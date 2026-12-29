use pylon_video_output::ColorDescription;

/// Matrix standard resolved from ITU-T H.273 code points.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ColorMatrix {
    Bt709,
    Bt601,
    Bt2020,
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

/// Maps H.273 `ColorDescription` plus coded dimensions to concrete BT.709 / BT.601 / BT.2020
/// limited / full parameters. Unspecified matrix (2) defaults to BT.709 for HD
/// (`coded_width >= 1280 || coded_height >= 720`) so wide cropped window shares get BT.709, and
/// BT.601 for SD.
pub fn resolve_color(desc: ColorDescription, coded_width: u32, coded_height: u32) -> ResolvedColor {
    let matrix = match desc.matrix {
        1 => ColorMatrix::Bt709,
        5 | 6 => ColorMatrix::Bt601,
        9 | 10 => ColorMatrix::Bt2020,
        _ => {
            if coded_width >= 1280 || coded_height >= 720 {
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
        ColorMatrix::Bt2020 => (0.2627_f32, 0.0593_f32),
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
    nv12_to_xrgb8888_strided(
        y_plane,
        y_stride,
        uv_plane,
        uv_stride,
        crop_x,
        crop_y,
        crop_w,
        crop_h,
        color,
        dst,
        crop_w * 4,
    );
}

/// Same as `nv12_to_xrgb8888`, writing into a destination buffer whose row stride in bytes may be
/// wider than `crop_w * 4` (for high-water `wl_shm` backing reuse).
#[allow(clippy::too_many_arguments)]
pub(crate) fn nv12_to_xrgb8888_strided(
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
    dst_stride: usize,
) {
    #[cfg(target_arch = "x86_64")]
    if std::arch::is_x86_feature_detected!("avx2") {
        // SAFETY: the function's one requirement is a processor with AVX2, which was just
        // detected. It indexes the slices it is given with bounds checks.
        unsafe {
            avx2::nv12_to_xrgb8888_strided(
                y_plane, y_stride, uv_plane, uv_stride, crop_x, crop_y, crop_w, crop_h, color, dst,
                dst_stride,
            )
        };
        return;
    }
    nv12_to_xrgb8888_scalar_strided(
        y_plane, y_stride, uv_plane, uv_stride, crop_x, crop_y, crop_w, crop_h, color, dst,
        dst_stride,
    );
}

/// The conversion one pixel at a time: what `nv12_to_xrgb8888` runs without AVX2, and the
/// reference that the vector code must equal.
#[allow(dead_code, clippy::too_many_arguments)]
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
    nv12_to_xrgb8888_scalar_strided(
        y_plane,
        y_stride,
        uv_plane,
        uv_stride,
        crop_x,
        crop_y,
        crop_w,
        crop_h,
        color,
        dst,
        crop_w * 4,
    );
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn nv12_to_xrgb8888_scalar_strided(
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
    dst_stride: usize,
) {
    let FixedPoint {
        y_off,
        y_k,
        rv_k,
        gu_k,
        gv_k,
        bu_k,
    } = FixedPoint::new(color);

    let row_bytes = crop_w * 4;
    debug_assert!(dst_stride >= row_bytes);
    debug_assert!(crop_h == 0 || dst.len() >= (crop_h - 1) * dst_stride + row_bytes);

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
        let out_line = &mut dst[row * dst_stride..row * dst_stride + row_bytes];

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

    struct Coefficients {
        y_off: __m256i,
        y_k: __m256i,
        rv_k: __m256i,
        gu_k: __m256i,
        gv_k: __m256i,
        bu_k: __m256i,
        round: __m256i,
        c_mid: __m256i,
        byte_mask: __m256i,
    }

    impl Coefficients {
        #[target_feature(enable = "avx2")]
        fn new(color: ResolvedColor) -> Self {
            let k = FixedPoint::new(color);
            Self {
                y_off: _mm256_set1_epi32(k.y_off),
                y_k: _mm256_set1_epi32(k.y_k),
                rv_k: _mm256_set1_epi32(k.rv_k),
                gu_k: _mm256_set1_epi32(k.gu_k),
                gv_k: _mm256_set1_epi32(k.gv_k),
                bu_k: _mm256_set1_epi32(k.bu_k),
                round: _mm256_set1_epi32(1 << (SHIFT - 1)),
                c_mid: _mm256_set1_epi16(128),
                byte_mask: _mm256_set1_epi16(0xFF),
            }
        }
    }

    /// Precomputed 32-bit chroma contributions for 16 chroma samples (32 pixels wide), shared
    /// across both vertical luma rows of a 4:2:0 pair.
    struct ChromaPair {
        r0: __m256i,
        r1: __m256i,
        r2: __m256i,
        r3: __m256i,
        g0: __m256i,
        g1: __m256i,
        g2: __m256i,
        g3: __m256i,
        b0: __m256i,
        b1: __m256i,
        b2: __m256i,
        b3: __m256i,
    }

    impl ChromaPair {
        #[target_feature(enable = "avx2")]
        #[inline]
        fn from_uv(uv: &[u8; PIXELS], k: &Coefficients) -> Self {
            // SAFETY: `uv` is 32 readable bytes and unaligned load accepts any alignment.
            let uv_vec = unsafe { _mm256_loadu_si256(uv.as_ptr().cast()) };
            let u16_v = _mm256_sub_epi16(_mm256_and_si256(uv_vec, k.byte_mask), k.c_mid);
            let v16_v = _mm256_sub_epi16(_mm256_srli_epi16::<8>(uv_vec), k.c_mid);
            let u_sign = _mm256_srai_epi16::<15>(u16_v);
            let v_sign = _mm256_srai_epi16::<15>(v16_v);

            let u_lo = _mm256_unpacklo_epi16(u16_v, u_sign);
            let u_hi = _mm256_unpackhi_epi16(u16_v, u_sign);
            let v_lo = _mm256_unpacklo_epi16(v16_v, v_sign);
            let v_hi = _mm256_unpackhi_epi16(v16_v, v_sign);

            let r_lo = _mm256_add_epi32(_mm256_mullo_epi32(v_lo, k.rv_k), k.round);
            let r_hi = _mm256_add_epi32(_mm256_mullo_epi32(v_hi, k.rv_k), k.round);
            let g_lo = _mm256_add_epi32(
                _mm256_add_epi32(
                    _mm256_mullo_epi32(u_lo, k.gu_k),
                    _mm256_mullo_epi32(v_lo, k.gv_k),
                ),
                k.round,
            );
            let g_hi = _mm256_add_epi32(
                _mm256_add_epi32(
                    _mm256_mullo_epi32(u_hi, k.gu_k),
                    _mm256_mullo_epi32(v_hi, k.gv_k),
                ),
                k.round,
            );
            let b_lo = _mm256_add_epi32(_mm256_mullo_epi32(u_lo, k.bu_k), k.round);
            let b_hi = _mm256_add_epi32(_mm256_mullo_epi32(u_hi, k.bu_k), k.round);

            Self {
                r0: _mm256_unpacklo_epi32(r_lo, r_lo),
                r1: _mm256_unpackhi_epi32(r_lo, r_lo),
                r2: _mm256_unpacklo_epi32(r_hi, r_hi),
                r3: _mm256_unpackhi_epi32(r_hi, r_hi),
                g0: _mm256_unpacklo_epi32(g_lo, g_lo),
                g1: _mm256_unpackhi_epi32(g_lo, g_lo),
                g2: _mm256_unpacklo_epi32(g_hi, g_hi),
                g3: _mm256_unpackhi_epi32(g_hi, g_hi),
                b0: _mm256_unpacklo_epi32(b_lo, b_lo),
                b1: _mm256_unpackhi_epi32(b_lo, b_lo),
                b2: _mm256_unpacklo_epi32(b_hi, b_hi),
                b3: _mm256_unpackhi_epi32(b_hi, b_hi),
            }
        }
    }

    /// Same contract and same output bytes as `nv12_to_xrgb8888_scalar`.
    #[cfg(test)]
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
        nv12_to_xrgb8888_strided(
            y_plane,
            y_stride,
            uv_plane,
            uv_stride,
            crop_x,
            crop_y,
            crop_w,
            crop_h,
            color,
            dst,
            crop_w * 4,
        );
    }

    /// Strided 2-row shared-chroma AVX2 converter using non-temporal streaming stores on
    /// 32-byte-aligned destination rows.
    #[allow(clippy::too_many_arguments)]
    #[target_feature(enable = "avx2")]
    pub(super) fn nv12_to_xrgb8888_strided(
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
        dst_stride: usize,
    ) {
        let k = Coefficients::new(color);
        let row_bytes = crop_w * 4;
        debug_assert!(dst_stride >= row_bytes);
        debug_assert!(crop_h == 0 || dst.len() >= (crop_h - 1) * dst_stride + row_bytes);
        // An odd left edge starts on the second pixel of a chroma pair: that pixel is converted
        // alone, so that the blocks after it start on a pair.
        let lead = (crop_x & 1).min(crop_w);
        let blocks = (crop_w - lead) / PIXELS * PIXELS;
        let mut streamed = false;

        let mut row = 0;
        while row < crop_h {
            let sy = crop_y + row;
            let y0_start = sy * y_stride + crop_x;
            let uv_row_off = (sy / 2) * uv_stride;
            let uv_end = uv_row_off + ((crop_x + crop_w + 1) & !1);
            if y0_start + crop_w > y_plane.len() || uv_end > uv_plane.len() {
                break;
            }
            let uv_line = &uv_plane[uv_row_off + (crop_x & !1)..uv_end];
            let y0_line = &y_plane[y0_start..y0_start + crop_w];

            // Pair two consecutive luma rows whenever they share the same 4:2:0 chroma row.
            let can_pair = (sy & 1) == 0
                && row + 1 < crop_h
                && (y0_start + y_stride + crop_w) <= y_plane.len();
            if can_pair {
                let y1_start = y0_start + y_stride;
                let y1_line = &y_plane[y1_start..y1_start + crop_w];
                let (out0_all, rest) = dst[row * dst_stride..].split_at_mut(dst_stride);
                let out0_line = &mut out0_all[..row_bytes];
                let out1_line = &mut rest[..row_bytes];

                let (y0_lead, y0_line) = y0_line.split_at(lead);
                let (y1_lead, y1_line) = y1_line.split_at(lead);
                let (uv_lead, uv_line) = uv_line.split_at(lead * 2);
                let (out0_lead, out0_line) = out0_line.split_at_mut(lead * 4);
                let (out1_lead, out1_line) = out1_line.split_at_mut(lead * 4);
                convert_short_pair(y0_lead, y1_lead, uv_lead, out0_lead, out1_lead, &k);

                let (y0_blocks, y0_tail) = y0_line.split_at(blocks);
                let (y1_blocks, y1_tail) = y1_line.split_at(blocks);
                let (uv_blocks, uv_tail) = uv_line.split_at(blocks);
                let (out0_blocks, out0_tail) = out0_line.split_at_mut(blocks * 4);
                let (out1_blocks, out1_tail) = out1_line.split_at_mut(blocks * 4);

                let stream0 = (out0_blocks.as_ptr() as usize & 31) == 0;
                let stream1 = (out1_blocks.as_ptr() as usize & 31) == 0;
                streamed |= (stream0 || stream1) && blocks > 0;

                for ((((y0, y1), uv), out0), out1) in y0_blocks
                    .as_chunks()
                    .0
                    .iter()
                    .zip(y1_blocks.as_chunks().0)
                    .zip(uv_blocks.as_chunks().0)
                    .zip(out0_blocks.as_chunks_mut().0)
                    .zip(out1_blocks.as_chunks_mut().0)
                {
                    let chroma = ChromaPair::from_uv(uv, &k);
                    convert_luma_block(y0, &chroma, out0, &k, stream0);
                    convert_luma_block(y1, &chroma, out1, &k, stream1);
                }
                convert_short_pair(y0_tail, y1_tail, uv_tail, out0_tail, out1_tail, &k);
                row += 2;
            } else {
                let out_line = &mut dst[row * dst_stride..row * dst_stride + row_bytes];
                let (y_lead, y_line) = y0_line.split_at(lead);
                let (uv_lead, uv_line) = uv_line.split_at(lead * 2);
                let (out_lead, out_line) = out_line.split_at_mut(lead * 4);
                convert_short(y_lead, uv_lead, out_lead, &k);

                let (y_blocks, y_tail) = y_line.split_at(blocks);
                let (uv_blocks, uv_tail) = uv_line.split_at(blocks);
                let (out_blocks, out_tail) = out_line.split_at_mut(blocks * 4);
                let stream = (out_blocks.as_ptr() as usize & 31) == 0;
                streamed |= stream && blocks > 0;
                for ((y, uv), out) in y_blocks
                    .as_chunks()
                    .0
                    .iter()
                    .zip(uv_blocks.as_chunks().0)
                    .zip(out_blocks.as_chunks_mut().0)
                {
                    let chroma = ChromaPair::from_uv(uv, &k);
                    convert_luma_block(y, &chroma, out, &k, stream);
                }
                convert_short(y_tail, uv_tail, out_tail, &k);
                row += 1;
            }
        }
        if streamed {
            // Non-temporal stores bypass cache coherence ordering until fenced.
            _mm_sfence();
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
        let chroma = ChromaPair::from_uv(&uv_block, k);
        convert_luma_block(&y_block, &chroma, &mut out_block, k, false);
        out.copy_from_slice(&out_block[..out.len()]);
    }

    #[target_feature(enable = "avx2")]
    fn convert_short_pair(
        y0: &[u8],
        y1: &[u8],
        uv: &[u8],
        out0: &mut [u8],
        out1: &mut [u8],
        k: &Coefficients,
    ) {
        if y0.is_empty() {
            return;
        }
        let mut y0_block = [0; PIXELS];
        let mut y1_block = [0; PIXELS];
        let mut uv_block = [0; PIXELS];
        let mut out0_block = [0; PIXELS * 4];
        let mut out1_block = [0; PIXELS * 4];
        y0_block[..y0.len()].copy_from_slice(y0);
        y1_block[..y1.len()].copy_from_slice(y1);
        uv_block[..uv.len()].copy_from_slice(uv);
        let chroma = ChromaPair::from_uv(&uv_block, k);
        convert_luma_block(&y0_block, &chroma, &mut out0_block, k, false);
        convert_luma_block(&y1_block, &chroma, &mut out1_block, k, false);
        out0.copy_from_slice(&out0_block[..out0.len()]);
        out1.copy_from_slice(&out1_block[..out1.len()]);
    }

    /// Converts `PIXELS` luma pixels against precomputed shared chroma sums.
    #[target_feature(enable = "avx2")]
    #[inline]
    fn convert_luma_block(
        y: &[u8; PIXELS],
        c: &ChromaPair,
        out: &mut [u8; PIXELS * 4],
        k: &Coefficients,
        stream: bool,
    ) {
        // SAFETY: `y` is 32 readable bytes and unaligned load accepts any alignment.
        let y_vec = unsafe { _mm256_loadu_si256(y.as_ptr().cast()) };
        let zero = _mm256_setzero_si256();
        let y_lo = _mm256_unpacklo_epi8(y_vec, zero);
        let y_hi = _mm256_unpackhi_epi8(y_vec, zero);

        let y0 = _mm256_mullo_epi32(
            _mm256_sub_epi32(_mm256_unpacklo_epi16(y_lo, zero), k.y_off),
            k.y_k,
        );
        let y1 = _mm256_mullo_epi32(
            _mm256_sub_epi32(_mm256_unpackhi_epi16(y_lo, zero), k.y_off),
            k.y_k,
        );
        let y2 = _mm256_mullo_epi32(
            _mm256_sub_epi32(_mm256_unpacklo_epi16(y_hi, zero), k.y_off),
            k.y_k,
        );
        let y3 = _mm256_mullo_epi32(
            _mm256_sub_epi32(_mm256_unpackhi_epi16(y_hi, zero), k.y_off),
            k.y_k,
        );

        let r_lo = _mm256_packs_epi32(
            _mm256_srai_epi32::<SHIFT>(_mm256_add_epi32(y0, c.r0)),
            _mm256_srai_epi32::<SHIFT>(_mm256_add_epi32(y1, c.r1)),
        );
        let r_hi = _mm256_packs_epi32(
            _mm256_srai_epi32::<SHIFT>(_mm256_add_epi32(y2, c.r2)),
            _mm256_srai_epi32::<SHIFT>(_mm256_add_epi32(y3, c.r3)),
        );
        let g_lo = _mm256_packs_epi32(
            _mm256_srai_epi32::<SHIFT>(_mm256_add_epi32(y0, c.g0)),
            _mm256_srai_epi32::<SHIFT>(_mm256_add_epi32(y1, c.g1)),
        );
        let g_hi = _mm256_packs_epi32(
            _mm256_srai_epi32::<SHIFT>(_mm256_add_epi32(y2, c.g2)),
            _mm256_srai_epi32::<SHIFT>(_mm256_add_epi32(y3, c.g3)),
        );
        let b_lo = _mm256_packs_epi32(
            _mm256_srai_epi32::<SHIFT>(_mm256_add_epi32(y0, c.b0)),
            _mm256_srai_epi32::<SHIFT>(_mm256_add_epi32(y1, c.b1)),
        );
        let b_hi = _mm256_packs_epi32(
            _mm256_srai_epi32::<SHIFT>(_mm256_add_epi32(y2, c.b2)),
            _mm256_srai_epi32::<SHIFT>(_mm256_add_epi32(y3, c.b3)),
        );

        // Packing to unsigned bytes clamps to 0..=255.
        let r = _mm256_packus_epi16(r_lo, r_hi);
        let g = _mm256_packus_epi16(g_lo, g_hi);
        let b = _mm256_packus_epi16(b_lo, b_hi);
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
        if stream {
            for (to, pixels) in out.as_chunks_mut::<32>().0.iter_mut().zip(ordered) {
                // SAFETY: caller verified `out` is 32-byte aligned and each chunk is 32 bytes.
                unsafe { _mm256_stream_si256(to.as_mut_ptr().cast(), pixels) };
            }
        } else {
            for (to, pixels) in out.as_chunks_mut::<32>().0.iter_mut().zip(ordered) {
                // SAFETY: `to` is 32 writable bytes and unaligned store accepts any alignment.
                unsafe { _mm256_storeu_si256(to.as_mut_ptr().cast(), pixels) };
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_color_handles_bt709_bt601_bt2020_and_unspecified_hd_heuristic() {
        let bt709 = ColorDescription {
            primaries: 1,
            transfer: 1,
            matrix: 1,
            full_range: false,
        };
        assert_eq!(
            resolve_color(bt709, 640, 360),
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
            resolve_color(bt601_full, 1920, 1080),
            ResolvedColor {
                matrix: ColorMatrix::Bt601,
                range: ColorRange::Full
            }
        );

        for matrix in [9, 10] {
            let bt2020 = ColorDescription {
                primaries: 9,
                transfer: 16,
                matrix,
                full_range: false,
            };
            assert_eq!(
                resolve_color(bt2020, 3840, 2160),
                ResolvedColor {
                    matrix: ColorMatrix::Bt2020,
                    range: ColorRange::Limited
                }
            );
        }

        let unspec = ColorDescription {
            primaries: 2,
            transfer: 2,
            matrix: 2,
            full_range: false,
        };
        assert_eq!(resolve_color(unspec, 1280, 720).matrix, ColorMatrix::Bt709);
        assert_eq!(resolve_color(unspec, 1920, 600).matrix, ColorMatrix::Bt709);
        assert_eq!(resolve_color(unspec, 854, 480).matrix, ColorMatrix::Bt601);
        assert_eq!(resolve_color(unspec, 1279, 719).matrix, ColorMatrix::Bt601);
    }

    #[test]
    fn bt2020_limited_bars_match_reference_coefficients() {
        let color = ResolvedColor {
            matrix: ColorMatrix::Bt2020,
            range: ColorRange::Limited,
        };
        let rows = yuv_to_rgb_rows(color);
        // Limited-range BT.2020 black and white.
        let cases = [
            ((16u8, 128u8, 128u8), (0i32, 0i32, 0i32)),
            ((235, 128, 128), (255, 255, 255)),
        ];
        for ((yv, uv, vv), (er, eg, eb)) in cases {
            let yf = yv as f32 / 255.0;
            let uf = uv as f32 / 255.0;
            let vf = vv as f32 / 255.0;
            let eval = |row: [f32; 4]| {
                ((row[0] * yf + row[1] * uf + row[2] * vf + row[3]).clamp(0.0, 1.0) * 255.0).round()
                    as i32
            };
            assert!((eval(rows[0]) - er).abs() <= 1);
            assert!((eval(rows[1]) - eg).abs() <= 1);
            assert!((eval(rows[2]) - eb).abs() <= 1);
        }
        // Check pure saturated primaries stay within sane range and match integer conversion.
        let y_plane = [128u8; 4];
        let uv_plane = [64u8, 220u8];
        let mut out = [0u8; 16];
        nv12_to_xrgb8888(&y_plane, 2, &uv_plane, 2, 0, 0, 2, 2, color, &mut out);
        let mut scalar = [0u8; 16];
        nv12_to_xrgb8888_scalar(&y_plane, 2, &uv_plane, 2, 0, 0, 2, 2, color, &mut scalar);
        assert_eq!(out, scalar);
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

    const COLORS: [ResolvedColor; 6] = [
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
        ResolvedColor {
            matrix: ColorMatrix::Bt2020,
            range: ColorRange::Limited,
        },
        ResolvedColor {
            matrix: ColorMatrix::Bt2020,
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
