// A software decoder's picture (three planes, 8-bit 4:2:0) into an NV12 picture (the luma, then
// the two chroma planes interleaved), byte for byte: no range or colour conversion, the picture
// keeps the values the bitstream gave. NV12 surfaces have even sizes; a picture of an odd width or
// height goes into one a pixel larger, its last column or line repeated into the extra one.

use ffmpeg_sys_next as ff;

use super::surface::Nv12Picture;
use crate::Error;

/// The size of the surface a picture of `width` by `height` goes into: each rounded up to even.
pub(crate) fn surface_size(width: u32, height: u32) -> (u32, u32) {
    (width.next_multiple_of(2), height.next_multiple_of(2))
}

/// Copies `frame`, an 8-bit 4:2:0 planar picture, into `out`, whose size is `surface_size` of the
/// frame's.
pub(crate) fn planar_to_nv12(frame: &ff::AVFrame, out: &mut Nv12Picture) -> Result<(), Error> {
    if frame.width <= 0 || frame.height <= 0 {
        return Err(Error::Media(format!("a {}x{} picture has non-positive dimensions", frame.width, frame.height)));
    }
    let (w, h) = (frame.width as usize, frame.height as usize);
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    if out.size() != surface_size(w as u32, h as u32) {
        return Err(Error::Media(format!("a {w}x{h} picture into a {:?} surface", out.size())));
    }
    let strides = [frame.linesize[0], frame.linesize[1], frame.linesize[2]];
    if strides.iter().any(|&s| s <= 0) || frame.data[..3].iter().any(|p| p.is_null()) {
        return Err(Error::Media("a picture without three planes laid out top down".into()));
    }
    let [ys, us, vs] = strides.map(|s| s as usize);
    // SAFETY: a decoded frame's planes hold `height` lines (the chroma `height / 2` rounded up) of
    // their stride each, and every line at least the plane's width.
    let (y, u, v) = unsafe {
        (
            std::slice::from_raw_parts(frame.data[0], ys * (h - 1) + w),
            std::slice::from_raw_parts(frame.data[1], us * (ch - 1) + cw),
            std::slice::from_raw_parts(frame.data[2], vs * (ch - 1) + cw),
        )
    };
    let planes = out.planes()?;
    let (out_h, out_w) = (h.next_multiple_of(2), w.next_multiple_of(2));
    for row in 0..out_h {
        let from = &y[row.min(h - 1) * ys..][..w];
        let to = &mut planes.y[row * planes.y_stride..][..out_w];
        to[..w].copy_from_slice(from);
        if out_w > w {
            to[w] = from[w - 1];
        }
    }
    for row in 0..ch {
        let (u, v) = (&u[row * us..][..cw], &v[row * vs..][..cw]);
        let (to, _) = planes.uv[row * planes.uv_stride..][..2 * cw].as_chunks_mut::<2>();
        for ((pair, &u), &v) in to.iter_mut().zip(u).zip(v) {
            pair[0] = u;
            pair[1] = v;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::video::ffi::Frame;

    /// A planar 4:2:0 frame of `w` by `h` whose luma is `10 * line + column`, chroma blue `100 +
    /// 10 * line + column` and red `200 - 10 * line - column` (all small sizes).
    fn planar(w: i32, h: i32) -> Frame {
        let frame = Frame::alloc().unwrap();
        // SAFETY: a fresh frame gets its own buffer, then its planes are written within their size.
        unsafe {
            (*frame.0).format = ff::AVPixelFormat::AV_PIX_FMT_YUV420P as i32;
            (*frame.0).width = w;
            (*frame.0).height = h;
            check(ff::av_frame_get_buffer(frame.0, 0));
            let f = &*frame.0;
            let (cw, ch) = ((w + 1) / 2, (h + 1) / 2);
            for line in 0..h {
                for col in 0..w {
                    *f.data[0].add((line * f.linesize[0] + col) as usize) = (10 * line + col) as u8;
                }
            }
            for line in 0..ch {
                for col in 0..cw {
                    *f.data[1].add((line * f.linesize[1] + col) as usize) = (100 + 10 * line + col) as u8;
                    *f.data[2].add((line * f.linesize[2] + col) as usize) = (200 - 10 * line - col) as u8;
                }
            }
        }
        frame
    }

    fn check(code: i32) {
        assert!(code >= 0, "{code}");
    }

    #[test]
    fn the_chroma_planes_are_interleaved_and_the_luma_copied() {
        let frame = planar(4, 2);
        let mut out = Nv12Picture::new(4, 2).unwrap();
        // SAFETY: the frame holds a picture.
        planar_to_nv12(unsafe { &*frame.0 }, &mut out).unwrap();
        assert_eq!(out.packed(), vec![0, 1, 2, 3, 10, 11, 12, 13, 100, 200, 101, 199]);
    }

    #[test]
    fn an_odd_size_goes_into_the_next_even_one_with_its_last_column_and_line_repeated() {
        assert_eq!(surface_size(3, 3), (4, 4));
        let frame = planar(3, 3);
        let mut out = Nv12Picture::new(4, 4).unwrap();
        // SAFETY: the frame holds a picture.
        planar_to_nv12(unsafe { &*frame.0 }, &mut out).unwrap();
        let want = vec![
            0, 1, 2, 2,
            10, 11, 12, 12,
            20, 21, 22, 22,
            20, 21, 22, 22,
            100, 200, 101, 199,
            110, 190, 111, 189,
        ];
        assert_eq!(out.packed(), want);
    }

    #[test]
    fn a_surface_of_the_wrong_size_is_refused() {
        let frame = planar(4, 2);
        let mut out = Nv12Picture::new(4, 4).unwrap();
        // SAFETY: the frame holds a picture.
        assert!(planar_to_nv12(unsafe { &*frame.0 }, &mut out).is_err());
    }

    #[test]
    fn non_positive_frame_dimensions_are_refused() {
        let mut out = Nv12Picture::new(4, 4).unwrap();
        for (w, h) in [(-1, 2), (4, -1), (-4, 2), (4, -2), (-2, -2), (0, 2), (2, 0)] {
            // SAFETY: zero-initialized frame is valid for reading dimension fields.
            let mut frame: ff::AVFrame = unsafe { std::mem::zeroed() };
            frame.width = w;
            frame.height = h;
            assert!(planar_to_nv12(&frame, &mut out).is_err(), "{w}x{h} should be refused");
        }
    }
}
