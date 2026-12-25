// Packed pictures to planar ones on the CPU, for an encoder that takes its pictures from memory.
//
// The colours that come out:
//
// - Matrix BT.709, range limited (Y 16 to 235, chroma 16 to 240). Every encoder of ours says so in
//   its stream, the video processors of the hardware encoders convert to it, and receivers convert
//   back by what the stream says: a share must not change its colours when its encoder changes.
// - One chroma sample for every 2x2 pixels, the mean of the four, so it sits at their centre. The
//   GPUs' converters put it between the two left pixels, half a pixel further left. Doing that here
//   takes a wider filter, for a shift that nobody sees.
//
// Input at least twice as large as the output each way is halved first, each pixel the mean of 2x2:
// the conversion's time is in the pixels it converts, and that makes them a quarter. What then is
// left to scale is done on the planes (`scale.rs`).
//
// The scalar code is the reference and what runs on a processor without AVX2. The vector code gives
// the same bytes.

use super::{
    picture::{I420, Packed, PackedFormat, PicturePool, PlaneMut},
    scale::Shrinker,
};
use crate::Error;

/// Fractional bits of the coefficients: the largest that leaves them within 16 bits, signed.
const SHIFT: u32 = 15;
/// Chroma is worked out from the sum of four pixels: two bits more to shift out.
const CHROMA_SHIFT: u32 = SHIFT + 2;
const Y_BIAS: i32 = (16 << SHIFT) + (1 << (SHIFT - 1));
const CHROMA_BIAS: i32 = (128 << CHROMA_SHIFT) + (1 << (CHROMA_SHIFT - 1));

/// What the first three bytes of a pixel count for in Y, U and V, in 1/32768.
#[derive(Clone, Copy)]
struct Weights {
    y: [i16; 3],
    u: [i16; 3],
    v: [i16; 3],
}

impl Weights {
    /// For B, G, R. BT.709 (red 0.2126, blue 0.0722) from 0..=255 to 219 steps of Y and 224 of
    /// chroma. U's and V's add up to nothing, so that a grey has no colour.
    const BGR: Weights = Weights { y: [2032, 20127, 5983], u: [14392, -11094, -3298], v: [-1320, -13072, 14392] };

    fn of(format: PackedFormat) -> Weights {
        let Weights { y, u, v } = Weights::BGR;
        let reversed = |[b, g, r]: [i16; 3]| [r, g, b];
        match format {
            PackedFormat::Bgrx => Weights { y, u, v },
            PackedFormat::Rgbx => Weights { y: reversed(y), u: reversed(u), v: reversed(v) },
        }
    }
}

/// Converts packed pictures to planar ones, smaller where asked for. It keeps the memory it needs
/// for that from one picture to the next.
#[derive(Debug, Default)]
pub struct Converter {
    scalar: bool,
    /// The picture converted but not yet at its size.
    between: Option<I420>,
    shrinker: Shrinker,
}

impl Converter {
    pub fn new() -> Converter {
        Converter::default()
    }

    /// One that runs the scalar code on every processor, to compare with and to time.
    pub fn scalar() -> Converter {
        Converter { scalar: true, between: None, shrinker: Shrinker::scalar() }
    }

    /// Writes `from`, scaled to the size of `to`, into `to`. Never up: `to` is at most as wide and
    /// as high as `from`. The last column or line of an odd size is left out.
    ///
    /// Uses AVX2 where the processor has it; the bytes written are the same either way.
    pub fn convert(&mut self, from: &Packed, to: &mut I420) -> Result<(), Error> {
        from.check()?;
        let (to_width, to_height) = (to.width() as usize, to.height() as usize);
        if to_width > from.width || to_height > from.height {
            return Err(Error::Media(format!("a picture of {}x{} converted to a larger one, {to_width}x{to_height}", from.width, from.height)));
        }
        let halve = from.width >= 2 * to_width && from.height >= 2 * to_height;
        let converted = |side: usize| (if halve { side / 2 } else { side }) & !1;
        let (width, height) = (converted(from.width), converted(from.height));
        if (width, height) == (to_width, to_height) {
            convert(from, &mut to.planes_mut(), halve, self.scalar);
            return Ok(());
        }
        let (width, height) = (width as u32, height as u32);
        let between = match &mut self.between {
            Some(between) if (between.width(), between.height()) == (width, height) => between,
            between => between.insert(I420::new(&PicturePool::new(), width, height)?),
        };
        convert(from, &mut between.planes_mut(), halve, self.scalar);
        self.shrinker.shrink(between, to)
    }
}

/// Converts the top left of `from`, as much as `to` has room for: pixel by pixel, or with `halve`
/// each 2x2 of them as one.
fn convert(from: &Packed, to: &mut [PlaneMut; 3], halve: bool, scalar: bool) {
    let weights = Weights::of(from.format);
    #[cfg(target_arch = "x86_64")]
    if !scalar && std::arch::is_x86_feature_detected!("avx2") {
        // SAFETY: the functions' one requirement is a processor with AVX2, which was just detected.
        // They index the slices they are given with bounds checks.
        unsafe {
            if halve {
                avx2::convert::<4, { 8 * avx2::PIXELS }>(from, to, &weights);
            } else {
                avx2::convert::<2, { 4 * avx2::PIXELS }>(from, to, &weights);
            }
        }
        return;
    }
    let _ = scalar;
    convert_scalar(from, to, halve, &weights);
}

/// The conversion one pixel at a time: what runs without AVX2, and the reference that the vector
/// code must equal.
fn convert_scalar(from: &Packed, [to_y, to_u, to_v]: &mut [PlaneMut; 3], halve: bool, weights: &Weights) {
    let scale = if halve { 2 } else { 1 };
    let width = to_y.width;
    let weigh = |sums: [i32; 3], weights: [i16; 3]| -> i32 { sums.iter().zip(weights).map(|(sum, weight)| sum * i32::from(weight)).sum() };
    // Reused across rows: the first three bytes of the four pixels under each chroma sample, added up.
    let mut sums = vec![[0i32; 3]; to_u.width];
    for chroma_y in 0..to_u.height {
        sums.fill([0; 3]);
        for (row, y_line) in to_y.two_lines(2 * chroma_y).into_iter().enumerate() {
            let from_y = scale * (2 * chroma_y + row);
            let upper = from.line(from_y, scale * width);
            let lower = from.line(from_y + scale - 1, scale * width);
            for (x, y) in y_line.iter_mut().enumerate() {
                let pixel: [i32; 3] = std::array::from_fn(|c| {
                    let value = |line: &[u8], column: usize| i32::from(line[4 * column + c]);
                    if halve {
                        (value(upper, 2 * x) + value(upper, 2 * x + 1) + value(lower, 2 * x) + value(lower, 2 * x + 1) + 2) >> 2
                    } else {
                        value(upper, x)
                    }
                });
                *y = ((weigh(pixel, weights.y) + Y_BIAS) >> SHIFT) as u8;
                for (sum, value) in sums[x / 2].iter_mut().zip(pixel) {
                    *sum += value;
                }
            }
        }
        let chroma = to_u.line(chroma_y).iter_mut().zip(to_v.line(chroma_y));
        for ((u, v), &sums) in chroma.zip(&sums) {
            *u = ((weigh(sums, weights.u) + CHROMA_BIAS) >> CHROMA_SHIFT) as u8;
            *v = ((weigh(sums, weights.v) + CHROMA_BIAS) >> CHROMA_SHIFT) as u8;
        }
    }
}

#[cfg(target_arch = "x86_64")]
mod avx2 {
    use std::arch::x86_64::*;

    use super::{
        super::scale::avx2::{load, pack, store},
        CHROMA_BIAS, CHROMA_SHIFT, Packed, PlaneMut, SHIFT, Weights, Y_BIAS,
    };

    /// Pixels of an output line made at a time: one register of Y.
    pub(super) const PIXELS: usize = 32;

    /// Weights in the lanes of `Pixels`.
    struct Lanes {
        first_third: __m256i,
        second: __m256i,
    }

    impl Lanes {
        #[target_feature(enable = "avx2")]
        fn new([first, second, third]: [i16; 3]) -> Lanes {
            let pair = |low: i16, high: i16| _mm256_unpacklo_epi16(_mm256_set1_epi16(low), _mm256_set1_epi16(high));
            Lanes { first_third: pair(first, third), second: pair(second, 0) }
        }
    }

    /// Eight pixels, or sums of them, one in each 32-bit lane: its first and third byte as two
    /// 16-bit values, and its second with the ignored fourth.
    #[derive(Clone, Copy)]
    struct Pixels {
        first_third: __m256i,
        second: __m256i,
    }

    impl Pixels {
        #[target_feature(enable = "avx2")]
        #[inline]
        fn read(from: &[u8; 32]) -> Pixels {
            let pixels = load(from);
            Pixels { first_third: _mm256_and_si256(pixels, _mm256_set1_epi16(0xff)), second: _mm256_srli_epi16::<8>(pixels) }
        }

        #[target_feature(enable = "avx2")]
        #[inline]
        fn plus(self, other: Pixels) -> Pixels {
            Pixels { first_third: _mm256_add_epi16(self.first_third, other.first_third), second: _mm256_add_epi16(self.second, other.second) }
        }

        /// The sums of neighbours: of `self`'s, then of `other`'s, within each half of the
        /// registers. Adding both 16-bit values of a lane at once is right as long as the lower
        /// one does not overflow, and no more than four bytes are added up here.
        #[target_feature(enable = "avx2")]
        #[inline]
        fn neighbours(self, other: Pixels) -> Pixels {
            Pixels { first_third: _mm256_hadd_epi32(self.first_third, other.first_third), second: _mm256_hadd_epi32(self.second, other.second) }
        }

        /// The weighted sum of each pixel's three bytes.
        #[target_feature(enable = "avx2")]
        #[inline]
        fn weigh(self, weights: &Lanes) -> __m256i {
            _mm256_add_epi32(_mm256_madd_epi16(self.first_third, weights.first_third), _mm256_madd_epi16(self.second, weights.second))
        }
    }

    /// Same output bytes as `convert_scalar`. `LINES` input lines make two output lines, `BYTES` of
    /// each of them `PIXELS` pixels: 2 and 4 times `PIXELS` as they are, 4 and 8 times halved.
    #[target_feature(enable = "avx2")]
    pub(super) fn convert<const LINES: usize, const BYTES: usize>(from: &Packed, [to_y, to_u, to_v]: &mut [PlaneMut; 3], weights: &Weights) {
        const { assert!(BYTES == LINES * 2 * PIXELS) };
        let scale = LINES / 2;
        let width = to_y.width;
        let weights = [Lanes::new(weights.y), Lanes::new(weights.u), Lanes::new(weights.v)];
        for chroma_y in 0..to_u.height {
            let lines: [_; LINES] = std::array::from_fn(|i| from.line(LINES * chroma_y + i, scale * width).as_chunks::<BYTES>());
            let [upper, lower] = to_y.two_lines(2 * chroma_y).map(|line| line.as_chunks_mut::<PIXELS>());
            let (u, u_rest) = to_u.line(chroma_y).as_chunks_mut::<{ PIXELS / 2 }>();
            let (v, v_rest) = to_v.line(chroma_y).as_chunks_mut::<{ PIXELS / 2 }>();
            for (i, (((upper, lower), u), v)) in upper.0.iter_mut().zip(lower.0).zip(u).zip(v).enumerate() {
                convert_block(lines.map(|line| &line.0[i]), [upper, lower], [u, v], &weights);
            }
            if !upper.1.is_empty() {
                // Through buffers of a whole block: nothing beside the lines is read or written.
                let mut from = [[0; BYTES]; LINES];
                for (block, line) in from.iter_mut().zip(lines) {
                    block[..line.1.len()].copy_from_slice(line.1);
                }
                let (mut y, mut chroma) = ([[0; PIXELS]; 2], [[0; PIXELS / 2]; 2]);
                convert_block(from.each_ref(), y.each_mut(), chroma.each_mut(), &weights);
                for (rest, block) in [upper.1, lower.1].into_iter().zip(&y) {
                    rest.copy_from_slice(&block[..rest.len()]);
                }
                for (rest, block) in [u_rest, v_rest].into_iter().zip(&chroma) {
                    rest.copy_from_slice(&block[..rest.len()]);
                }
            }
        }
    }

    /// Makes `PIXELS` pixels of two lines and the chroma under them.
    #[target_feature(enable = "avx2")]
    #[inline]
    fn convert_block<const LINES: usize, const BYTES: usize>(
        from: [&[u8; BYTES]; LINES],
        y: [&mut [u8; PIXELS]; 2],
        [u, v]: [&mut [u8; PIXELS / 2]; 2],
        [y_weights, u_weights, v_weights]: &[Lanes; 3],
    ) {
        let lines = if LINES == 4 {
            [halved(from[0], from[1]), halved(from[LINES - 2], from[LINES - 1])]
        } else {
            [as_they_are(from[0]), as_they_are(from[1])]
        };
        for (to, pixels) in y.into_iter().zip(lines) {
            let mut values = [_mm256_setzero_si256(); 4];
            for (value, pixels) in values.iter_mut().zip(pixels) {
                *value = _mm256_srai_epi32::<{ SHIFT as i32 }>(_mm256_add_epi32(pixels.weigh(y_weights), _mm256_set1_epi32(Y_BIAS)));
            }
            store(to, pack(values));
        }

        let [upper, lower] = lines;
        let first = upper[0].plus(lower[0]).neighbours(upper[1].plus(lower[1]));
        let second = upper[2].plus(lower[2]).neighbours(upper[3].plus(lower[3]));
        let bias = _mm256_set1_epi32(CHROMA_BIAS);
        let chroma = |weights: &Lanes| {
            let first = _mm256_srai_epi32::<{ CHROMA_SHIFT as i32 }>(_mm256_add_epi32(first.weigh(weights), bias));
            let second = _mm256_srai_epi32::<{ CHROMA_SHIFT as i32 }>(_mm256_add_epi32(second.weigh(weights), bias));
            _mm256_packs_epi32(first, second)
        };
        // Everything since the sums worked within the halves of the registers. In pairs of samples,
        // the first half holds 0, 2, 4, 6 of U and then of V, the second 1, 3, 5, 7 of both.
        let mixed = _mm256_packus_epi16(chroma(u_weights), chroma(v_weights));
        let by_plane = _mm256_permute4x64_epi64::<0b11_01_10_00>(mixed);
        let order = _mm256_broadcastsi128_si256(_mm_setr_epi8(0, 1, 8, 9, 2, 3, 10, 11, 4, 5, 12, 13, 6, 7, 14, 15));
        let mut both = [0; PIXELS];
        store(&mut both, _mm256_shuffle_epi8(by_plane, order));
        u.copy_from_slice(&both[..PIXELS / 2]);
        v.copy_from_slice(&both[PIXELS / 2..]);
    }

    #[target_feature(enable = "avx2")]
    #[inline]
    fn as_they_are<const BYTES: usize>(line: &[u8; BYTES]) -> [Pixels; 4] {
        let line = line.as_chunks().0;
        [Pixels::read(&line[0]), Pixels::read(&line[1]), Pixels::read(&line[2]), Pixels::read(&line[3])]
    }

    /// The rounded means of 2x2 pixels of two lines.
    #[target_feature(enable = "avx2")]
    #[inline]
    fn halved<const BYTES: usize>(upper: &[u8; BYTES], lower: &[u8; BYTES]) -> [Pixels; 4] {
        let (upper, lower) = (upper.as_chunks().0, lower.as_chunks().0);
        let mean = |i: usize| {
            let sums = |i: usize| Pixels::read(&upper[i]).plus(Pixels::read(&lower[i]));
            let Pixels { first_third, second } = sums(2 * i).neighbours(sums(2 * i + 1));
            // The sums of neighbours come in pairs from one register and the other in turn.
            let mean = |sums| {
                let rounded = _mm256_srli_epi16::<2>(_mm256_add_epi16(sums, _mm256_set1_epi16(2)));
                _mm256_permute4x64_epi64::<0b11_01_10_00>(rounded)
            };
            Pixels { first_third: mean(first_third), second: mean(second) }
        };
        [mean(0), mean(1), mean(2), mean(3)]
    }
}

#[cfg(test)]
mod tests {
    use super::{super::picture::testing::noise, *};

    /// BT.709, limited range, Y, Cb and Cr of R, G and B of 0 to 255, not rounded.
    fn floating_point([b, g, r]: [f64; 3]) -> [f64; 3] {
        let (kr, kb) = (0.2126, 0.0722);
        let y = kr * r + (1.0 - kr - kb) * g + kb * b;
        let chroma = |difference: f64, k: f64| 128.0 + 224.0 * difference / (2.0 * (1.0 - k)) / 255.0;
        [16.0 + 219.0 * y / 255.0, chroma(b - y, kb), chroma(r - y, kr)]
    }

    fn packed(width: usize, height: usize, format: PackedFormat, bytes: &[u8]) -> Packed<'_> {
        Packed { width, height, format, stride: bytes.len() / height, bytes }
    }

    fn planar(width: usize, height: usize) -> I420 {
        I420::new(&PicturePool::new(), width as u32, height as u32).unwrap()
    }

    /// Every sample of the planes, without the padding.
    fn samples(picture: &I420) -> [Vec<u8>; 3] {
        picture.planes().map(|plane| (0..plane.height).flat_map(|y| plane.line(y)).copied().collect())
    }

    #[test]
    fn the_weights_are_bt709_limited_range_rounded_and_leave_a_grey_without_colour() {
        let black = floating_point([0.0; 3]);
        for c in 0..3 {
            let mut one = [0.0; 3];
            one[c] = 1.0;
            let exact: [f64; 3] = std::array::from_fn(|plane| (floating_point(one)[plane] - black[plane]) * 32768.0);
            let Weights { y, u, v } = Weights::BGR;
            // A chroma weight may be the other neighbour of the exact value: they have to add up to 0.
            assert_eq!(f64::from(y[c]), exact[0].round());
            assert!((f64::from(u[c]) - exact[1]).abs() < 1.0 && (f64::from(v[c]) - exact[2]).abs() < 1.0, "{exact:?}");
        }
        for weights in [Weights::BGR.u, Weights::BGR.v] {
            assert_eq!(weights.iter().map(|&w| i32::from(w)).sum::<i32>(), 0);
        }
    }

    /// Pictures of one colour each, unscaled and halved.
    #[test]
    fn colour_bars_and_a_grey_ramp_are_within_one_unit_of_the_floating_point_result() {
        let bars = (0..8u8).flat_map(|bar| [191, 255].map(|level| [bar & 1, bar >> 1 & 1, bar >> 2].map(|on| on * level)));
        for bgr in bars.chain((0..=255).map(|grey| [grey; 3])) {
            let expected = floating_point(bgr.map(f64::from));
            let pixel = |format| match format {
                PackedFormat::Bgrx => [bgr[0], bgr[1], bgr[2], 0x5a],
                PackedFormat::Rgbx => [bgr[2], bgr[1], bgr[0], 0x5a],
            };
            for format in [PackedFormat::Bgrx, PackedFormat::Rgbx] {
                let bytes = pixel(format).repeat(68 * 4);
                for mut converter in [Converter::new(), Converter::scalar()] {
                    for (width, height) in [(68, 4), (34, 2)] {
                        let mut out = planar(width, height);
                        converter.convert(&packed(68, 4, format, &bytes), &mut out).unwrap();
                        for (plane, expected) in samples(&out).iter().zip(expected) {
                            assert!(plane.iter().all(|&s| (f64::from(s) - expected).abs() <= 1.0), "{bgr:?} {format:?}: {plane:?}, {expected}");
                        }
                        if bgr[0] == bgr[1] && bgr[1] == bgr[2] {
                            assert!(samples(&out)[1..].iter().flatten().all(|&s| s == 128), "{bgr:?}");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn a_chroma_sample_is_that_of_the_mean_of_its_four_pixels() {
        let pixels: [[u8; 4]; 4] = [[255, 0, 10, 1], [0, 200, 0, 2], [31, 0, 0, 3], [0, 90, 255, 4]];
        let mean: [f64; 3] = std::array::from_fn(|c| pixels.iter().map(|p| f64::from(p[c])).sum::<f64>() / 4.0);
        let expected = floating_point(mean);
        for mut converter in [Converter::new(), Converter::scalar()] {
            let mut out = planar(2, 2);
            converter.convert(&packed(2, 2, PackedFormat::Bgrx, pixels.as_flattened()), &mut out).unwrap();
            let [y, u, v] = samples(&out);
            for (y, pixel) in y.iter().zip(pixels) {
                let expected = floating_point([pixel[0], pixel[1], pixel[2]].map(f64::from))[0];
                assert!((f64::from(*y) - expected).abs() <= 0.51, "{y} {expected}");
            }
            assert!((f64::from(u[0]) - expected[1]).abs() <= 0.51 && (f64::from(v[0]) - expected[2]).abs() <= 0.51, "{u:?} {v:?} {expected:?}");
        }
    }

    /// A picture `scale` times as large, each pixel a square of them, converts to the picture.
    #[test]
    fn a_picture_enlarged_by_a_whole_factor_scales_back_to_itself() {
        let (width, height) = (70, 6);
        let pixels = noise(width * height * 4, 0xace);
        let mut expected = planar(width, height);
        Converter::new().convert(&packed(width, height, PackedFormat::Bgrx, &pixels), &mut expected).unwrap();
        for scale in [2, 4, 6] {
            let large: Vec<u8> = (0..height * scale)
                .flat_map(|y| (0..width * scale).map(move |x| (y / scale * width + x / scale) * 4))
                .flat_map(|at| pixels[at..at + 4].to_vec())
                .collect();
            for mut converter in [Converter::new(), Converter::scalar()] {
                let mut out = planar(width, height);
                converter.convert(&packed(width * scale, height * scale, PackedFormat::Bgrx, &large), &mut out).unwrap();
                let (got, expected) = (samples(&out), samples(&expected));
                assert_eq!(got[0], expected[0], "scale {scale}");
                // Chroma is worked out for smaller blocks and then averaged: rounded twice.
                for (got, expected) in got[1..].iter().flatten().zip(expected[1..].iter().flatten()) {
                    assert!(got.abs_diff(*expected) <= 1, "scale {scale}: {got} {expected}");
                }
            }
        }
    }

    #[test]
    fn the_last_column_and_line_of_an_odd_size_are_left_out() {
        let (width, height) = (67, 5);
        let pixels = noise(width * height * 4, 0xdad);
        let even: Vec<u8> = pixels.chunks(width * 4).take(height - 1).flat_map(|line| &line[..(width - 1) * 4]).copied().collect();
        let (mut got, mut expected) = (planar(width - 1, height - 1), planar(width - 1, height - 1));
        let mut converter = Converter::new();
        converter.convert(&packed(width, height, PackedFormat::Bgrx, &pixels), &mut got).unwrap();
        converter.convert(&packed(width - 1, height - 1, PackedFormat::Bgrx, &even), &mut expected).unwrap();
        assert_eq!(samples(&got), samples(&expected));
    }

    #[test]
    fn a_larger_output_and_a_picture_that_is_not_all_there_are_refused() {
        let bytes = [0; 8 * 4 * 4];
        let from = packed(8, 4, PackedFormat::Bgrx, &bytes);
        let mut converter = Converter::new();
        assert!(converter.convert(&from, &mut planar(8, 4)).is_ok());
        assert!(converter.convert(&from, &mut planar(10, 4)).is_err());
        assert!(converter.convert(&from, &mut planar(8, 6)).is_err());
        for broken in [
            Packed { bytes: &bytes[1..], ..from },
            Packed { stride: 31, ..from },
            Packed { height: 5, ..from },
            Packed { width: 0, ..from },
            Packed { height: 0, ..from },
            Packed { stride: usize::MAX, ..from },
        ] {
            assert!(converter.convert(&broken, &mut planar(2, 2)).is_err());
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

    const FORMATS: [PackedFormat; 2] = [PackedFormat::Bgrx, PackedFormat::Rgbx];
    /// What an output byte that must not be written is.
    const MARK: u8 = 0xa5;

    /// A picture of `width` by `height` (even) made from one as large or, halved, twice as large
    /// each way, with `padding` bytes after each line of the four planes.
    #[derive(Clone, Copy, Debug)]
    struct Case {
        width: usize,
        height: usize,
        halve: bool,
        format: PackedFormat,
        padding: usize,
    }

    impl Case {
        fn source_size(&self) -> (usize, usize) {
            let scale = if self.halve { 2 } else { 1 };
            (scale * self.width, scale * self.height)
        }

        /// The shortest slices that hold the packed picture, the Y plane and a chroma plane.
        fn lengths(&self) -> [usize; 3] {
            let (width, height) = self.source_size();
            [(width * 4, height), (self.width, self.height), (self.width / 2, self.height / 2)].map(|(line, lines)| (line + self.padding) * (lines - 1) + line)
        }

        fn run(&self, from: &[u8], [y, u, v]: [&mut [u8]; 3], scalar: bool) {
            needs_avx2();
            let (width, height) = self.source_size();
            let from = Packed { width, height, format: self.format, stride: width * 4 + self.padding, bytes: from };
            let plane = |bytes, scale| PlaneMut { width: self.width / scale, height: self.height / scale, stride: self.width / scale + self.padding, bytes };
            convert(&from, &mut [plane(y, 1), plane(u, 2), plane(v, 2)], self.halve, scalar);
        }

        /// The planes, `extra` bytes longer than they need be, all `MARK` before the conversion.
        fn converted(&self, from: &[u8], scalar: bool, extra: usize) -> [Vec<u8>; 3] {
            let [_, y, chroma] = self.lengths();
            let mut planes = [y, chroma, chroma].map(|length| vec![MARK; length + extra]);
            self.run(from, planes.each_mut().map(Vec::as_mut_slice), scalar);
            planes
        }
    }

    /// Converts all 65536 pairs of a first and a second byte with each of the given third bytes,
    /// 512 wide so that every pixel goes through a whole vector block. Each triple is a square of
    /// four pixels, so that it is converted to chroma too.
    fn assert_triples_equal(thirds: impl Iterator<Item = u8>, format: PackedFormat) {
        const SIDE: usize = 512;
        let case = Case { width: SIDE, height: SIDE, halve: false, format, padding: 0 };
        let mut from: Vec<u8> = (0..SIDE * SIDE).flat_map(|i| [(i % SIDE / 2) as u8, (i / SIDE / 2) as u8, 0, i as u8]).collect();
        for third in thirds {
            for pixel in from.as_chunks_mut::<4>().0 {
                pixel[2] = third;
            }
            let (vector, scalar) = (case.converted(&from, false, 0), case.converted(&from, true, 0));
            for (plane, side) in [(0, SIDE), (1, SIDE / 2), (2, SIDE / 2)] {
                if let Some(at) = (0..side * side).find(|&at| vector[plane][at] != scalar[plane][at]) {
                    let (first, second) = (at % side * 256 / side, at / side * 256 / side);
                    panic!("{format:?} {first} {second} {third}, plane {plane}: vector {}, scalar {}", vector[plane][at], scalar[plane][at]);
                }
            }
        }
    }

    #[test]
    fn all_16_7_million_bgr_triples_convert_to_the_scalar_bytes() {
        assert_triples_equal(0..=255, PackedFormat::Bgrx);
    }

    #[test]
    fn every_pair_of_two_bytes_with_every_17th_third_converts_to_the_scalar_bytes_in_both_formats() {
        for format in FORMATS {
            assert_triples_equal((0..=255).step_by(17), format);
        }
    }

    fn small_cases(padding: usize) -> impl Iterator<Item = Case> {
        [2, 4, 6, 14, 16, 18, 30, 32, 34, 62, 64, 66, 100].into_iter().flat_map(move |width| {
            [2, 4, 6]
                .into_iter()
                .flat_map(move |height| [false, true].into_iter().flat_map(move |halve| FORMATS.map(|format| Case { width, height, halve, format, padding })))
        })
    }

    #[test]
    fn small_pictures_convert_to_the_scalar_bytes_and_padding_is_neither_used_nor_written() {
        for tight in small_cases(0) {
            let from = noise(tight.lengths()[0], 0x51ed);
            let expected = tight.converted(&from, true, 0);
            assert_eq!(tight.converted(&from, false, 0), expected, "{tight:?}");

            // The same with padding of its own after each line, an odd number of bytes.
            let wide = Case { padding: 77, ..tight };
            let line = tight.source_size().0 * 4;
            for poison in [0x00, 0x80, 0xff] {
                let mut wide_from = vec![poison; wide.lengths()[0] + 128];
                for (to, from) in wide_from.chunks_mut(line + wide.padding).zip(from.chunks(line)) {
                    to[..line].copy_from_slice(from);
                }
                let got = wide.converted(&wide_from, false, 128);
                for ((got, expected), line) in got.iter().zip(&expected).zip([tight.width, tight.width / 2, tight.width / 2]) {
                    let mut expected = expected.chunks(line);
                    for got in got.chunks(line + wide.padding) {
                        let written = expected.next().unwrap_or_default();
                        assert_eq!(got[..written.len()], *written, "{wide:?} poison {poison:#x}");
                        assert!(got[written.len()..].iter().all(|&b| b == MARK), "{wide:?}");
                    }
                    assert!(expected.next().is_none());
                }
            }
        }
    }

    #[test]
    fn the_fourth_byte_of_a_pixel_does_not_change_the_output() {
        for case in small_cases(0) {
            let mut from = noise(case.lengths()[0], 0xfade);
            let expected = case.converted(&from, true, 0);
            for fourth in [0x00, 0xff] {
                for pixel in from.as_chunks_mut::<4>().0 {
                    pixel[3] = fourth;
                }
                assert_eq!(case.converted(&from, false, 0), expected, "{case:?}");
            }
        }
    }

    /// Through the converter: as large, scaled on the planes, halved, and both.
    #[test]
    fn whole_pictures_convert_and_scale_to_the_scalar_bytes() {
        for (from, to) in [
            ((1920, 1080), (1920, 1080)),
            ((1923, 1081), (1922, 1080)),
            ((2560, 1440), (1920, 1080)),
            ((3840, 2160), (1920, 1080)),
            ((3440, 1440), (1280, 536)),
            ((3840, 2160), (640, 360)),
            ((1366, 768), (1366, 768)),
            ((101, 3), (34, 2)),
        ] {
            needs_avx2();
            let stride = from.0 * 4 + 20;
            let bytes = noise(stride * from.1, 0xbeef);
            let packed = Packed { width: from.0, height: from.1, format: PackedFormat::Bgrx, stride, bytes: &bytes };
            let pool = PicturePool::new();
            let (mut got, mut expected) = (I420::new(&pool, to.0, to.1).unwrap(), I420::new(&pool, to.0, to.1).unwrap());
            Converter::new().convert(&packed, &mut got).unwrap();
            Converter::scalar().convert(&packed, &mut expected).unwrap();
            for (got, expected) in got.planes().iter().zip(expected.planes()) {
                assert!((0..got.height).all(|y| got.line(y) == expected.line(y)), "{from:?} to {to:?}");
            }
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn planes_that_touch_inaccessible_pages_on_either_side_convert_without_a_fault() {
        use super::super::picture::testing::Guarded;
        let mut memory = [Guarded::new(16384), Guarded::new(4096), Guarded::new(4096), Guarded::new(4096)];
        for case in small_cases(0).chain(small_cases(13)) {
            let [from_length, y_length, chroma_length] = case.lengths();
            for after in [false, true] {
                let [from, y, u, v] = &mut memory;
                let from = from.against_guard(from_length, after);
                from.copy_from_slice(&noise(from_length, 3));
                let planes = [y.against_guard(y_length, after), u.against_guard(chroma_length, after), v.against_guard(chroma_length, after)];
                let mut planes = planes.map(|plane| {
                    plane.fill(MARK);
                    plane
                });
                case.run(from, planes.each_mut().map(|plane| &mut **plane), false);
                assert_eq!(planes.map(|plane| plane.to_vec()), case.converted(from, true, 0), "{case:?}");
            }
        }
    }
}
