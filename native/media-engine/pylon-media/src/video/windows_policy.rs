// Portable decision helpers and synchronization used by the Windows encoder and
// Windows Graphics Capture session, kept here so their logic is unit-tested on
// Linux as well as Windows.

use std::sync::{Mutex, MutexGuard};

/// Which of libavcodec's hardware encoders runs on Windows, from the adapter's vendor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum D3d11Backend {
    /// `h264_qsv`, fed Quick Sync frames mapped from the D3D11 textures.
    QuickSync,
    /// `h264_nvenc`, fed the D3D11 textures.
    Nvenc,
    /// `h264_amf` or `av1_amf`, fed the D3D11 textures.
    Amf,
}

/// Whether a rebuilt D3D11 video-processor import should reuse the previous
/// import's output texture pool (and any derived Quick Sync frames context).
pub(crate) fn reuse_encoder_output_pool(
    backend: D3d11Backend,
    import_output: (u32, u32),
    target_output: (u32, u32),
) -> bool {
    if import_output != target_output {
        return false;
    }
    // Every backend keeps the open encoder's output pool across input-only resizes:
    // NVENC holds raw registered pointers to its textures, Quick Sync holds a derived
    // QSV frames context backed by it, and AMF aborts on frames from another pool.
    matches!(backend, D3d11Backend::QuickSync | D3d11Backend::Nvenc | D3d11Backend::Amf)
}

/// Serializes free-threaded capture callbacks against each other and against teardown.
///
/// `RemoveFrameArrived` does not wait for an in-flight WinRT MTA callback to exit.
/// Holding the gate across each callback and marking it stopped under the same lock
/// during teardown ensures the pool is not closed while a callback runs, and prevents
/// concurrent resize callbacks from overwriting a newer full-size frame with an older
/// clipped one.
#[derive(Default)]
pub(crate) struct CallbackGate(Mutex<bool>);

impl CallbackGate {
    /// Enters a callback while capture is active, or returns `None` once stopped.
    pub(crate) fn enter(&self) -> Option<MutexGuard<'_, bool>> {
        let guard = self.0.lock().ok()?;
        (!*guard).then_some(guard)
    }

    /// Marks callbacks stopped and waits for any in-flight callback to return.
    pub(crate) fn stop(&self) {
        if let Ok(mut stopped) = self.0.lock() {
            *stopped = true;
        }
    }
}

/// Picture dimensions to deliver for a captured frame with content size `content`
/// and backing texture size `texture`, or `None` when the content is empty or
/// exceeds the texture.
pub(crate) fn capture_frame_size(content: (i32, i32), texture: (u32, u32)) -> Option<(u32, u32)> {
    if content.0 <= 0 || content.1 <= 0 {
        return None;
    }
    let (cw, ch) = (content.0 as u32, content.1 as u32);
    // An upward resize can still yield an old surface smaller than ContentSize
    // before pool recreation takes effect; drop it instead of delivering a clipped corner.
    if cw > texture.0 || ch > texture.1 {
        return None;
    }
    Some((cw, ch))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        sync::{Arc, mpsc},
        thread,
        time::Duration,
    };

    #[test]
    fn encoder_reuses_output_pool_across_input_resizes_for_every_backend() {
        for backend in [D3d11Backend::QuickSync, D3d11Backend::Nvenc, D3d11Backend::Amf] {
            assert!(
                reuse_encoder_output_pool(backend, (1920, 1080), (1920, 1080)),
                "{backend:?} should reuse its output pool when the encoded size is unchanged"
            );
            assert!(
                !reuse_encoder_output_pool(backend, (1920, 1080), (1280, 720)),
                "{backend:?} must not reuse its output pool when the encoded size changed"
            );
        }
    }

    #[test]
    fn clipped_upward_resize_capture_frames_are_dropped_while_down_resizes_pass() {
        assert_eq!(capture_frame_size((1920, 1080), (800, 600)), None);
        assert_eq!(capture_frame_size((1200, 600), (1000, 800)), None);
        assert_eq!(capture_frame_size((1000, 900), (1000, 800)), None);
        assert_eq!(capture_frame_size((0, 600), (800, 600)), None);
        assert_eq!(capture_frame_size((800, -1), (800, 600)), None);
        assert_eq!(capture_frame_size((800, 600), (1920, 1080)), Some((800, 600)));
        assert_eq!(capture_frame_size((1920, 1080), (1920, 1080)), Some((1920, 1080)));
    }

    #[test]
    fn callback_gate_blocks_teardown_until_in_flight_callback_exits_then_rejects_new_ones() {
        let gate = Arc::new(CallbackGate::default());
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let (stopped_tx, stopped_rx) = mpsc::channel();

        let callback_gate = gate.clone();
        let callback = thread::spawn(move || {
            let guard = callback_gate.enter().expect("active gate admits callback");
            entered_tx.send(()).unwrap();
            release_rx.recv().unwrap();
            drop(guard);
        });

        entered_rx.recv().unwrap();
        let stopper_gate = gate.clone();
        let stopper = thread::spawn(move || {
            stopper_gate.stop();
            stopped_tx.send(()).unwrap();
        });

        assert!(
            stopped_rx.recv_timeout(Duration::from_millis(50)).is_err(),
            "stop must wait for the in-flight callback to exit"
        );
        release_tx.send(()).unwrap();
        stopped_rx.recv_timeout(Duration::from_secs(2)).expect("stop returns after callback exits");
        callback.join().unwrap();
        stopper.join().unwrap();

        assert!(gate.enter().is_none(), "stopped gate rejects subsequent callbacks");
    }
}
