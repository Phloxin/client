// Decoding on an NVIDIA GPU under NVIDIA's own driver: which render nodes that is, the CUDA device
// FFmpeg's NVDEC decoders share, and where they are freed. The pictures are copied into memory: no
// buffer of NVIDIA's driver is ever handed out.
//
// Freeing the last NVDEC decoder of a process blocks for up to about 270 ms, whatever its age
// (measured on driver 550: until the next of the driver's 250 ms ticks), and while it does no other
// decoder can be made. A decode has 250 ms before it counts as stuck. So no decoder is freed where
// it was used (`FreedElsewhere`), and one is made only while none is being freed (`Freeing::opening`).

use std::{
    ffi::CStr,
    mem::ManuallyDrop,
    ops::{Deref, DerefMut},
    sync::{
        Arc, Condvar, LazyLock, Mutex, MutexGuard, Weak,
        mpsc::{self, Sender},
    },
    time::{Duration, Instant},
};

use ffmpeg_sys_next as ff;

use super::va::is_nvidia_vaapi_driver;
use crate::{
    Error,
    video::ffi::{self, Buffer},
};

/// The kernel driver of the device behind the render node `node` ("nvidia", "amdgpu", "i915"), as
/// sysfs names it; `None` where there is no such node.
pub(crate) fn kernel_driver(node: &CStr) -> Option<String> {
    let node = std::fs::canonicalize(node.to_str().ok()?).ok()?;
    let driver = std::fs::read_link(std::path::Path::new("/sys/class/drm").join(node.file_name()?).join("device/driver")).ok()?;
    Some(driver.file_name()?.to_str()?.to_owned())
}

/// What decodes on a render node.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum DecodesOn<V> {
    /// The VA-API display that was opened on it.
    Vaapi(V),
    /// NVDEC, on the node's NVIDIA GPU.
    Nvdec,
}

/// Whether a CPU-memory-only decode device on the render node whose kernel driver is
/// `kernel_driver` uses NVDEC: only under NVIDIA's own driver, whose NVDEC copies decoded pictures
/// into CPU memory and needs no DMA-BUF support from the compositor.
pub(crate) fn cpu_backed_uses_nvdec(kernel_driver: Option<&str>) -> bool {
    kernel_driver == Some("nvidia")
}

/// What decodes on the render node whose kernel driver is `kernel_driver`: NVDEC under NVIDIA's own
/// driver, else the VA display `open_va` opens, with its driver's vendor string. NVIDIA's driver has
/// no VA-API of its own, and the bridge there is for it is never used, so none is opened there; a
/// VA display that turns out to be that bridge's, where sysfs named no driver, is let go. A GPU of
/// NVIDIA's under the kernel's nouveau driver decodes through VA-API as others do.
pub(crate) fn decodes_on<V>(kernel_driver: Option<&str>, open_va: impl FnOnce() -> Result<(V, String), Error>) -> Result<DecodesOn<V>, Error> {
    if kernel_driver == Some("nvidia") {
        return Ok(DecodesOn::Nvdec);
    }
    let (va, vendor) = open_va()?;
    Ok(if is_nvidia_vaapi_driver(&vendor) { DecodesOn::Nvdec } else { DecodesOn::Vaapi(va) })
}

/// An NVIDIA GPU that pictures are decoded on. Its CUDA device is made with the first decoder,
/// shared by every decoder there is meanwhile, and closed after the last: open, it holds about
/// 140 MB of the GPU's memory.
pub(crate) struct NvdecDevice {
    make: fn() -> Result<Buffer, String>,
    cuda: Mutex<Weak<Cuda>>,
}

/// FFmpeg's CUDA device context, closed on the thread that frees the decoders, after them.
pub(crate) struct Cuda(FreedElsewhere<CudaContext>);

struct CudaContext(Buffer);

// SAFETY: FFmpeg's device context is reference counted with atomic counts and only read once made;
// each call FFmpeg makes with it makes its CUDA context current on the calling thread first.
unsafe impl Send for CudaContext {}
unsafe impl Sync for CudaContext {}

impl Cuda {
    pub(crate) fn context(&self) -> &Buffer {
        &self.0.0
    }
}

impl NvdecDevice {
    pub(crate) fn new() -> NvdecDevice {
        NvdecDevice::made_by(cuda_context)
    }

    /// The same, its CUDA device made by `make`.
    pub(crate) fn made_by(make: fn() -> Result<Buffer, String>) -> NvdecDevice {
        NvdecDevice { make, cuda: Mutex::default() }
    }

    /// The CUDA device: the one there is, or a new one (about 80 ms).
    pub(crate) fn cuda(&self) -> Result<Arc<Cuda>, String> {
        let mut shared = lock(&self.cuda);
        if let Some(cuda) = shared.upgrade() {
            return Ok(cuda);
        }
        let began = Instant::now();
        let context = CudaContext((self.make)()?);
        tracing::info!(ms = ms(began.elapsed()), "CUDA device made for decoding");
        let cuda = Arc::new(Cuda(FreedElsewhere::new(context, "CUDA device", freeing())));
        *shared = Arc::downgrade(&cuda);
        Ok(cuda)
    }
}

/// FFmpeg's CUDA device on the first GPU CUDA lists. Fails where NVIDIA's driver library is not
/// there or lists no GPU.
fn cuda_context() -> Result<Buffer, String> {
    ffi::quiet_logs();
    ffi::device(ff::AVHWDeviceType::AV_HWDEVICE_TYPE_CUDA, c"0").map_err(|e| format!("no CUDA device: {e}"))
}

/// Where this process's NVDEC decoders and CUDA devices are freed: one thread for all of them, as
/// the driver's own lock is the process's.
pub(crate) fn freeing() -> &'static Freeing {
    static FREEING: LazyLock<Freeing> = LazyLock::new(Freeing::start);
    &FREEING
}

/// A thread that frees what is handed to it, one thing after another, and the turns that keep a
/// free and the making of a decoder apart.
#[derive(Clone, Debug)]
pub(crate) struct Freeing {
    queue: Sender<Freed>,
    turns: Arc<Turns>,
}

struct Freed {
    what: &'static str,
    value: Box<dyn Send>,
}

#[derive(Debug, Default)]
struct Turns {
    now: Mutex<Turn>,
    changed: Condvar,
}

#[derive(Debug, Default)]
struct Turn {
    /// Sinks that are making their decoder.
    opening: usize,
    /// Something is being freed.
    freeing: bool,
}

impl Freeing {
    pub(crate) fn start() -> Freeing {
        let (queue, freed) = mpsc::channel::<Freed>();
        let turns = Arc::new(Turns::default());
        let turn = turns.clone();
        let spawned = std::thread::Builder::new().name("pylon-media decoder free".into()).spawn(move || {
            for Freed { what, value } in freed {
                let mut now = lock(&turn.now);
                while now.opening > 0 {
                    now = turn.changed.wait(now).unwrap_or_else(|e| e.into_inner());
                }
                now.freeing = true;
                drop(now);
                let began = Instant::now();
                drop(value);
                tracing::debug!(what, ms = ms(began.elapsed()), "freed");
                lock(&turn.now).freeing = false;
                turn.changed.notify_all();
            }
        });
        if let Err(error) = spawned {
            // Each thing is then freed where it is let go of.
            tracing::error!(%error, "no thread to free decoders on");
        }
        Freeing { queue, turns }
    }

    /// A turn to make a decoder in: nothing is freed until it is dropped. Waits for the free there
    /// is now, at most `bound`; `None` when it still goes on then.
    pub(crate) fn opening(&self, bound: Duration) -> Option<Opening> {
        let now = lock(&self.turns.now);
        let (mut now, _) = self.turns.changed.wait_timeout_while(now, bound, |now| now.freeing).unwrap_or_else(|e| e.into_inner());
        if now.freeing {
            return None;
        }
        now.opening += 1;
        Some(Opening(Some(self.turns.clone())))
    }
}

/// A sink's turn to make its decoder (`Freeing::opening`).
pub(crate) struct Opening(Option<Arc<Turns>>);

impl Opening {
    /// For a decoder that no free is kept apart from.
    pub(crate) fn at_any_time() -> Opening {
        Opening(None)
    }
}

impl Drop for Opening {
    fn drop(&mut self) {
        if let Some(turns) = &self.0 {
            lock(&turns.now).opening -= 1;
            turns.changed.notify_all();
        }
    }
}

/// A value that is freed on `Freeing`'s thread, wherever it is dropped.
pub(crate) struct FreedElsewhere<T: Send + 'static> {
    value: ManuallyDrop<T>,
    what: &'static str,
    freeing: Freeing,
}

impl<T: Send + 'static> FreedElsewhere<T> {
    pub(crate) fn new(value: T, what: &'static str, freeing: &Freeing) -> FreedElsewhere<T> {
        FreedElsewhere { value: ManuallyDrop::new(value), what, freeing: freeing.clone() }
    }
}

impl<T: Send + 'static> Deref for FreedElsewhere<T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.value
    }
}

impl<T: Send + 'static> DerefMut for FreedElsewhere<T> {
    fn deref_mut(&mut self) -> &mut T {
        &mut self.value
    }
}

impl<T: Send + 'static> Drop for FreedElsewhere<T> {
    fn drop(&mut self) {
        // SAFETY: taken once, here, and not used again.
        let value = unsafe { ManuallyDrop::take(&mut self.value) };
        // Without its thread the queue hands the value back, and it is freed here.
        let _ = self.freeing.queue.send(Freed { what: self.what, value: Box::new(value) });
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

fn ms(time: Duration) -> f64 {
    time.as_secs_f64() * 1000.0
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    /// What decodes on `node` of a machine whose render nodes are `nodes`, each with its kernel
    /// driver and the vendor string of its VA driver, if it has one.
    fn on(node: &str, nodes: &[(&str, &str, Option<&str>)]) -> Result<DecodesOn<()>, Error> {
        let found = nodes.iter().find(|(name, ..)| *name == node);
        decodes_on(found.map(|(_, driver, _)| *driver), || match found.and_then(|(.., va)| *va) {
            Some(vendor) => Ok(((), vendor.to_owned())),
            None => Err(Error::Media("no VA display".into())),
        })
    }

    const RADEONSI: &str = "Mesa Gallium driver 26.3.1 for AMD Radeon RX 7900 XTX (radeonsi, navi31, ACO, DRM 3.64, 7.3.6)";
    const IHD: &str = "Intel iHD driver for Intel(R) Gen Graphics - 25.2.6";
    const BRIDGE: &str = "VA-API NVDEC driver [direct backend]";

    #[test]
    fn a_machine_with_an_nvidia_gpu_alone_decodes_through_nvdec_and_opens_no_va_display() {
        assert_eq!(on("renderD128", &[("renderD128", "nvidia", None)]).unwrap(), DecodesOn::Nvdec);
        assert_eq!(on("renderD128", &[("renderD128", "nvidia", Some(BRIDGE))]).unwrap(), DecodesOn::Nvdec);
        let chosen = decodes_on::<()>(Some("nvidia"), || panic!("a VA display was opened on NVIDIA's driver"));
        assert_eq!(chosen.unwrap(), DecodesOn::Nvdec);
    }

    #[test]
    fn beside_an_amd_or_intel_gpu_the_node_that_is_decoded_on_decides() {
        for (driver, vendor) in [("amdgpu", RADEONSI), ("i915", IHD), ("xe", IHD)] {
            for (theirs, nvidias) in [("renderD128", "renderD129"), ("renderD129", "renderD128")] {
                let nodes = [(theirs, driver, Some(vendor)), (nvidias, "nvidia", None)];
                assert_eq!(on(theirs, &nodes).unwrap(), DecodesOn::Vaapi(()), "{driver} on {theirs}");
                assert_eq!(on(nvidias, &nodes).unwrap(), DecodesOn::Nvdec, "NVIDIA beside {driver} on {nvidias}");
            }
        }
    }

    #[test]
    fn a_gpu_without_a_va_driver_does_not_decode_even_beside_an_nvidia_one() {
        assert!(on("renderD128", &[("renderD128", "amdgpu", None), ("renderD129", "nvidia", None)]).is_err());
    }

    #[test]
    fn a_machine_without_a_gpu_has_nothing_that_decodes() {
        assert!(on("renderD128", &[]).is_err());
        assert_eq!(kernel_driver(c"/dev/dri/no-such-render-node"), None);
    }

    #[test]
    fn an_nvidia_gpu_under_nouveau_decodes_through_vaapi() {
        let nouveau = "Mesa Gallium driver 25.0.1 for NVE7";
        assert_eq!(on("renderD128", &[("renderD128", "nouveau", Some(nouveau))]).unwrap(), DecodesOn::Vaapi(()));
    }

    #[test]
    fn cpu_backed_device_uses_nvdec_only_under_nvidias_driver() {
        assert!(cpu_backed_uses_nvdec(Some("nvidia")));
        for other in [Some("amdgpu"), Some("i915"), Some("xe"), Some("nouveau"), None] {
            assert!(!cpu_backed_uses_nvdec(other), "{other:?}");
        }
    }

    #[test]
    fn a_va_display_that_is_the_bridge_to_nvdec_is_let_go_where_no_kernel_driver_is_named() {
        assert_eq!(decodes_on(None, || Ok(((), BRIDGE.to_owned()))).unwrap(), DecodesOn::Nvdec);
    }

    #[test]
    fn decoders_at_the_same_time_share_one_cuda_device_and_after_the_last_a_new_one_is_made() {
        static MADE: AtomicUsize = AtomicUsize::new(0);
        fn make() -> Result<Buffer, String> {
            MADE.fetch_add(1, Ordering::AcqRel);
            // SAFETY: plain allocation; nothing reads it as a device.
            Ok(Buffer(unsafe { ff::av_buffer_allocz(1) }))
        }
        let device = NvdecDevice::made_by(make);
        assert_eq!(MADE.load(Ordering::Acquire), 0, "made before a decoder needs it");
        let first = device.cuda().unwrap();
        let second = device.cuda().unwrap();
        assert_eq!(first.context().0, second.context().0);
        drop(first);
        let third = device.cuda().unwrap();
        assert_eq!(MADE.load(Ordering::Acquire), 1);
        drop((second, third));
        drop(device.cuda().unwrap());
        assert_eq!(MADE.load(Ordering::Acquire), 2);
    }

    #[test]
    fn no_turn_to_open_is_given_while_a_free_runs_and_no_free_begins_during_one() {
        struct SlowToFree(mpsc::Receiver<()>, Sender<()>);
        impl Drop for SlowToFree {
            fn drop(&mut self) {
                let _ = self.1.send(());
                let _ = self.0.recv();
            }
        }
        let long = Duration::from_secs(5);
        let freeing = Freeing::start();
        let (end, ends) = mpsc::channel();
        let (began, begins) = mpsc::channel();
        let slow = FreedElsewhere::new(SlowToFree(ends, began), "test", &freeing);

        let turns = (freeing.opening(Duration::ZERO).expect("nothing is freed"), freeing.opening(Duration::ZERO).expect("two may open at once"));
        drop(slow);
        drop(turns.0);
        assert!(begins.recv_timeout(Duration::from_millis(50)).is_err(), "freed while a decoder was being opened");
        drop(turns.1);
        begins.recv_timeout(long).expect("freed once none is being opened");

        assert!(freeing.opening(Duration::from_millis(20)).is_none(), "a turn given while a free runs");
        let waits = std::thread::spawn({
            let freeing = freeing.clone();
            move || freeing.opening(long).is_some()
        });
        end.send(()).unwrap();
        assert!(waits.join().unwrap(), "no turn once the free ended");
    }
}
