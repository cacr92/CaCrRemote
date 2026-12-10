//! Port of `libs/controller/include/mobile_cursor_presentation.h`.
//!
//! Owned by one controller session. The session serializes observations and
//! input. PNG decoding happens at the platform boundary, so `store_decoded`
//! takes an already-decoded image; the cache and all policy match C++.

use std::collections::VecDeque;
use std::sync::{Arc, OnceLock};
use std::time::Instant;

use cacrremote_wire::cursor::{
    CursorPresentation, CursorRenderMode, CursorState, HostPlatform, RemoteCursorShape,
};
use cacrremote_wire::remote_action::MAX_CURSOR_IMAGE_EDGE;

/// Decoded cursor bitmap, top-down straight RGBA8888.
#[derive(Clone, Debug, PartialEq)]
pub struct CapturedCursorImage {
    pub width: u32,
    pub height: u32,
    pub hotspot_x: i32,
    pub hotspot_y: i32,
    pub scale_factor: f32,
    /// Exactly `width * height * 4` bytes for well-formed images.
    pub rgba: Vec<u8>,
}

/// Admission order follows cursor-image messages so both peers evict the same
/// entry without coupling bitmap delivery to cursor-state timing.
#[derive(Default)]
struct ImageCache {
    entries: VecDeque<(u64, Arc<CapturedCursorImage>)>,
}

impl ImageCache {
    fn find(&self, id: u64) -> Option<&Arc<CapturedCursorImage>> {
        self.entries
            .iter()
            .find(|(key, _)| *key == id)
            .map(|(_, value)| value)
    }

    fn insert(&mut self, id: u64, value: Arc<CapturedCursorImage>) {
        if let Some(index) = self.entries.iter().position(|(key, _)| *key == id) {
            self.entries.remove(index);
        }
        self.entries.push_front((id, value));
        if self.entries.len() > 64 {
            self.entries.pop_back();
        }
    }
}

pub struct MobileCursorPresentation {
    pub platform: HostPlatform,
    policy: CursorPresentation,
    last_state: CursorState,
    images: ImageCache,
    sequence: Option<u32>,
    embedded: bool,
}

impl Default for MobileCursorPresentation {
    fn default() -> Self {
        Self::new()
    }
}

impl MobileCursorPresentation {
    pub fn new() -> Self {
        Self {
            platform: HostPlatform::Unknown,
            policy: CursorPresentation::new(),
            last_state: CursorState::default(),
            images: ImageCache::default(),
            sequence: None,
            embedded: false,
        }
    }

    /// Returns false when the state is older than one already applied. Legacy
    /// senders may leave the sequence at zero for the entire session.
    pub fn observe(&mut self, state: &CursorState) -> bool {
        self.observe_at(state, now_milliseconds())
    }

    /// The same observation with an explicit monotonic clock.
    pub fn observe_at(&mut self, state: &CursorState, now: u64) -> bool {
        let unsequenced = state.render_mode == CursorRenderMode::Legacy
            && state.seq == 0
            && self.sequence.unwrap_or(0) == 0;
        if !unsequenced {
            if let Some(sequence) = self.sequence {
                if state.seq.wrapping_sub(sequence) as i32 <= 0 {
                    return false;
                }
            }
        }
        self.sequence = Some(state.seq);
        self.last_state = *state;
        self.embedded = state.render_mode == CursorRenderMode::Embedded;
        self.policy.observe(state, now);
        true
    }

    pub fn state(&self) -> &CursorState {
        &self.last_state
    }

    /// Inserts a decoded bitmap, replacing and refreshing an existing entry.
    pub fn store_decoded(&mut self, image_id: u64, image: Arc<CapturedCursorImage>) {
        self.images.insert(image_id, image);
    }

    pub fn bitmap(&self, resolved: RemoteCursorShape) -> Option<Arc<CapturedCursorImage>> {
        if resolved == RemoteCursorShape::None
            || !self.last_state.visible
            || self.last_state.image_id == 0
            || (self.last_state.render_mode != CursorRenderMode::Separate
                && self.last_state.render_mode != CursorRenderMode::Legacy)
        {
            return None;
        }
        self.images.find(self.last_state.image_id).cloned()
    }

    /// Source pixels per mobile logical unit. Measure the painted pixels so a
    /// padded cursor and a tightly packed one have the same visible size.
    pub fn display_scale(image: &CapturedCursorImage) -> f32 {
        const VISIBLE_EDGE: f32 = 15.0;
        let mut left = image.width;
        let mut top = image.height;
        let mut right = 0;
        let mut bottom = 0;
        for y in 0..image.height {
            for x in 0..image.width {
                let alpha = image
                    .rgba
                    .get(((y * image.width + x) * 4 + 3) as usize)
                    .copied()
                    .unwrap_or(0);
                if alpha == 0 {
                    continue;
                }
                left = left.min(x);
                top = top.min(y);
                right = right.max(x + 1);
                bottom = bottom.max(y + 1);
            }
        }
        let canvas_edge = image.width.max(image.height);
        let painted_edge = if right > left {
            (right - left).max(bottom - top)
        } else {
            canvas_edge
        };
        // Bound the backing image even for a single painted pixel on a large canvas.
        (painted_edge as f32 / VISIBLE_EDGE).max(canvas_edge as f32 / MAX_CURSOR_IMAGE_EDGE as f32)
    }

    pub fn note_input(&mut self) {
        self.policy.note_input(now_milliseconds());
    }

    pub fn note_input_at(&mut self, now: u64) {
        self.policy.note_input(now);
    }

    pub fn shape(&mut self) -> RemoteCursorShape {
        if self.embedded {
            RemoteCursorShape::None
        } else {
            self.policy.resolve(now_milliseconds(), self.platform)
        }
    }

    pub fn shape_at(&mut self, now: u64) -> RemoteCursorShape {
        if self.embedded {
            RemoteCursorShape::None
        } else {
            self.policy.resolve(now, self.platform)
        }
    }
}

/// Monotonic milliseconds, like the C++ `steady_clock` mapping.
fn now_milliseconds() -> u64 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_millis() as u64
}

#[cfg(test)]
mod tests {
    use super::*;
    use cacrremote_wire::cursor::CursorHiddenReason;

    fn image(width: u32, height: u32, rgba: Vec<u8>) -> Arc<CapturedCursorImage> {
        Arc::new(CapturedCursorImage {
            width,
            height,
            hotspot_x: 0,
            hotspot_y: 0,
            scale_factor: 1.0,
            rgba,
        })
    }

    fn opaque(width: u32, height: u32) -> Vec<u8> {
        vec![255; (width * height * 4) as usize]
    }

    #[test]
    fn accepts_the_first_legacy_sample_without_a_sequence() {
        let mut presentation = MobileCursorPresentation::new();
        let state = CursorState {
            render_mode: CursorRenderMode::Legacy,
            ..CursorState::default()
        };
        assert!(presentation.observe(&state));
        assert!(presentation.observe(&state));
    }

    #[test]
    fn rejects_stale_sequences() {
        let mut presentation = MobileCursorPresentation::new();
        let mut state = CursorState {
            render_mode: CursorRenderMode::Separate,
            seq: 5,
            ..CursorState::default()
        };
        assert!(presentation.observe(&state));
        state.seq = 5;
        assert!(!presentation.observe(&state));
        state.seq = 4;
        assert!(!presentation.observe(&state));
        state.seq = 6;
        assert!(presentation.observe(&state));
    }

    #[test]
    fn returns_stored_bitmaps_only_for_visible_separate_cursors() {
        let mut presentation = MobileCursorPresentation::new();
        let mut state = CursorState {
            render_mode: CursorRenderMode::Separate,
            visible: true,
            image_id: 42,
            seq: 1,
            ..CursorState::default()
        };
        presentation.observe(&state);
        assert!(presentation.bitmap(RemoteCursorShape::Default).is_none());
        presentation.store_decoded(42, image(1, 1, opaque(1, 1)));
        assert!(presentation.bitmap(RemoteCursorShape::Default).is_some());
        assert!(presentation.bitmap(RemoteCursorShape::None).is_none());
        state.visible = false;
        state.seq = 2;
        presentation.observe(&state);
        assert!(presentation.bitmap(RemoteCursorShape::Default).is_none());
    }

    #[test]
    fn evicts_the_oldest_of_sixty_five_images() {
        let mut presentation = MobileCursorPresentation::new();
        let mut state = CursorState {
            render_mode: CursorRenderMode::Separate,
            visible: true,
            seq: 1,
            image_id: 1,
            ..CursorState::default()
        };
        presentation.observe(&state);
        for id in 1..=65 {
            presentation.store_decoded(id, image(1, 1, opaque(1, 1)));
        }
        assert!(presentation.bitmap(RemoteCursorShape::Default).is_none());
        state.image_id = 2;
        state.seq = 2;
        presentation.observe(&state);
        assert!(presentation.bitmap(RemoteCursorShape::Default).is_some());
    }

    #[test]
    fn display_scale_uses_painted_and_canvas_edges() {
        let full = image(16, 16, opaque(16, 16));
        assert!((MobileCursorPresentation::display_scale(&full) - 16.0 / 15.0).abs() < 1e-6);

        let mut single = vec![0; 256 * 256 * 4];
        single[3] = 255;
        let single = image(256, 256, single);
        assert_eq!(MobileCursorPresentation::display_scale(&single), 1.0);

        let mut padded = vec![0; 32 * 32 * 4];
        for y in 0..15 {
            for x in 0..15 {
                padded[((y * 32 + x) * 4 + 3) as usize] = 255;
            }
        }
        let padded = image(32, 32, padded);
        assert_eq!(MobileCursorPresentation::display_scale(&padded), 1.0);
    }

    #[test]
    fn embedded_cursors_never_resolve_to_a_shape() {
        let mut presentation = MobileCursorPresentation::new();
        let state = CursorState {
            render_mode: CursorRenderMode::Embedded,
            ..CursorState::default()
        };
        presentation.observe(&state);
        assert_eq!(presentation.shape(), RemoteCursorShape::None);
        assert_eq!(
            presentation.state().hidden_reason,
            CursorHiddenReason::Unspecified
        );
    }
}
