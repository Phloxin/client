// Planar pictures made smaller on the CPU, by an area average: each output sample is the mean,
// rounded, of a box of input samples, and the boxes cover every input sample once.
//
// The scalar code is the reference and what runs on a processor without AVX2. The vector code gives
// the same bytes.

use super::picture::{I420, Plane, PlaneMut};
use crate::Error;

/// The size of a camera's small layer for a picture of `width` by `height`: a quarter each way,
/// rounded down to even sides.
pub fn quarter_size(width: u32, height: u32) -> (u32, u32) {
    ((width / 4) & !1, (height / 4) & !1)
}

/// Makes planar pictures smaller. It keeps what it worked out for the size it was last used with.
#[derive(Debug, Default)]
pub struct Shrinker {
    scalar: bool,
    luma: PlaneShrinker,
    chroma: PlaneShrinker,
}

impl Shrinker {
    pub fn new() -> Shrinker {
        Shrinker::default()
    }

    /// One that runs the scalar code on every processor, to compare with and to time.
    pub fn scalar() -> Shrinker {
        Shrinker { scalar: true, ..Shrinker::default() }
    }

    /// Writes `from`, scaled to the size of `to`, into `to`. Never up: `to` is at most as wide and
    /// as high as `from`.
    ///
    /// Uses AVX2 where the processor has it; the bytes written are the same either way.
    pub fn shrink(&mut self, from: &I420, to: &mut I420) -> Result<(), Error> {
        if to.width() > from.width() || to.height() > from.height() {
            return Err(Error::Media(format!("a picture of {}x{} made larger, {}x{}", from.width(), from.height(), to.width(), to.height())));
        }
        let [y, u, v] = from.planes();
        let [mut to_y, mut to_u, mut to_v] = to.planes_mut();
        self.luma.shrink(&y, &mut to_y, self.scalar);
        self.chroma.shrink(&u, &mut to_u, self.scalar);
        self.chroma.shrink(&v, &mut to_v, self.scalar);
        Ok(())
    }
}

/// Makes one plane smaller, and the next of the same two sizes without working them out again.
#[derive(Debug, Default)]
struct PlaneShrinker {
    /// Input and output width.
    widths: (usize, usize),
    columns: Vec<(usize, usize)>,
    /// Reusable per-column accumulator for `average` / `average_wide`.
    sums: Vec<u32>,
    /// For the vector code, when no column box is wider than two samples and the lines are long
    /// enough to be loaded.
    #[cfg(target_arch = "x86_64")]
    pairs: Option<Vec<avx2::Pairs>>,
}

impl PlaneShrinker {
    fn shrink(&mut self, from: &Plane, to: &mut PlaneMut, scalar: bool) {
        if self.widths != (from.width, to.width) {
            self.widths = (from.width, to.width);
            self.columns = boxes(from.width, to.width);
            #[cfg(target_arch = "x86_64")]
            {
                self.pairs = avx2::pairs(from.width, &self.columns);
            }
        }
        #[cfg(target_arch = "x86_64")]
        if !scalar && std::arch::is_x86_feature_detected!("avx2") {
            let quarter = from.width == 4 * to.width && from.height == 4 * to.height;
            // SAFETY: the functions' one requirement is a processor with AVX2, which was just
            // detected. They index the slices they are given with bounds checks.
            unsafe {
                match &self.pairs {
                    _ if quarter => avx2::mean_4x4(from, to),
                    Some(pairs) if from.height <= 2 * to.height => avx2::average_pairs(from, to, pairs),
                    _ => avx2::average_wide(from, to, &self.columns, &mut self.sums),
                }
            }
            return;
        }
        let _ = scalar;
        average(from, to, &self.columns, &mut self.sums);
    }
}

/// The input lines (or columns) `[start, end)` that each of `to` outputs averages, of `from`
/// inputs. They cover every input once, and with `to <= from` none is empty.
fn boxes(from: usize, to: usize) -> Vec<(usize, usize)> {
    (0..to).map(|i| box_of(i, from, to)).collect()
}

fn box_of(i: usize, from: usize, to: usize) -> (usize, usize) {
    (i * from / to, (i + 1) * from / to)
}

/// The area average: what runs without AVX2, and the reference that the vector code must equal.
/// Always inlined, so that the compiler makes a version of it for AVX2 as well (`average_wide`).
#[inline(always)]
fn average(from: &Plane, to: &mut PlaneMut, columns: &[(usize, usize)], sums: &mut Vec<u32>) {
    // Each input column's sum over the lines of the box, reusing the caller's scratch buffer.
    sums.resize(from.width, 0);
    for out_y in 0..to.height {
        let (top, bottom) = box_of(out_y, from.height, to.height);
        sums.fill(0);
        for y in top..bottom {
            for (sum, &sample) in sums.iter_mut().zip(from.line(y)) {
                *sum += u32::from(sample);
            }
        }
        for (out, &(left, right)) in to.line(out_y).iter_mut().zip(columns) {
            let count = ((right - left) * (bottom - top)) as u32;
            let sum: u32 = sums[left..right].iter().sum();
            *out = ((sum + count / 2) / count) as u8;
        }
    }
}

#[cfg(target_arch = "x86_64")]
pub(super) mod avx2 {
    use std::arch::x86_64::*;

    use super::{Plane, PlaneMut, box_of};

    /// Output samples made at a time: one register of bytes.
    pub(crate) const OUT: usize = 32;
    /// Output samples of one `Pairs`, and those of one half of its registers.
    const GROUP: usize = 16;
    const HALF: usize = 8;

    /// Where 16 neighbouring output samples take their input from. Each half of them has boxes of
    /// one or two samples, so its input is within 16 samples.
    #[derive(Clone, Debug)]
    pub(crate) struct Pairs {
        /// The first of the 16 samples loaded for each half.
        at: [usize; 2],
        /// For each output the two samples of its box within those loaded, the one sample twice
        /// where the box is one sample wide. The highest bit set gives a zero (outputs after the
        /// line's end).
        pick: [[u8; 16]; 2],
    }

    /// The `Pairs` for whole blocks of `OUT` that cover `columns`, or nothing when a box is wider
    /// than two samples or the line shorter than a load.
    pub(crate) fn pairs(width: usize, columns: &[(usize, usize)]) -> Option<Vec<Pairs>> {
        if width < 16 || columns.iter().any(|(left, right)| right - left > 2) {
            return None;
        }
        let mut pairs = vec![Pairs { at: [0; 2], pick: [[0x80; 16]; 2] }; columns.len().next_multiple_of(OUT) / GROUP];
        for (i, boxes) in columns.chunks(HALF).enumerate() {
            let pairs = &mut pairs[i / 2];
            // Never past the end of the line.
            let at = boxes[0].0.min(width - 16);
            pairs.at[i % 2] = at;
            for (pick, (left, right)) in pairs.pick[i % 2].as_chunks_mut::<2>().0.iter_mut().zip(boxes) {
                *pick = [(left - at) as u8, (right - 1 - at) as u8];
            }
        }
        Some(pairs)
    }

    /// The compiler's own AVX2 version of the scalar code, for boxes wider than two samples: such
    /// an output is so small that the additions, which it does several at a time, are most of the
    /// work.
    #[target_feature(enable = "avx2")]
    pub(super) fn average_wide(from: &Plane, to: &mut PlaneMut, columns: &[(usize, usize)], sums: &mut Vec<u32>) {
        super::average(from, to, columns, sums);
    }

    /// The area average with boxes of at most two samples each way. Same output bytes as `average`.
    #[target_feature(enable = "avx2")]
    pub(super) fn average_pairs(from: &Plane, to: &mut PlaneMut, pairs: &[Pairs]) {
        for out_y in 0..to.height {
            let (top, bottom) = box_of(out_y, from.height, to.height);
            let line = to.line(out_y);
            if bottom - top == 1 {
                average_line::<1>([from.line(top)], line, pairs);
            } else {
                average_line::<2>([from.line(top), from.line(top + 1)], line, pairs);
            }
        }
    }

    /// One output line from the one or two input lines of its box.
    #[target_feature(enable = "avx2")]
    #[inline]
    fn average_line<const LINES: usize>(from: [&[u8]; LINES], to: &mut [u8], pairs: &[Pairs]) {
        let (blocks, rest) = to.as_chunks_mut::<OUT>();
        let (block_pairs, rest_pairs) = pairs.as_chunks::<2>().0.split_at(blocks.len());
        for (out, pairs) in blocks.iter_mut().zip(block_pairs) {
            average_block(from, out, pairs);
        }
        if let Some(pairs) = rest_pairs.first() {
            let mut out = [0; OUT];
            average_block(from, &mut out, pairs);
            rest.copy_from_slice(&out[..rest.len()]);
        }
    }

    #[target_feature(enable = "avx2")]
    #[inline]
    fn average_block<const LINES: usize>(from: [&[u8]; LINES], to: &mut [u8; OUT], pairs: &[Pairs; 2]) {
        let first = average_group(from, &pairs[0]);
        let second = average_group(from, &pairs[1]);
        // Packing works within each half of a register: 0..8 and 16..24, then 8..16 and 24..32.
        store(to, _mm256_permute4x64_epi64::<0b11_01_10_00>(_mm256_packus_epi16(first, second)));
    }

    /// 16 output samples in 16-bit lanes. A box one sample wide counts its sample twice, so every
    /// sum is of two samples a line and one shift divides them all: (2s + n) / 2n rounded down is
    /// (s + n / 2) / n rounded down.
    #[target_feature(enable = "avx2")]
    #[inline]
    fn average_group<const LINES: usize>(from: [&[u8]; LINES], pairs: &Pairs) -> __m256i {
        let pick = join(&pairs.pick[0], &pairs.pick[1]);
        let mut sums = _mm256_set1_epi16(LINES as i16);
        for line in from {
            let [first, second] = pairs.at.map(|at| line[at..].first_chunk().expect("16 samples from here are within the line"));
            let samples = _mm256_shuffle_epi8(join(first, second), pick);
            sums = _mm256_add_epi16(sums, _mm256_maddubs_epi16(samples, _mm256_set1_epi8(1)));
        }
        if LINES == 1 { _mm256_srli_epi16::<1>(sums) } else { _mm256_srli_epi16::<2>(sums) }
    }

    /// The mean of each 4x4 block, for a plane exactly a quarter as wide and high. Same output
    /// bytes as `average`.
    #[target_feature(enable = "avx2")]
    pub(super) fn mean_4x4(from: &Plane, to: &mut PlaneMut) {
        for out_y in 0..to.height {
            let lines: [&[u8]; 4] = std::array::from_fn(|i| from.line(4 * out_y + i));
            let (blocks, rest) = to.line(out_y).as_chunks_mut::<OUT>();
            let from_blocks = lines.map(|line| line.as_chunks::<{ 4 * OUT }>());
            for (i, out) in blocks.iter_mut().enumerate() {
                mean_block([&from_blocks[0].0[i], &from_blocks[1].0[i], &from_blocks[2].0[i], &from_blocks[3].0[i]], out);
            }
            if !rest.is_empty() {
                let (mut from, mut out) = ([[0; 4 * OUT]; 4], [0; OUT]);
                for (block, (_, rest)) in from.iter_mut().zip(from_blocks) {
                    block[..rest.len()].copy_from_slice(rest);
                }
                mean_block([&from[0], &from[1], &from[2], &from[3]], &mut out);
                rest.copy_from_slice(&out[..rest.len()]);
            }
        }
    }

    #[target_feature(enable = "avx2")]
    #[inline]
    fn mean_block(from: [&[u8; 4 * OUT]; 4], to: &mut [u8; OUT]) {
        let mut means = [_mm256_setzero_si256(); 4];
        for (i, mean) in means.iter_mut().enumerate() {
            let mut sums = _mm256_setzero_si256();
            for line in from {
                sums = _mm256_add_epi16(sums, _mm256_maddubs_epi16(load(&line.as_chunks().0[i]), _mm256_set1_epi8(1)));
            }
            let sums = _mm256_madd_epi16(sums, _mm256_set1_epi16(1));
            *mean = _mm256_srli_epi32::<4>(_mm256_add_epi32(sums, _mm256_set1_epi32(8)));
        }
        store(to, pack(means));
    }

    /// The 32 values of 0 to 255 in the 32-bit lanes of four registers, in order, as bytes.
    #[target_feature(enable = "avx2")]
    #[inline]
    pub(crate) fn pack([a, b, c, d]: [__m256i; 4]) -> __m256i {
        // Packing works within each half of a register, which leaves the values in fours: those of
        // the first halves of a, b, c and d, then those of the second halves.
        let fours = _mm256_packus_epi16(_mm256_packs_epi32(a, b), _mm256_packs_epi32(c, d));
        _mm256_permutevar8x32_epi32(fours, _mm256_setr_epi32(0, 4, 1, 5, 2, 6, 3, 7))
    }

    #[target_feature(enable = "avx2")]
    #[inline]
    pub(crate) fn load(from: &[u8; 32]) -> __m256i {
        // SAFETY: the reference is to 32 readable bytes, what the load reads, and the load asks for
        // no alignment.
        unsafe { _mm256_loadu_si256(from.as_ptr().cast()) }
    }

    #[target_feature(enable = "avx2")]
    #[inline]
    pub(crate) fn store(to: &mut [u8; 32], value: __m256i) {
        // SAFETY: the reference is to 32 writable bytes, what the store writes, and the store asks
        // for no alignment.
        unsafe { _mm256_storeu_si256(to.as_mut_ptr().cast(), value) }
    }

    /// One register of two halves.
    #[target_feature(enable = "avx2")]
    #[inline]
    fn join(low: &[u8; 16], high: &[u8; 16]) -> __m256i {
        // SAFETY: each reference is to 16 readable bytes, what each of the two loads reads, and
        // they ask for no alignment.
        unsafe { _mm256_loadu2_m128i(high.as_ptr().cast(), low.as_ptr().cast()) }
    }
}

#[cfg(test)]
mod tests {
    use super::{super::picture::PicturePool, super::picture::testing::noise, *};
    use crate::video::preview_cpu;

    fn picture(width: u32, height: u32, seed: u32) -> I420 {
        let mut picture = I420::new(&PicturePool::new(), width, height).unwrap();
        for (i, mut plane) in (0..).zip(picture.planes_mut()) {
            for y in 0..plane.height {
                let width = plane.width;
                plane.line(y).copy_from_slice(&noise(width, seed + 1000 * i + y as u32));
            }
        }
        picture
    }

    #[test]
    fn a_quarter_has_even_sides() {
        assert_eq!(quarter_size(1280, 720), (320, 180));
        assert_eq!(quarter_size(640, 360), (160, 90));
        assert_eq!(quarter_size(854, 480), (212, 120));
        assert_eq!(quarter_size(1278, 718), (318, 178));
    }

    #[test]
    fn each_output_is_the_rounded_mean_of_its_box() {
        // 3 samples to 2: boxes of one and of two samples. 0 to 90 in tens.
        let from = Plane { width: 3, height: 3, stride: 3, bytes: &[0, 10, 21, 30, 40, 50, 60, 70, 81] };
        let mut out = [0xee; 2 * 3];
        let mut to = PlaneMut { width: 2, height: 2, stride: 3, bytes: &mut out };
        let mut sums = Vec::new();
        average(&from, &mut to, &boxes(3, 2), &mut sums);
        // 0; (10 + 21) / 2 = 15.5; (30 + 60) / 2; (40 + 50 + 70 + 81) / 4 = 60.25.
        assert_eq!(out, [0, 16, 0xee, 45, 60, 0xee]);
    }

    #[test]
    fn a_picture_shrunk_is_the_same_as_the_previews_average_of_it() {
        for ((width, height), (to_width, to_height)) in [((2560, 1440), (1920, 1080)), ((1280, 720), (320, 180)), ((854, 480), (212, 120)), ((66, 34), (10, 6))] {
            let from = picture(width, height, 5);
            let [y, u, v] = from.planes();
            let mut uv = vec![0; width as usize * height as usize / 2];
            for (i, pair) in uv.as_chunks_mut::<2>().0.iter_mut().enumerate() {
                let (row, column) = (i / u.width, i % u.width);
                *pair = [u.line(row)[column], v.line(row)[column]];
            }
            let nv12 = preview_cpu::Nv12 { y: y.bytes, y_pitch: y.stride, uv: &uv, uv_pitch: width as usize, width: width as usize, height: height as usize };
            let pool = PicturePool::new();
            let (mut expected, mut got) = (I420::new(&pool, to_width, to_height).unwrap(), I420::new(&pool, to_width, to_height).unwrap());
            let [y, u, v] = expected.planes_mut();
            preview_cpu::shrink(
                &nv12,
                &mut preview_cpu::Planes { width: y.width, height: y.height, y: y.bytes, y_stride: y.stride, u: u.bytes, u_stride: u.stride, v: v.bytes, v_stride: v.stride },
            );
            for mut shrinker in [Shrinker::new(), Shrinker::scalar()] {
                shrinker.shrink(&from, &mut got).unwrap();
                for (got, expected) in got.planes().iter().zip(expected.planes()) {
                    assert!((0..got.height).all(|y| got.line(y) == expected.line(y)), "{width}x{height} to {to_width}x{to_height}, {shrinker:?}");
                }
            }
        }
    }

    #[test]
    fn one_shrinker_follows_a_change_of_size() {
        let mut one = Shrinker::new();
        for (from, to) in [((200, 100), (150, 76)), ((200, 100), (50, 26)), ((160, 100), (50, 26)), ((200, 100), (150, 76)), ((200, 100), (200, 100))] {
            let from = picture(from.0, from.1, 77);
            let pool = PicturePool::new();
            let (mut got, mut expected) = (I420::new(&pool, to.0, to.1).unwrap(), I420::new(&pool, to.0, to.1).unwrap());
            one.shrink(&from, &mut got).unwrap();
            Shrinker::scalar().shrink(&from, &mut expected).unwrap();
            for (got, expected) in got.planes().iter().zip(expected.planes()) {
                assert!((0..got.height).all(|y| got.line(y) == expected.line(y)));
            }
        }
    }

    #[test]
    fn a_larger_output_is_refused() {
        let pool = PicturePool::new();
        let from = I420::new(&pool, 64, 32).unwrap();
        for (width, height) in [(66, 32), (64, 34)] {
            assert!(Shrinker::new().shrink(&from, &mut I420::new(&pool, width, height).unwrap()).is_err());
        }
    }
}

/// The vector code against the scalar code.
#[cfg(all(test, target_arch = "x86_64"))]
mod avx2_tests {
    use super::{
        super::picture::testing::{needs_avx2, noise},
        *,
    };

    /// A plane in `from_stride`, shrunk into one in `to_stride`.
    #[derive(Clone, Copy, Debug)]
    struct Case {
        from: (usize, usize),
        from_stride: usize,
        to: (usize, usize),
        to_stride: usize,
    }

    impl Case {
        /// The shortest slices that hold the planes.
        fn lengths(&self) -> (usize, usize) {
            (self.from_stride * (self.from.1 - 1) + self.from.0, self.to_stride * (self.to.1 - 1) + self.to.0)
        }

        fn run(&self, from: &[u8], to: &mut [u8], scalar: bool) {
            let from = Plane { width: self.from.0, height: self.from.1, stride: self.from_stride, bytes: from };
            let mut to = PlaneMut { width: self.to.0, height: self.to.1, stride: self.to_stride, bytes: to };
            needs_avx2();
            PlaneShrinker::default().shrink(&from, &mut to, scalar);
        }
    }

    /// Lines tightly packed: widths around the size of a load and of a block, every way the vector
    /// code has (a quarter, boxes of up to two samples, wider ones).
    fn small_cases() -> Vec<Case> {
        let mut cases = Vec::new();
        for to_width in [1, 2, 7, 8, 9, 15, 16, 17, 31, 32, 33, 40, 63, 64, 65, 100] {
            for from_width in [to_width, to_width + 1, to_width * 4 / 3, to_width * 3 / 2, 2 * to_width - 1, 2 * to_width, 2 * to_width + 1, 3 * to_width, 4 * to_width, 5 * to_width] {
                for (from_height, to_height) in [(1, 1), (2, 1), (3, 2), (4, 3), (4, 1), (8, 2), (5, 1)] {
                    cases.push(Case { from: (from_width, from_height), from_stride: from_width, to: (to_width, to_height), to_stride: to_width });
                }
            }
        }
        cases
    }

    #[test]
    fn small_planes_shrink_to_the_scalar_bytes_and_padding_is_neither_used_nor_written() {
        for tight in small_cases() {
            let (from_length, to_length) = tight.lengths();
            let from = noise(from_length, 0x51ed);
            let mut expected = vec![0; to_length];
            tight.run(&from, &mut expected, true);
            let mut got = vec![0; to_length];
            tight.run(&from, &mut got, false);
            assert_eq!(got, expected, "{tight:?}");

            let wide = Case { from_stride: tight.from_stride + 45, to_stride: tight.to_stride + 39, ..tight };
            for poison in [0x00, 0x80, 0xff] {
                let mut wide_from = vec![poison; wide.from_stride * wide.from.1 + 64];
                for (line, from) in wide_from.chunks_mut(wide.from_stride).zip(from.chunks(tight.from_stride)) {
                    line[..from.len()].copy_from_slice(from);
                }
                let mut wide_to = vec![0xa5; wide.to_stride * wide.to.1 + 64];
                wide.run(&wide_from, &mut wide_to, false);
                for (y, line) in wide_to.chunks(wide.to_stride).enumerate() {
                    let written = if y < wide.to.1 { wide.to.0 } else { 0 };
                    assert_eq!(line[..written], expected[y.min(wide.to.1 - 1) * tight.to_stride..][..written], "{wide:?}");
                    assert!(line[written..].iter().all(|&b| b == 0xa5), "{wide:?}");
                }
            }
        }
    }

    #[test]
    fn whole_pictures_shrink_to_the_scalar_bytes() {
        for (from, to) in [
            ((2560, 1440), (1920, 1080)),
            ((1920, 1080), (1280, 720)),
            ((1920, 1080), (960, 540)),
            ((1280, 720), (320, 180)),
            ((1720, 720), (960, 402)),
            ((1366, 768), (1280, 720)),
        ] {
            let case = Case { from, from_stride: from.0, to, to_stride: to.0 };
            let (from_length, to_length) = case.lengths();
            let from = noise(from_length, 0xbeef);
            let (mut got, mut expected) = (vec![0; to_length], vec![0; to_length]);
            case.run(&from, &mut got, false);
            case.run(&from, &mut expected, true);
            assert!(got == expected, "{case:?}");
        }
    }

    /// One block for each sum of 16 samples there is, from all black to all white.
    #[test]
    fn a_4x4_block_of_every_sum_is_its_rounded_mean() {
        const BLOCKS: usize = 16 * 255 + 1;
        let mut from = vec![0; 4 * BLOCKS * 4];
        for block in 0..BLOCKS {
            for i in 0..16 {
                from[i / 4 * 4 * BLOCKS + 4 * block + i % 4] = ((block + i) / 16) as u8;
            }
        }
        let case = Case { from: (4 * BLOCKS, 4), from_stride: 4 * BLOCKS, to: (BLOCKS, 1), to_stride: BLOCKS };
        for scalar in [false, true] {
            let mut got = vec![0; BLOCKS];
            case.run(&from, &mut got, scalar);
            for (sum, &mean) in got.iter().enumerate() {
                assert_eq!(mean, (sum as f64 / 16.0).round() as u8, "sum {sum}, scalar {scalar}");
            }
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn planes_that_touch_inaccessible_pages_on_either_side_shrink_without_a_fault() {
        use super::super::picture::testing::Guarded;
        let (mut from_memory, mut to_memory) = (Guarded::new(8192), Guarded::new(4096));
        for case in small_cases() {
            let (from_length, to_length) = case.lengths();
            for after in [false, true] {
                let from = from_memory.against_guard(from_length, after);
                let to = to_memory.against_guard(to_length, after);
                from.copy_from_slice(&noise(from_length, 3));
                let mut expected = vec![0; to_length];
                case.run(from, to, false);
                case.run(from, &mut expected, true);
                assert_eq!(to, expected, "{case:?}");
            }
        }
    }
}
