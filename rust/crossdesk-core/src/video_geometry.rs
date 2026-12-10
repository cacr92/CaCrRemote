//! Port of `apps/desktop/src/gui/rendering/video_geometry.h`.
//!
//! Bounds and positions use logical pixels; the right and bottom edges are
//! exclusive. Normalization maps a contained point onto the host's `0..1`
//! pointer space.

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct VideoPoint {
    pub x: f32,
    pub y: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VideoEdge {
    Left,
    Top,
    Right,
    Bottom,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct VideoBounds {
    pub left: f32,
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
}

impl VideoBounds {
    pub fn contains(&self, point: VideoPoint) -> bool {
        point.x >= self.left && point.x < self.right && point.y >= self.top && point.y < self.bottom
    }

    pub fn last_point(&self) -> VideoPoint {
        VideoPoint {
            x: next_toward(self.right, self.left),
            y: next_toward(self.bottom, self.top),
        }
    }

    pub fn clamp(&self, point: VideoPoint) -> VideoPoint {
        let last = self.last_point();
        VideoPoint {
            x: point.x.clamp(self.left, last.x),
            y: point.y.clamp(self.top, last.y),
        }
    }

    /// `None` when the point is outside the frame.
    pub fn normalize(&self, point: VideoPoint, scale_factor: f32) -> Option<VideoPoint> {
        if !self.contains(point) {
            return None;
        }
        let pixel = 1.0 / scale_factor;
        Some(VideoPoint {
            x: self.normalize_axis(point.x, self.left, self.right, pixel),
            y: self.normalize_axis(point.y, self.top, self.bottom, pixel),
        })
    }

    fn normalize_axis(&self, value: f32, first: f32, end: f32, pixel: f32) -> f32 {
        // When the video is scaled down, one local pixel can cover several
        // host pixels. Let the first and last physical pixels reach the edges.
        if end - first >= 2.0 * pixel {
            if f64::from(value) - f64::from(first) < f64::from(pixel) {
                return 0.0;
            }
            // Fractional DPI can round the pointer and the frame edge apart.
            if value >= next_toward(end - pixel, first) {
                return 1.0;
            }
        }
        (value - first) / (end - first)
    }

    pub fn offset_from_edge(
        &self,
        mut point: VideoPoint,
        edge: VideoEdge,
        outward: f32,
    ) -> VideoPoint {
        match edge {
            VideoEdge::Left => point.x = self.left - outward,
            VideoEdge::Top => point.y = self.top - outward,
            VideoEdge::Right => point.x = self.right + outward,
            VideoEdge::Bottom => point.y = self.bottom + outward,
        }
        point
    }

    pub fn has_reentered_from(&self, point: VideoPoint, edge: VideoEdge, inset: f32) -> bool {
        if !self.contains(point) {
            return false;
        }
        match edge {
            VideoEdge::Left => point.x >= self.left + inset,
            VideoEdge::Top => point.y >= self.top + inset,
            VideoEdge::Right => point.x <= self.right - inset,
            VideoEdge::Bottom => point.y <= self.bottom - inset,
        }
    }
}

/// `std::nextafter` toward `toward` (the workspace MSRV predates `next_down`).
fn next_toward(value: f32, toward: f32) -> f32 {
    if !value.is_finite() || value == toward {
        return value;
    }
    if value == 0.0 {
        return if toward > 0.0 {
            f32::from_bits(1)
        } else {
            -f32::from_bits(1)
        };
    }
    let bits = value.to_bits() as i32;
    let step = if (toward > value) == (value > 0.0) {
        1
    } else {
        -1
    };
    f32::from_bits(bits.wrapping_add(step) as u32)
}

/// The letterboxed video rectangle inside a display area.
pub fn contained_video_bounds(
    area_width: f32,
    area_height: f32,
    video_width: i32,
    video_height: i32,
) -> Option<VideoBounds> {
    if !area_width.is_finite()
        || !area_height.is_finite()
        || area_width <= 0.0
        || area_height <= 0.0
        || video_width <= 0
        || video_height <= 0
    {
        return None;
    }
    let scale = (f64::from(area_width) / f64::from(video_width))
        .min(f64::from(area_height) / f64::from(video_height));
    let width = (f64::from(video_width) * scale) as f32;
    let height = (f64::from(video_height) * scale) as f32;
    let left = (area_width - width) * 0.5;
    let top = (area_height - height) * 0.5;
    Some(VideoBounds {
        left,
        top,
        right: left + width,
        bottom: top + height,
    })
}

/// Maps a point in the display area to normalized host coordinates.
pub fn map_video_point(
    x: f32,
    y: f32,
    area_width: f32,
    area_height: f32,
    video_width: i32,
    video_height: i32,
    scale_factor: f32,
) -> Option<VideoPoint> {
    contained_video_bounds(area_width, area_height, video_width, video_height)?
        .normalize(VideoPoint { x, y }, scale_factor)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bounds(left: f32, top: f32, right: f32, bottom: f32) -> VideoBounds {
        VideoBounds {
            left,
            top,
            right,
            bottom,
        }
    }

    #[test]
    fn edges_are_exclusive_and_last_point_is_inside() {
        let frame = bounds(0.0, 0.0, 100.0, 50.0);
        assert!(frame.contains(VideoPoint { x: 0.0, y: 0.0 }));
        assert!(!frame.contains(VideoPoint { x: 100.0, y: 0.0 }));
        assert!(!frame.contains(VideoPoint { x: 0.0, y: 50.0 }));
        let last = frame.last_point();
        assert!(last.x < 100.0 && last.y < 50.0);
        assert_eq!(
            frame.clamp(VideoPoint { x: 200.0, y: -5.0 }),
            VideoPoint { x: last.x, y: 0.0 }
        );
    }

    #[test]
    fn normalization_reaches_both_edges_at_any_scale() {
        let frame = bounds(10.0, 20.0, 110.0, 70.0);
        assert_eq!(
            frame.normalize(VideoPoint { x: 10.0, y: 20.0 }, 1.0),
            Some(VideoPoint { x: 0.0, y: 0.0 })
        );
        let last = frame.last_point();
        assert_eq!(
            frame.normalize(last, 1.0),
            Some(VideoPoint { x: 1.0, y: 1.0 })
        );
        assert_eq!(frame.normalize(VideoPoint { x: 110.0, y: 20.0 }, 1.0), None);
        // One physical pixel at the edges maps to the host edge at 2x DPI.
        assert_eq!(
            frame.normalize(VideoPoint { x: 10.4, y: 69.6 }, 2.0),
            Some(VideoPoint { x: 0.0, y: 1.0 })
        );
    }

    #[test]
    fn contained_bounds_letterbox_and_reject_bad_geometry() {
        // 16:9 video in a 2:1 area: full height, centered horizontally.
        let wide = contained_video_bounds(200.0, 100.0, 1920, 1080).unwrap();
        assert_eq!((wide.top, wide.bottom), (0.0, 100.0));
        assert!((wide.left - 11.111_11).abs() < 0.001);
        assert!((wide.right - 188.888_89).abs() < 0.001);
        // 9:16 video in a 1:2 area: full width, centered vertically.
        let tall = contained_video_bounds(100.0, 200.0, 1080, 1920).unwrap();
        assert_eq!((tall.left, tall.right), (0.0, 100.0));
        assert!((tall.top - 11.111_11).abs() < 0.001);
        assert!((tall.bottom - 188.888_89).abs() < 0.001);
        assert_eq!(contained_video_bounds(0.0, 100.0, 1920, 1080), None);
        assert_eq!(contained_video_bounds(200.0, 100.0, 0, 1080), None);
        assert_eq!(contained_video_bounds(f32::NAN, 100.0, 1920, 1080), None);
    }

    #[test]
    fn edge_offsets_and_reentry() {
        let frame = bounds(0.0, 0.0, 100.0, 100.0);
        assert_eq!(
            frame.offset_from_edge(VideoPoint { x: 50.0, y: 50.0 }, VideoEdge::Right, 4.0),
            VideoPoint { x: 104.0, y: 50.0 }
        );
        assert!(frame.has_reentered_from(VideoPoint { x: 3.0, y: 50.0 }, VideoEdge::Left, 2.0));
        assert!(!frame.has_reentered_from(VideoPoint { x: 1.0, y: 50.0 }, VideoEdge::Left, 2.0));
        assert!(!frame.has_reentered_from(VideoPoint { x: 120.0, y: 50.0 }, VideoEdge::Left, 2.0));
    }

    #[test]
    fn map_video_point_normalizes_inside_the_frame_only() {
        // The area center maps to the host center inside the letterbox.
        let point = map_video_point(100.0, 50.0, 200.0, 100.0, 1920, 1080, 1.0).unwrap();
        assert!((point.x - 0.5).abs() < 1.0e-5);
        assert!((point.y - 0.5).abs() < 1.0e-5);
        assert_eq!(
            map_video_point(190.0, 50.0, 200.0, 100.0, 1920, 1080, 1.0),
            None
        );
    }
}
