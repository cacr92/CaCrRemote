//! `gui/runtime/cursor_image_decode.*`: validates the wire bitmap before it is
//! inflated, then decodes it to RGBA.
//!
//! Mirrors the C++ guards: strict base64, PNG signature, exact dimensions and
//! a bounded inflate so a hostile bitmap cannot allocate without limit.

use std::io::Read;

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use cacrremote_wire::remote_action::{CursorImage, MAX_CURSOR_IMAGE_BASE64, MAX_CURSOR_IMAGE_EDGE};
use flate2::read::ZlibDecoder;

pub struct DecodedCursorImage {
    pub width: u32,
    pub height: u32,
    pub hotspot_x: i32,
    pub hotspot_y: i32,
    pub scale_factor: f32,
    pub rgba: Vec<u8>,
}

pub fn decode_cursor_image(image: &CursorImage) -> Option<DecodedCursorImage> {
    let data = image.data.as_bytes();
    if data.is_empty()
        || data.len() > MAX_CURSOR_IMAGE_BASE64
        || data.len() % 4 != 0
        || image.width == 0
        || image.height == 0
        || image.width > MAX_CURSOR_IMAGE_EDGE
        || image.height > MAX_CURSOR_IMAGE_EDGE
        || !image.scale_factor.is_finite()
        || image.scale_factor <= 0.0
    {
        return None;
    }
    let padding = match data.last() {
        Some(b'=') if data.len() >= 2 && data[data.len() - 2] == b'=' => 2,
        Some(b'=') => 1,
        _ => 0,
    };
    let alphabet = |byte: u8| byte.is_ascii_alphanumeric() || byte == b'+' || byte == b'/';
    if !data[..data.len() - padding]
        .iter()
        .all(|byte| alphabet(*byte))
    {
        return None;
    }
    let png = BASE64.decode(data).ok()?;
    if png.len() + padding != data.len() / 4 * 3 {
        return None;
    }

    const SIGNATURE: [u8; 8] = [137, b'P', b'N', b'G', 13, 10, 26, 10];
    if png.len() < 33 || png[..8] != SIGNATURE {
        return None;
    }
    inflates_within_bounds(&png, image.width, image.height)?;

    let mut decoder = png::Decoder::new(png.as_slice());
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder.read_info().ok()?;
    let mut pixels = vec![0u8; reader.output_buffer_size()];
    let info = reader.next_frame(&mut pixels).ok()?;
    if info.width != image.width
        || info.height != image.height
        || info.color_type != png::ColorType::Rgba
    {
        return None;
    }
    pixels.truncate(info.buffer_size());
    if pixels.len() != image.width as usize * image.height as usize * 4 {
        return None;
    }
    Some(DecodedCursorImage {
        width: image.width,
        height: image.height,
        hotspot_x: image.hotspot_x.clamp(0, image.width as i32),
        hotspot_y: image.hotspot_y.clamp(0, image.height as i32),
        scale_factor: image.scale_factor,
        rgba: pixels,
    })
}

/// Requires IEND to be the last chunk and the concatenated IDAT to inflate at
/// most to the largest possible scanline buffer (16 bits, seven passes).
fn inflates_within_bounds(png: &[u8], width: u32, height: u32) -> Option<()> {
    let mut compressed = Vec::new();
    let mut offset = 8;
    loop {
        if png.len() - offset < 12 {
            return None;
        }
        let chunk = &png[offset..];
        let size = u32::from_be_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]) as usize;
        if size > png.len() - offset - 12 {
            return None;
        }
        if &chunk[4..8] == b"IEND" {
            let bound = width as usize * height as usize * 8 + height as usize * 7;
            let mut inflated = Vec::new();
            ZlibDecoder::new(compressed.as_slice())
                .take(bound as u64 + 1)
                .read_to_end(&mut inflated)
                .ok()?;
            return (size == 0
                && offset + 12 == png.len()
                && !compressed.is_empty()
                && !inflated.is_empty()
                && inflated.len() <= bound)
                .then_some(());
        }
        if &chunk[4..8] == b"IDAT" {
            compressed.extend_from_slice(&chunk[8..8 + size]);
        }
        offset += size + 12;
    }
}

#[cfg(test)]
mod tests {
    use super::decode_cursor_image;
    use crate::cursor_image::{cursor_image_id, encode_cursor_image, CapturedCursorImage};
    use cacrremote_wire::remote_action::RemoteAction;

    fn bitmap(rgba: &[u8]) -> RemoteAction {
        let image = CapturedCursorImage {
            width: 2,
            height: 2,
            hotspot_x: 1,
            hotspot_y: 1,
            scale_factor: 1.25,
            rgba,
        };
        let id = cursor_image_id(&image);
        RemoteAction::from_json(&encode_cursor_image(&image, id)).unwrap()
    }

    #[test]
    fn a_valid_bitmap_round_trips() {
        let mut rgba = vec![0u8; 16];
        for (index, byte) in rgba.iter_mut().enumerate() {
            *byte = (index * 17) as u8;
        }
        let action = bitmap(&rgba);
        let decoded = decode_cursor_image(&action.cursor_bitmap).unwrap();
        assert_eq!((decoded.width, decoded.height), (2, 2));
        assert_eq!((decoded.hotspot_x, decoded.hotspot_y), (1, 1));
        assert_eq!(decoded.scale_factor, 1.25);
        assert_eq!(decoded.rgba, rgba);
    }

    #[test]
    fn malformed_bitmaps_are_rejected() {
        let action = bitmap(&[0u8; 16]);

        let mut bad_scale = action.cursor_bitmap.clone();
        bad_scale.scale_factor = 0.0;
        assert!(decode_cursor_image(&bad_scale).is_none());

        let mut bad_width = action.cursor_bitmap.clone();
        bad_width.width = 1;
        assert!(decode_cursor_image(&bad_width).is_none());

        let mut bad_alphabet = action.cursor_bitmap.clone();
        bad_alphabet.data.replace_range(0..1, "!");
        assert!(decode_cursor_image(&bad_alphabet).is_none());

        let mut truncated = action.cursor_bitmap;
        truncated.data.truncate(truncated.data.len() - 4);
        assert!(decode_cursor_image(&truncated).is_none());
    }

    #[test]
    fn hotspots_are_clamped_to_the_image() {
        let action = bitmap(&[0u8; 16]);
        let mut image = action.cursor_bitmap;
        image.hotspot_x = 99;
        image.hotspot_y = -5;
        let decoded = decode_cursor_image(&image).unwrap();
        assert_eq!((decoded.hotspot_x, decoded.hotspot_y), (2, 0));
    }
}
