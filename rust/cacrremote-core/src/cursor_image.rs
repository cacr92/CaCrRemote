//! `gui/runtime/cursor_image.*`: cache id and encoded bitmap for a captured
//! cursor.
//!
//! The id covers geometry, scale and pixels in a fixed byte order so cached
//! metadata stays current when the same artwork is shown at a different DPI.

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use cacrremote_wire::remote_action::{
    CursorImage, Payload, RemoteAction, MAX_CURSOR_IMAGE_BASE64, MAX_CURSOR_IMAGE_EDGE,
};

pub struct CapturedCursorImage<'a> {
    pub width: i32,
    pub height: i32,
    pub hotspot_x: i32,
    pub hotspot_y: i32,
    pub scale_factor: f32,
    pub rgba: &'a [u8],
}

pub fn cursor_image_id(image: &CapturedCursorImage) -> u64 {
    let mut hash = 14695981039346656037u64;
    let mut add = |byte: u8| hash = (hash ^ u64::from(byte)).wrapping_mul(1099511628211);
    for field in [
        image.width as u32,
        image.height as u32,
        image.hotspot_x as u32,
        image.hotspot_y as u32,
        image.scale_factor.to_bits(),
    ] {
        for shift in (0..32).step_by(8) {
            add((field >> shift) as u8);
        }
    }
    for byte in image.rgba {
        add(*byte);
    }
    if hash == 0 {
        1
    } else {
        hash
    }
}

/// Base64 PNG in a cursor-image action, or an empty string when the image is
/// unusable or too large for the wire.
pub fn encode_cursor_image(image: &CapturedCursorImage, id: u64) -> String {
    let width = image.width;
    let height = image.height;
    if width <= 0
        || height <= 0
        || width as u32 > MAX_CURSOR_IMAGE_EDGE
        || height as u32 > MAX_CURSOR_IMAGE_EDGE
        || image.rgba.len() != width as usize * height as usize * 4
    {
        return String::new();
    }
    let Some(png) = encode_png(image.rgba, width as u32, height as u32) else {
        return String::new();
    };
    let size = 4 * png.len().div_ceil(3);
    if size == 0 || size > MAX_CURSOR_IMAGE_BASE64 {
        return String::new();
    }
    let data = BASE64.encode(&png);
    let bitmap = CursorImage {
        image_id: id,
        width: width as u32,
        height: height as u32,
        hotspot_x: image.hotspot_x,
        hotspot_y: image.hotspot_y,
        scale_factor: image.scale_factor,
        data,
    };
    RemoteAction {
        payload: Payload::CursorImage(bitmap.clone()),
        cursor_bitmap: bitmap,
        ..RemoteAction::default()
    }
    .to_json()
}

fn encode_png(rgba: &[u8], width: u32, height: u32) -> Option<Vec<u8>> {
    let mut bytes = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut bytes, width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().ok()?;
        writer.write_image_data(rgba).ok()?;
    }
    Some(bytes)
}

#[cfg(test)]
mod tests {
    use super::{cursor_image_id, encode_cursor_image, CapturedCursorImage};
    use base64::engine::general_purpose::STANDARD as BASE64;
    use base64::Engine;
    use cacrremote_wire::remote_action::RemoteAction;

    fn image(rgba: &[u8]) -> CapturedCursorImage<'_> {
        CapturedCursorImage {
            width: 2,
            height: 2,
            hotspot_x: 1,
            hotspot_y: 2,
            scale_factor: 1.5,
            rgba,
        }
    }

    #[test]
    fn the_id_covers_geometry_scale_and_pixels() {
        let pixels = [0u8; 16];
        let base = cursor_image_id(&image(&pixels));
        assert_ne!(base, 0);

        let mut moved = image(&pixels);
        moved.hotspot_x = 0;
        assert_ne!(cursor_image_id(&moved), base);

        let mut scaled = image(&pixels);
        scaled.scale_factor = 2.0;
        assert_ne!(cursor_image_id(&scaled), base);

        let mut painted = [0u8; 16];
        painted[15] = 1;
        assert_ne!(cursor_image_id(&image(&painted)), base);
        assert_eq!(
            cursor_image_id(&image(&painted)),
            cursor_image_id(&image(&painted))
        );
    }

    #[test]
    fn encoding_round_trips_through_the_wire_action() {
        let mut rgba = vec![0u8; 2 * 2 * 4];
        for (index, byte) in rgba.iter_mut().enumerate() {
            *byte = index as u8 * 10;
        }
        let encoded = encode_cursor_image(&image(&rgba), 7);
        let action = RemoteAction::from_json(&encoded).expect("valid action");
        let bitmap = action.cursor_bitmap;
        assert_eq!(bitmap.image_id, 7);
        assert_eq!((bitmap.width, bitmap.height), (2, 2));
        assert_eq!((bitmap.hotspot_x, bitmap.hotspot_y), (1, 2));
        assert_eq!(bitmap.scale_factor, 1.5);

        let png = BASE64.decode(&bitmap.data).unwrap();
        let mut decoder = png::Decoder::new(png.as_slice());
        decoder.set_transformations(png::Transformations::EXPAND);
        let mut reader = decoder.read_info().unwrap();
        let mut pixels = vec![0u8; reader.output_buffer_size()];
        let info = reader.next_frame(&mut pixels).unwrap();
        assert_eq!((info.width, info.height), (2, 2));
        assert_eq!(&pixels[..info.buffer_size()], &rgba[..]);
    }

    #[test]
    fn malformed_images_are_rejected() {
        assert_eq!(encode_cursor_image(&image(&[0u8; 15]), 1), "");
        let mut too_wide = image(&[0u8; 16]);
        too_wide.width = 0;
        assert_eq!(encode_cursor_image(&too_wide, 1), "");
    }
}
