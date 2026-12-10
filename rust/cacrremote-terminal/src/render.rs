//! Port of `libs/terminal/src/terminal_renderer.cpp` (layout and ANSI output).

use crate::{AnsiDetail, Viewport};

/// Decoded NV12 picture, mirroring `cacrremote::DecodedFrame`'s fields used here.
#[derive(Clone, Debug, Default)]
pub struct DecodedFrame {
    pub width: u32,
    pub height: u32,
    pub nv12: Vec<u8>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cell {
    pub top: u32,
    pub bottom: u32,
    pub glyph: u32,
}

impl Default for Cell {
    fn default() -> Self {
        Self {
            top: 0,
            bottom: 0,
            glyph: 0x2580,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Grid {
    pub viewport: Viewport,
    pub content: Rect,
    pub cells: Vec<Cell>,
    pub source: Rect,
    pub source_width: u32,
    pub source_height: u32,
    pub samples_x: i32,
    pub samples_y: i32,
}

#[derive(Clone, Debug, Default)]
pub struct PixelFrame {
    pub width: i32,
    pub height: i32,
    pub rgb: Vec<u8>,
}

const INVALID: &str = "invalid frame or viewport";

pub fn fit(w: i32, h: i32, cols: i32, rows: i32, aspect: f64) -> Rect {
    if w <= 0 || h <= 0 || cols <= 0 || rows <= 0 || !aspect.is_finite() || aspect <= 0.0 {
        return Rect::default();
    }
    let scale = (f64::from(cols) * aspect / f64::from(w)).min(f64::from(rows) / f64::from(h));
    let cw = (f64::from(w) * scale / aspect) as i32;
    let ch = (f64::from(h) * scale) as i32;
    let cw = cw.max(1).min(cols);
    let ch = ch.max(1).min(rows);
    Rect {
        x: (cols - cw) / 2,
        y: (rows - ch) / 2,
        width: cw,
        height: ch,
    }
}

fn pixel(f: &DecodedFrame, x: i32, y: i32) -> u32 {
    let width = f.width as usize;
    let offset = width * f.height as usize + (y / 2) as usize * width + (x & !1) as usize;
    let yy = (i32::from(f.nv12[y as usize * width + x as usize]) - 16).max(0);
    let u = i32::from(f.nv12[offset]) - 128;
    let v = i32::from(f.nv12[offset + 1]) - 128;
    let clamp = |n: i32| n.clamp(0, 255) as u32;
    (clamp((298 * yy + 409 * v + 128) >> 8) << 16)
        | (clamp((298 * yy - 100 * u - 208 * v + 128) >> 8) << 8)
        | clamp((298 * yy + 516 * u + 128) >> 8)
}

fn validate_size(width: u32, height: u32, v: &Viewport) -> Result<(), &'static str> {
    if v.columns < 1
        || v.rows < 1
        || v.columns > 240
        || v.rows > 100
        || v.row_offset < 0
        || v.row_offset > 100
        || !v.cell_aspect.is_finite()
        || v.cell_aspect < 0.2
        || v.cell_aspect > 2.0
        || !v.zoom.is_finite()
        || v.zoom < 1.0
        || v.zoom > 32.0
        || !v.center_x.is_finite()
        || !v.center_y.is_finite()
        || v.center_x < 0.0
        || v.center_x > 1.0
        || v.center_y < 0.0
        || v.center_y > 1.0
        || width == 0
        || height == 0
        || width > 8192
        || height > 8192
        || width & 1 != 0
        || height & 1 != 0
        || width as usize * height as usize > 16_777_216
    {
        return Err(INVALID);
    }
    Ok(())
}

pub(crate) fn validate_frame(f: &DecodedFrame, v: &Viewport) -> Result<(), &'static str> {
    validate_size(f.width, f.height, v)?;
    if f.nv12.len() < f.width as usize * f.height as usize * 3 / 2 {
        return Err(INVALID);
    }
    Ok(())
}

pub(crate) fn crop(source_width: u32, source_height: u32, v: &Viewport) -> Rect {
    let mut width = f64::from(source_width);
    let mut height = f64::from(source_height);
    if v.native {
        let sx = if v.utf8 && v.detail == AnsiDetail::Quadrant {
            2
        } else {
            1
        };
        let sy = if v.utf8 { 2 } else { 1 };
        let ow = if v.pixel_mode {
            (if v.pixel_width > 0 {
                v.pixel_width
            } else {
                v.columns * 10
            })
            .clamp(2, 1920)
        } else {
            v.columns * sx
        };
        let oh = if v.pixel_mode {
            (if v.pixel_height > 0 {
                v.pixel_height
            } else {
                v.rows * 20
            })
            .clamp(2, 1080)
        } else {
            v.rows * sy
        };
        let aspect = f64::from(v.columns) * v.cell_aspect * f64::from(oh)
            / (f64::from(v.rows) * f64::from(ow));
        // Fit square source pixels into non-square character samples without
        // downsampling either dimension. Native mode may show a small crop.
        width = width.min((f64::from(ow) * aspect.min(1.0)).floor());
        height = height.min((f64::from(oh) * (1.0 / aspect).min(1.0)).floor());
    }
    let w = ((width / v.zoom) as i32).max(1);
    let h = ((height / v.zoom) as i32).max(1);
    let x = (v.center_x * f64::from(source_width) - f64::from(w) * 0.5) as i32;
    let y = (v.center_y * f64::from(source_height) - f64::from(h) * 0.5) as i32;
    Rect {
        x: x.clamp(0, source_width as i32 - w),
        y: y.clamp(0, source_height as i32 - h),
        width: w,
        height: h,
    }
}

// Area resampling integrates the entire source footprint. Thin lines cannot
// disappear merely because a nearest-neighbour sample landed beside them.
pub(crate) fn sample(f: &DecodedFrame, x0: f64, y0: f64, x1: f64, y1: f64) -> u32 {
    let mut sums = [0.0f64; 3];
    let mut weight = 0.0f64;
    let mut y = y0.floor() as i32;
    while y < (f.height as i32).min(y1.ceil() as i32) {
        let wy = y1.min(f64::from(y + 1)) - y0.max(f64::from(y));
        let mut x = x0.floor() as i32;
        while x < (f.width as i32).min(x1.ceil() as i32) {
            let w = wy * (x1.min(f64::from(x + 1)) - x0.max(f64::from(x)));
            let c = pixel(f, x.max(0), y.max(0));
            sums[0] += f64::from(c >> 16) * w;
            sums[1] += f64::from((c >> 8) & 255) * w;
            sums[2] += f64::from(c & 255) * w;
            weight += w;
            x += 1;
        }
        y += 1;
    }
    if weight <= 0.0 {
        return 0;
    }
    let round = |i: usize| (sums[i] / weight).round().clamp(0.0, 255.0) as u32;
    (round(0) << 16) | (round(1) << 8) | round(2)
}

type QuadrantPixels = [u32; 4];

#[derive(Clone, Copy, Debug, Default)]
struct QuadrantEdge {
    weight: f64,
    error: [f64; 3],
}

type QuadrantEdges = [QuadrantEdge; 4];

#[derive(Clone, Copy, Debug, Default)]
struct QuadrantFit {
    cell: Cell,
    pixels: QuadrantPixels,
    error: f64,
}

fn channel(color: u32, index: i32) -> i32 {
    ((color >> (16 - 8 * index)) & 255) as i32
}

// Seven partitions suffice; their complements produce the same pixel colours.
const QUADRANT_GLYPHS: [u32; 8] = [0x20, 0x2598, 0x259D, 0x2580, 0x2596, 0x258C, 0x259E, 0x259B];

fn quadrant(pixels: &QuadrantPixels) -> QuadrantFit {
    let mut channels = [[0i32; 3]; 4];
    let mut total = [0i32; 3];
    let mut squares = 0i32;
    let mut mean = 0u32;
    let mut flat = true;
    for c in 0..3i32 {
        let mut lo = 255;
        let mut hi = 0;
        for (i, pixel) in pixels.iter().enumerate() {
            let value = channel(*pixel, c);
            channels[i][c as usize] = value;
            lo = lo.min(value);
            hi = hi.max(value);
            total[c as usize] += value;
            squares += value * value;
        }
        // Keep the per-channel threshold small to retain faint/coloured detail
        // above this range, rather than judging flatness by average luminance.
        flat = flat && hi - lo <= 6;
        mean |= (((total[c as usize] + 2) / 4) as u32) << (16 - 8 * c);
    }
    if flat {
        let mut fit = QuadrantFit {
            cell: Cell {
                top: mean,
                bottom: mean,
                glyph: 0x20,
            },
            pixels: [mean; 4],
            error: f64::from(squares),
        };
        for c in 0..3 {
            let value = channel(mean, c);
            fit.error += f64::from(4 * value * value - 2 * value * total[c as usize]);
        }
        return fit;
    }
    // Reuse subset sums. Integer rounded means and sum-of-squares give exactly
    // the original RGB squared error without rescanning four pixels per mask.
    const COUNTS: [i32; 8] = [0, 1, 1, 2, 1, 2, 2, 3];
    let mut sums = [[0i32; 3]; 8];
    let mut best = QuadrantFit::default();
    let mut best_error = i32::MAX;
    let mut best_mask = 0usize;
    for mask in 1..8usize {
        let bit = if mask & 1 != 0 {
            0
        } else if mask & 2 != 0 {
            1
        } else {
            2
        };
        let rest = mask & (mask - 1);
        let count = COUNTS[mask];
        let mut fg = 0u32;
        let mut bg = 0u32;
        let mut error = squares;
        for c in 0..3usize {
            let sum = sums[rest][c] + channels[bit][c];
            sums[mask][c] = sum;
            let front = (sum + count / 2) / count;
            let back = (total[c] - sum + (4 - count) / 2) / (4 - count);
            fg |= (front as u32) << (16 - 8 * c as i32);
            bg |= (back as u32) << (16 - 8 * c as i32);
            error += count * front * front - 2 * front * sum + (4 - count) * back * back
                - 2 * back * (total[c] - sum);
        }
        if error < best_error {
            best_error = error;
            best_mask = mask;
            best.cell = Cell {
                top: fg,
                bottom: bg,
                glyph: QUADRANT_GLYPHS[mask],
            };
        }
    }
    best.error = f64::from(best_error);
    for (i, slot) in best.pixels.iter_mut().enumerate() {
        *slot = if (best_mask >> i) & 1 != 0 {
            best.cell.top
        } else {
            best.cell.bottom
        };
    }
    if best.cell.top == best.cell.bottom {
        best.cell.glyph = 0x20;
    }
    best
}

fn refine_quadrant(
    pixels: &QuadrantPixels,
    edges: &QuadrantEdges,
    initial: &QuadrantFit,
) -> QuadrantFit {
    let mut channels = [[0i32; 3]; 4];
    let mut weighted = [[0.0f64; 3]; 4];
    for i in 0..4 {
        for c in 0..3 {
            channels[i][c] = channel(pixels[i], c as i32);
            weighted[i][c] =
                (1.0 + edges[i].weight) * f64::from(channels[i][c]) + edges[i].error[c];
        }
    }
    let score = |fit: &QuadrantFit| {
        let mut value = fit.error;
        for i in 0..4 {
            for c in 0..3 {
                let d = f64::from(channel(fit.pixels[i], c as i32) - channels[i][c]);
                // Match neighbouring quantization errors, preserving the source
                // gradient. The neighbour-only constant does not affect selection.
                value += edges[i].weight * d * d - 2.0 * edges[i].error[c] * d;
            }
        }
        value
    };
    let mut best = *initial;
    let mut best_score = score(&best);
    let max_error = initial.error + (48.0f64).min(initial.error * 0.05);
    for mask in 1..8usize {
        let mut sums = [[0.0f64; 3]; 2];
        let mut weights = [0.0f64; 2];
        for i in 0..4 {
            let g = (mask >> i) & 1;
            let weight = 1.0 + edges[i].weight;
            weights[g] += weight;
            for c in 0..3 {
                sums[g][c] += weighted[i][c];
            }
        }
        let mut colors = [0u32; 2];
        for (g, weight) in weights.iter().enumerate() {
            for (c, sum) in sums[g].iter_mut().enumerate() {
                let value = (*sum / weight).round().clamp(0.0, 255.0);
                *sum = value;
                colors[g] |= (value as u32) << (16 - 8 * c as i32);
            }
        }
        let mut fit = QuadrantFit {
            cell: Cell {
                top: colors[1],
                bottom: colors[0],
                glyph: QUADRANT_GLYPHS[mask],
            },
            pixels: [0; 4],
            error: 0.0,
        };
        for i in 0..4 {
            fit.pixels[i] = colors[(mask >> i) & 1];
            for (c, value) in channels[i].iter().enumerate() {
                let d = f64::from(*value - channel(fit.pixels[i], c as i32));
                fit.error += d * d;
            }
        }
        // Limit the cost of continuity to 5% of the independent fit's error,
        // capped at 2 RGB levels RMS over the cell's twelve channel samples.
        if fit.error > max_error {
            continue;
        }
        let value = score(&fit);
        if value < best_score {
            best_score = value;
            best = fit;
        }
    }
    if best.cell.top == best.cell.bottom {
        best.cell.glyph = 0x20;
    }
    best
}

fn append_utf8(out: &mut Vec<u8>, c: u32) {
    if c < 128 {
        out.push(c as u8);
    } else if c < 2048 {
        out.push(0xc0 | (c >> 6) as u8);
        out.push(0x80 | (c & 63) as u8);
    } else {
        out.push(0xe0 | (c >> 12) as u8);
        out.push(0x80 | ((c >> 6) & 63) as u8);
        out.push(0x80 | (c & 63) as u8);
    }
}

fn append_number(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(value.to_string().as_bytes());
}

pub fn layout_frame(frame: &DecodedFrame, viewport: Viewport) -> Result<Grid, &'static str> {
    validate_frame(frame, &viewport)?;
    layout(frame.width, frame.height, viewport)
}

pub fn layout(width: u32, height: u32, viewport: Viewport) -> Result<Grid, &'static str> {
    validate_size(width, height, &viewport)?;
    let v = viewport;
    let sx = if v.utf8 && v.detail == AnsiDetail::Quadrant {
        2
    } else {
        1
    };
    let sy = if v.utf8 { 2 } else { 1 };
    let source = crop(width, height, &v);
    Ok(Grid {
        content: fit(
            source.width,
            source.height,
            v.columns * sx,
            v.rows * sy,
            v.cell_aspect * f64::from(sy) / f64::from(sx),
        ),
        viewport: v,
        cells: Vec::new(),
        source,
        source_width: width,
        source_height: height,
        samples_x: sx,
        samples_y: sy,
    })
}

pub fn convert(frame: &DecodedFrame, viewport: Viewport) -> Result<Grid, &'static str> {
    let mut g = layout_frame(frame, viewport)?;
    let source = g.source;
    let sx = g.samples_x;
    let sy = g.samples_y;
    let columns = g.viewport.columns;
    let rows = g.viewport.rows;
    g.cells = vec![Cell::default(); (columns * rows) as usize];
    let mut samples = vec![[0u32; 4]; if sx == 2 { g.cells.len() } else { 0 }];
    let mut fits = vec![QuadrantFit::default(); samples.len()];
    let pixel_at = |x: i32, y: i32| {
        let r = g.content;
        if x < r.x || y < r.y || x >= r.x + r.width || y >= r.y + r.height {
            return 0;
        }
        let x0 =
            f64::from(source.x) + f64::from(x - r.x) * f64::from(source.width) / f64::from(r.width);
        let y0 = f64::from(source.y)
            + f64::from(y - r.y) * f64::from(source.height) / f64::from(r.height);
        sample(
            frame,
            x0,
            y0,
            x0 + f64::from(source.width) / f64::from(r.width),
            y0 + f64::from(source.height) / f64::from(r.height),
        )
    };
    for y in 0..rows {
        for x in 0..columns {
            let index = (y * columns + x) as usize;
            if sx == 2 {
                samples[index] = [
                    pixel_at(x * 2, y * 2),
                    pixel_at(x * 2 + 1, y * 2),
                    pixel_at(x * 2, y * 2 + 1),
                    pixel_at(x * 2 + 1, y * 2 + 1),
                ];
                fits[index] = quadrant(&samples[index]);
                g.cells[index] = fits[index].cell;
            } else {
                let top = pixel_at(x, y * sy);
                g.cells[index] = Cell {
                    top,
                    bottom: if sy == 1 {
                        top
                    } else {
                        pixel_at(x, y * sy + sy - 1)
                    },
                    glyph: 0x2580,
                };
            }
        }
    }
    // Read only independent fits so refinement has no left-to-right/top-to-bottom
    // feedback, and a changed cell cannot propagate through the entire frame.
    if sx == 2 {
        for y in 0..rows {
            for x in 0..columns {
                let index = (y * columns + x) as usize;
                if fits[index].cell.glyph == 0x20 || fits[index].error == 0.0 {
                    continue;
                }
                let mut edges = [QuadrantEdge::default(); 4];
                let mut edge = |i: usize, neighbour: usize, j: usize| {
                    let mut contrast = 0;
                    for c in 0..3 {
                        contrast = contrast.max(
                            (channel(samples[index][i], c) - channel(samples[neighbour][j], c))
                                .abs(),
                        );
                    }
                    // Fade out across real edges instead of smoothing text into its
                    // background. Equal source colours receive the strongest constraint.
                    let strength = (1.0 - f64::from(contrast) / 24.0).max(0.0);
                    let weight = 0.35 * strength * strength;
                    edges[i].weight += weight;
                    for (c, error) in edges[i].error.iter_mut().enumerate() {
                        *error += weight
                            * f64::from(
                                channel(fits[neighbour].pixels[j], c as i32)
                                    - channel(samples[neighbour][j], c as i32),
                            );
                    }
                };
                if x > 0 {
                    edge(0, index - 1, 1);
                    edge(2, index - 1, 3);
                }
                if x + 1 < columns {
                    edge(1, index + 1, 0);
                    edge(3, index + 1, 2);
                }
                if y > 0 {
                    edge(0, index - columns as usize, 2);
                    edge(1, index - columns as usize, 3);
                }
                if y + 1 < rows {
                    edge(2, index + columns as usize, 0);
                    edge(3, index + columns as usize, 1);
                }
                let total: f64 = edges.iter().map(|e| e.weight).sum();
                if total > 0.0 {
                    g.cells[index] = refine_quadrant(&samples[index], &edges, &fits[index]).cell;
                }
            }
        }
    }
    Ok(g)
}

pub fn map_pointer(g: &Grid, x: i32, y: i32) -> Option<(f32, f32)> {
    let x = x * g.samples_x;
    let y = (y - g.viewport.row_offset) * g.samples_y;
    let r = g.content;
    if r.width == 0
        || r.height == 0
        || g.source_width == 0
        || g.source_height == 0
        || x < r.x
        || y < r.y
        || x >= r.x + r.width
        || y >= r.y + r.height
    {
        return None;
    }
    let fx = (x - r.x) as f32 / (r.width - 1).max(1) as f32;
    let fy = (y - r.y) as f32 / (r.height - 1).max(1) as f32;
    Some((
        (g.source.x as f32 + fx * (g.source.width - 1).max(0) as f32)
            / (g.source_width - 1).max(1) as f32,
        (g.source.y as f32 + fy * (g.source.height - 1).max(0) as f32)
            / (g.source_height - 1).max(1) as f32,
    ))
}

fn terminal_color(c: u32, depth: i32) -> u32 {
    let r = (c >> 16) as i32;
    let g = ((c >> 8) & 255) as i32;
    let b = (c & 255) as i32;
    if depth == 24 {
        return c;
    }
    if depth == 256 {
        const LEVELS: [i32; 6] = [0, 95, 135, 175, 215, 255];
        let index = |value: i32| {
            let mut best = 0;
            for (i, level) in LEVELS.iter().enumerate().skip(1) {
                if (*level - value).abs() < (LEVELS[best] - value).abs() {
                    best = i;
                }
            }
            best
        };
        let (ri, gi, bi) = (index(r), index(g), index(b));
        let cube = (r - LEVELS[ri]) * (r - LEVELS[ri])
            + (g - LEVELS[gi]) * (g - LEVELS[gi])
            + (b - LEVELS[bi]) * (b - LEVELS[bi]);
        let gray = (((f64::from(r + g + b) / 3.0) - 8.0) / 10.0)
            .round()
            .clamp(0.0, 23.0) as i32;
        let gv = 8 + 10 * gray;
        let gray_error = (r - gv) * (r - gv) + (g - gv) * (g - gv) + (b - gv) * (b - gv);
        return if gray_error < cube {
            232 + gray as u32
        } else {
            16 + 36 * ri as u32 + 6 * gi as u32 + bi as u32
        };
    }
    u32::from(r >= 128) + u32::from(g >= 128) * 2 + u32::from(b >= 128) * 4
}

fn append_color(out: &mut Vec<u8>, c: u32, fg: bool, depth: i32) {
    if depth == 24 || depth == 256 {
        out.extend_from_slice(if fg { b"\x1b[38;" } else { b"\x1b[48;" });
        if depth == 24 {
            out.extend_from_slice(b"2;");
            append_number(out, c >> 16);
            out.push(b';');
            append_number(out, (c >> 8) & 255);
            out.push(b';');
            append_number(out, c & 255);
        } else {
            out.extend_from_slice(b"5;");
            append_number(out, c);
        }
    } else {
        out.extend_from_slice(b"\x1b[");
        append_number(out, (if fg { 30 } else { 40 }) + c);
    }
    out.push(b'm');
}

#[derive(Clone, Copy)]
struct AnsiColors {
    fg: u32,
    bg: u32,
}

impl Default for AnsiColors {
    fn default() -> Self {
        Self {
            fg: u32::MAX,
            bg: u32::MAX,
        }
    }
}

fn append_cells(
    out: &mut Vec<u8>,
    g: &Grid,
    y: i32,
    begin: i32,
    end: i32,
    colors: &mut AnsiColors,
) {
    for x in begin..end {
        let c = g.cells[(y * g.viewport.columns + x) as usize];
        // Spaces need no foreground SGR. Keep backgrounds for block glyphs too,
        // since font rasterization can expose them at the cell's edges.
        if g.viewport.utf8 && c.glyph != 0x20 {
            let fg = terminal_color(c.top, g.viewport.colors);
            if colors.fg != fg {
                append_color(out, fg, true, g.viewport.colors);
                colors.fg = fg;
            }
        }
        // Track the emitted palette index so quantized colours do not resend SGR.
        let bg = terminal_color(
            if g.viewport.utf8 { c.bottom } else { c.top },
            g.viewport.colors,
        );
        if colors.bg != bg {
            append_color(out, bg, false, g.viewport.colors);
            colors.bg = bg;
        }
        append_utf8(out, if g.viewport.utf8 { c.glyph } else { 0x20 });
    }
}

fn same_terminal_cell(a: &Cell, b: &Cell, v: &Viewport) -> bool {
    if a == b {
        return true;
    }
    if !v.utf8 {
        return terminal_color(a.top, v.colors) == terminal_color(b.top, v.colors);
    }
    a.glyph == b.glyph
        && terminal_color(a.bottom, v.colors) == terminal_color(b.bottom, v.colors)
        && (a.glyph == 0x20 || terminal_color(a.top, v.colors) == terminal_color(b.top, v.colors))
}

fn append_cursor(out: &mut Vec<u8>, row: i32, column: i32) {
    out.extend_from_slice(b"\x1b[");
    append_number(out, (row + 1) as u32);
    out.push(b';');
    append_number(out, (column + 1) as u32);
    out.push(b'H');
}

pub fn lines(g: &Grid) -> Vec<Vec<u8>> {
    let mut out = Vec::with_capacity(g.viewport.rows as usize);
    for y in 0..g.viewport.rows {
        let mut line = Vec::with_capacity(g.viewport.columns as usize * 40 + 4);
        append_cells(
            &mut line,
            g,
            y,
            0,
            g.viewport.columns,
            &mut AnsiColors::default(),
        );
        line.extend_from_slice(b"\x1b[0m");
        out.push(line);
    }
    out
}

pub fn difference(g: &Grid, previous: Option<&Grid>) -> Vec<u8> {
    let mut out = Vec::new();
    let mut skipped = Vec::new();
    let mut joined = Vec::new();
    let mut colors = AnsiColors::default();
    let same = previous.is_some_and(|p| {
        p.viewport.columns == g.viewport.columns
            && p.viewport.rows == g.viewport.rows
            && p.viewport.row_offset == g.viewport.row_offset
            && p.viewport.colors == g.viewport.colors
            && p.viewport.utf8 == g.viewport.utf8
            && p.cells.len() == g.cells.len()
    });
    let old = if same { previous } else { None };
    for y in 0..g.viewport.rows {
        let offset = y * g.viewport.columns;
        let unchanged = |x: i32| {
            old.is_some_and(|p| {
                same_terminal_cell(
                    &g.cells[(offset + x) as usize],
                    &p.cells[(offset + x) as usize],
                    &g.viewport,
                )
            })
        };
        let mut begin = 0;
        let mut end = g.viewport.columns;
        if same {
            while begin < end && unchanged(begin) {
                begin += 1;
            }
            while end > begin && unchanged(end - 1) {
                end -= 1;
            }
        }
        if begin == end {
            continue;
        }
        append_cursor(&mut out, g.viewport.row_offset + y, begin);
        if !same {
            append_cells(&mut out, g, y, begin, end, &mut colors);
            continue;
        }
        append_cells(&mut out, g, y, begin, begin + 1, &mut colors);
        let mut x = begin + 1;
        while x < end {
            let start = x;
            if !unchanged(x) {
                x += 1;
                while x < end && !unchanged(x) {
                    x += 1;
                }
                append_cells(&mut out, g, y, start, x, &mut colors);
                continue;
            }
            while x < end && unchanged(x) {
                x += 1;
            }
            // end already excludes the unchanged suffix, so x is a changed cell.
            // Compare actual bytes, including the next cell's SGR: crossing a short
            // gap can be cheaper than moving the cursor and restoring its colours.
            skipped.clear();
            let mut skip_colors = colors;
            append_cursor(&mut skipped, g.viewport.row_offset + y, x);
            append_cells(&mut skipped, g, y, x, x + 1, &mut skip_colors);
            joined.clear();
            let mut join_colors = colors;
            let mut gap = start;
            while gap <= x && joined.len() <= skipped.len() {
                append_cells(&mut joined, g, y, gap, gap + 1, &mut join_colors);
                gap += 1;
            }
            if joined.len() <= skipped.len() {
                out.extend_from_slice(&joined);
                colors = join_colors;
            } else {
                out.extend_from_slice(&skipped);
                colors = skip_colors;
            }
            x += 1;
        }
    }
    if !out.is_empty() {
        out.extend_from_slice(b"\x1b[0m");
    }
    out
}

pub fn base64(data: &[u8]) -> Vec<u8> {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = Vec::with_capacity(data.len().div_ceil(3) * 4);
    for (i, chunk) in data.chunks(3).enumerate() {
        let base = i * 3;
        let mut n = u32::from(chunk[0]) << 16;
        if chunk.len() > 1 {
            n |= u32::from(chunk[1]) << 8;
        }
        if chunk.len() > 2 {
            n |= u32::from(chunk[2]);
        }
        out.push(TABLE[(n >> 18) as usize]);
        out.push(TABLE[((n >> 12) & 63) as usize]);
        out.push(if base + 1 < data.len() {
            TABLE[((n >> 6) & 63) as usize]
        } else {
            b'='
        });
        out.push(if base + 2 < data.len() {
            TABLE[(n & 63) as usize]
        } else {
            b'='
        });
    }
    out
}

pub fn image_pixels(
    frame: &DecodedFrame,
    requested: &Viewport,
) -> Result<PixelFrame, &'static str> {
    let mut v = *requested;
    v.pixel_mode = true;
    validate_frame(frame, &v)?;
    let width = (if v.pixel_width > 0 {
        v.pixel_width
    } else {
        v.columns * 10
    })
    .clamp(2, 1920);
    let height = (if v.pixel_height > 0 {
        v.pixel_height
    } else {
        v.rows * 20
    })
    .clamp(2, 1080);
    let source = crop(frame.width, frame.height, &v);
    let r = fit(
        source.width,
        source.height,
        width,
        height,
        f64::from(v.columns) * v.cell_aspect * f64::from(height)
            / (f64::from(v.rows) * f64::from(width)),
    );
    let mut pixels = PixelFrame {
        width,
        height,
        rgb: vec![0; (width * height * 3) as usize],
    };
    if r.width == source.width && r.height == source.height {
        for y in 0..r.height {
            for x in 0..r.width {
                let c = pixel(frame, source.x + x, source.y + y);
                let dst = ((y + r.y) * width + x + r.x) as usize * 3;
                pixels.rgb[dst] = (c >> 16) as u8;
                pixels.rgb[dst + 1] = (c >> 8) as u8;
                pixels.rgb[dst + 2] = c as u8;
            }
        }
        return Ok(pixels);
    }
    // Separable area integration. Integer overlap weights avoid per-pixel
    // floor/ceil and repeated NV12 conversion in overlapping vertical samples.
    // Adjacent output rows can share only their boundary source row, so one
    // cached horizontal row suffices, even when upscaling.
    struct Span {
        first: i32,
        last: i32,
        begin: i32,
        end: i32,
    }
    let mut spans = Vec::with_capacity(r.width as usize);
    for x in 0..r.width {
        let begin = x * source.width;
        let end = begin + source.width;
        spans.push(Span {
            first: begin / r.width,
            last: (end + r.width - 1) / r.width,
            begin,
            end,
        });
    }
    let mut source_row = vec![0u32; source.width as usize];
    let mut horizontal = vec![0u32; (r.width * 3) as usize];
    let mut sums = vec![0u64; (r.width * 3) as usize];
    let area = u64::from(source.width as u32) * source.height as u64;
    let mut cached_y = -1;
    for y in 0..r.height {
        sums.fill(0);
        let begin = y * source.height;
        let end = begin + source.height;
        let mut sy = begin / r.height;
        while sy < (end + r.height - 1) / r.height {
            if cached_y != sy {
                for x in 0..source.width {
                    source_row[x as usize] = pixel(frame, source.x + x, source.y + sy);
                }
                horizontal.fill(0);
                for (x, span) in spans.iter().enumerate() {
                    for sx in span.first..span.last {
                        let weight =
                            span.end.min((sx + 1) * r.width) - span.begin.max(sx * r.width);
                        let c = source_row[sx as usize];
                        horizontal[x * 3] += (c >> 16) * weight as u32;
                        horizontal[x * 3 + 1] += ((c >> 8) & 255) * weight as u32;
                        horizontal[x * 3 + 2] += (c & 255) * weight as u32;
                    }
                }
                cached_y = sy;
            }
            let weight = end.min((sy + 1) * r.height) - begin.max(sy * r.height);
            for (sum, value) in sums.iter_mut().zip(&horizontal) {
                *sum += u64::from(*value) * weight as u64;
            }
            sy += 1;
        }
        let dst = ((y + r.y) * width + r.x) as usize * 3;
        for (i, sum) in sums.iter().enumerate() {
            pixels.rgb[dst + i] = ((sum + area / 2) / area) as u8;
        }
    }
    Ok(pixels)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(width: u32, height: u32, seed: u8) -> DecodedFrame {
        let size = width as usize * height as usize * 3 / 2;
        DecodedFrame {
            width,
            height,
            nv12: (0..size)
                .map(|i| (i * 37 + usize::from(seed) * 11) as u8)
                .collect(),
        }
    }

    #[test]
    fn fits_keeps_aspect_and_centers() {
        assert_eq!(
            fit(160, 90, 80, 23, 0.5),
            Rect {
                x: 0,
                y: 0,
                width: 80,
                height: 22
            }
        );
        assert_eq!(fit(0, 90, 80, 23, 0.5), Rect::default());
        let r = fit(100, 100, 40, 20, 1.0);
        assert_eq!((r.width, r.height), (20, 20));
        assert_eq!((r.x, r.y), (10, 0));
    }

    #[test]
    fn layout_crops_around_the_center() {
        let g = layout(64, 48, Viewport::default()).unwrap();
        assert_eq!(
            g.source,
            Rect {
                x: 0,
                y: 0,
                width: 64,
                height: 48
            }
        );
        assert_eq!((g.samples_x, g.samples_y), (1, 2));
        assert_eq!(g.viewport.columns, 80);
        assert_eq!(g.viewport.rows, 23);
    }

    #[test]
    fn rejects_invalid_frames_and_viewports() {
        let bad = Viewport {
            columns: 0,
            ..Viewport::default()
        };
        assert_eq!(layout(64, 48, bad).unwrap_err(), INVALID);
        let f = frame(64, 48, 1);
        let mut short = f.clone();
        short.nv12.pop();
        assert_eq!(convert(&short, Viewport::default()).unwrap_err(), INVALID);
        assert_eq!(layout(65, 48, Viewport::default()).unwrap_err(), INVALID);
    }

    #[test]
    fn converts_every_cell_and_maps_the_pointer() {
        let g = convert(&frame(64, 48, 3), Viewport::default()).unwrap();
        assert_eq!(g.cells.len(), 80 * 23);
        assert!(map_pointer(&g, 9, 0).is_some());
        assert!(map_pointer(&g, 69, 22).is_some());
        assert!(map_pointer(&g, 8, 0).is_none());
        assert!(map_pointer(&g, 0, 23).is_none());
    }

    #[test]
    fn lines_have_one_reset_per_row() {
        let g = convert(
            &frame(16, 16, 5),
            Viewport {
                columns: 8,
                rows: 4,
                ..Viewport::default()
            },
        )
        .unwrap();
        let lines = lines(&g);
        assert_eq!(lines.len(), 4);
        for line in &lines {
            assert!(line.ends_with(b"\x1b[0m"));
        }
    }

    #[test]
    fn difference_skips_unchanged_rows() {
        let g = convert(
            &frame(16, 16, 5),
            Viewport {
                columns: 8,
                rows: 4,
                ..Viewport::default()
            },
        )
        .unwrap();
        assert!(!difference(&g, None).is_empty());
        assert!(difference(&g, Some(&g)).is_empty());
    }

    #[test]
    fn image_pixels_match_the_requested_size() {
        let p = image_pixels(
            &frame(64, 48, 9),
            &Viewport {
                columns: 8,
                rows: 4,
                ..Viewport::default()
            },
        )
        .unwrap();
        assert_eq!((p.width, p.height), (80, 80));
        assert_eq!(p.rgb.len(), 80 * 80 * 3);
    }

    #[test]
    fn base64_pads_partial_groups() {
        assert_eq!(base64(b""), b"".to_vec());
        assert_eq!(base64(b"f"), b"Zg==".to_vec());
        assert_eq!(base64(b"fo"), b"Zm8=".to_vec());
        assert_eq!(base64(b"foo"), b"Zm9v".to_vec());
    }
}
