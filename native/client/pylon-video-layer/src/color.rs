use pylon_video_output::ColorDescription;

/// Matrix standard resolved from ITU-T H.273 code points.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ColorMatrix {
    Bt709,
    Bt601,
}

/// Quantization range resolved from `ColorDescription::full_range`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ColorRange {
    Limited,
    Full,
}

/// Fully resolved YCbCr interpretation for display conversion and metadata.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ResolvedColor {
    pub matrix: ColorMatrix,
    pub range: ColorRange,
}

/// Maps H.273 `ColorDescription` plus coded height to concrete BT.709 / BT.601 limited / full
/// parameters. Unspecified matrix (2) defaults to BT.709 for HD (`coded_height >= 720`) and
/// BT.601 for SD.
pub fn resolve_color(desc: ColorDescription, coded_height: u32) -> ResolvedColor {
    let matrix = match desc.matrix {
        1 => ColorMatrix::Bt709,
        5 | 6 => ColorMatrix::Bt601,
        _ => {
            if coded_height >= 720 {
                ColorMatrix::Bt709
            } else {
                ColorMatrix::Bt601
            }
        }
    };
    let range = if desc.full_range {
        ColorRange::Full
    } else {
        ColorRange::Limited
    };
    ResolvedColor { matrix, range }
}

/// Floating-point rows `[r, g, b]` where each row is `[k_y, k_u, k_v, bias]` operating on
/// normalized `[0, 1]` Y, U, V samples as sampled by D3D11 `R8_UNORM` / `R8G8_UNORM` SRVs.
pub fn yuv_to_rgb_rows(color: ResolvedColor) -> [[f32; 4]; 3] {
    let (kr, kb) = match color.matrix {
        ColorMatrix::Bt709 => (0.2126_f32, 0.0722_f32),
        ColorMatrix::Bt601 => (0.2990_f32, 0.1140_f32),
    };
    let kg = 1.0 - kr - kb;

    let (y_scale, y_offset, c_scale) = match color.range {
        ColorRange::Limited => (255.0 / 219.0, 16.0 / 255.0, 255.0 / 224.0),
        ColorRange::Full => (1.0, 0.0, 1.0),
    };
    let c_mid = 128.0 / 255.0;

    let rv = 2.0 * (1.0 - kr) * c_scale;
    let gu = -2.0 * kb * (1.0 - kb) / kg * c_scale;
    let gv = -2.0 * kr * (1.0 - kr) / kg * c_scale;
    let bu = 2.0 * (1.0 - kb) * c_scale;

    let r_bias = -y_scale * y_offset - rv * c_mid;
    let g_bias = -y_scale * y_offset - (gu + gv) * c_mid;
    let b_bias = -y_scale * y_offset - bu * c_mid;

    [
        [y_scale, 0.0, rv, r_bias],
        [y_scale, gu, gv, g_bias],
        [y_scale, bu, 0.0, b_bias],
    ]
}

/// Fractional bits of the fixed-point coefficients.
const SHIFT: i32 = 16;

/// `yuv_to_rgb_rows` as fixed-point coefficients that apply to byte values (0..255), once
/// `y_off` is taken from Y and 128 from U and V.
struct FixedPoint {
    y_off: i32,
    y_k: i32,
    rv_k: i32,
    gu_k: i32,
    gv_k: i32,
    bu_k: i32,
}

impl FixedPoint {
    fn new(color: ResolvedColor) -> Self {
        const SCALE: f32 = (1 << SHIFT) as f32;
        let rows = yuv_to_rgb_rows(color);
        Self {
            y_off: match color.range {
                ColorRange::Limited => 16,
                ColorRange::Full => 0,
            },
            y_k: (rows[0][0] * SCALE).round() as i32,
            rv_k: (rows[0][2] * SCALE).round() as i32,
            gu_k: (rows[1][1] * SCALE).round() as i32,
            gv_k: (rows[1][2] * SCALE).round() as i32,
            bu_k: (rows[2][1] * SCALE).round() as i32,
        }
    }
}

/// Converts CPU NV12 planes into packed little-endian `XRGB8888` (`[B, G, R, 0xFF]` per pixel)
/// for `wl_shm` presentation. Crops to `[crop_x..crop_x+crop_w, crop_y..crop_y+crop_h]`.
///
/// Uses AVX2 where the processor has it; the bytes written are the same either way.
#[allow(clippy::too_many_arguments)]
pub fn nv12_to_xrgb8888(
    y_plane: &[u8],
    y_stride: usize,
    uv_plane: &[u8],
    uv_stride: usize,
    crop_x: usize,
    crop_y: usize,
    crop_w: usize,
    crop_h: usize,
    color: ResolvedColor,
    dst: &mut [u8],
) {
    #[cfg(target_arch = "x86_64")]
    if std::arch::is_x86_feature_detected!("avx2") {
        // SAFETY: the function's one requirement is a processor with AVX2, which was just
        // detected. It indexes the slices it is given with bounds checks.
        unsafe {
            avx2::nv12_to_xrgb8888(
                y_plane, y_stride, uv_plane, uv_stride, crop_x, crop_y, crop_w, crop_h, color, dst,
            )
        };
        return;
    }
    nv12_to_xrgb8888_scalar(
        y_plane, y_stride, uv_plane, uv_stride, crop_x, crop_y, crop_w, crop_h, color, dst,
    );
}

/// The conversion one pixel at a time: what `nv12_to_xrgb8888` runs without AVX2, and the
/// reference that the vector code must equal.
#[allow(clippy::too_many_arguments)]
pub(crate) fn nv12_to_xrgb8888_scalar(
    y_plane: &[u8],
    y_stride: usize,
    uv_plane: &[u8],
    uv_stride: usize,
    crop_x: usize,
    crop_y: usize,
    crop_w: usize,
    crop_h: usize,
    color: ResolvedColor,
    dst: &mut [u8],
) {
    let FixedPoint {
        y_off,
        y_k,
        rv_k,
        gu_k,
        gv_k,
        bu_k,
    } = FixedPoint::new(color);

    let dst_stride = crop_w * 4;
    debug_assert!(dst.len() >= dst_stride * crop_h);

    for row in 0..crop_h {
        let sy = crop_y + row;
        let y_row_off = sy * y_stride;
        let uv_row_off = (sy / 2) * uv_stride;
        if y_row_off + crop_x + crop_w > y_plane.len() {
            break;
        }
        let uv_end = uv_row_off + ((crop_x + crop_w + 1) & !1);
        if uv_end > uv_plane.len() {
            break;
        }
        let y_line = &y_plane[y_row_off..];
        let uv_line = &uv_plane[uv_row_off..];
        let out_line = &mut dst[row * dst_stride..(row + 1) * dst_stride];

        for col in 0..crop_w {
            let sx = crop_x + col;
            let uv_idx = sx & !1;
            let yv = (y_line[sx] as i32) - y_off;
            let uv = (uv_line[uv_idx] as i32) - 128;
            let vv = (uv_line[uv_idx + 1] as i32) - 128;

            let y_scaled = y_k * yv + (1 << (SHIFT - 1));
            let r = ((y_scaled + rv_k * vv) >> SHIFT).clamp(0, 255) as u8;
            let g = ((y_scaled + gu_k * uv + gv_k * vv) >> SHIFT).clamp(0, 255) as u8;
            let b = ((y_scaled + bu_k * uv) >> SHIFT).clamp(0, 255) as u8;

            let o = col * 4;
            out_line[o] = b;
            out_line[o + 1] = g;
            out_line[o + 2] = r;
            out_line[o + 3] = 0xFF;
        }
    }
}

#[cfg(target_arch = "x86_64")]
mod avx2 {
    use std::arch::x86_64::*;

    use super::{FixedPoint, ResolvedColor, SHIFT};

    /// Pixels converted at a time: one register of Y bytes.
    const PIXELS: usize = 32;

    /// A coefficient `k` as `high * 65536 + low` with both parts in 16 bits. `k * x` then is
    /// `high * x` whole units plus `low * x` of fraction, so 16-bit multiplications give the
    /// result of the 32-bit fixed-point sum exactly.
    fn split(k: i32) -> (i16, i16) {
        let low = k as i16;
        let high = (k - i32::from(low)) >> SHIFT;
        (high as i16, low)
    }

    struct Coefficients {
        y_off: __m256i,
        y_high: __m256i,
        rv_high: __m256i,
        gu_high: __m256i,
        gv_high: __m256i,
        bu_high: __m256i,
        /// Pairs of low parts for `_mm256_madd_epi16`, the first of each pair for Y.
        y_rv_low: __m256i,
        y_gu_low: __m256i,
        y_bu_low: __m256i,
        /// The low part for V, and the 16384 that makes a 2 beside V the rounding term 32768.
        gv_low_round: __m256i,
    }

    impl Coefficients {
        #[target_feature(enable = "avx2")]
        fn new(color: ResolvedColor) -> Self {
            let k = FixedPoint::new(color);
            let (y_high, y_low) = split(k.y_k);
            let (rv_high, rv_low) = split(k.rv_k);
            let (gu_high, gu_low) = split(k.gu_k);
            let (gv_high, gv_low) = split(k.gv_k);
            let (bu_high, bu_low) = split(k.bu_k);
            Self {
                y_off: _mm256_set1_epi16(k.y_off as i16),
                y_high: _mm256_set1_epi16(y_high),
                rv_high: _mm256_set1_epi16(rv_high),
                gu_high: _mm256_set1_epi16(gu_high),
                gv_high: _mm256_set1_epi16(gv_high),
                bu_high: _mm256_set1_epi16(bu_high),
                y_rv_low: pair(y_low, rv_low),
                y_gu_low: pair(y_low, gu_low),
                y_bu_low: pair(y_low, bu_low),
                gv_low_round: pair(gv_low, 1 << 14),
            }
        }
    }

    /// `first` and `second` alternating in the 16-bit lanes, `first` in the even ones.
    #[target_feature(enable = "avx2")]
    fn pair(first: i16, second: i16) -> __m256i {
        _mm256_unpacklo_epi16(_mm256_set1_epi16(first), _mm256_set1_epi16(second))
    }

    /// Same contract and same output bytes as `nv12_to_xrgb8888_scalar`.
    #[allow(clippy::too_many_arguments)]
    #[target_feature(enable = "avx2")]
    pub(super) fn nv12_to_xrgb8888(
        y_plane: &[u8],
        y_stride: usize,
        uv_plane: &[u8],
        uv_stride: usize,
        crop_x: usize,
        crop_y: usize,
        crop_w: usize,
        crop_h: usize,
        color: ResolvedColor,
        dst: &mut [u8],
    ) {
        let k = Coefficients::new(color);
        let dst_stride = crop_w * 4;
        debug_assert!(dst.len() >= dst_stride * crop_h);
        // An odd left edge starts on the second pixel of a chroma pair: that pixel is converted
        // alone, so that the blocks after it start on a pair.
        let lead = (crop_x & 1).min(crop_w);
        let blocks = (crop_w - lead) / PIXELS * PIXELS;

        for row in 0..crop_h {
            let sy = crop_y + row;
            let y_start = sy * y_stride + crop_x;
            let uv_row_off = (sy / 2) * uv_stride;
            let uv_end = uv_row_off + ((crop_x + crop_w + 1) & !1);
            if y_start + crop_w > y_plane.len() || uv_end > uv_plane.len() {
                break;
            }
            let y_line = &y_plane[y_start..y_start + crop_w];
            let uv_line = &uv_plane[uv_row_off + (crop_x & !1)..uv_end];
            let out_line = &mut dst[row * dst_stride..(row + 1) * dst_stride];

            let (y_lead, y_line) = y_line.split_at(lead);
            let (uv_lead, uv_line) = uv_line.split_at(lead * 2);
            let (out_lead, out_line) = out_line.split_at_mut(lead * 4);
            convert_short(y_lead, uv_lead, out_lead, &k);

            let (y_blocks, y_tail) = y_line.split_at(blocks);
            let (uv_blocks, uv_tail) = uv_line.split_at(blocks);
            let (out_blocks, out_tail) = out_line.split_at_mut(blocks * 4);
            for ((y, uv), out) in y_blocks
                .as_chunks()
                .0
                .iter()
                .zip(uv_blocks.as_chunks().0)
                .zip(out_blocks.as_chunks_mut().0)
            {
                convert_block(y, uv, out, &k);
            }
            convert_short(y_tail, uv_tail, out_tail, &k);
        }
    }

    /// Converts fewer than `PIXELS` pixels, the first of which starts a chroma pair, through
    /// buffers of a whole block: nothing beside the slices is read or written.
    #[target_feature(enable = "avx2")]
    fn convert_short(y: &[u8], uv: &[u8], out: &mut [u8], k: &Coefficients) {
        if y.is_empty() {
            return;
        }
        let mut y_block = [0; PIXELS];
        let mut uv_block = [0; PIXELS];
        let mut out_block = [0; PIXELS * 4];
        y_block[..y.len()].copy_from_slice(y);
        uv_block[..uv.len()].copy_from_slice(uv);
        convert_block(&y_block, &uv_block, &mut out_block, k);
        out.copy_from_slice(&out_block[..out.len()]);
    }

    /// Converts `PIXELS` pixels of one line; `uv` holds the pairs of their chroma.
    ///
    /// The unpack and pack instructions work within each 128-bit half of a register, so between
    /// loading and storing the pixels are in two halves, 0..16 and 16..32; the last step puts
    /// them in order.
    #[target_feature(enable = "avx2")]
    #[inline]
    fn convert_block(
        y: &[u8; PIXELS],
        uv: &[u8; PIXELS],
        out: &mut [u8; PIXELS * 4],
        k: &Coefficients,
    ) {
        // SAFETY: each reference is to 32 readable bytes, what the load reads, and the load asks
        // for no alignment.
        let (y, uv) = unsafe {
            (
                _mm256_loadu_si256(y.as_ptr().cast()),
                _mm256_loadu_si256(uv.as_ptr().cast()),
            )
        };

        let c_mid = _mm256_set1_epi16(128);
        let u = _mm256_sub_epi16(_mm256_and_si256(uv, _mm256_set1_epi16(0xFF)), c_mid);
        let v = _mm256_sub_epi16(_mm256_srli_epi16::<8>(uv), c_mid);
        let zero = _mm256_setzero_si256();
        // Every chroma sample twice, for the two pixels it covers.
        let (r0, g0, b0) = convert_16(
            _mm256_unpacklo_epi8(y, zero),
            _mm256_unpacklo_epi16(u, u),
            _mm256_unpacklo_epi16(v, v),
            k,
        );
        let (r1, g1, b1) = convert_16(
            _mm256_unpackhi_epi8(y, zero),
            _mm256_unpackhi_epi16(u, u),
            _mm256_unpackhi_epi16(v, v),
            k,
        );

        // Packing to unsigned bytes clamps to 0..=255.
        let r = _mm256_packus_epi16(r0, r1);
        let g = _mm256_packus_epi16(g0, g1);
        let b = _mm256_packus_epi16(b0, b1);
        let x = _mm256_set1_epi8(-1);

        let bg0 = _mm256_unpacklo_epi8(b, g);
        let bg1 = _mm256_unpackhi_epi8(b, g);
        let rx0 = _mm256_unpacklo_epi8(r, x);
        let rx1 = _mm256_unpackhi_epi8(r, x);
        let p0 = _mm256_unpacklo_epi16(bg0, rx0);
        let p1 = _mm256_unpackhi_epi16(bg0, rx0);
        let p2 = _mm256_unpacklo_epi16(bg1, rx1);
        let p3 = _mm256_unpackhi_epi16(bg1, rx1);

        let ordered = [
            _mm256_permute2x128_si256::<0x20>(p0, p1),
            _mm256_permute2x128_si256::<0x20>(p2, p3),
            _mm256_permute2x128_si256::<0x31>(p0, p1),
            _mm256_permute2x128_si256::<0x31>(p2, p3),
        ];
        for (to, pixels) in out.as_chunks_mut::<32>().0.iter_mut().zip(ordered) {
            // SAFETY: `to` is 32 writable bytes, what the store writes, and the store asks for
            // no alignment.
            unsafe { _mm256_storeu_si256(to.as_mut_ptr().cast(), pixels) };
        }
    }

    /// R, G and B of 16 pixels in 16-bit lanes, not yet clamped, from Y as it is stored and U
    /// and V with 128 taken off. No lane overflows: every coefficient is below 2.2 in size, so
    /// each result and each part of it stays within -600..=600.
    #[target_feature(enable = "avx2")]
    #[inline]
    fn convert_16(
        y: __m256i,
        u: __m256i,
        v: __m256i,
        k: &Coefficients,
    ) -> (__m256i, __m256i, __m256i) {
        let y = _mm256_sub_epi16(y, k.y_off);
        let y_whole = _mm256_mullo_epi16(y, k.y_high);
        let round = _mm256_set1_epi32(1 << (SHIFT - 1));

        // The fractions of Y and of one chroma sample, rounded together as the scalar code does,
        // plus the whole units of both.
        let y_and_one = |c: __m256i, low: __m256i, high: __m256i| {
            let f0 = _mm256_madd_epi16(_mm256_unpacklo_epi16(y, c), low);
            let f1 = _mm256_madd_epi16(_mm256_unpackhi_epi16(y, c), low);
            let carry = _mm256_packs_epi32(
                _mm256_srai_epi32::<SHIFT>(_mm256_add_epi32(f0, round)),
                _mm256_srai_epi32::<SHIFT>(_mm256_add_epi32(f1, round)),
            );
            let whole = _mm256_add_epi16(y_whole, _mm256_mullo_epi16(c, high));
            _mm256_add_epi16(whole, carry)
        };
        let r = y_and_one(v, k.y_rv_low, k.rv_high);
        let b = y_and_one(u, k.y_bu_low, k.bu_high);

        let two = _mm256_set1_epi16(2);
        let f0 = _mm256_add_epi32(
            _mm256_madd_epi16(_mm256_unpacklo_epi16(y, u), k.y_gu_low),
            _mm256_madd_epi16(_mm256_unpacklo_epi16(v, two), k.gv_low_round),
        );
        let f1 = _mm256_add_epi32(
            _mm256_madd_epi16(_mm256_unpackhi_epi16(y, u), k.y_gu_low),
            _mm256_madd_epi16(_mm256_unpackhi_epi16(v, two), k.gv_low_round),
        );
        let carry = _mm256_packs_epi32(
            _mm256_srai_epi32::<SHIFT>(f0),
            _mm256_srai_epi32::<SHIFT>(f1),
        );
        let chroma_whole = _mm256_add_epi16(
            _mm256_mullo_epi16(u, k.gu_high),
            _mm256_mullo_epi16(v, k.gv_high),
        );
        let g = _mm256_add_epi16(_mm256_add_epi16(y_whole, chroma_whole), carry);
        (r, g, b)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_color_handles_bt709_bt601_and_unspecified_height_heuristic() {
        let bt709 = ColorDescription {
            primaries: 1,
            transfer: 1,
            matrix: 1,
            full_range: false,
        };
        assert_eq!(
            resolve_color(bt709, 360),
            ResolvedColor {
                matrix: ColorMatrix::Bt709,
                range: ColorRange::Limited
            }
        );

        let bt601_full = ColorDescription {
            primaries: 6,
            transfer: 6,
            matrix: 6,
            full_range: true,
        };
        assert_eq!(
            resolve_color(bt601_full, 1080),
            ResolvedColor {
                matrix: ColorMatrix::Bt601,
                range: ColorRange::Full
            }
        );

        let unspec = ColorDescription {
            primaries: 2,
            transfer: 2,
            matrix: 2,
            full_range: false,
        };
        assert_eq!(resolve_color(unspec, 720).matrix, ColorMatrix::Bt709);
        assert_eq!(resolve_color(unspec, 480).matrix, ColorMatrix::Bt601);
    }

    #[test]
    fn bt709_limited_bars_convert_within_one_rgb_unit() {
        type Bar = ((u8, u8, u8), (u8, u8, u8));
        let bars: [Bar; 8] = [
            ((180, 128, 128), (191, 191, 191)), // 75% white
            ((168, 44, 136), (191, 191, 0)),    // yellow
            ((145, 147, 44), (0, 191, 191)),    // cyan
            ((133, 63, 52), (0, 191, 0)),       // green
            ((63, 193, 204), (191, 0, 191)),    // magenta
            ((51, 109, 212), (191, 0, 0)),      // red
            ((28, 212, 120), (0, 0, 191)),      // blue
            ((16, 128, 128), (0, 0, 0)),        // black
        ];
        let color = ResolvedColor {
            matrix: ColorMatrix::Bt709,
            range: ColorRange::Limited,
        };
        let rows = yuv_to_rgb_rows(color);

        for &((yv, uv, vv), (er, eg, eb)) in &bars {
            // Check float HLSL matrix.
            let yf = yv as f32 / 255.0;
            let uf = uv as f32 / 255.0;
            let vf = vv as f32 / 255.0;
            let eval = |row: [f32; 4]| {
                ((row[0] * yf + row[1] * uf + row[2] * vf + row[3]).clamp(0.0, 1.0) * 255.0).round()
                    as i32
            };
            let (fr, fg, fb) = (eval(rows[0]), eval(rows[1]), eval(rows[2]));
            assert!((fr - er as i32).abs() <= 1, "float r={fr} expected {er}");
            assert!((fg - eg as i32).abs() <= 1, "float g={fg} expected {eg}");
            assert!((fb - eb as i32).abs() <= 1, "float b={fb} expected {eb}");

            // Check integer wl_shm converter on a 2x2 block.
            let y_plane = [yv; 4];
            let uv_plane = [uv, vv];
            let mut out = [0u8; 16];
            nv12_to_xrgb8888(&y_plane, 2, &uv_plane, 2, 0, 0, 2, 2, color, &mut out);
            assert_eq!(out[3], 0xFF);
            let (ir, ig, ib) = (out[2] as i32, out[1] as i32, out[0] as i32);
            assert!((ir - er as i32).abs() <= 1, "int r={ir} expected {er}");
            assert!((ig - eg as i32).abs() <= 1, "int g={ig} expected {eg}");
            assert!((ib - eb as i32).abs() <= 1, "int b={ib} expected {eb}");
        }
    }
}

/// The vector code against the scalar code. These call the AVX2 function itself and fail on a
/// processor without AVX2, so that a pass always means that the vector code ran.
#[cfg(all(test, target_arch = "x86_64"))]
mod avx2_tests {
    use super::*;

    const COLORS: [ResolvedColor; 4] = [
        ResolvedColor {
            matrix: ColorMatrix::Bt709,
            range: ColorRange::Limited,
        },
        ResolvedColor {
            matrix: ColorMatrix::Bt709,
            range: ColorRange::Full,
        },
        ResolvedColor {
            matrix: ColorMatrix::Bt601,
            range: ColorRange::Limited,
        },
        ResolvedColor {
            matrix: ColorMatrix::Bt601,
            range: ColorRange::Full,
        },
    ];

    /// Two planes and the part of them to convert.
    #[derive(Clone, Copy, Debug)]
    struct Crop {
        y_stride: usize,
        uv_stride: usize,
        x: usize,
        y: usize,
        w: usize,
        h: usize,
    }

    impl Crop {
        /// The shortest planes from which every line of the crop can be converted.
        fn plane_lengths(&self) -> (usize, usize) {
            let last = self.y + self.h - 1;
            (
                last * self.y_stride + self.x + self.w,
                last / 2 * self.uv_stride + (self.x + self.w).next_multiple_of(2),
            )
        }

        fn vector(&self, y: &[u8], uv: &[u8], color: ResolvedColor, dst: &mut [u8]) {
            assert!(
                std::arch::is_x86_feature_detected!("avx2"),
                "this test needs a processor with AVX2"
            );
            // SAFETY: AVX2 was just detected, the function's one requirement.
            unsafe {
                avx2::nv12_to_xrgb8888(
                    y,
                    self.y_stride,
                    uv,
                    self.uv_stride,
                    self.x,
                    self.y,
                    self.w,
                    self.h,
                    color,
                    dst,
                )
            }
        }

        fn scalar(&self, y: &[u8], uv: &[u8], color: ResolvedColor, dst: &mut [u8]) {
            nv12_to_xrgb8888_scalar(
                y,
                self.y_stride,
                uv,
                self.uv_stride,
                self.x,
                self.y,
                self.w,
                self.h,
                color,
                dst,
            );
        }
    }

    /// Repeatable bytes without a pattern that a swapped or shifted lane could hide in.
    fn noise(len: usize, seed: u32) -> Vec<u8> {
        let mut state = seed | 1;
        (0..len)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 17;
                state ^= state << 5;
                (state >> 16) as u8
            })
            .collect()
    }

    /// Converts all 65536 pairs of Y and V for each of the given U, in every colour. One picture
    /// per U, 512 wide so that every pixel goes through a whole vector block: V changes along
    /// the line, and the four pixels under one chroma sample times the 64 chroma lines are the
    /// 256 values of Y.
    fn assert_triples_equal(u_values: impl Iterator<Item = u8> + Clone) {
        const W: usize = 512;
        const H: usize = 128;
        let crop = Crop {
            y_stride: W,
            uv_stride: W,
            x: 0,
            y: 0,
            w: W,
            h: H,
        };
        let y: Vec<u8> = (0..W * H)
            .map(|i| {
                let (row, col) = (i / W, i % W);
                (row / 2 * 4 + row % 2 * 2 + col % 2) as u8
            })
            .collect();
        let (mut vector, mut scalar) = (vec![0; W * H * 4], vec![0; W * H * 4]);
        for color in COLORS {
            for u in u_values.clone() {
                let uv: Vec<u8> = (0..W * H / 2)
                    .map(|i| if i % 2 == 0 { u } else { (i % W / 2) as u8 })
                    .collect();
                vector.fill(0);
                scalar.fill(0);
                crop.vector(&y, &uv, color, &mut vector);
                crop.scalar(&y, &uv, color, &mut scalar);
                if vector != scalar {
                    let at = (0..W * H)
                        .find(|p| vector[p * 4..p * 4 + 4] != scalar[p * 4..p * 4 + 4])
                        .unwrap();
                    panic!(
                        "{color:?} y={} u={u} v={}: vector {:?}, scalar {:?}",
                        y[at],
                        at % W / 2,
                        &vector[at * 4..at * 4 + 4],
                        &scalar[at * 4..at * 4 + 4]
                    );
                }
            }
        }
    }

    #[test]
    fn all_16_7_million_yuv_triples_convert_to_the_scalar_bytes_in_every_colour() {
        assert_triples_equal(0..=255);
    }

    #[test]
    fn every_y_and_v_with_every_17th_u_converts_to_the_scalar_bytes_in_every_colour() {
        assert_triples_equal((0..=255).step_by(17));
    }

    const WIDTHS: [usize; 13] = [1, 2, 3, 15, 16, 17, 31, 32, 33, 34, 63, 65, 100];
    const HEIGHTS: [usize; 4] = [1, 2, 3, 4];

    /// Every size of `WIDTHS` by `HEIGHTS` at even and odd left and top edges.
    fn small_crops() -> impl Iterator<Item = Crop> {
        WIDTHS.into_iter().flat_map(|w| {
            HEIGHTS.into_iter().flat_map(move |h| {
                (0..4).map(move |edge| {
                    let (x, y) = (edge % 2 * 3, edge / 2);
                    Crop {
                        y_stride: x + w,
                        uv_stride: (x + w).next_multiple_of(2),
                        x,
                        y,
                        w,
                        h,
                    }
                })
            })
        })
    }

    #[test]
    fn small_and_odd_sizes_equal_the_scalar_bytes_and_leave_the_rest_of_the_buffer_alone() {
        for crop in small_crops() {
            let (y_len, uv_len) = crop.plane_lengths();
            let (y, uv) = (noise(y_len, 0x51ed), noise(uv_len, 0xc0de));
            for color in COLORS {
                let written = crop.w * crop.h * 4;
                let (mut vector, mut scalar) =
                    (vec![0xA5; written + 256], vec![0xA5; written + 256]);
                crop.vector(&y, &uv, color, &mut vector);
                crop.scalar(&y, &uv, color, &mut scalar);
                assert_eq!(vector, scalar, "{crop:?} {color:?}");
                assert!(
                    vector[written..].iter().all(|&b| b == 0xA5),
                    "{crop:?} {color:?}"
                );
            }
        }
    }

    /// The same picture packed tightly and with poison in every byte outside the crop (line
    /// padding, lines above, columns to the left) converts to the same bytes.
    #[test]
    fn bytes_outside_the_crop_do_not_change_the_output() {
        /// `len` bytes of `poison` with the crop's own bytes copied from the tight plane.
        fn widened(
            tight: &[u8],
            tight_stride: usize,
            stride: usize,
            columns: std::ops::Range<usize>,
            rows: std::ops::Range<usize>,
            poison: u8,
        ) -> Vec<u8> {
            let mut wide = vec![poison; stride * rows.end];
            for row in rows {
                wide[row * stride..][columns.clone()]
                    .copy_from_slice(&tight[row * tight_stride..][columns.clone()]);
            }
            wide
        }

        for tight in small_crops() {
            let (y_len, uv_len) = tight.plane_lengths();
            let (y, uv) = (noise(y_len, 0x1dea), noise(uv_len, 0xf00d));
            let color = COLORS[0];
            let mut expected = vec![0; tight.w * tight.h * 4];
            tight.scalar(&y, &uv, color, &mut expected);

            let wide = Crop {
                y_stride: tight.y_stride + 45,
                uv_stride: tight.uv_stride + 62,
                ..tight
            };
            let right = tight.x + tight.w;
            for poison in [0x00, 0x80, 0xFF] {
                let wide_y = widened(
                    &y,
                    tight.y_stride,
                    wide.y_stride,
                    tight.x..right,
                    tight.y..tight.y + tight.h,
                    poison,
                );
                let wide_uv = widened(
                    &uv,
                    tight.uv_stride,
                    wide.uv_stride,
                    tight.x & !1..right.next_multiple_of(2),
                    tight.y / 2..(tight.y + tight.h - 1) / 2 + 1,
                    poison,
                );
                let mut got = vec![0; expected.len()];
                wide.vector(&wide_y, &wide_uv, color, &mut got);
                assert_eq!(got, expected, "{wide:?} poison {poison:#x}");
            }
        }
    }

    #[test]
    fn planes_too_short_for_the_crop_stop_both_at_the_same_line() {
        let crop = Crop {
            y_stride: 40,
            uv_stride: 40,
            x: 1,
            y: 1,
            w: 37,
            h: 7,
        };
        let (y_len, uv_len) = crop.plane_lengths();
        let (y, uv) = (noise(y_len, 7), noise(uv_len, 9));
        for (y_len, uv_len) in [
            (y_len - 1, uv_len),
            (y_len, uv_len - 1),
            (3 * 40, uv_len),
            (y_len, 40),
            (0, 0),
        ] {
            let len = crop.w * crop.h * 4;
            let (mut vector, mut scalar) = (vec![0xA5; len], vec![0xA5; len]);
            crop.vector(&y[..y_len], &uv[..uv_len], COLORS[0], &mut vector);
            crop.scalar(&y[..y_len], &uv[..uv_len], COLORS[0], &mut scalar);
            assert_eq!(vector, scalar, "y {y_len} uv {uv_len}");
            assert!(vector.ends_with(&[0xA5; 37 * 4]), "y {y_len} uv {uv_len}");
        }
    }

    /// 8192 x 4320 is the largest picture the decoders hand over; the layer sets no limit of
    /// its own.
    #[test]
    fn an_8192_by_4320_picture_equals_the_scalar_bytes() {
        let crop = Crop {
            y_stride: 8192 + 64,
            uv_stride: 8192 + 64,
            x: 0,
            y: 0,
            w: 8192,
            h: 4320,
        };
        let (y_len, uv_len) = crop.plane_lengths();
        let (y, uv) = (noise(y_len, 0xbeef), noise(uv_len, 0xcafe));
        let (mut vector, mut scalar) = (vec![0; 8192 * 4320 * 4], vec![0; 8192 * 4320 * 4]);
        crop.vector(&y, &uv, COLORS[0], &mut vector);
        crop.scalar(&y, &uv, COLORS[0], &mut scalar);
        assert!(vector == scalar);
    }

    /// Memory between two pages that no access is allowed to: reading or writing one byte before
    /// the first or after the last byte ends the test process with a segmentation fault.
    #[cfg(target_os = "linux")]
    struct Guarded {
        base: *mut u8,
        page: usize,
        inner: usize,
    }

    #[cfg(target_os = "linux")]
    impl Guarded {
        fn new(at_least: usize) -> Self {
            // SAFETY: a new anonymous mapping, checked, whose first and last pages then lose all
            // access; nothing else points into it.
            unsafe {
                let page = libc::sysconf(libc::_SC_PAGESIZE) as usize;
                let inner = at_least.next_multiple_of(page);
                let base = libc::mmap(
                    std::ptr::null_mut(),
                    inner + 2 * page,
                    libc::PROT_READ | libc::PROT_WRITE,
                    libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
                    -1,
                    0,
                );
                assert_ne!(base, libc::MAP_FAILED);
                let base = base.cast::<u8>();
                for guard in [base, base.add(page + inner)] {
                    assert_eq!(libc::mprotect(guard.cast(), page, libc::PROT_NONE), 0);
                }
                Self { base, page, inner }
            }
        }

        /// The accessible bytes, all of them between the two guard pages.
        fn bytes(&mut self) -> &mut [u8] {
            // SAFETY: `inner` readable and writable bytes after the first page, zeroed by the
            // kernel, borrowed for as long as `self` is.
            unsafe { std::slice::from_raw_parts_mut(self.base.add(self.page), self.inner) }
        }

        /// `len` bytes that touch the guard page after them, or the one before them.
        fn against_guard(&mut self, len: usize, after: bool) -> &mut [u8] {
            let start = if after { self.inner - len } else { 0 };
            &mut self.bytes()[start..start + len]
        }
    }

    #[cfg(target_os = "linux")]
    impl Drop for Guarded {
        fn drop(&mut self) {
            // SAFETY: the whole mapping made in `new`; no borrow of it outlives `self`.
            unsafe { libc::munmap(self.base.cast(), self.inner + 2 * self.page) };
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn slices_that_touch_inaccessible_pages_on_either_side_convert_without_a_fault() {
        let (mut y_mem, mut uv_mem, mut dst_mem) =
            (Guarded::new(4096), Guarded::new(4096), Guarded::new(4096));
        for crop in small_crops() {
            let (y_len, uv_len) = crop.plane_lengths();
            for after in [false, true] {
                let y = y_mem.against_guard(y_len, after);
                let uv = uv_mem.against_guard(uv_len, after);
                let dst = dst_mem.against_guard(crop.w * crop.h * 4, after);
                y.copy_from_slice(&noise(y_len, 3));
                uv.copy_from_slice(&noise(uv_len, 5));
                let mut expected = vec![0; dst.len()];
                crop.vector(y, uv, COLORS[0], dst);
                crop.scalar(y, uv, COLORS[0], &mut expected);
                assert_eq!(dst, expected, "{crop:?}");
            }
        }
    }
}
