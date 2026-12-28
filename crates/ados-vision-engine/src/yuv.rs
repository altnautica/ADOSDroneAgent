//! BT.601 range and colour conversions shared by the capture sources and the
//! engine.
//!
//! The frame bus carries RGB full range, and NV12 and YUV 4:2:0 limited range
//! (untagged YUV, as the encoders and ffmpeg read it). Sources that deliver
//! full-range YUV convert it; the engine turns limited-range YUV into the RGB
//! its models and trackers read.

use ados_protocol::framebus::FrameFormat;

fn clamp8(v: i32) -> u8 {
    v.clamp(0, 255) as u8
}

/// A limited-range sample as full-range RGB.
pub fn rgb_from_limited(y: u8, u: u8, v: u8) -> [u8; 3] {
    let c = 298 * (i32::from(y) - 16);
    let d = i32::from(u) - 128;
    let e = i32::from(v) - 128;
    [
        clamp8((c + 409 * e + 128) >> 8),
        clamp8((c - 100 * d - 208 * e + 128) >> 8),
        clamp8((c + 516 * d + 128) >> 8),
    ]
}

/// Full-range luma as limited range.
pub fn luma_to_limited(y: u8) -> u8 {
    (16 + (u16::from(y) * 219 + 127) / 255) as u8
}

/// A full-range chroma value as limited range.
pub fn chroma_to_limited(c: u8) -> u8 {
    ((u16::from(c) * 224 + 128 * 31 + 127) / 255) as u8
}

/// Bring a full-range 4:2:0 frame, `luma` bytes of Y followed by its chroma,
/// to limited range in place.
pub fn limit_range_420(frame: &mut [u8], luma: usize) {
    let (y, chroma) = frame.split_at_mut(luma);
    for v in y {
        *v = luma_to_limited(*v);
    }
    for v in chroma {
        *v = chroma_to_limited(*v);
    }
}

/// Two pixels that share one chroma sample.
fn paint_pair(rgb: &mut [u8; 6], y: &[u8; 2], u: u8, v: u8) {
    rgb[..3].copy_from_slice(&rgb_from_limited(y[0], u, v));
    rgb[3..].copy_from_slice(&rgb_from_limited(y[1], u, v));
}

/// A limited-range NV12 or YUV 4:2:0 frame as packed RGB. `false`, writing
/// nothing, for any other format, an odd size, or a slice of the wrong length.
pub fn rgb24_from_420(format: FrameFormat, src: &[u8], w: usize, h: usize, out: &mut [u8]) -> bool {
    let planar = match format {
        FrameFormat::Yuv420p => true,
        FrameFormat::Nv12 => false,
        _ => return false,
    };
    let px = w * h;
    if px == 0
        || !w.is_multiple_of(2)
        || !h.is_multiple_of(2)
        || src.len() != px + px / 2
        || out.len() != px * 3
    {
        return false;
    }
    let (luma, chroma) = src.split_at(px);
    let (us, vs) = chroma.split_at(px / 4);
    let half = w / 2;
    for (r, (row, dst)) in luma
        .chunks_exact(w)
        .zip(out.chunks_exact_mut(w * 3))
        .enumerate()
    {
        let c = r / 2;
        let pairs = row.as_chunks::<2>().0.iter();
        let cells = pairs.zip(dst.as_chunks_mut::<6>().0);
        if planar {
            let (u, v) = (&us[c * half..][..half], &vs[c * half..][..half]);
            for ((y, rgb), (u, v)) in cells.zip(u.iter().zip(v)) {
                paint_pair(rgb, y, *u, *v);
            }
        } else {
            let uv = chroma[c * w..][..w].as_chunks::<2>().0;
            for ((y, rgb), [u, v]) in cells.zip(uv) {
                paint_pair(rgb, y, *u, *v);
            }
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_range_ends_convert_exactly() {
        assert_eq!(rgb_from_limited(16, 128, 128), [0, 0, 0]);
        assert_eq!(rgb_from_limited(235, 128, 128), [255, 255, 255]);
        assert_eq!([0, 255].map(luma_to_limited), [16, 235]);
        assert_eq!([0, 128, 255].map(chroma_to_limited), [16, 128, 240]);
        let mut frame = [0, 255, 0, 255, 128, 255];
        limit_range_420(&mut frame, 4);
        assert_eq!(frame, [16, 235, 16, 235, 128, 240]);
    }

    /// Two rows of 8: a red left half and a blue right half, in both layouts.
    #[test]
    fn both_chroma_layouts_land_on_the_right_pixels() {
        let row = [81, 81, 81, 81, 41, 41, 41, 41];
        for (format, chroma) in [
            (FrameFormat::Yuv420p, [90, 90, 240, 240, 240, 240, 110, 110]),
            (FrameFormat::Nv12, [90, 240, 90, 240, 240, 110, 240, 110]),
        ] {
            let src = [row, row, chroma].concat();
            let mut out = vec![0u8; 48];
            assert!(rgb24_from_420(format, &src, 8, 2, &mut out));
            for (i, px) in out.as_chunks::<3>().0.iter().enumerate() {
                let (on, off) = if i % 8 < 4 { (0, 2) } else { (2, 0) };
                assert!(px[on] > 245 && px[off] < 10, "{format:?} {i}: {px:?}");
            }
        }
    }

    #[test]
    fn a_frame_that_does_not_fit_is_refused() {
        let mut out = vec![0u8; 12];
        let yuv = FrameFormat::Yuv420p;
        assert!(!rgb24_from_420(yuv, &[0; 5], 2, 2, &mut out));
        assert!(!rgb24_from_420(yuv, &[0; 6], 3, 2, &mut out));
        assert!(!rgb24_from_420(yuv, &[0; 6], 2, 2, &mut out[..11]));
        assert!(!rgb24_from_420(FrameFormat::Gray8, &[0; 6], 2, 2, &mut out));
        assert!(rgb24_from_420(yuv, &[0; 6], 2, 2, &mut out));
    }
}
