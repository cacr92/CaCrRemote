//! `libs/controller`: bounded screenshot conversion and preview signatures.
//!
//! NV12 is converted through an aligned crop, scaled with a box filter and
//! compressed to PNG, shrinking the edge until the result fits `max_bytes`.
//!
//! shortcut: the C++ build converts and scales with libyuv; this port uses the
//! same BT.601 limited-range matrix with a box filter, so output dimensions and
//! bounds match while compressed bytes may differ.

use crate::latest_frame::DecodedFrame;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ImageRegion {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

pub struct FrameImage {
    pub width: i32,
    pub height: i32,
    pub region: ImageRegion,
    pub png: Vec<u8>,
}

const MAX_IMAGE_EDGE: i32 = 2048;
const MIN_IMAGE_EDGE: i32 = 64;
const MIN_BYTES: usize = 4096;
const MAX_BYTES: usize = 2 * 1024 * 1024;
const MAX_PIXELS: u64 = 16_777_216;
const MAX_DIMENSION: u32 = 8192;

pub fn encode_frame_image(
    frame: &DecodedFrame,
    mut region: ImageRegion,
    max_edge: i32,
    max_bytes: usize,
) -> Result<FrameImage, &'static str> {
    if frame.width == 0
        || frame.height == 0
        || frame.width > MAX_DIMENSION
        || frame.height > MAX_DIMENSION
        || frame.width & 1 != 0
        || frame.height & 1 != 0
        || u64::from(frame.width) * u64::from(frame.height) > MAX_PIXELS
        || frame.nv12.len() != frame.width as usize * frame.height as usize * 3 / 2
        || !(MIN_IMAGE_EDGE..=MAX_IMAGE_EDGE).contains(&max_edge)
        || !(MIN_BYTES..=MAX_BYTES).contains(&max_bytes)
    {
        return Err("INVALID_IMAGE_REQUEST");
    }
    if region.width == 0 && region.height == 0 {
        region = ImageRegion {
            x: 0,
            y: 0,
            width: frame.width as i32,
            height: frame.height as i32,
        };
    }
    if !valid_region(frame, region) {
        return Err("INVALID_REGION");
    }

    // NV12 chroma is shared by 2x2 blocks: crop from the aligned corner and
    // then offset the RGB crop by at most one pixel.
    let left = region.x & !1;
    let top = region.y & !1;
    let width = region.width + region.x - left;
    let height = region.height + region.y - top;
    let argb = nv12_to_rgb(frame, left, top, width, height);
    if argb.is_empty() {
        return Err("IMAGE_CONVERSION_FAILED");
    }

    let mut edge = max_edge;
    loop {
        let scale = (f64::from(edge) / f64::from(region.width.max(region.height))).min(1.0);
        let out_width = ((f64::from(region.width) * scale) as i32).max(1);
        let out_height = ((f64::from(region.height) * scale) as i32).max(1);
        let rgb = scale_rgb(
            &argb,
            width as usize,
            (region.x - left) as usize,
            (region.y - top) as usize,
            region.width as usize,
            region.height as usize,
            out_width as usize,
            out_height as usize,
        );
        match encode_png(&rgb, out_width as u32, out_height as u32) {
            Ok(png) if png.len() <= max_bytes => {
                return Ok(FrameImage {
                    width: out_width,
                    height: out_height,
                    region,
                    png,
                });
            }
            Ok(_) => {}
            Err(message) => return Err(message),
        }
        if edge == 32 {
            return Err("IMAGE_TOO_LARGE");
        }
        edge = (32).max(edge * 3 / 4);
    }
}

fn valid_region(frame: &DecodedFrame, region: ImageRegion) -> bool {
    region.x >= 0
        && region.y >= 0
        && region.width >= 1
        && region.height >= 1
        && region.width <= frame.width as i32
        && region.height <= frame.height as i32
        && i64::from(region.x) + i64::from(region.width) <= i64::from(frame.width)
        && i64::from(region.y) + i64::from(region.height) <= i64::from(frame.height)
}

/// Crops an aligned NV12 window into packed RGB. Y is limited range BT.601.
fn nv12_to_rgb(frame: &DecodedFrame, left: i32, top: i32, width: i32, height: i32) -> Vec<u8> {
    let frame_width = frame.width as usize;
    let luma_origin = top as usize * frame_width + left as usize;
    let chroma_origin =
        frame_width * frame.height as usize + (top as usize / 2) * frame_width + left as usize;
    let mut rgb = vec![0u8; width as usize * height as usize * 3];
    for row in 0..height as usize {
        for column in 0..width as usize {
            let y = f32::from(frame.nv12[luma_origin + row * frame_width + column]);
            let uv = chroma_origin + (row / 2) * frame_width + (column & !1);
            let u = f32::from(frame.nv12[uv]) - 128.0;
            let v = f32::from(frame.nv12[uv + 1]) - 128.0;
            let luma = (y - 16.0).max(0.0) * 1.164;
            let pixel = [
                luma + 1.596 * v,
                luma - 0.392 * u - 0.813 * v,
                luma + 2.017 * u,
            ];
            let destination = (row * width as usize + column) * 3;
            for (offset, value) in pixel.iter().enumerate() {
                rgb[destination + offset] = value.round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    rgb
}

/// Box filter over the source rectangle of every output pixel.
#[allow(clippy::too_many_arguments)]
fn scale_rgb(
    rgb: &[u8],
    stride: usize,
    offset_x: usize,
    offset_y: usize,
    width: usize,
    height: usize,
    out_width: usize,
    out_height: usize,
) -> Vec<u8> {
    let mut scaled = vec![0u8; out_width * out_height * 3];
    for y in 0..out_height {
        let start_y = offset_y + y * height / out_height;
        let end_y = offset_y + ((y + 1) * height / out_height).max(y * height / out_height + 1);
        for x in 0..out_width {
            let start_x = offset_x + x * width / out_width;
            let end_x = offset_x + ((x + 1) * width / out_width).max(x * width / out_width + 1);
            let mut sum = [0u32; 3];
            let mut count = 0u32;
            for row in start_y..end_y.min(offset_y + height) {
                for column in start_x..end_x.min(offset_x + width) {
                    let source = (row * stride + column) * 3;
                    for channel in 0..3 {
                        sum[channel] += u32::from(rgb[source + channel]);
                    }
                    count += 1;
                }
            }
            let destination = (y * out_width + x) * 3;
            for channel in 0..3 {
                scaled[destination + channel] = (sum[channel] / count.max(1)) as u8;
            }
        }
    }
    scaled
}

fn encode_png(rgb: &[u8], width: u32, height: u32) -> Result<Vec<u8>, &'static str> {
    let mut bytes = Vec::new();
    let mut encoder = png::Encoder::new(&mut bytes, width, height);
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder
        .write_header()
        .map_err(|_| "IMAGE_ENCODING_FAILED")?;
    writer
        .write_image_data(rgb)
        .map_err(|_| "IMAGE_ENCODING_FAILED")?;
    writer.finish().map_err(|_| "IMAGE_ENCODING_FAILED")?;
    Ok(bytes)
}

pub fn image_base64(data: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let n = (u32::from(chunk[0]) << 16)
            | (chunk.get(1).map_or(0, |byte| u32::from(*byte)) << 8)
            | chunk.get(2).map_or(0, |byte| u32::from(*byte));
        out.push(char::from(ALPHABET[(n >> 18) as usize & 63]));
        out.push(char::from(ALPHABET[(n >> 12) as usize & 63]));
        out.push(if chunk.len() > 1 {
            char::from(ALPHABET[(n >> 6) as usize & 63])
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            char::from(ALPHABET[n as usize & 63])
        } else {
            '='
        });
    }
    out
}

/// Converts packed NV12 into RGBA for direct canvas display.
pub fn nv12_to_rgba(nv12: &[u8], width: u32, height: u32) -> Option<Vec<u8>> {
    let (width, height) = (width as usize, height as usize);
    let luma_size = width.checked_mul(height)?;
    if width == 0 || height == 0 || nv12.len() < luma_size * 3 / 2 {
        return None;
    }
    let mut rgba = vec![0u8; luma_size * 4];
    for row in 0..height {
        for column in 0..width {
            let y = f32::from(nv12[row * width + column]);
            let uv = luma_size + (row / 2) * width + (column & !1);
            let u = f32::from(nv12[uv]) - 128.0;
            let v = f32::from(nv12[uv + 1]) - 128.0;
            let luma = (y - 16.0).max(0.0) * 1.164;
            let destination = (row * width + column) * 4;
            rgba[destination] = (luma + 1.596 * v).round().clamp(0.0, 255.0) as u8;
            rgba[destination + 1] = (luma - 0.392 * u - 0.813 * v).round().clamp(0.0, 255.0) as u8;
            rgba[destination + 2] = (luma + 2.017 * u).round().clamp(0.0, 255.0) as u8;
            rgba[destination + 3] = 255;
        }
    }
    Some(rgba)
}

/// FNV-1a over the luma rectangle and its aligned chroma rows.
pub fn frame_signature(frame: &DecodedFrame, region: ImageRegion) -> Result<u64, &'static str> {
    if frame.width == 0
        || frame.height == 0
        || frame.width & 1 != 0
        || frame.height & 1 != 0
        || !valid_region(frame, region)
    {
        return Err("INVALID_REGION");
    }
    let luma_size = frame.width as usize * frame.height as usize;
    if frame.nv12.len() < luma_size * 3 / 2 {
        return Err("INVALID_REGION");
    }
    let mut hash = 14695981039346656037u64;
    let mut add = |byte: u8| hash = (hash ^ u64::from(byte)).wrapping_mul(1099511628211);
    let frame_width = frame.width as usize;
    for y in region.y..region.y + region.height {
        let offset = y as usize * frame_width + region.x as usize;
        for byte in &frame.nv12[offset..offset + region.width as usize] {
            add(*byte);
        }
    }
    let chroma_x = (region.x & !1) as usize;
    let chroma_end = ((region.x + region.width + 1) & !1) as usize;
    for y in region.y / 2..(region.y + region.height + 1) / 2 {
        let offset = luma_size + y as usize * frame_width + chroma_x;
        for byte in &frame.nv12[offset..offset + chroma_end - chroma_x] {
            add(*byte);
        }
    }
    Ok(hash)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    fn frame(width: u32, height: u32, nv12: Vec<u8>) -> DecodedFrame {
        DecodedFrame {
            width,
            height,
            generation: 0,
            frame_id: 1,
            queued: Instant::now(),
            nv12,
        }
    }

    fn gray_frame(width: u32, height: u32, luma: u8) -> DecodedFrame {
        let size = (width * height) as usize;
        let mut nv12 = vec![luma; size + size / 2];
        for byte in &mut nv12[size..] {
            *byte = 128;
        }
        frame(width, height, nv12)
    }

    #[test]
    fn a_frame_converts_to_a_bounded_png() {
        let frame = gray_frame(4, 4, 128);
        let image = encode_frame_image(&frame, ImageRegion::default(), 64, 4096).expect("image");
        assert_eq!((image.width, image.height), (4, 4));
        assert_eq!(image.region.width, 4);
        assert!(image.png.len() <= 4096);

        let mut decoder = png::Decoder::new(image.png.as_slice());
        decoder.set_transformations(png::Transformations::EXPAND);
        let mut reader = decoder.read_info().unwrap();
        let mut pixels = vec![0u8; reader.output_buffer_size()];
        let info = reader.next_frame(&mut pixels).unwrap();
        assert_eq!((info.width, info.height), (4, 4));
        // Limited-range Y=128 maps to neutral gray.
        let first = &pixels[..3];
        assert_eq!(first[0], first[1]);
        assert_eq!(first[1], first[2]);
        assert!((125..=135).contains(&first[0]));
    }

    #[test]
    fn odd_regions_use_the_aligned_crop() {
        let frame = gray_frame(4, 4, 200);
        let image = encode_frame_image(
            &frame,
            ImageRegion {
                x: 1,
                y: 1,
                width: 2,
                height: 2,
            },
            64,
            4096,
        )
        .expect("image");
        assert_eq!((image.width, image.height), (2, 2));
        assert_eq!(image.region.x, 1);
    }

    #[test]
    fn invalid_requests_and_regions_are_rejected() {
        let source = gray_frame(4, 4, 128);
        let full = ImageRegion::default();
        assert_eq!(
            encode_frame_image(&source, full, 32, 4096).err(),
            Some("INVALID_IMAGE_REQUEST")
        );
        assert_eq!(
            encode_frame_image(&source, full, 64, 100).err(),
            Some("INVALID_IMAGE_REQUEST")
        );
        let out_of_bounds = ImageRegion {
            x: 3,
            y: 0,
            width: 2,
            height: 2,
        };
        assert_eq!(
            encode_frame_image(&source, out_of_bounds, 64, 4096).err(),
            Some("INVALID_REGION")
        );
        // A full-frame signature still rejects odd frames.
        let odd = frame(3, 2, vec![0; 9]);
        assert_eq!(
            frame_signature(&odd, full_region(3, 2)).err(),
            Some("INVALID_REGION")
        );
    }

    #[test]
    fn a_noise_frame_shrinks_until_it_fits() {
        let mut noise = frame(256, 256, vec![0; 256 * 256 * 3 / 2]);
        let mut state = 7u32;
        for byte in &mut noise.nv12 {
            state = state.wrapping_mul(1664525).wrapping_add(1013904223);
            *byte = (state >> 24) as u8;
        }
        // Random data at full size exceeds the budget; the edge shrinks to fit.
        let image = encode_frame_image(&noise, ImageRegion::default(), 128, 20_000).expect("image");
        assert!(image.png.len() <= 20_000);
        assert!(image.width < 128);
        assert_eq!(image.width, image.height);
    }

    #[test]
    fn rgba_conversion_is_neutral_for_gray() {
        let frame = gray_frame(2, 2, 128);
        let rgba = nv12_to_rgba(&frame.nv12, 2, 2).expect("rgba");
        assert_eq!(rgba.len(), 16);
        for pixel in rgba.chunks_exact(4) {
            assert_eq!(pixel[0], pixel[1]);
            assert_eq!(pixel[1], pixel[2]);
            assert_eq!(pixel[3], 255);
        }
        assert!(nv12_to_rgba(&[0; 3], 2, 2).is_none());
    }

    #[test]
    fn base64_matches_rfc4648_vectors() {
        let vectors = [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foob", "Zm9vYg=="),
            ("fooba", "Zm9vYmE="),
            ("foobar", "Zm9vYmFy"),
        ];
        for (input, expected) in vectors {
            assert_eq!(image_base64(input.as_bytes()), expected);
        }
    }

    fn full_region(width: u32, height: u32) -> ImageRegion {
        ImageRegion {
            x: 0,
            y: 0,
            width: width as i32,
            height: height as i32,
        }
    }

    #[test]
    fn signatures_cover_the_luma_and_aligned_chroma() {
        let mut frame = gray_frame(4, 4, 128);
        let full = full_region(4, 4);
        let base = frame_signature(&frame, full).expect("signature");
        assert_eq!(frame_signature(&frame, full).unwrap(), base);

        frame.nv12[0] ^= 1;
        assert_ne!(frame_signature(&frame, full).unwrap(), base);

        // A one-pixel region at x=1 still covers both chroma samples of its pair.
        frame.nv12[0] ^= 1;
        let before = frame_signature(
            &frame,
            ImageRegion {
                x: 1,
                y: 0,
                width: 1,
                height: 2,
            },
        )
        .unwrap();
        frame.nv12[4 * 4 + 1] ^= 1;
        let after = frame_signature(
            &frame,
            ImageRegion {
                x: 1,
                y: 0,
                width: 1,
                height: 2,
            },
        )
        .unwrap();
        assert_ne!(before, after);
    }

    #[test]
    fn zero_sized_frames_are_rejected_by_every_converter() {
        for (width, height) in [(0, 0), (0, 2), (2, 0)] {
            let empty = frame(width, height, Vec::new());
            assert_eq!(
                encode_frame_image(&empty, ImageRegion::default(), 64, 4096).err(),
                Some("INVALID_IMAGE_REQUEST")
            );
            assert_eq!(
                frame_signature(&empty, full_region(width, height)).err(),
                Some("INVALID_REGION")
            );
        }
        assert!(nv12_to_rgba(&[], 0, 2).is_none());
        assert!(nv12_to_rgba(&[0; 6], 2, 0).is_none());
    }

    #[test]
    fn odd_and_oversized_dimensions_are_rejected_before_conversion() {
        for (width, height, len) in [(3, 2, 9), (2, 3, 9), (5, 5, 37)] {
            let odd = frame(width, height, vec![128; len]);
            assert_eq!(
                encode_frame_image(&odd, ImageRegion::default(), 64, 4096).err(),
                Some("INVALID_IMAGE_REQUEST")
            );
        }
        let oversized = frame(8194, 2, vec![128; 8194 * 2 * 3 / 2]);
        assert_eq!(
            encode_frame_image(&oversized, ImageRegion::default(), 64, 4096).err(),
            Some("INVALID_IMAGE_REQUEST")
        );
    }

    #[test]
    fn a_region_with_only_one_zero_axis_is_invalid() {
        let source = gray_frame(4, 4, 128);
        for region in [
            ImageRegion {
                x: 0,
                y: 0,
                width: 0,
                height: 2,
            },
            ImageRegion {
                x: 0,
                y: 0,
                width: 2,
                height: 0,
            },
        ] {
            assert_eq!(
                encode_frame_image(&source, region, 64, 4096).err(),
                Some("INVALID_REGION")
            );
        }
    }

    #[test]
    fn a_truncated_buffer_cannot_be_signed() {
        let short = frame(4, 4, vec![0; 4 * 4 * 3 / 2 - 1]);
        assert_eq!(
            frame_signature(&short, full_region(4, 4)).err(),
            Some("INVALID_REGION")
        );
    }
}
