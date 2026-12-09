//! Tagged-SDR to BT.601 limited-range NV12, from `deps/submodules/minirtc/src/shared/sdr_color.h`.
//!
//! The untagged NV12 API uses the same matrix as libyuv. Chroma is shared by
//! each 2x2 block, so the conversion works in place without an RGB buffer.

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SdrColor {
    pub full_range: bool,
    pub bt709: bool,
}

impl SdrColor {
    pub fn needs_conversion(&self) -> bool {
        self.full_range || self.bt709
    }

    pub fn normalize(&self, nv12: &mut [u8], width: i32, height: i32) {
        if !self.needs_conversion() || width <= 0 || height <= 0 || (width | height) & 1 != 0 {
            return;
        }
        let width = width as usize;
        let height = height as usize;
        // A short buffer is a caller bug; refusing it is safer than panicking.
        if nv12.len() < width * height * 3 / 2 {
            return;
        }
        let y_scale = if self.full_range { 219.0 / 255.0 } else { 1.0 };
        let c_scale = if self.full_range {
            1.0 / 255.0
        } else {
            1.0 / 224.0
        };
        let y_offset = if self.full_range { 16.0 } else { 0.0 };
        let code = |x: f32, hi: f32| (x.clamp(16.0, hi) + 0.5) as u8;

        let uv_base = width * height;
        for row in (0..height).step_by(2) {
            for x in (0..width).step_by(2) {
                let chroma = uv_base + row / 2 * width + x;
                let cb = (nv12[chroma] as f32 - 128.0) * c_scale;
                let cr = (nv12[chroma + 1] as f32 - 128.0) * c_scale;
                // Substitute BT.709 R',G',B' into the BT.601 luma equation.
                let dy = if self.bt709 {
                    0.101_579 * cb + 0.196_076 * cr
                } else {
                    0.0
                };
                nv12[chroma] = code(
                    128.0
                        + 224.0
                            * if self.bt709 {
                                (1.8556 * cb - dy) / 1.772
                            } else {
                                cb
                            },
                    240.0,
                );
                nv12[chroma + 1] = code(
                    128.0
                        + 224.0
                            * if self.bt709 {
                                (1.5748 * cr - dy) / 1.402
                            } else {
                                cr
                            },
                    240.0,
                );
                for y_row in row..row + 2 {
                    let y_base = y_row * width + x;
                    for pixel in &mut nv12[y_base..y_base + 2] {
                        *pixel = code(*pixel as f32 * y_scale + y_offset + 219.0 * dy, 235.0);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const UNTAGGED: SdrColor = SdrColor {
        full_range: false,
        bt709: false,
    };

    fn picture(width: usize, height: usize) -> Vec<u8> {
        (0..width * height * 3 / 2)
            .map(|value| (value * 7 + 3) as u8)
            .collect()
    }

    #[test]
    fn untagged_nv12_is_left_alone() {
        let mut frame = picture(4, 4);
        let original = frame.clone();
        UNTAGGED.normalize(&mut frame, 4, 4);
        assert_eq!(frame, original);
    }

    #[test]
    fn invalid_geometry_is_ignored() {
        let mut frame = picture(4, 4);
        let original = frame.clone();
        SdrColor {
            full_range: true,
            bt709: true,
        }
        .normalize(&mut frame, 3, 4);
        assert_eq!(frame, original);
        SdrColor {
            full_range: true,
            bt709: true,
        }
        .normalize(&mut frame, 4, 0);
        assert_eq!(frame, original);
        // Short buffer: no panic, no change.
        let mut short = vec![1u8; 4];
        SdrColor {
            full_range: true,
            bt709: true,
        }
        .normalize(&mut short, 4, 4);
        assert_eq!(short, vec![1u8; 4]);
    }

    #[test]
    fn full_range_endpoints_map_to_limited_range() {
        // One 2x2 block: Y=255, neutral chroma 128.
        let mut frame = vec![255u8, 255, 255, 255, 128, 128];
        SdrColor {
            full_range: true,
            bt709: false,
        }
        .normalize(&mut frame, 2, 2);
        assert_eq!(frame, vec![235, 235, 235, 235, 128, 128]);

        // Y=0 maps to 16; chroma stays neutral.
        let mut frame = vec![0u8, 0, 0, 0, 128, 128];
        SdrColor {
            full_range: true,
            bt709: false,
        }
        .normalize(&mut frame, 2, 2);
        assert_eq!(frame, vec![16, 16, 16, 16, 128, 128]);
    }

    #[test]
    fn bt709_matrix_changes_chroma_and_luma() {
        // Y=128, Cb=200, Cr=64.
        let mut frame = vec![128u8, 128, 128, 128, 200, 64];
        SdrColor {
            full_range: false,
            bt709: true,
        }
        .normalize(&mut frame, 2, 2);
        // Values from the C++ reference build.
        assert_eq!(frame, vec![123, 123, 123, 123, 206, 60]);
    }

    #[test]
    fn full_range_bt709_combines_both_adjustments() {
        let mut frame = vec![200u8, 10, 240, 30, 30, 220];
        SdrColor {
            full_range: true,
            bt709: true,
        }
        .normalize(&mut frame, 2, 2);
        // Values from the C++ reference build.
        assert_eq!(frame, vec![195, 32, 229, 49, 34, 214]);
    }
}
