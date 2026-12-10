//! Port of `libs/terminal/src/sixel_renderer.cpp`.

use crate::render::{image_pixels, DecodedFrame, PixelFrame};
use crate::Viewport;

const BUDGET: usize = 1_900_000;

pub fn sixel_viewport(mut v: Viewport) -> Result<Viewport, &'static str> {
    if v.columns < 1 || v.columns > 240 || v.rows < 1 || v.rows > 100 {
        return Err("invalid Sixel viewport");
    }
    fn limit(cells: &mut i32, pixels: &mut i32, fallback: i32, maximum: i32) {
        let original_cells = *cells;
        if *pixels <= 0 {
            *pixels = *cells * fallback;
        }
        *cells = 1.max(
            (*cells).min((i64::from(maximum) * i64::from(*cells) / i64::from(*pixels)) as i32),
        );
        *pixels = (((i64::from(*pixels) * i64::from(*cells) + i64::from(original_cells / 2))
            / i64::from(original_cells)) as i32)
            .clamp(2, maximum);
    }
    limit(&mut v.columns, &mut v.pixel_width, 10, 1920);
    limit(&mut v.rows, &mut v.pixel_height, 20, 1080);
    v.pixel_mode = true;
    Ok(v)
}

pub fn sixel_reply(response: &[u8]) -> bool {
    let mut pos = 0;
    while let Some(found) = find(response, b"\x1b[?", pos) {
        pos = found + 1;
        let Some(end) = find(response, b"c", found + 3) else {
            continue;
        };
        if end - found > 1024 {
            continue;
        }
        let mut cur = found + 3;
        let mut first = true;
        let mut supported = false;
        while cur < end {
            let mut value: u32 = 0;
            let start = cur;
            while cur < end && response[cur].is_ascii_digit() {
                value = value
                    .saturating_mul(10)
                    .saturating_add(u32::from(response[cur] - b'0'));
                cur += 1;
            }
            if cur == start {
                break;
            }
            // The first parameter identifies the terminal, not a capability.
            supported = supported || (!first && value == 4);
            first = false;
            if cur == end {
                if supported {
                    return true;
                }
                break;
            }
            if response[cur] != b';' {
                break;
            }
            cur += 1;
        }
    }
    false
}

fn find(haystack: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    haystack
        .get(from..)?
        .windows(needle.len())
        .position(|window| window == needle)
        .map(|index| index + from)
}

struct Palette {
    levels: i32,
    grays: i32,
    colors: Vec<[i32; 3]>,
}

impl Palette {
    fn new(levels: i32, grays: i32) -> Self {
        let mut colors = Vec::with_capacity((levels * levels * levels + grays) as usize);
        for r in 0..levels {
            for g in 0..levels {
                for b in 0..levels {
                    colors.push([
                        Self::level(r, levels),
                        Self::level(g, levels),
                        Self::level(b, levels),
                    ]);
                }
            }
        }
        for i in 0..grays {
            let value = Self::gray(i, grays);
            colors.push([value, value, value]);
        }
        Self {
            levels,
            grays,
            colors,
        }
    }

    fn level(i: i32, levels: i32) -> i32 {
        (i * 255 + (levels - 1) / 2) / (levels - 1)
    }

    fn gray(i: i32, grays: i32) -> i32 {
        (i * 255 + (grays - 1) / 2) / (grays - 1)
    }

    fn index(&self, rgb: &[u8]) -> u8 {
        let r = i32::from(rgb[0]);
        let g = i32::from(rgb[1]);
        let b = i32::from(rgb[2]);
        let gray = ((r + g + b) * (self.grays - 1) + 382) / 765;
        let gray_index = self.levels * self.levels * self.levels + gray;
        if self.levels == 0 {
            return gray_index as u8;
        }
        let mut index = 0;
        let mut cube_error = 0;
        let mut gray_error = 0;
        for value in [r, g, b] {
            let step = (value * (self.levels - 1) + 127) / 255;
            index = index * self.levels + step;
            let dc = value - Self::level(step, self.levels);
            let dg = value - Self::gray(gray, self.grays);
            cube_error += dc * dc;
            gray_error += dg * dg;
        }
        if gray_error < cube_error {
            gray_index as u8
        } else {
            index as u8
        }
    }
}

fn run(out: &mut Vec<u8>, bits: u8, count: i32) {
    if count > 3 {
        out.push(b'!');
        out.extend_from_slice(count.to_string().as_bytes());
        out.push(b'?' + bits);
    } else {
        for _ in 0..count {
            out.push(b'?' + bits);
        }
    }
}

fn encode(pixels: &PixelFrame, v: &Viewport, palette: &Palette) -> Vec<u8> {
    let width = pixels.width;
    let height = pixels.height;
    let mut out = Vec::new();
    out.extend_from_slice(b"\x1b7\x1b[");
    out.extend_from_slice((v.row_offset + 1).to_string().as_bytes());
    out.extend_from_slice(b";1H\x1bP0;1;0q\"1;1;");
    out.extend_from_slice(width.to_string().as_bytes());
    out.push(b';');
    out.extend_from_slice(height.to_string().as_bytes());
    // Define a complete palette for every frame, including black margins.
    // Pb=1 preserves pixels outside the image in its final partial six-row band.
    for (i, color) in palette.colors.iter().enumerate() {
        out.push(b'#');
        out.extend_from_slice(i.to_string().as_bytes());
        out.extend_from_slice(b";2");
        for value in color {
            out.push(b';');
            out.extend_from_slice(((value * 100 + 127) / 255).to_string().as_bytes());
        }
    }
    let mut planes = vec![0u8; palette.colors.len() * width as usize];
    let mut ends = vec![0i32; palette.colors.len()];
    let mut y = 0;
    while y < height {
        planes.fill(0);
        ends.fill(0);
        for dy in 0..6.min(height - y) {
            for x in 0..width {
                let color = palette.index(&pixels.rgb[((y + dy) * width + x) as usize * 3..][..3]);
                let slot = &mut planes[color as usize * width as usize + x as usize];
                *slot |= 1 << dy;
                let end = &mut ends[color as usize];
                *end = (*end).max(x + 1);
            }
        }
        let mut first = true;
        for (color, end) in ends.iter().enumerate() {
            if *end == 0 {
                continue;
            }
            if !first {
                out.push(b'$'); // Return to the left edge without advancing the band.
            }
            first = false;
            out.push(b'#');
            out.extend_from_slice(color.to_string().as_bytes());
            let plane = &planes[color * width as usize..];
            let mut x = 0;
            while x < *end {
                let mut stop = x + 1;
                while stop < *end && plane[stop as usize] == plane[x as usize] {
                    stop += 1;
                }
                run(&mut out, plane[x as usize], stop - x);
                x = stop;
            }
            if out.len() > BUDGET {
                return Vec::new();
            }
        }
        if y + 6 < height {
            out.push(b'-');
        }
        y += 6;
    }
    out.extend_from_slice(b"\x1b\\\x1b8");
    out
}

pub fn sixel(frame: &DecodedFrame, viewport: &Viewport) -> Result<Vec<u8>, &'static str> {
    let v = sixel_viewport(*viewport)?;
    let pixels = image_pixels(frame, &v)?;
    // Sixel cannot scale a smaller bitmap to a cell placement. Reduce color
    // detail on high-entropy frames instead of shrinking or misplacing them.
    for (levels, grays) in [(6, 32), (3, 16), (2, 8), (0, 4)] {
        let out = encode(&pixels, &v, &Palette::new(levels, grays));
        if !out.is_empty() {
            return Ok(out);
        }
    }
    // Four planes at 1920 x 1080 always fit the budget above.
    Err("Sixel output budget exceeded")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame() -> DecodedFrame {
        let (width, height) = (16u32, 16u32);
        DecodedFrame {
            width,
            height,
            nv12: (0..width as usize * height as usize * 3 / 2)
                .map(|i| i as u8)
                .collect(),
        }
    }

    #[test]
    fn limits_the_cell_viewport() {
        let v = sixel_viewport(Viewport {
            columns: 10,
            rows: 5,
            ..Viewport::default()
        })
        .unwrap();
        assert!(v.pixel_mode);
        assert_eq!((v.columns, v.rows), (10, 5));
        assert_eq!((v.pixel_width, v.pixel_height), (100, 100));
        assert_eq!(
            sixel_viewport(Viewport {
                columns: 0,
                ..Viewport::default()
            })
            .unwrap_err(),
            "invalid Sixel viewport"
        );
        let wide = sixel_viewport(Viewport {
            columns: 200,
            pixel_width: 100,
            ..Viewport::default()
        })
        .unwrap();
        assert!(wide.columns <= 200);
        assert!(wide.pixel_width <= 1920);
    }

    #[test]
    fn detects_sixel_capability_replies() {
        assert!(sixel_reply(b"\x1b[?62;4c"));
        assert!(sixel_reply(b"\x1b[?1;2;4c"));
        assert!(!sixel_reply(b"\x1b[?4c"));
        assert!(!sixel_reply(b"\x1b[?62;1c"));
        assert!(!sixel_reply(b"\x1b[?62;4"));
        assert!(!sixel_reply(b"no reply"));
    }

    #[test]
    fn encodes_a_complete_image() {
        let out = sixel(
            &frame(),
            &Viewport {
                columns: 4,
                rows: 2,
                ..Viewport::default()
            },
        )
        .unwrap();
        assert!(out.starts_with(b"\x1b7\x1b[1;1H\x1bP0;1;0q\"1;1;"));
        assert!(out.ends_with(b"\x1b\\\x1b8"));
        assert!(out.windows(2).any(|window| window == b"#0"));
    }

    #[test]
    fn rejects_invalid_frames() {
        let mut frame = frame();
        frame.nv12.truncate(10);
        assert_eq!(
            sixel(&frame, &Viewport::default()).unwrap_err(),
            "invalid frame or viewport"
        );
    }
}
