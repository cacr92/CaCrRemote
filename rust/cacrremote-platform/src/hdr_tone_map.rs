//! CPU HDR tone mapping, from `apps/desktop/src/platform/windows/screen_capturer/hdr_tone_map_math.h`.
//!
//! The capture shader applies the same gamut and tone mapping; this row kernel
//! is the fallback when the GPU path is unavailable.

/// Mirrors the FP16 input policy: positive infinity is a bright highlight,
/// NaNs and negative infinity contribute zero.
pub fn decode_sc_rgb_channel(bits: u16) -> f32 {
    if bits & 0x7c00 == 0x7c00 {
        return if bits == 0x7c00 { 1000.0 } else { 0.0 };
    }
    half_to_float(bits)
}

fn half_to_float(bits: u16) -> f32 {
    let sign = (bits & 0x8000) as u32;
    let exponent = ((bits >> 10) & 0x1f) as u32;
    let mantissa = (bits & 0x03ff) as u32;
    if exponent == 0 {
        let value = mantissa as f32 * 2f32.powi(-24);
        return if sign == 0 { value } else { -value };
    }
    f32::from_bits((sign << 16) | ((exponent + 112) << 23) | (mantissa << 13))
}

pub fn encode_srgb_byte(linear: f32) -> u8 {
    let srgb = if linear < 0.003_130_8 {
        12.92 * linear
    } else {
        1.055 * linear.powf(1.0 / 2.4) - 0.055
    };
    (srgb.clamp(0.0, 1.0) * 255.0 + 0.5) as u8
}

/// Maps one row of RGBA half-float pixels into BGRA8. Stops at whichever
/// buffer ends first; the source assumes both hold `width` pixels.
pub fn tone_map_sc_rgb_row(rgba16f: &[u16], bgra8: &mut [u8], width: usize, inverse_white: f32) {
    let pixels = width.min(rgba16f.len() / 4).min(bgra8.len() / 4);
    for index in 0..pixels {
        let source = &rgba16f[index * 4..index * 4 + 4];
        let mut rgb = [
            decode_sc_rgb_channel(source[0]),
            decode_sc_rgb_channel(source[1]),
            decode_sc_rgb_channel(source[2]),
        ];
        let lowest = rgb[0].min(rgb[1]).min(rgb[2]);
        if lowest < 0.0 {
            let luminance = 0.2126 * rgb[0] + 0.7152 * rgb[1] + 0.0722 * rgb[2];
            if luminance > 0.0 {
                let chroma_scale = luminance / (luminance - lowest);
                for channel in &mut rgb {
                    *channel = (*channel - lowest) * chroma_scale;
                }
            } else {
                rgb = [0.0; 3];
            }
        }
        for channel in &mut rgb {
            *channel *= inverse_white;
        }
        const KNEE: f32 = 0.8;
        let peak = rgb[0].max(rgb[1]).max(rgb[2]);
        if peak > KNEE {
            let excess = peak - KNEE;
            const ROOM: f32 = 1.0 - KNEE;
            let scale = (KNEE + ROOM * (excess / (ROOM + excess))) / peak;
            for channel in &mut rgb {
                *channel *= scale;
            }
        }
        let destination = &mut bgra8[index * 4..index * 4 + 4];
        destination[0] = encode_srgb_byte(rgb[2]);
        destination[1] = encode_srgb_byte(rgb[1]);
        destination[2] = encode_srgb_byte(rgb[0]);
        destination[3] = 255;
    }
}

/// Maps a mapped FP16 surface whose rows are `pitch` bytes apart into a
/// tightly packed BGRA8 buffer, like `HdrToneMapper::MapOnCpu`. Returns false
/// when the source cannot hold `height` rows of `width` pixels.
pub fn tone_map_rows(
    source: &[u8],
    pitch: usize,
    width: usize,
    height: usize,
    inverse_white: f32,
    out: &mut Vec<u8>,
) -> bool {
    let row_bytes = width.saturating_mul(8);
    let span = pitch
        .saturating_mul(height.saturating_sub(1))
        .saturating_add(row_bytes);
    if width == 0 || height == 0 || pitch < row_bytes || source.len() < span {
        return false;
    }
    out.clear();
    out.resize(width * height * 4, 0);
    let row_len = width * 4;
    for row in 0..height {
        let start = row * pitch;
        // SAFETY: mapped FP16 rows are 8-byte aligned and `pitch` is a whole
        // number of pixels, so this row holds exactly `row_len` half-floats;
        // the span check above keeps them inside `source`.
        let rgba =
            unsafe { std::slice::from_raw_parts(source[start..].as_ptr().cast::<u16>(), row_len) };
        let destination = &mut out[row * row_len..(row + 1) * row_len];
        tone_map_sc_rgb_row(rgba, destination, width, inverse_white);
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    const HALF_ONE: u16 = 0x3c00;
    const HALF_HALF: u16 = 0x3800;

    #[test]
    fn rows_are_mapped_across_pitch_padding() {
        // Two 1-pixel rows, 8 bytes of pixels and 8 bytes of padding each.
        let mut source = Vec::new();
        for _ in 0..2 {
            for channel in [HALF_ONE, HALF_ONE, HALF_ONE, 0] {
                source.extend_from_slice(&channel.to_le_bytes());
            }
            source.extend_from_slice(&[0xaa; 8]);
        }
        let mut out = Vec::new();
        assert!(tone_map_rows(&source, 16, 1, 2, 1.0, &mut out));
        assert_eq!(out, vec![243, 243, 243, 255, 243, 243, 243, 255]);
    }

    #[test]
    fn short_surfaces_are_refused() {
        let source = vec![0u8; 16];
        let mut out = Vec::new();
        assert!(!tone_map_rows(&source, 8, 2, 2, 1.0, &mut out));
        assert!(!tone_map_rows(&source, 0, 1, 1, 1.0, &mut out));
        assert!(!tone_map_rows(&source, 8, 0, 1, 1.0, &mut out));
        assert!(!tone_map_rows(&source, 8, 1, 0, 1.0, &mut out));
    }

    #[test]
    fn half_decode_matches_ieee_754_binary16() {
        assert_eq!(half_to_float(0x0000), 0.0);
        assert_eq!(half_to_float(HALF_ONE), 1.0);
        assert_eq!(half_to_float(HALF_HALF), 0.5);
        assert_eq!(half_to_float(0x4200), 3.0);
        assert_eq!(half_to_float(0x8000), -0.0);
        // Smallest subnormal is 2^-24.
        assert_eq!(half_to_float(0x0001), 2f32.powi(-24));
        // Largest finite half is 65504.
        assert_eq!(half_to_float(0x7bff), 65504.0);
    }

    #[test]
    fn special_channels_follow_the_capture_shader_policy() {
        assert_eq!(decode_sc_rgb_channel(0x7c00), 1000.0);
        assert_eq!(decode_sc_rgb_channel(0xfc00), 0.0);
        assert_eq!(decode_sc_rgb_channel(0x7e00), 0.0);
        assert_eq!(decode_sc_rgb_channel(HALF_ONE), 1.0);
    }

    #[test]
    fn srgb_encode_rounds_like_the_shader_fallback() {
        assert_eq!(encode_srgb_byte(0.0), 0);
        assert_eq!(encode_srgb_byte(1.0), 255);
        assert_eq!(encode_srgb_byte(0.5), 188);
        assert_eq!(encode_srgb_byte(-1.0), 0);
        assert_eq!(encode_srgb_byte(2.0), 255);
    }

    #[test]
    fn identity_row_passes_channels_through_to_bgra() {
        let mut source = Vec::new();
        for channel in [
            HALF_ONE, HALF_ONE, HALF_ONE, 0x0000, 0, HALF_ONE, HALF_ONE, 0x0000,
        ] {
            source.push(channel);
        }
        let mut destination = vec![0u8; 8];
        tone_map_sc_rgb_row(&source, &mut destination, 2, 1.0);
        // 1.0 linear sits above the 0.8 knee, so the roll-off reaches ~0.9.
        assert_eq!(destination, vec![243, 243, 243, 255, 243, 243, 0, 255]);
    }

    #[test]
    fn bright_highlights_roll_off_and_negatives_are_gamut_mapped() {
        // 1000.0 (positive infinity) reaches white after the knee.
        let source = [0x7c00, 0x7c00, 0x7c00, 0];
        let mut destination = vec![0u8; 4];
        tone_map_sc_rgb_row(&source, &mut destination, 1, 1.0);
        assert_eq!(destination, vec![255, 255, 255, 255]);

        // A negative channel with no positive luminance clamps to black.
        let source = [0x8000, 0xbc00, 0x8000, 0];
        let mut destination = vec![0u8; 4];
        tone_map_sc_rgb_row(&source, &mut destination, 1, 1.0);
        assert_eq!(destination, vec![0, 0, 0, 255]);

        // A negative channel with positive luminance keeps chroma relative to
        // the white point instead of clipping it.
        let source = [HALF_ONE, 0xb400, HALF_ONE, 0];
        let mut destination = vec![0u8; 4];
        tone_map_sc_rgb_row(&source, &mut destination, 1, 1.0);
        assert_eq!(destination[3], 255);
        assert_eq!(destination[0], destination[2]);
        assert!(destination[0] > 0);
    }

    #[test]
    fn short_buffers_are_left_untouched() {
        let source = [HALF_ONE; 4];
        let mut destination = vec![0u8; 8];
        tone_map_sc_rgb_row(&source, &mut destination, 3, 1.0);
        assert_eq!(&destination[4..], &[0, 0, 0, 0]);

        let mut destination = vec![0u8; 4];
        tone_map_sc_rgb_row(&source[..3], &mut destination, 1, 1.0);
        assert_eq!(destination, vec![0, 0, 0, 0]);
    }

    #[test]
    fn inverse_white_dims_linear_highlights() {
        let source = [HALF_ONE; 4];
        let mut destination = vec![0u8; 4];
        tone_map_sc_rgb_row(&source, &mut destination, 1, 0.5);
        assert_eq!(destination[3], 255);
        assert_eq!(destination[0], 188);
    }
}
