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

/// Converts CPU NV12 planes into packed little-endian `XRGB8888` (`[B, G, R, 0xFF]` per pixel)
/// for `wl_shm` presentation. Crops to `[crop_x..crop_x+crop_w, crop_y..crop_y+crop_h]`.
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
    let rows = yuv_to_rgb_rows(color);
    // Fixed-point 16-bit fractional coefficients operating directly on byte values (0..255).
    const SHIFT: i32 = 16;
    const SCALE: f32 = (1 << SHIFT) as f32;
    let y_k = (rows[0][0] * SCALE).round() as i32;
    let rv_k = (rows[0][2] * SCALE).round() as i32;
    let gu_k = (rows[1][1] * SCALE).round() as i32;
    let gv_k = (rows[1][2] * SCALE).round() as i32;
    let bu_k = (rows[2][1] * SCALE).round() as i32;
    let y_off = match color.range {
        ColorRange::Limited => 16,
        ColorRange::Full => 0,
    };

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
