//! Process-wide cursor state, from `apps/desktop/src/common/shared_cursor_state.*`.
//!
//! The capture side publishes a generation-tagged snapshot; the GUI copies it
//! without holding the capture lock. A cleared state stays unavailable until
//! the next publish.

use std::sync::{Arc, Mutex, OnceLock};

use cacrremote_wire::cursor::{
    CapturedCursorImage, CursorHiddenReason, CursorRenderMode, RemoteCursorShape,
};

#[derive(Clone, Debug)]
pub struct SharedCursorState {
    pub generation: u64,
    pub visible: bool,
    pub bitmap: Option<Arc<CapturedCursorImage>>,
    pub shape: RemoteCursorShape,
    pub render_mode: CursorRenderMode,
    pub hidden_reason: CursorHiddenReason,
}

impl Default for SharedCursorState {
    fn default() -> Self {
        Self {
            generation: 0,
            visible: false,
            bitmap: None,
            shape: RemoteCursorShape::None,
            render_mode: CursorRenderMode::Unknown,
            hidden_reason: CursorHiddenReason::SamplingFailed,
        }
    }
}

struct Shared {
    state: SharedCursorState,
    available: bool,
}

fn shared() -> &'static Mutex<Shared> {
    static SHARED: OnceLock<Mutex<Shared>> = OnceLock::new();
    SHARED.get_or_init(|| {
        Mutex::new(Shared {
            state: SharedCursorState::default(),
            available: false,
        })
    })
}

fn lock() -> std::sync::MutexGuard<'static, Shared> {
    // INFALLIBLE: no code panics while holding this lock.
    shared()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

pub fn publish_shared_cursor_state(
    mode: CursorRenderMode,
    shape: RemoteCursorShape,
    bitmap: Option<Arc<CapturedCursorImage>>,
) {
    let mut shared = lock();
    shared.state.generation += 1;
    shared.state.visible = mode == CursorRenderMode::Separate;
    shared.state.bitmap = bitmap;
    shared.state.shape = if shared.state.visible {
        shape
    } else {
        RemoteCursorShape::None
    };
    shared.state.render_mode = mode;
    shared.state.hidden_reason = match mode {
        CursorRenderMode::Hidden => CursorHiddenReason::SystemHidden,
        CursorRenderMode::Unknown => CursorHiddenReason::SamplingFailed,
        _ => CursorHiddenReason::Unspecified,
    };
    shared.available = true;
}

pub fn shared_cursor_state() -> Option<SharedCursorState> {
    let shared = lock();
    shared.available.then(|| shared.state.clone())
}

pub fn clear_shared_cursor_state() {
    let mut shared = lock();
    shared.state.generation += 1;
    shared.state.visible = false;
    shared.state.bitmap = None;
    shared.state.shape = RemoteCursorShape::None;
    shared.state.render_mode = CursorRenderMode::Unknown;
    shared.state.hidden_reason = CursorHiddenReason::SamplingFailed;
    shared.available = false;
}

#[cfg(test)]
mod tests {
    use super::*;

    // The state is process-wide; keep these cases in one test so they do not
    // race each other in the parallel test runner.
    #[test]
    fn publishing_clearing_and_republishing() {
        assert!(shared_cursor_state().is_none());

        let bitmap = Arc::new(CapturedCursorImage {
            width: 2,
            height: 2,
            hotspot_x: 0,
            hotspot_y: 0,
            scale_factor: 1.0,
            rgba: vec![255; 16],
        });
        publish_shared_cursor_state(
            CursorRenderMode::Separate,
            RemoteCursorShape::Pointer,
            Some(bitmap.clone()),
        );
        let state = shared_cursor_state().expect("published");
        assert!(state.visible);
        assert_eq!(state.shape, RemoteCursorShape::Pointer);
        assert_eq!(state.render_mode, CursorRenderMode::Separate);
        assert_eq!(state.hidden_reason, CursorHiddenReason::Unspecified);
        assert_eq!(state.bitmap.as_ref().map(|image| image.width), Some(2));
        assert_eq!(state.generation, 1);

        // A hidden publish keeps the bitmap reference but clears the shape.
        publish_shared_cursor_state(
            CursorRenderMode::Hidden,
            RemoteCursorShape::Text,
            Some(bitmap),
        );
        let state = shared_cursor_state().expect("published");
        assert!(!state.visible);
        assert_eq!(state.shape, RemoteCursorShape::None);
        assert_eq!(state.hidden_reason, CursorHiddenReason::SystemHidden);
        assert!(state.bitmap.is_some());
        assert_eq!(state.generation, 2);

        publish_shared_cursor_state(CursorRenderMode::Unknown, RemoteCursorShape::Wait, None);
        let state = shared_cursor_state().expect("published");
        assert_eq!(state.hidden_reason, CursorHiddenReason::SamplingFailed);
        assert_eq!(state.shape, RemoteCursorShape::None);

        clear_shared_cursor_state();
        assert!(shared_cursor_state().is_none());
        publish_shared_cursor_state(CursorRenderMode::Embedded, RemoteCursorShape::Grab, None);
        let state = shared_cursor_state().expect("republished");
        assert_eq!(state.shape, RemoteCursorShape::None);
        assert_eq!(state.hidden_reason, CursorHiddenReason::Unspecified);
        assert_eq!(state.generation, 5);
    }
}
