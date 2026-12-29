//! Pictures from the helper to the client: three places in shared memory, of which the helper
//! writes one while the client copies out of another, so neither ever waits for the other and the
//! newest picture is always the one that is taken.
//!
//! Each place has a word that says whose it is. The helper takes a place that is free, or else the
//! oldest picture nobody has taken yet; the client takes one by its number. Both do so with one
//! atomic exchange, so a picture being copied is never written to, and one being written is never
//! copied.
//!
//! Every picture is copied whole. The engine does say which parts of one are new, but leaves some
//! out when much changes at once, so a picture put together from those parts keeps old ones.

use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

use crate::{
    memory::SharedMemory,
    messages::{Painted, Rect},
};

pub const SLOTS: usize = 3;
/// Bytes of a pixel: blue, green, red and alpha, multiplied by it.
pub const PIXEL: usize = 4;
/// Before the places: their words.
const HEAD: usize = 4096;

/// Whose a place is, in the two lowest bits of its word. Above them is the picture's number.
const FREE: u64 = 0;
const WRITING: u64 = 1;
const READY: u64 = 2;
const TAKEN: u64 = 3;

const fn word(serial: u64, owner: u64) -> u64 {
    serial << 2 | owner
}

/// The memory for pictures of up to `slot` bytes each.
pub fn memory_len(slot: usize) -> usize {
    HEAD + SLOTS * slot.next_multiple_of(64)
}

/// How large a picture the memory takes.
pub fn slot_len(memory: &SharedMemory) -> usize {
    // Whole cache lines, so that every place starts on one.
    (memory.len().saturating_sub(HEAD) / SLOTS) & !63
}

/// The word of each place.
fn words(memory: &SharedMemory) -> &[AtomicU64; SLOTS] {
    assert!(memory.len() >= HEAD);
    // SAFETY: the memory is at least a page, aligned to one, and lives as long as the reference.
    // Both processes reach these bytes only as atomics, and any value is a valid one.
    unsafe { &*memory.base().cast::<[AtomicU64; SLOTS]>() }
}

/// Where a place's bytes start. They stay inside the memory for `slot_len` bytes.
fn slot(memory: &SharedMemory, at: usize) -> *mut u8 {
    assert!(at < SLOTS);
    // SAFETY: `HEAD` and `SLOTS` times `slot_len` fit in the memory by how `slot_len` is made.
    unsafe { memory.base().add(HEAD + at * slot_len(memory)) }
}

/// A sum of every byte that depends on where each is.
pub fn checksum(bytes: &[u8]) -> u64 {
    let (words, rest) = bytes.as_chunks::<8>();
    let step = |sum: u64, word: u64| {
        (sum ^ word)
            .wrapping_mul(0x9e37_79b9_7f4a_7c15)
            .rotate_left(29)
    };
    let sum = words.iter().fold(bytes.len() as u64, |sum, word| {
        step(sum, u64::from_le_bytes(*word))
    });
    rest.iter().fold(sum, |sum, byte| step(sum, (*byte).into()))
}

/// A part of the picture, by its edges.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Area {
    left: usize,
    top: usize,
    right: usize,
    bottom: usize,
}

impl Area {
    /// None when nothing of it is inside a picture of this size.
    fn within(rect: Rect, width: usize, height: usize) -> Option<Self> {
        let edge = |at: i32, most: usize| (at.max(0) as usize).min(most);
        let area = Self {
            left: edge(rect.x, width),
            top: edge(rect.y, height),
            right: edge(rect.x.saturating_add(rect.width), width),
            bottom: edge(rect.y.saturating_add(rect.height), height),
        };
        (area.left < area.right && area.top < area.bottom).then_some(area)
    }
}

/// A picture as the browser engine hands it over.
#[derive(Clone, Copy)]
pub struct Drawn<'a> {
    pub pixels: &'a [u8],
    pub width: u32,
    pub height: u32,
    /// Something the engine draws apart, to go on top: an open list of choices.
    pub over: Option<Over<'a>>,
}

#[derive(Clone, Copy)]
pub struct Over<'a> {
    pub pixels: &'a [u8],
    pub at: Rect,
}

/// The helper's end.
pub struct PictureWriter {
    memory: SharedMemory,
    serial: u64,
    overwritten: u64,
}

impl PictureWriter {
    pub fn new(memory: SharedMemory) -> Self {
        Self {
            memory,
            serial: 0,
            overwritten: 0,
        }
    }

    /// Goes on in other memory. Pictures keep their numbers.
    pub fn replace(&mut self, memory: SharedMemory) {
        self.memory = memory;
    }

    /// Puts the picture into a place and gives it to the client. None when it does not fit, when
    /// its bytes are not those of its size, or when the client holds every place.
    pub fn write(&mut self, drawn: Drawn<'_>, generation: u32) -> Option<Painted> {
        let (width, height) = (drawn.width as usize, drawn.height as usize);
        let len = width.checked_mul(height)?.checked_mul(PIXEL)?;
        if len == 0 || len != drawn.pixels.len() || len > slot_len(&self.memory) {
            return None;
        }
        let at = self.take_place()?;
        let whole = Area {
            left: 0,
            top: 0,
            right: width,
            bottom: height,
        };
        self.copy(at, drawn.pixels, whole, (0, 0), width, width);
        if let Some(over) = drawn.over {
            self.lay_over(at, over, width, height);
        }
        self.serial += 1;
        // Everything written above is there for whoever takes the place after this.
        words(&self.memory)[at].store(word(self.serial, READY), Ordering::Release);
        Some(Painted {
            generation,
            slot: at as u32,
            serial: self.serial,
            width: drawn.width,
            height: drawn.height,
            painted_us: 0,
            copy_us: 0,
            overwritten: self.overwritten,
            checksum: None,
        })
    }

    /// Lays it over what the place has, as much of it as is inside the picture.
    fn lay_over(&self, at: usize, over: Over<'_>, width: usize, height: usize) {
        let Some(area) = Area::within(over.at, width, height) else {
            return;
        };
        let (across, down) = (over.at.width as usize, over.at.height as usize);
        if over.pixels.len() != across * down * PIXEL {
            return;
        }
        // Where the part that is inside the picture starts in what is laid over it.
        let from = (
            (area.left as i64 - i64::from(over.at.x)) as usize,
            (area.top as i64 - i64::from(over.at.y)) as usize,
        );
        self.copy(at, over.pixels, area, from, across, width);
    }

    /// Copies `area` of the place's picture, which is `width` pixels wide, from the pixels at `from`
    /// in a picture `across` pixels wide.
    fn copy(
        &self,
        at: usize,
        pixels: &[u8],
        area: Area,
        from: (usize, usize),
        across: usize,
        width: usize,
    ) {
        let slot = slot(&self.memory, at);
        let copy = |source: &[u8], offset: usize| {
            assert!(offset + source.len() <= slot_len(&self.memory));
            // SAFETY: inside the place, which is ours alone until its word says otherwise, and the
            // source is not in shared memory.
            unsafe {
                std::ptr::copy_nonoverlapping(source.as_ptr(), slot.add(offset), source.len());
            }
        };
        let row = (area.right - area.left) * PIXEL;
        if row == width * PIXEL && across == width {
            let start = from.1 * across * PIXEL;
            let len = (area.bottom - area.top) * row;
            copy(&pixels[start..start + len], area.top * width * PIXEL);
            return;
        }
        for y in 0..area.bottom - area.top {
            let start = ((from.1 + y) * across + from.0) * PIXEL;
            let to = ((area.top + y) * width + area.left) * PIXEL;
            copy(&pixels[start..start + row], to);
        }
    }

    /// Takes a place to write: a free one, or the one with the oldest picture nobody has taken.
    fn take_place(&mut self) -> Option<usize> {
        // The client can take or free a place in between; it holds one at a time, so another look
        // finds one. A client that does otherwise gets no picture.
        for _ in 0..8 {
            let words = words(&self.memory);
            let now: [u64; SLOTS] = std::array::from_fn(|at| words[at].load(Ordering::Acquire));
            let free = (0..SLOTS).find(|at| now[*at] & 3 == FREE);
            let ready = || {
                (0..SLOTS)
                    .filter(|at| now[*at] & 3 == READY)
                    .min_by_key(|at| now[*at])
            };
            let at = free.or_else(ready)?;
            let taken = words[at].compare_exchange(
                now[at],
                word(self.serial, WRITING),
                Ordering::AcqRel,
                Ordering::Relaxed,
            );
            if taken.is_ok() {
                self.overwritten += u64::from(free.is_none());
                return Some(at);
            }
        }
        None
    }
}

/// The client's end.
pub struct PictureReader {
    memory: Arc<SharedMemory>,
}

impl PictureReader {
    pub fn new(memory: SharedMemory) -> Self {
        let memory = Arc::new(memory);
        Self { memory }
    }

    pub fn memory(&self) -> &Arc<SharedMemory> {
        &self.memory
    }

    /// Whether a picture of this many bytes fits.
    pub fn fits(&self, len: usize) -> bool {
        len <= slot_len(&self.memory)
    }

    /// Copies the picture into `out`, which then has it and nothing else, and frees its place. False
    /// when the helper has already written over it (a newer one has been told of, or will be), and
    /// for one that cannot be: then `out` is empty.
    pub fn take(&self, painted: &Painted, out: &mut Vec<u8>) -> bool {
        out.clear();
        let pixels = u64::from(painted.width) * u64::from(painted.height);
        let len = pixels.saturating_mul(PIXEL as u64);
        let at = painted.slot as usize;
        if at >= SLOTS || len == 0 || len > slot_len(&self.memory) as u64 {
            return false;
        }
        let len = len as usize;
        let ours = &words(&self.memory)[at];
        let taken = ours.compare_exchange(
            word(painted.serial, READY),
            word(painted.serial, TAKEN),
            Ordering::AcqRel,
            Ordering::Relaxed,
        );
        if taken.is_err() {
            return false;
        }
        out.reserve_exact(len);
        // SAFETY: `len` bytes are inside the place and `out` has room for them. They are copied from
        // a raw pointer: a helper that breaks the rules and writes now makes a wrong picture and
        // nothing worse, as any bytes are a picture. After the copy that many bytes are set.
        unsafe {
            std::ptr::copy_nonoverlapping(slot(&self.memory, at), out.as_mut_ptr(), len);
            out.set_len(len);
        }
        ours.store(word(painted.serial, FREE), Ordering::Release);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Mutex, mpsc};

    const WIDTH: u32 = 64;
    const HEIGHT: u32 = 48;
    const LEN: usize = WIDTH as usize * HEIGHT as usize * PIXEL;

    /// Two ends of the same memory, as two processes have it.
    fn ends(slot: usize) -> (PictureWriter, PictureReader) {
        let memory = SharedMemory::new(memory_len(slot)).unwrap();
        let handle = memory.handle().try_clone().unwrap();
        let other = SharedMemory::from_handle(handle, memory.len()).unwrap();
        (PictureWriter::new(other), PictureReader::new(memory))
    }

    fn drawn(pixels: &[u8]) -> Drawn<'_> {
        Drawn {
            pixels,
            width: WIDTH,
            height: HEIGHT,
            over: None,
        }
    }

    fn fill(pixels: &mut [u8], rect: Rect, value: u8) {
        for y in rect.y..rect.y + rect.height {
            for x in rect.x..rect.x + rect.width {
                let at = (y as usize * WIDTH as usize + x as usize) * PIXEL;
                pixels[at..at + PIXEL].fill(value);
            }
        }
    }

    /// A cheap source of numbers that are the same every run.
    fn numbers() -> impl FnMut(u32) -> u32 {
        let mut state = 0x2545_f491_4f6c_dd1du64;
        move |below| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 33) as u32 % below
        }
    }

    #[test]
    fn a_picture_is_whole_in_whichever_place_it_lands() {
        let (mut writer, reader) = ends(LEN);
        let mut next = numbers();
        let mut pixels = vec![0u8; LEN];
        let mut out = Vec::new();
        let (mut taken, mut waiting) = (0, Vec::new());
        for turn in 0..5000u32 {
            let (x, y) = (next(WIDTH), next(HEIGHT));
            let dirty = Rect {
                x: x as i32,
                y: y as i32,
                width: (1 + next(WIDTH - x)) as i32,
                height: (1 + next(HEIGHT - y)) as i32,
            };
            fill(&mut pixels, dirty, turn as u8);
            let painted = writer.write(drawn(&pixels), 1).unwrap();
            waiting.push((painted, pixels.clone()));
            // Now and then the client is slow, and pictures are written over.
            if next(3) > 0 {
                for (painted, was) in waiting.drain(..) {
                    if reader.take(&painted, &mut out) {
                        assert!(out == was, "turn {turn}");
                        taken += 1;
                    }
                }
                assert!(!out.is_empty(), "the newest picture is always there");
            }
        }
        assert!(taken > 3000, "{taken}");
    }

    #[test]
    fn pictures_of_several_sizes_follow_each_other() {
        let (mut writer, reader) = ends(LEN);
        let mut out = Vec::new();
        let first = vec![9u8; LEN];
        let painted = writer.write(drawn(&first), 1).unwrap();
        assert!(reader.take(&painted, &mut out) && out == first);
        let small = Drawn {
            pixels: &first[..32 * 32 * PIXEL],
            width: 32,
            height: 32,
            over: None,
        };
        let painted = writer.write(small, 2).unwrap();
        assert!(reader.take(&painted, &mut out) && out == small.pixels);
        let second = vec![7u8; LEN];
        let painted = writer.write(drawn(&second), 3).unwrap();
        assert!(reader.take(&painted, &mut out) && out == second);
    }

    #[test]
    fn what_lies_over_a_picture_goes_away_with_it() {
        let (mut writer, reader) = ends(LEN);
        let below = vec![1u8; LEN];
        let mut out = Vec::new();
        for at in [
            Rect {
                x: 10,
                y: 10,
                width: 20,
                height: 10,
            },
            Rect {
                x: -5,
                y: -5,
                width: 20,
                height: 20,
            },
            Rect {
                x: 50,
                y: 40,
                width: 30,
                height: 30,
            },
        ] {
            let pixels = vec![200u8; (at.width * at.height) as usize * PIXEL];
            let over = Some(Over {
                pixels: &pixels,
                at,
            });
            for _ in 0..4 {
                let with = Drawn {
                    over,
                    ..drawn(&below)
                };
                let painted = writer.write(with, 1).unwrap();
                assert!(reader.take(&painted, &mut out));
                let mut expected = below.clone();
                let x = at.x.max(0)..(at.x + at.width).min(WIDTH as i32);
                let y = at.y.max(0)..(at.y + at.height).min(HEIGHT as i32);
                let inside = Rect {
                    x: x.start,
                    y: y.start,
                    width: x.end - x.start,
                    height: y.end - y.start,
                };
                fill(&mut expected, inside, 200);
                assert!(out == expected, "{at:?}");
            }
            for _ in 0..4 {
                let painted = writer.write(drawn(&below), 1).unwrap();
                assert!(reader.take(&painted, &mut out) && out == below);
            }
        }
    }

    /// Two threads at full speed. A picture is one value all over, so any mix of two shows.
    #[test]
    fn no_picture_is_ever_a_mix_of_two() {
        let (mut writer, reader) = ends(LEN);
        let (tell, told) = mpsc::channel::<Painted>();
        let stop = Arc::new(Mutex::new(false));
        let stopped = Arc::clone(&stop);
        let writing = std::thread::spawn(move || {
            let mut written = 0u64;
            let mut pixels = vec![0u8; LEN];
            while !*stopped.lock().unwrap() {
                written += 1;
                pixels.fill(written as u8);
                let painted = writer.write(drawn(&pixels), 1);
                tell.send(painted.expect("a place is always found"))
                    .unwrap();
            }
            (written, writer.overwritten)
        });
        let mut out = Vec::new();
        let (mut taken, mut last) = (0u64, 0);
        while taken < 20_000 {
            let painted = told.recv().unwrap();
            if reader.take(&painted, &mut out) {
                assert!(out.iter().all(|byte| *byte == painted.serial as u8));
                assert!(painted.serial > last);
                last = painted.serial;
                taken += 1;
            }
        }
        *stop.lock().unwrap() = true;
        let (written, overwritten) = writing.join().unwrap();
        assert!(taken + overwritten <= written);
    }

    #[test]
    fn a_picture_that_cannot_be_is_not_taken() {
        let (mut writer, reader) = ends(LEN);
        let pixels = vec![1u8; LEN];
        let good = writer.write(drawn(&pixels), 1).unwrap();
        let mut out = vec![5; 10];
        for bad in [
            Painted { slot: 3, ..good },
            Painted {
                slot: u32::MAX,
                ..good
            },
            Painted { width: 0, ..good },
            Painted {
                height: HEIGHT * 100,
                ..good
            },
            Painted {
                width: u32::MAX,
                height: u32::MAX,
                ..good
            },
            Painted {
                serial: good.serial + 1,
                ..good
            },
        ] {
            assert!(!reader.take(&bad, &mut out), "{bad:?}");
            assert!(out.is_empty());
        }
        assert!(reader.take(&good, &mut out));
        assert!(!reader.take(&good, &mut out), "it is given once");
    }

    #[test]
    fn a_picture_that_does_not_fit_is_not_written() {
        let (mut writer, _reader) = ends(LEN);
        let pixels = vec![1u8; LEN * 2];
        let large = Drawn {
            height: HEIGHT * 2,
            ..drawn(&pixels)
        };
        assert_eq!(writer.write(large, 1), None);
        assert_eq!(
            writer.write(drawn(&pixels), 1),
            None,
            "bytes of another size"
        );
        assert!(writer.write(drawn(&pixels[..LEN]), 1).is_some());
    }

    #[test]
    fn a_client_that_holds_every_place_gets_no_more() {
        let (mut writer, reader) = ends(LEN);
        for word in words(&reader.memory) {
            word.store(TAKEN, Ordering::Release);
        }
        assert_eq!(writer.write(drawn(&vec![1u8; LEN]), 1), None);
    }

    #[test]
    fn memory_len_fits_slot_sizes_that_are_not_a_multiple_of_a_cache_line() {
        for slot in [1usize, 4, 63, 64, 65, 100, 127, 192] {
            let memory = SharedMemory::new(memory_len(slot)).unwrap();
            assert!(slot_len(&memory) >= slot, "slot {slot}");
        }
        // A 5x5 picture is 100 bytes, not a multiple of 64.
        let pixels = vec![42u8; 5 * 5 * PIXEL];
        let (mut writer, reader) = ends(pixels.len());
        let painted = writer
            .write(
                Drawn {
                    pixels: &pixels,
                    width: 5,
                    height: 5,
                    over: None,
                },
                1,
            )
            .unwrap();
        let mut out = Vec::new();
        assert!(reader.take(&painted, &mut out));
        assert_eq!(out, pixels);
    }

    #[test]
    fn a_checksum_tells_pictures_apart() {
        let mut bytes = vec![3u8; 1003];
        let sum = checksum(&bytes);
        assert_eq!(sum, checksum(&bytes.clone()));
        for at in [0, 500, 1002] {
            bytes[at] ^= 1;
            assert_ne!(sum, checksum(&bytes), "byte {at}");
            bytes[at] ^= 1;
        }
        bytes.swap(0, 999);
        assert_eq!(sum, checksum(&bytes), "the same bytes");
        bytes[..16].copy_from_slice(&[1, 0, 0, 0, 0, 0, 0, 0, 2, 0, 0, 0, 0, 0, 0, 0]);
        let sum = checksum(&bytes);
        bytes[..16].rotate_left(8);
        assert_ne!(sum, checksum(&bytes), "another order");
    }
}
