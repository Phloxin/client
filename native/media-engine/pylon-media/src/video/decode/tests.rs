// The toolchain end to end: each test clip goes through FFmpeg's software decoder and every
// frame comes out at the size it was encoded at. Software only: no hardware device is opened.

use std::{ffi::CStr, path::PathBuf};

use ffmpeg_sys_next as ff;

use crate::video::ffi::{Codec, Frame, Packet, Parser, check};

pub(super) fn clip(name: &str) -> Vec<u8> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("testdata/video").join(name);
    std::fs::read(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

/// The frames of an IVF file, and the fourcc of its header.
pub(super) fn ivf_frames(file: &[u8]) -> (&[u8], Vec<Vec<u8>>) {
    assert_eq!(&file[..4], b"DKIF", "not an IVF file");
    let header_len = u16::from_le_bytes([file[6], file[7]]) as usize;
    let fourcc = &file[8..12];
    let mut frames = Vec::new();
    let mut at = header_len;
    while at < file.len() {
        let size = u32::from_le_bytes(file[at..at + 4].try_into().unwrap()) as usize;
        frames.push(file[at + 12..at + 12 + size].to_vec());
        at += 12 + size;
    }
    (fourcc, frames)
}

/// The access units of an Annex B H264 stream, cut by FFmpeg's parser.
pub(super) fn annex_b_packets(codec: &Codec, mut data: &[u8]) -> Vec<Vec<u8>> {
    let mut parser = Parser::new(ff::AVCodecID::AV_CODEC_ID_H264).unwrap();
    let mut packets = Vec::new();
    while !data.is_empty() {
        let (consumed, packet) = parser.parse(codec, data);
        packets.extend(packet);
        data = &data[consumed..];
    }
    packets.extend(parser.parse(codec, &[]).1);
    packets
}

/// The width and height of every picture the decoder returns for `packets`, in order, once it
/// has been flushed. Also checks every picture is 8-bit 4:2:0.
fn decode_all(codec: &Codec, packets: &[Vec<u8>]) -> Vec<(i32, i32)> {
    let packet = Packet::alloc().unwrap();
    let frame = Frame::alloc().unwrap();
    let mut sizes = Vec::new();
    let receive = |sizes: &mut Vec<(i32, i32)>| loop {
        // SAFETY: the context and the frame are valid.
        let code = unsafe { ff::avcodec_receive_frame(codec.0, frame.0) };
        if code == ff::AVERROR(ff::EAGAIN) || code == ff::AVERROR_EOF {
            return;
        }
        check(code, "receive a frame").unwrap();
        // SAFETY: the frame holds a decoded picture until it is unref'd.
        unsafe {
            assert_eq!((*frame.0).format, ff::AVPixelFormat::AV_PIX_FMT_YUV420P as i32);
            sizes.push(((*frame.0).width, (*frame.0).height));
            ff::av_frame_unref(frame.0);
        }
    };
    for data in packets {
        // SAFETY: the packet is allocated with room for `data` and its padding, then copied
        // into, sent and released.
        unsafe {
            check(ff::av_new_packet(packet.0, data.len() as i32), "packet").unwrap();
            std::slice::from_raw_parts_mut((*packet.0).data, data.len()).copy_from_slice(data);
            let code = ff::avcodec_send_packet(codec.0, packet.0);
            ff::av_packet_unref(packet.0);
            check(code, "send a packet").unwrap();
        }
        receive(&mut sizes);
    }
    // SAFETY: a null packet flushes the decoder.
    check(unsafe { ff::avcodec_send_packet(codec.0, std::ptr::null()) }, "flush").unwrap();
    receive(&mut sizes);
    sizes
}

pub(super) fn decoder(name: &CStr) -> Codec {
    Codec::open_decoder(name).unwrap_or_else(|error| panic!("{error}"))
}

#[test]
fn the_h264_decoder_returns_every_frame_of_a_constrained_baseline_clip() {
    let codec = decoder(c"h264");
    let packets = annex_b_packets(&codec, &clip("h264-constrained-baseline-320x180.h264"));
    assert_eq!(decode_all(&codec, &packets), vec![(320, 180); 60]);
}

#[test]
fn the_h264_decoder_returns_every_frame_of_a_high_profile_clip() {
    let codec = decoder(c"h264");
    let packets = annex_b_packets(&codec, &clip("h264-high-320x180.h264"));
    assert_eq!(decode_all(&codec, &packets), vec![(320, 180); 60]);
}

#[test]
fn the_h264_decoder_follows_a_size_change_at_a_key_frame() {
    let codec = decoder(c"h264");
    let packets = annex_b_packets(&codec, &clip("h264-size-change-320x180-to-256x144.h264"));
    let mut want = vec![(320, 180); 30];
    want.extend(vec![(256, 144); 30]);
    assert_eq!(decode_all(&codec, &packets), want);
}

#[test]
fn the_vp9_decoder_returns_every_frame_of_a_profile_0_clip() {
    let file = clip("vp9-profile0-320x180.ivf");
    let (fourcc, packets) = ivf_frames(&file);
    assert_eq!(fourcc, b"VP90");
    assert_eq!(decode_all(&decoder(c"vp9"), &packets), vec![(320, 180); 60]);
}

#[test]
fn dav1d_returns_every_frame_of_an_av1_profile_0_clip() {
    let file = clip("av1-profile0-320x180.ivf");
    let (fourcc, packets) = ivf_frames(&file);
    assert_eq!(fourcc, b"AV01");
    assert_eq!(decode_all(&decoder(c"libdav1d"), &packets), vec![(320, 180); 60]);
}
