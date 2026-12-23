// Pictures in memory, packed and planar.
//
// A picture is megabytes, and memory that new comes with a page fault for every 4 KB written to it
// the first time. So the bytes of a picture come from a pool and go back to it when the picture is
// dropped.

use std::{
    fmt,
    ops::{Deref, DerefMut},
    sync::{Arc, Mutex},
    time::Instant,
};

use super::super::RawFrame;
use crate::Error;

/// Unused buffers a pool keeps at most.
const KEPT: usize = 4;
/// Lines of a planar picture start this many bytes apart, or a multiple: a cache line.
const LINE_ALIGN: usize = 64;

/// The unused buffers of pictures that were dropped, for the next ones. A clone is the same pool.
#[derive(Clone, Debug, Default)]
pub struct PicturePool {
    unused: Arc<Mutex<Vec<Vec<u8>>>>,
}

impl PicturePool {
    pub fn new() -> PicturePool {
        PicturePool::default()
    }

    /// `length` bytes: those of an earlier picture as it left them, or new ones, zeros. When there
    /// is no unused buffer of this length the unused ones of other lengths are freed: the pictures
    /// have changed their size.
    fn take(&self, length: usize) -> PooledBytes {
        let bytes = self.unused.lock().ok().and_then(|mut unused| {
            let found = unused.iter().position(|bytes| bytes.len() == length);
            if found.is_none() {
                unused.clear();
            }
            found.map(|at| unused.swap_remove(at))
        });
        PooledBytes { bytes: bytes.unwrap_or_else(|| vec![0; length]), pool: self.clone() }
    }
}

/// The bytes of a picture, given back to their pool when dropped.
struct PooledBytes {
    bytes: Vec<u8>,
    pool: PicturePool,
}

impl Deref for PooledBytes {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        &self.bytes
    }
}

impl DerefMut for PooledBytes {
    fn deref_mut(&mut self) -> &mut [u8] {
        &mut self.bytes
    }
}

impl Drop for PooledBytes {
    fn drop(&mut self) {
        if let Ok(mut unused) = self.pool.unused.lock()
            && unused.len() < KEPT
        {
            unused.push(std::mem::take(&mut self.bytes));
        }
    }
}

impl fmt::Debug for PooledBytes {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} bytes", self.bytes.len())
    }
}

/// The order of a packed pixel's four bytes. The fourth is ignored, so BGRA is `Bgrx` and RGBA is
/// `Rgbx`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PackedFormat {
    Bgrx,
    Rgbx,
}

/// One picture in memory, its bytes given back to a pool when dropped.
#[derive(Debug)]
pub struct MemoryFrame {
    pub width: u32,
    pub height: u32,
    pub format: PackedFormat,
    /// Bytes from the start of one line to the start of the next.
    pub stride: usize,
    bytes: PooledBytes,
    pub capture_time: Instant,
}

impl MemoryFrame {
    /// A picture with `stride * height` bytes from `pool`. They hold whatever an earlier picture
    /// left in them: the caller writes the whole picture.
    pub fn new(pool: &PicturePool, width: u32, height: u32, format: PackedFormat, stride: usize, capture_time: Instant) -> Result<MemoryFrame, Error> {
        let length = stride.checked_mul(height as usize);
        let Some(length) = length.filter(|_| width > 0 && height > 0 && stride / 4 >= width as usize) else {
            return Err(Error::Media(format!("a picture of {width}x{height} in lines of {stride} bytes")));
        };
        Ok(MemoryFrame { width, height, format, stride, bytes: pool.take(length), capture_time })
    }

    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    pub fn bytes_mut(&mut self) -> &mut [u8] {
        &mut self.bytes
    }

    pub fn packed(&self) -> Packed<'_> {
        Packed { width: self.width as usize, height: self.height as usize, format: self.format, stride: self.stride, bytes: &self.bytes }
    }
}

impl RawFrame for MemoryFrame {
    fn capture_time(&self) -> Instant {
        self.capture_time
    }
}

/// A packed picture somewhere in memory: a `MemoryFrame`'s, or one still in the buffer it came in.
#[derive(Clone, Copy)]
pub struct Packed<'a> {
    pub width: usize,
    pub height: usize,
    pub format: PackedFormat,
    /// Bytes from the start of one line to the start of the next.
    pub stride: usize,
    /// From the first pixel to at least the last one. The last line needs no padding after it.
    pub bytes: &'a [u8],
}

impl<'a> Packed<'a> {
    /// Whether the picture is all there.
    pub(super) fn check(&self) -> Result<(), Error> {
        let needed = (self.width > 0 && self.height > 0 && self.stride / 4 >= self.width)
            .then(|| self.stride.checked_mul(self.height - 1)?.checked_add(self.width * 4))
            .flatten();
        match needed {
            Some(needed) if self.bytes.len() >= needed => Ok(()),
            _ => Err(Error::Media(format!("a picture of {}x{} in {} bytes, its lines {} apart", self.width, self.height, self.bytes.len(), self.stride))),
        }
    }

    /// The first `width` pixels of line `y`.
    pub(super) fn line(&self, y: usize, width: usize) -> &'a [u8] {
        &self.bytes[y * self.stride..][..width * 4]
    }
}

/// One plane of a planar picture.
#[derive(Clone, Copy)]
pub struct Plane<'a> {
    pub width: usize,
    pub height: usize,
    pub stride: usize,
    /// From the first sample to at least the last one.
    pub bytes: &'a [u8],
}

impl<'a> Plane<'a> {
    pub fn line(&self, y: usize) -> &'a [u8] {
        &self.bytes[y * self.stride..][..self.width]
    }
}

/// One plane of a planar picture, to write.
pub struct PlaneMut<'a> {
    pub width: usize,
    pub height: usize,
    pub stride: usize,
    /// From the first sample to at least the last one.
    pub bytes: &'a mut [u8],
}

impl PlaneMut<'_> {
    pub fn line(&mut self, y: usize) -> &mut [u8] {
        &mut self.bytes[y * self.stride..][..self.width]
    }

    /// The lines `y` and `y + 1`.
    pub(super) fn two_lines(&mut self, y: usize) -> [&mut [u8]; 2] {
        let (first, second) = self.bytes[y * self.stride..].split_at_mut(self.stride);
        [&mut first[..self.width], &mut second[..self.width]]
    }
}

/// A planar picture with one sample of each chroma for every 2x2 pixels, its width and height
/// even, its bytes from a pool.
#[derive(Debug)]
pub struct I420 {
    width: usize,
    height: usize,
    y_stride: usize,
    chroma_stride: usize,
    /// The planes one after the other: Y, U, V.
    bytes: PooledBytes,
}

impl I420 {
    /// A picture with bytes from `pool`. They hold whatever an earlier picture left in them: the
    /// caller writes all three planes.
    pub fn new(pool: &PicturePool, width: u32, height: u32) -> Result<I420, Error> {
        if width == 0 || height == 0 || !width.is_multiple_of(2) || !height.is_multiple_of(2) {
            return Err(Error::Media(format!("a planar picture of {width}x{height}: even sides are needed")));
        }
        let (width, height) = (width as usize, height as usize);
        let y_stride = width.next_multiple_of(LINE_ALIGN);
        let chroma_stride = (width / 2).next_multiple_of(LINE_ALIGN);
        let length = y_stride.checked_add(chroma_stride).and_then(|line| line.checked_mul(height));
        let length = length.ok_or_else(|| Error::Media(format!("a planar picture of {width}x{height}")))?;
        Ok(I420 { width, height, y_stride, chroma_stride, bytes: pool.take(length) })
    }

    pub fn width(&self) -> u32 {
        self.width as u32
    }

    pub fn height(&self) -> u32 {
        self.height as u32
    }

    /// The planes Y, U and V.
    pub fn planes(&self) -> [Plane<'_>; 3] {
        let (y, chroma) = self.bytes.split_at(self.y_stride * self.height);
        let (u, v) = chroma.split_at(self.chroma_stride * self.height / 2);
        let chroma = |bytes| Plane { width: self.width / 2, height: self.height / 2, stride: self.chroma_stride, bytes };
        [Plane { width: self.width, height: self.height, stride: self.y_stride, bytes: y }, chroma(u), chroma(v)]
    }

    /// The planes Y, U and V, to write.
    pub fn planes_mut(&mut self) -> [PlaneMut<'_>; 3] {
        let (width, height, stride) = (self.width / 2, self.height / 2, self.chroma_stride);
        let (y, chroma) = self.bytes.split_at_mut(self.y_stride * self.height);
        let (u, v) = chroma.split_at_mut(stride * height);
        let chroma = |bytes| PlaneMut { width, height, stride, bytes };
        [PlaneMut { width: self.width, height: self.height, stride: self.y_stride, bytes: y }, chroma(u), chroma(v)]
    }
}

/// What the tests of the vector code share.
#[cfg(test)]
pub(super) mod testing {
    /// Repeatable bytes without a pattern that a swapped or shifted lane could hide in.
    pub(crate) fn noise(length: usize, seed: u32) -> Vec<u8> {
        let mut state = seed | 1;
        (0..length)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 17;
                state ^= state << 5;
                (state >> 16) as u8
            })
            .collect()
    }

    /// The vector code runs in what follows. A test that means it fails on another processor, so
    /// that a pass always means that the vector code ran.
    #[cfg(target_arch = "x86_64")]
    pub(crate) fn needs_avx2() {
        assert!(std::arch::is_x86_feature_detected!("avx2"), "this test needs a processor with AVX2");
    }

    /// Memory between two pages that no access is allowed to: reading or writing one byte before
    /// the first or after the last byte ends the test process with a segmentation fault.
    #[cfg(target_os = "linux")]
    pub(crate) struct Guarded {
        base: *mut u8,
        page: usize,
        inner: usize,
    }

    #[cfg(target_os = "linux")]
    impl Guarded {
        pub(crate) fn new(at_least: usize) -> Self {
            // SAFETY: a new anonymous mapping, checked, whose first and last pages then lose all
            // access; nothing else points into it.
            unsafe {
                let page = libc::sysconf(libc::_SC_PAGESIZE) as usize;
                let inner = at_least.next_multiple_of(page);
                let access = libc::PROT_READ | libc::PROT_WRITE;
                let base = libc::mmap(std::ptr::null_mut(), inner + 2 * page, access, libc::MAP_PRIVATE | libc::MAP_ANONYMOUS, -1, 0);
                assert_ne!(base, libc::MAP_FAILED);
                let base = base.cast::<u8>();
                for guard in [base, base.add(page + inner)] {
                    assert_eq!(libc::mprotect(guard.cast(), page, libc::PROT_NONE), 0);
                }
                Self { base, page, inner }
            }
        }

        /// `length` bytes that touch the guard page after them, or the one before them.
        pub(crate) fn against_guard(&mut self, length: usize, after: bool) -> &mut [u8] {
            // SAFETY: `inner` readable and writable bytes after the first page, zeroed by the
            // kernel, borrowed for as long as `self` is.
            let bytes = unsafe { std::slice::from_raw_parts_mut(self.base.add(self.page), self.inner) };
            let start = if after { self.inner - length } else { 0 };
            &mut bytes[start..start + length]
        }
    }

    #[cfg(target_os = "linux")]
    impl Drop for Guarded {
        fn drop(&mut self) {
            // SAFETY: the whole mapping made in `new`; no borrow of it outlives `self`.
            unsafe { libc::munmap(self.base.cast(), self.inner + 2 * self.page) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unused(pool: &PicturePool) -> Vec<usize> {
        pool.unused.lock().unwrap().iter().map(Vec::len).collect()
    }

    #[test]
    fn a_dropped_pictures_bytes_are_the_next_pictures_of_the_same_size() {
        let pool = PicturePool::new();
        let mut first = MemoryFrame::new(&pool, 6, 4, PackedFormat::Bgrx, 32, Instant::now()).unwrap();
        assert!(first.bytes().iter().all(|&b| b == 0));
        first.bytes_mut().fill(7);
        let at = first.bytes().as_ptr();
        // While the first is held a second one has bytes of its own.
        let second = MemoryFrame::new(&pool, 6, 4, PackedFormat::Bgrx, 32, Instant::now()).unwrap();
        assert_ne!(second.bytes().as_ptr(), at);
        drop(first);
        let third = MemoryFrame::new(&pool, 6, 4, PackedFormat::Rgbx, 32, Instant::now()).unwrap();
        assert_eq!(third.bytes().as_ptr(), at);
        assert_eq!(third.bytes(), [7; 32 * 4]);
        assert!(unused(&pool).is_empty());
    }

    #[test]
    fn a_new_size_frees_the_unused_buffers_of_the_old_and_two_sizes_in_turn_both_stay() {
        let pool = PicturePool::new();
        let (small, large) = ((2, 2), (128, 2));
        let picture = |size: (u32, u32)| I420::new(&pool, size.0, size.1).unwrap();
        drop((picture(small), picture(small)));
        assert_eq!(unused(&pool), [256, 256]);
        drop(picture(large));
        assert_eq!(unused(&pool), [384]);
        // Both held at once, as a camera's two layers are: after that both are found again.
        drop((picture(small), picture(large)));
        for size in [small, large, small, large] {
            drop(picture(size));
            let mut lengths = unused(&pool);
            lengths.sort();
            assert_eq!(lengths, [256, 384]);
        }
    }

    #[test]
    fn a_pool_keeps_no_more_than_its_limit() {
        let pool = PicturePool::new();
        let held: Vec<I420> = (0..KEPT + 3).map(|_| I420::new(&pool, 2, 2).unwrap()).collect();
        drop(held);
        assert_eq!(unused(&pool).len(), KEPT);
    }

    #[test]
    fn the_planes_of_a_planar_picture_have_their_sizes_and_do_not_overlap() {
        for (width, height) in [(2, 2), (62, 6), (64, 6), (66, 6), (130, 34), (1920, 1080)] {
            let mut picture = I420::new(&PicturePool::new(), width, height).unwrap();
            assert_eq!((picture.width(), picture.height()), (width, height));
            for (value, mut plane) in (1..).zip(picture.planes_mut()) {
                for y in 0..plane.height {
                    plane.line(y).fill(value);
                }
            }
            let sizes = [(width, height), (width / 2, height / 2), (width / 2, height / 2)];
            for ((value, plane), (width, height)) in (1..).zip(picture.planes()).zip(sizes) {
                assert_eq!((plane.width, plane.height), (width as usize, height as usize));
                assert!((0..plane.height).all(|y| plane.line(y).iter().all(|&sample| sample == value)));
            }
        }
    }

    #[test]
    fn a_picture_without_pixels_with_odd_planes_or_with_lines_too_short_is_refused() {
        let pool = PicturePool::new();
        for (width, height) in [(0, 2), (2, 0), (3, 2), (2, 3)] {
            assert!(I420::new(&pool, width, height).is_err(), "{width}x{height}");
        }
        for (width, height, stride) in [(0, 2, 16), (2, 0, 16), (5, 2, 19), (5, 2, 0), (1, 2, usize::MAX)] {
            assert!(MemoryFrame::new(&pool, width, height, PackedFormat::Bgrx, stride, Instant::now()).is_err(), "{width}x{height} {stride}");
        }
        assert!(MemoryFrame::new(&pool, 5, 2, PackedFormat::Bgrx, 20, Instant::now()).is_ok());
    }
}
