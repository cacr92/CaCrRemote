//! Serialized remote input, from
//! `apps/desktop/src/gui/features/input/remote_input_dispatcher.cpp`.
//!
//! The owner thread calls [`RemoteInputDispatcher::tick`]; MiniRTC callbacks
//! only enqueue. Failed cleanup is retried with backoff and blocks fresh input
//! from the same controller until held keys and buttons are released.

use std::collections::{HashMap, HashSet, VecDeque};
use std::time::{Duration, Instant};

use cacrremote_wire::remote_action::{KeyFlag, MouseFlag, Payload, RemoteAction};

pub const MAX_PENDING_PER_CONTROLLER: usize = 128;
const RETRY_BASE: Duration = Duration::from_millis(100);
const RETRY_MAX: Duration = Duration::from_millis(1000);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputOutcome {
    /// The native API accepted the operation.
    Applied,
    Ignored,
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PushResult {
    Queued,
    Coalesced,
    Rejected,
    Overflow,
}

pub trait InputBackend {
    fn apply(&mut self, controller: &str, action: &RemoteAction) -> InputOutcome;
    fn release(&mut self, controller: &str) -> InputOutcome;
    /// Release only the buttons in `mask` (bit 0 left, 1 right, 2 middle).
    fn release_mouse(&mut self, controller: &str, mask: u8) -> InputOutcome {
        let _ = mask;
        self.release(controller)
    }
    fn set_display(&mut self, _display: i32) {}
    fn reset_display(&mut self) -> InputOutcome {
        InputOutcome::Applied
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ItemKind {
    Input,
    Cleanup,
    ResetDisplay,
}

struct Item {
    controller: String,
    action: Option<RemoteAction>,
    queued_at: Instant,
    kind: ItemKind,
    /// Zero means full cleanup.
    mouse_mask: u8,
}

struct Retry {
    due: Instant,
    delay: Duration,
    mouse_mask: u8,
}

/// The queue fed by callbacks and drained by [`Self::tick`].
pub struct RemoteInputDispatcher<B: InputBackend> {
    backend: B,
    pending: VecDeque<Item>,
    connected: HashSet<String>,
    blocked: HashSet<String>,
    pending_counts: HashMap<String, usize>,
    last_pointer_sequence: HashMap<String, u64>,
    retries: HashMap<String, Retry>,
    last_was_retry: bool,
}

impl<B: InputBackend> RemoteInputDispatcher<B> {
    pub fn new(backend: B) -> Self {
        Self {
            backend,
            pending: VecDeque::new(),
            connected: HashSet::new(),
            blocked: HashSet::new(),
            pending_counts: HashMap::new(),
            last_pointer_sequence: HashMap::new(),
            retries: HashMap::new(),
            last_was_retry: false,
        }
    }

    pub fn backend(&self) -> &B {
        &self.backend
    }

    pub fn backend_mut(&mut self) -> &mut B {
        &mut self.backend
    }

    /// Actions the dispatcher injects locally.
    pub fn accepts(action: &RemoteAction) -> bool {
        matches!(
            action.payload,
            Payload::TouchFrame
                | Payload::Mouse(_)
                | Payload::Keyboard(_)
                | Payload::KeyboardState(_)
                | Payload::TextInput(_)
                | Payload::DisplayId(_)
                | Payload::ServiceCommand(_)
        )
    }

    pub fn connect(&mut self, controller: &str) {
        if controller.is_empty() || !self.connected.insert(controller.to_string()) {
            return;
        }
        // A new session's input must not replay an old display reset.
        self.pending
            .retain(|item| item.kind != ItemKind::ResetDisplay);
    }

    pub fn push(&mut self, controller: &str, action: RemoteAction, now: Instant) -> PushResult {
        if !Self::accepts(&action) {
            return PushResult::Rejected;
        }
        if !self.connected.contains(controller) {
            return PushResult::Rejected;
        }
        if action.pointer_sequence != 0
            && matches!(action.payload, Payload::Mouse(_))
            && is_move(&action)
        {
            let latest = self
                .last_pointer_sequence
                .entry(controller.to_string())
                .or_insert(0);
            if action.pointer_sequence <= *latest {
                return PushResult::Rejected;
            }
            *latest = action.pointer_sequence;
        }
        if is_absolute_move(&action) {
            if let Some(last) = self.pending.back_mut() {
                if last.controller == controller
                    && last.kind == ItemKind::Input
                    && last.action.as_ref().is_some_and(is_absolute_move)
                {
                    last.action = Some(action);
                    last.queued_at = now;
                    return PushResult::Coalesced;
                }
            }
        }
        let pending = self
            .pending_counts
            .entry(controller.to_string())
            .or_insert(0);
        if *pending >= MAX_PENDING_PER_CONTROLLER {
            self.queue_release(controller, now);
            return PushResult::Overflow;
        }
        *pending += 1;
        self.pending.push_back(Item {
            controller: controller.to_string(),
            action: Some(action),
            queued_at: now,
            kind: ItemKind::Input,
            mouse_mask: 0,
        });
        PushResult::Queued
    }

    pub fn disconnect(&mut self, controller: &str, now: Instant) {
        if !self.connected.remove(controller) {
            return;
        }
        self.last_pointer_sequence.remove(controller);
        self.queue_release(controller, now);
        if self.connected.is_empty() {
            self.pending
                .retain(|item| item.kind != ItemKind::ResetDisplay);
            self.pending.push_back(Item {
                controller: String::new(),
                action: None,
                queued_at: now,
                kind: ItemKind::ResetDisplay,
                mouse_mask: 0,
            });
        }
    }

    pub fn has_pending_work(&self) -> bool {
        !self.pending.is_empty() || !self.retries.is_empty()
    }

    /// Runs the next due item. Returns true when the backend was called.
    pub fn tick(&mut self, now: Instant) -> bool {
        let Some(mut item) = self.next(now) else {
            return false;
        };
        let outcome = match item.kind {
            ItemKind::ResetDisplay => self.backend.reset_display(),
            ItemKind::Input => {
                let action = item.action.as_ref().expect("input item has an action");
                self.backend.apply(&item.controller, action)
            }
            ItemKind::Cleanup => {
                if item.mouse_mask != 0 {
                    self.backend
                        .release_mouse(&item.controller, item.mouse_mask)
                } else {
                    self.backend.release(&item.controller)
                }
            }
        };
        match item.kind {
            ItemKind::Cleanup => self.complete_cleanup(&item, outcome, now),
            ItemKind::Input => {
                let action = item.action.take().expect("input item has an action");
                if outcome == InputOutcome::Failed {
                    if matches!(action.payload, Payload::TouchFrame) {
                        self.queue_release(&item.controller, now);
                    } else if let Some(mask) = mouse_up_mask(&action) {
                        self.queue_mouse_release(&item.controller, mask, now);
                    }
                }
            }
            ItemKind::ResetDisplay => {}
        }
        true
    }

    /// Disconnect every controller and drain queued cleanup.
    pub fn shutdown(&mut self, now: Instant) -> usize {
        let controllers: HashSet<String> = self
            .connected
            .iter()
            .chain(self.blocked.iter())
            .cloned()
            .chain(self.pending.iter().map(|item| item.controller.clone()))
            .filter(|controller| !controller.is_empty())
            .collect();
        self.connected.clear();
        self.pending.clear();
        self.pending_counts.clear();
        self.retries.clear();
        for controller in &controllers {
            self.blocked.insert(controller.clone());
            self.pending.push_back(Item {
                controller: controller.clone(),
                action: None,
                queued_at: now,
                kind: ItemKind::Cleanup,
                mouse_mask: 0,
            });
            self.pending_counts.insert(controller.clone(), 1);
        }
        controllers.len()
    }

    fn next(&mut self, now: Instant) -> Option<Item> {
        let due_retry = self
            .retries
            .iter()
            .filter(|(_, retry)| retry.due <= now)
            .min_by_key(|(_, retry)| retry.due)
            .map(|(controller, retry)| (controller.clone(), retry.due, retry.mouse_mask));
        let runnable = self.pending.iter().position(|item| {
            item.kind != ItemKind::Input || !self.blocked.contains(&item.controller)
        });
        if let Some((controller, due, mouse_mask)) = due_retry {
            if runnable.is_none() || !self.last_was_retry {
                self.last_was_retry = true;
                return Some(Item {
                    controller,
                    action: None,
                    queued_at: due,
                    kind: ItemKind::Cleanup,
                    mouse_mask,
                });
            }
        }
        let index = runnable?;
        self.last_was_retry = false;
        let item = self.pending.remove(index)?;
        if item.kind != ItemKind::ResetDisplay {
            let remaining = self
                .pending_counts
                .get_mut(&item.controller)
                .map(|count| {
                    *count = count.saturating_sub(1);
                    *count
                })
                .unwrap_or(0);
            if remaining == 0 {
                self.pending_counts.remove(&item.controller);
            }
        }
        Some(item)
    }

    fn queue_release(&mut self, controller: &str, now: Instant) {
        self.pending
            .retain(|item| item.controller != controller || item.kind == ItemKind::ResetDisplay);
        self.pending_counts.remove(controller);
        self.blocked.insert(controller.to_string());
        if let Some(retry) = self.retries.get_mut(controller) {
            retry.mouse_mask = 0;
        } else {
            self.pending.push_back(Item {
                controller: controller.to_string(),
                action: None,
                queued_at: now,
                kind: ItemKind::Cleanup,
                mouse_mask: 0,
            });
            self.pending_counts.insert(controller.to_string(), 1);
        }
    }

    fn queue_mouse_release(&mut self, controller: &str, mask: u8, now: Instant) {
        if !self.blocked.insert(controller.to_string()) {
            return;
        }
        self.pending.push_front(Item {
            controller: controller.to_string(),
            action: None,
            queued_at: now,
            kind: ItemKind::Cleanup,
            mouse_mask: mask,
        });
        *self
            .pending_counts
            .entry(controller.to_string())
            .or_insert(0) += 1;
    }

    fn complete_cleanup(&mut self, item: &Item, outcome: InputOutcome, now: Instant) {
        let queued_full = item.mouse_mask != 0
            && self.pending.iter().any(|queued| {
                queued.controller == item.controller
                    && queued.kind == ItemKind::Cleanup
                    && queued.mouse_mask == 0
            });
        if queued_full {
            self.retries.remove(&item.controller);
            return;
        }
        if item.mouse_mask != 0 {
            if let Some(retry) = self.retries.get(&item.controller) {
                if retry.mouse_mask == 0 {
                    if outcome == InputOutcome::Failed {
                        self.schedule_retry(&item.controller, 0, now);
                    } else if let Some(retry) = self.retries.get_mut(&item.controller) {
                        retry.due = now;
                    }
                    return;
                }
            }
        }
        self.remove_queued_cleanup(&item.controller);
        if outcome == InputOutcome::Failed {
            self.schedule_retry(&item.controller, item.mouse_mask, now);
        } else {
            self.retries.remove(&item.controller);
            self.blocked.remove(&item.controller);
        }
    }

    fn remove_queued_cleanup(&mut self, controller: &str) {
        let before = self.pending.len();
        self.pending.retain(|queued| {
            !(queued.controller == controller && queued.kind == ItemKind::Cleanup)
        });
        let removed = before - self.pending.len();
        if removed != 0 {
            let remaining = self
                .pending_counts
                .get(controller)
                .copied()
                .unwrap_or(0)
                .saturating_sub(removed);
            if remaining == 0 {
                self.pending_counts.remove(controller);
            } else {
                self.pending_counts
                    .insert(controller.to_string(), remaining);
            }
        }
    }

    fn schedule_retry(&mut self, controller: &str, mouse_mask: u8, finished: Instant) {
        let (delay, due) = match self.retries.get(controller) {
            Some(retry) => {
                let delay = (retry.delay * 2).min(RETRY_MAX);
                (delay, finished + delay)
            }
            None => (RETRY_BASE, finished + RETRY_BASE),
        };
        self.retries.insert(
            controller.to_string(),
            Retry {
                due,
                delay,
                mouse_mask,
            },
        );
        self.blocked.insert(controller.to_string());
    }
}

fn is_move(action: &RemoteAction) -> bool {
    matches!(&action.payload, Payload::Mouse(mouse) if mouse.flag == MouseFlag::Move)
}

fn is_absolute_move(action: &RemoteAction) -> bool {
    matches!(&action.payload, Payload::Mouse(mouse) if mouse.flag == MouseFlag::Move && !mouse.relative)
}

fn mouse_up_mask(action: &RemoteAction) -> Option<u8> {
    let Payload::Mouse(mouse) = &action.payload else {
        return None;
    };
    match mouse.flag {
        MouseFlag::LeftUp => Some(1),
        MouseFlag::RightUp => Some(2),
        MouseFlag::MiddleUp => Some(4),
        _ => None,
    }
}

/// A key event helper for backends that only need the last edge.
pub fn key_is_down(action: &RemoteAction) -> Option<bool> {
    match &action.payload {
        Payload::Keyboard(key) => Some(key.flag == KeyFlag::KeyDown),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cacrremote_wire::remote_action::{Key, Mouse};

    #[derive(Default)]
    struct Recorder {
        applied: Vec<String>,
        releases: Vec<(String, u8)>,
        resets: u32,
        fail_next: usize,
    }

    impl InputBackend for Recorder {
        fn apply(&mut self, controller: &str, action: &RemoteAction) -> InputOutcome {
            if self.fail_next > 0 {
                self.fail_next -= 1;
                return InputOutcome::Failed;
            }
            self.applied
                .push(format!("{controller}:{}", action.to_json()));
            InputOutcome::Applied
        }

        fn release(&mut self, controller: &str) -> InputOutcome {
            self.releases.push((controller.to_string(), 0));
            if self.fail_next > 0 {
                self.fail_next -= 1;
                return InputOutcome::Failed;
            }
            InputOutcome::Applied
        }

        fn release_mouse(&mut self, controller: &str, mask: u8) -> InputOutcome {
            self.releases.push((controller.to_string(), mask));
            if self.fail_next > 0 {
                self.fail_next -= 1;
                return InputOutcome::Failed;
            }
            InputOutcome::Applied
        }

        fn reset_display(&mut self) -> InputOutcome {
            self.resets += 1;
            InputOutcome::Applied
        }
    }

    fn mouse(flag: MouseFlag, x: f32, sequence: u64) -> RemoteAction {
        RemoteAction {
            payload: Payload::Mouse(Mouse {
                x,
                y: 0.0,
                flag,
                ..Mouse::default()
            }),
            pointer_sequence: sequence,
            ..RemoteAction::default()
        }
    }

    fn drain(dispatcher: &mut RemoteInputDispatcher<Recorder>, now: Instant) {
        for _ in 0..256 {
            if !dispatcher.tick(now) {
                break;
            }
        }
    }

    #[test]
    fn queued_input_reaches_the_backend_in_order() {
        let start = Instant::now();
        let mut dispatcher = RemoteInputDispatcher::new(Recorder::default());
        dispatcher.connect("peer");
        assert_eq!(
            dispatcher.push("peer", mouse(MouseFlag::Move, 0.1, 1), start),
            PushResult::Queued
        );
        assert_eq!(
            dispatcher.push(
                "peer",
                RemoteAction {
                    payload: Payload::Keyboard(Key::default()),
                    ..RemoteAction::default()
                },
                start
            ),
            PushResult::Queued
        );
        drain(&mut dispatcher, start);
        assert_eq!(dispatcher.backend().applied.len(), 2);
        assert!(dispatcher.backend().applied[0].contains("\"mouse\""));
        assert!(dispatcher.backend().applied[1].contains("\"keyboard\""));
    }

    #[test]
    fn repeated_and_absolute_moves_coalesce() {
        let start = Instant::now();
        let mut dispatcher = RemoteInputDispatcher::new(Recorder::default());
        dispatcher.connect("peer");
        dispatcher.push("peer", mouse(MouseFlag::Move, 0.1, 5), start);
        assert_eq!(
            dispatcher.push("peer", mouse(MouseFlag::Move, 0.9, 5), start),
            PushResult::Rejected
        );
        assert_eq!(
            dispatcher.push("peer", mouse(MouseFlag::Move, 0.9, 6), start),
            PushResult::Coalesced
        );
        drain(&mut dispatcher, start);
        assert_eq!(dispatcher.backend().applied.len(), 1);
        let applied = RemoteAction::from_json(&dispatcher.backend().applied[0]["peer:".len()..])
            .expect("recorded action");
        let Payload::Mouse(mouse) = applied.payload else {
            panic!("expected a mouse action");
        };
        assert_eq!(mouse.x, 0.9);
    }

    #[test]
    fn overflow_clears_input_and_releases_the_controller() {
        let start = Instant::now();
        let mut dispatcher = RemoteInputDispatcher::new(Recorder::default());
        dispatcher.connect("peer");
        for index in 0..MAX_PENDING_PER_CONTROLLER {
            assert_eq!(
                dispatcher.push(
                    "peer",
                    RemoteAction {
                        payload: Payload::Keyboard(Key::default()),
                        ..RemoteAction::default()
                    },
                    start
                ),
                PushResult::Queued,
                "{index}"
            );
        }
        assert_eq!(
            dispatcher.push("peer", mouse(MouseFlag::Move, 0.5, 1), start),
            PushResult::Overflow
        );
        // Fresh input waits behind the release.
        assert_eq!(
            dispatcher.push("peer", mouse(MouseFlag::Move, 0.6, 2), start),
            PushResult::Queued
        );
        drain(&mut dispatcher, start);
        assert_eq!(dispatcher.backend().releases, vec![("peer".into(), 0)]);
        assert_eq!(dispatcher.backend().applied.len(), 1);
    }

    #[test]
    fn disconnect_releases_and_resets_when_the_last_peer_leaves() {
        let start = Instant::now();
        let mut dispatcher = RemoteInputDispatcher::new(Recorder::default());
        dispatcher.connect("peer");
        dispatcher.disconnect("peer", start);
        drain(&mut dispatcher, start);
        assert_eq!(dispatcher.backend().releases, vec![("peer".into(), 0)]);
        assert_eq!(dispatcher.backend().resets, 1);
        assert!(!dispatcher.has_pending_work());
    }

    #[test]
    fn failed_cleanup_retries_with_backoff_and_blocks_input() {
        let start = Instant::now();
        let mut dispatcher = RemoteInputDispatcher::new(Recorder {
            fail_next: usize::MAX,
            ..Recorder::default()
        });
        dispatcher.connect("peer");
        dispatcher.disconnect("peer", start);
        // First cleanup fails, then the trailing display reset runs.
        assert!(dispatcher.tick(start));
        assert!(dispatcher.tick(start));
        assert_eq!(dispatcher.backend().resets, 1);
        // Retry scheduled 100 ms later, not immediately runnable.
        assert!(!dispatcher.tick(start));
        assert!(dispatcher.tick(start + RETRY_BASE));
        assert!(!dispatcher.tick(start + RETRY_BASE + Duration::from_millis(1)));
        assert!(dispatcher.tick(start + Duration::from_millis(300)));
        assert_eq!(dispatcher.backend().releases.len(), 3);
        assert!(dispatcher.has_pending_work());

        dispatcher.backend_mut().fail_next = 0;
        let success_at = start + Duration::from_millis(700);
        assert!(dispatcher.tick(success_at));
        assert_eq!(dispatcher.backend().releases.len(), 4);
        assert!(!dispatcher.has_pending_work());
    }

    #[test]
    fn failed_button_up_queues_a_targeted_release() {
        let start = Instant::now();
        let mut dispatcher = RemoteInputDispatcher::new(Recorder {
            fail_next: 1,
            ..Recorder::default()
        });
        dispatcher.connect("peer");
        dispatcher.push("peer", mouse(MouseFlag::LeftUp, 0.5, 0), start);
        assert!(dispatcher.tick(start));
        assert!(dispatcher.tick(start));
        assert_eq!(dispatcher.backend().releases, vec![("peer".into(), 1)]);
    }

    #[test]
    fn rejected_actions_never_enter_the_queue() {
        let start = Instant::now();
        let mut dispatcher = RemoteInputDispatcher::new(Recorder::default());
        assert_eq!(
            dispatcher.push("peer", mouse(MouseFlag::Move, 0.5, 0), start),
            PushResult::Rejected
        );
        dispatcher.connect("peer");
        assert_eq!(
            dispatcher.push(
                "peer",
                RemoteAction {
                    payload: Payload::PrivacyStatus(Default::default()),
                    ..RemoteAction::default()
                },
                start
            ),
            PushResult::Rejected
        );
        assert!(!dispatcher.has_pending_work());
    }
}
