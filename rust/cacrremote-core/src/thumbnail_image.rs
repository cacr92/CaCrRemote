//! Preview codec from `thumbnail/thumbnail.cpp`: NV12 frames become RGBA PNG
//! previews capped at 1024 px on the long edge, and cached previews are
//! center-cropped and box-filtered for the recent-connections cards.
//!
//! shortcut: the C++ build scales with libyuv `kFilterBox`; this port keeps the
//! same BT.601 limited-range matrix and integer box filter, so dimensions and
//! layout match while pixel values may differ slightly.

use std::path::Path;

/// Enough detail for high-DPI cards, independent of the session display.
pub const PREVIEW_MAX_EDGE: u32 = 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecodedPreview {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// Long-edge-capped preview size; never upscales.
pub fn preview_size(width: u32, height: u32) -> (u32, u32) {
    if width == 0 || height == 0 {
        return (0, 0);
    }
    let scale = (f64::from(PREVIEW_MAX_EDGE) / f64::from(width.max(height))).min(1.0);
    (
        (f64::from(width) * scale).round().max(1.0) as u32,
        (f64::from(height) * scale).round().max(1.0) as u32,
    )
}

/// Writes an NV12 frame as an RGBA PNG preview. False when the frame layout is
/// wrong or the file cannot be written.
pub fn save_preview(path: &Path, nv12: &[u8], width: u32, height: u32) -> bool {
    let (target_width, target_height) = preview_size(width, height);
    let Some(rgba) = scale_nv12_to_rgba(nv12, width, height, target_width, target_height) else {
        return false;
    };
    encode_rgba(path, target_width, target_height, &rgba)
}

/// Loads a cached preview and fits it into `target_width` x `target_height`
/// with cover semantics: crop once from the center, then box-filter down.
pub fn decode_image(path: &Path, target_width: u32, target_height: u32) -> Option<DecodedPreview> {
    if target_width == 0 || target_height == 0 {
        return None;
    }
    let (source_width, source_height, pixels) = read_rgba(path)?;
    let (crop_width, crop_height) =
        cover_crop(source_width, source_height, target_width, target_height)?;
    let scale = (crop_width as f64 / f64::from(target_width))
        .min(crop_height as f64 / f64::from(target_height))
        .min(1.0);
    let output_width = (f64::from(target_width) * scale).round().max(1.0) as usize;
    let output_height = (f64::from(target_height) * scale).round().max(1.0) as usize;
    let offset_x = (source_width - crop_width) / 2;
    let offset_y = (source_height - crop_height) / 2;
    let mut rgba = vec![0u8; output_width * output_height * 4];
    for y in 0..output_height {
        let start_y = y * crop_height / output_height;
        let end_y = ((y + 1) * crop_height / output_height).max(start_y + 1);
        for x in 0..output_width {
            let start_x = x * crop_width / output_width;
            let end_x = ((x + 1) * crop_width / output_width).max(start_x + 1);
            let mut sum = [0u32; 4];
            let mut count = 0u32;
            for row in start_y..end_y {
                for column in start_x..end_x {
                    let source = ((offset_y + row) * source_width + offset_x + column) * 4;
                    for channel in 0..4 {
                        sum[channel] += u32::from(pixels[source + channel]);
                    }
                    count += 1;
                }
            }
            let destination = (y * output_width + x) * 4;
            for channel in 0..4 {
                rgba[destination + channel] = (sum[channel] / count.max(1)) as u8;
            }
        }
    }
    Some(DecodedPreview {
        width: output_width as u32,
        height: output_height as u32,
        rgba,
    })
}

/// Center crop matching the UI's image-fit: cover.
fn cover_crop(
    source_width: usize,
    source_height: usize,
    target_width: u32,
    target_height: u32,
) -> Option<(usize, usize)> {
    if source_width == 0 || source_height == 0 {
        return None;
    }
    let (target_width, target_height) = (target_width as usize, target_height as usize);
    if source_width as u64 * target_height as u64 > source_height as u64 * target_width as u64 {
        let crop_width = (source_height as u64 * target_width as u64 / target_height as u64).max(1);
        Some((crop_width as usize, source_height))
    } else {
        let crop_height = (source_width as u64 * target_height as u64 / target_width as u64).max(1);
        Some((source_width, crop_height as usize))
    }
}

/// NV12 -> I420 planes -> box scale -> RGBA. `None` when the buffer cannot
/// hold the declared layout.
fn scale_nv12_to_rgba(
    nv12: &[u8],
    width: u32,
    height: u32,
    target_width: u32,
    target_height: u32,
) -> Option<Vec<u8>> {
    let (width, height) = (width as usize, height as usize);
    let (target_width, target_height) = (target_width as usize, target_height as usize);
    if width == 0 || height == 0 || target_width == 0 || target_height == 0 {
        return None;
    }
    let luma = width.checked_mul(height)?;
    let chroma_width = width.div_ceil(2);
    let chroma_height = height.div_ceil(2);
    let expected = luma.checked_add(chroma_width.checked_mul(chroma_height)?.checked_mul(2)?)?;
    if nv12.len() < expected {
        return None;
    }
    let (source_y, source_uv) = nv12.split_at(luma);
    let mut source_u = vec![0u8; chroma_width * chroma_height];
    let mut source_v = vec![0u8; chroma_width * chroma_height];
    for row in 0..chroma_height {
        for column in 0..chroma_width {
            let offset = row * chroma_width * 2 + column * 2;
            source_u[row * chroma_width + column] = source_uv[offset];
            source_v[row * chroma_width + column] = source_uv[offset + 1];
        }
    }
    let target_chroma_width = target_width.div_ceil(2);
    let target_chroma_height = target_height.div_ceil(2);
    let y_plane = scale_plane(source_y, width, width, height, target_width, target_height);
    let u_plane = scale_plane(
        &source_u,
        chroma_width,
        chroma_width,
        chroma_height,
        target_chroma_width,
        target_chroma_height,
    );
    let v_plane = scale_plane(
        &source_v,
        chroma_width,
        chroma_width,
        chroma_height,
        target_chroma_width,
        target_chroma_height,
    );
    Some(i420_to_rgba(
        &y_plane,
        &u_plane,
        &v_plane,
        target_width,
        target_height,
        target_chroma_width,
    ))
}

/// Box filter over the source rectangle of every output pixel.
fn scale_plane(
    source: &[u8],
    source_stride: usize,
    source_width: usize,
    source_height: usize,
    output_width: usize,
    output_height: usize,
) -> Vec<u8> {
    let mut output = vec![0u8; output_width * output_height];
    for y in 0..output_height {
        let start_y = y * source_height / output_height;
        let end_y = ((y + 1) * source_height / output_height).max(start_y + 1);
        for x in 0..output_width {
            let start_x = x * source_width / output_width;
            let end_x = ((x + 1) * source_width / output_width).max(start_x + 1);
            let mut sum = 0u32;
            let mut count = 0u32;
            for row in start_y..end_y.min(source_height) {
                for column in start_x..end_x.min(source_width) {
                    sum += u32::from(source[row * source_stride + column]);
                    count += 1;
                }
            }
            output[y * output_width + x] = (sum / count.max(1)) as u8;
        }
    }
    output
}

fn i420_to_rgba(
    y_plane: &[u8],
    u_plane: &[u8],
    v_plane: &[u8],
    width: usize,
    height: usize,
    chroma_width: usize,
) -> Vec<u8> {
    let mut rgba = vec![0u8; width * height * 4];
    for row in 0..height {
        for column in 0..width {
            let y = f32::from(y_plane[row * width + column]);
            let chroma = (row / 2) * chroma_width + column / 2;
            let u = f32::from(u_plane[chroma]) - 128.0;
            let v = f32::from(v_plane[chroma]) - 128.0;
            let luma = (y - 16.0).max(0.0) * 1.164;
            let destination = (row * width + column) * 4;
            rgba[destination] = (luma + 1.596 * v).round().clamp(0.0, 255.0) as u8;
            rgba[destination + 1] = (luma - 0.392 * u - 0.813 * v).round().clamp(0.0, 255.0) as u8;
            rgba[destination + 2] = (luma + 2.017 * u).round().clamp(0.0, 255.0) as u8;
            rgba[destination + 3] = 255;
        }
    }
    rgba
}

fn encode_rgba(path: &Path, width: u32, height: u32, rgba: &[u8]) -> bool {
    let Ok(file) = std::fs::File::create(path) else {
        return false;
    };
    let mut encoder = png::Encoder::new(std::io::BufWriter::new(file), width, height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let Ok(mut writer) = encoder.write_header() else {
        return false;
    };
    writer.write_image_data(rgba).is_ok() && writer.finish().is_ok()
}

fn read_rgba(path: &Path) -> Option<(usize, usize, Vec<u8>)> {
    let data = std::fs::read(path).ok()?;
    let mut decoder = png::Decoder::new(data.as_slice());
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder.read_info().ok()?;
    let mut pixels = vec![0u8; reader.output_buffer_size()];
    let info = reader.next_frame(&mut pixels).ok()?;
    if info.width == 0 || info.height == 0 {
        return None;
    }
    let (width, height) = (info.width as usize, info.height as usize);
    pixels.truncate(info.buffer_size());
    let count = width * height;
    match info.color_type {
        png::ColorType::Rgba if pixels.len() == count * 4 => Some((width, height, pixels)),
        png::ColorType::Rgb if pixels.len() == count * 3 => {
            let mut rgba = vec![0u8; count * 4];
            for (source, destination) in pixels.chunks_exact(3).zip(rgba.chunks_exact_mut(4)) {
                destination[..3].copy_from_slice(source);
                destination[3] = 255;
            }
            Some((width, height, rgba))
        }
        png::ColorType::Grayscale if pixels.len() == count => {
            let mut rgba = vec![0u8; count * 4];
            for (source, destination) in pixels.iter().zip(rgba.chunks_exact_mut(4)) {
                destination[..3].fill(*source);
                destination[3] = 255;
            }
            Some((width, height, rgba))
        }
        png::ColorType::GrayscaleAlpha if pixels.len() == count * 2 => {
            let mut rgba = vec![0u8; count * 4];
            for (source, destination) in pixels.chunks_exact(2).zip(rgba.chunks_exact_mut(4)) {
                destination[..3].fill(source[0]);
                destination[3] = source[1];
            }
            Some((width, height, rgba))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::time::SystemTime;

    fn temp_path(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "cacrremote-preview-{name}-{}-{}.png",
            std::process::id(),
            SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ))
    }

    fn gray_nv12(width: u32, height: u32, luma: u8) -> Vec<u8> {
        let size = (width * height) as usize;
        let mut nv12 = vec![luma; size + size / 2];
        for byte in &mut nv12[size..] {
            *byte = 128;
        }
        nv12
    }

    fn write_rgba(path: &Path, width: u32, height: u32, rgba: &[u8]) {
        let file = std::fs::File::create(path).unwrap();
        let mut encoder = png::Encoder::new(file, width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().unwrap();
        writer.write_image_data(rgba).unwrap();
        writer.finish().unwrap();
    }

    #[test]
    fn preview_size_caps_the_long_edge_without_upscaling() {
        assert_eq!(preview_size(1920, 1080), (1024, 576));
        assert_eq!(preview_size(1025, 1), (1024, 1));
        assert_eq!(preview_size(640, 480), (640, 480));
        assert_eq!(preview_size(0, 480), (0, 0));
    }

    #[test]
    fn a_frame_round_trips_through_a_preview() {
        let path = temp_path("round-trip");
        let nv12 = gray_nv12(8, 8, 128);
        assert!(save_preview(&path, &nv12, 8, 8));
        let preview = decode_image(&path, 4, 4).expect("preview");
        assert_eq!((preview.width, preview.height), (4, 4));
        assert_eq!(preview.rgba.len(), 4 * 4 * 4);
        for pixel in preview.rgba.chunks_exact(4) {
            assert_eq!(pixel[0], pixel[1]);
            assert_eq!(pixel[1], pixel[2]);
            assert!((125..=135).contains(&pixel[0]));
            assert_eq!(pixel[3], 255);
        }
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn cover_fit_keeps_the_centered_columns() {
        let path = temp_path("cover");
        let (width, height) = (8u32, 4u32);
        let mut rgba = vec![0u8; (width * height) as usize * 4];
        for y in 0..height as usize {
            for x in 0..width as usize {
                let pixel = (y * width as usize + x) * 4;
                let green = (3..5).contains(&x);
                rgba[pixel] = if green { 0 } else { 255 };
                rgba[pixel + 1] = if green { 255 } else { 0 };
                rgba[pixel + 2] = 0;
                rgba[pixel + 3] = 255;
            }
        }
        write_rgba(&path, width, height, &rgba);
        let preview = decode_image(&path, 2, 4).expect("preview");
        assert_eq!((preview.width, preview.height), (2, 4));
        for pixel in preview.rgba.chunks_exact(4) {
            assert_eq!(pixel[..3], [0, 255, 0]);
        }
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn invalid_frames_and_previews_are_rejected() {
        let path = temp_path("invalid");
        assert!(!save_preview(&path, &[0; 3], 4, 4));
        assert!(!path.exists());
        assert!(decode_image(&path, 4, 4).is_none());
        assert!(save_preview(&path, &gray_nv12(4, 4, 128), 4, 4));
        assert!(decode_image(&path, 0, 4).is_none());
        let _ = std::fs::remove_file(&path);
    }
}
