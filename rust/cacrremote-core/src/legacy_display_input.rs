//! `gui/runtime/legacy_display_input.*`: input ordering for legacy hosts.
//!
//! Hosts predating per-packet display targeting inject into their selected
//! capture, so selection, mouse and keyboard share one reliable stream. The
//! send itself stays with the MiniRTC transport (unit 9); callers pass it in.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use cacrremote_wire::remote_action::ControlType;
use serde_json::{json, Value};

const ACK_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_PENDING: usize = 128;

struct Packet {
    payload: String,
    hover: bool,
}

pub struct LegacyDisplayInput {
    target: i32,
    sequence: i64,
    /// Positive request id, zero applied, negative failed.
    awaiting: i64,
    deadline: Option<Instant>,
    pending: VecDeque<Packet>,
}

impl Default for LegacyDisplayInput {
    fn default() -> Self {
        Self {
            target: -1,
            sequence: 1,
            awaiting: 0,
            deadline: None,
            pending: VecDeque::new(),
        }
    }
}

impl LegacyDisplayInput {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn select(&mut self, send: &mut dyn FnMut(&str) -> i32, slot: i32, now: Instant) -> bool {
        if slot == self.target && (self.awaiting == 0 || now < self.deadline.unwrap_or(now)) {
            return self.awaiting >= 0;
        }
        self.target = slot;
        self.pending.clear();
        self.sequence += 1;
        let request = self.sequence;
        self.awaiting = request;
        self.deadline = Some(now + ACK_TIMEOUT);
        // The legacy host replies after SwitchDisplay has actually succeeded.
        if send(&display_id_request(request, slot)) == 0 {
            return true;
        }
        self.awaiting = -1;
        false
    }

    pub fn acknowledge(&mut self, request: i64, applied: bool) {
        if request > 1 && self.awaiting == request {
            self.awaiting = if applied { 0 } else { -1 };
        }
    }

    pub fn flush(&mut self, send: &mut dyn FnMut(&str) -> i32) {
        if !self.ready() {
            return;
        }
        for packet in self.pending.drain(..) {
            if send(&packet.payload) != 0 {
                self.awaiting = -1;
                break;
            }
        }
    }

    /// `text` wraps the payload in the input RPC so it keeps its place among
    /// clicks and modifiers; `hover` lets a newer pointer move replace a
    /// queued one.
    pub fn send(
        &mut self,
        send: &mut dyn FnMut(&str) -> i32,
        payload: &str,
        text: bool,
        hover: bool,
        now: Instant,
    ) -> i32 {
        let message = if text {
            let Ok(action) = serde_json::from_str::<Value>(payload) else {
                return -1;
            };
            Self::input_request(1, action)
        } else {
            payload.to_string()
        };
        if self.ready() {
            self.flush(send);
            return if self.ready() { send(&message) } else { -1 };
        }
        if self.awaiting < 0 || self.deadline.is_some_and(|deadline| now >= deadline) {
            return -1;
        }
        if hover {
            if let Some(last) = self.pending.back_mut() {
                if last.hover {
                    last.payload = message;
                    return 0;
                }
            }
        }
        if self.pending.len() >= MAX_PENDING {
            self.pending.clear();
            self.awaiting = -1;
            return -1;
        }
        self.pending.push_back(Packet {
            payload: message,
            hover,
        });
        0
    }

    pub fn reset(&mut self) {
        self.awaiting = 0;
        self.pending.clear();
        self.target = -1;
        self.deadline = None;
    }

    pub fn discard_pending(&mut self) {
        self.pending.clear();
    }

    pub fn target(&self) -> i32 {
        self.target
    }

    pub fn ready(&self) -> bool {
        self.target >= 0 && self.awaiting == 0
    }

    fn input_request(request: i64, action: Value) -> String {
        json!({
            "type": "automation",
            "version": 1,
            "id": request,
            "method": "input",
            "arguments": action,
        })
        .to_string()
    }
}

fn display_id_request(request: i64, slot: i32) -> String {
    LegacyDisplayInput::input_request(
        request,
        json!({"type": ControlType::DisplayId as i32, "display_id": slot}),
    )
}

#[cfg(test)]
mod tests {
    use super::LegacyDisplayInput;
    use serde_json::Value;
    use std::cell::RefCell;
    use std::rc::Rc;
    use std::time::{Duration, Instant};

    fn sender() -> (Rc<RefCell<Vec<String>>>, impl FnMut(&str) -> i32) {
        let sent = Rc::new(RefCell::new(Vec::new()));
        let handle = Rc::clone(&sent);
        let push = move |payload: &str| {
            handle.borrow_mut().push(payload.to_string());
            0
        };
        (sent, push)
    }

    #[test]
    fn selection_serializes_input_until_the_host_acknowledges() {
        let mut input = LegacyDisplayInput::new();
        let (sent, mut send) = sender();
        let start = Instant::now();
        assert!(input.select(&mut send, 2, start));
        assert_eq!(sent.borrow().len(), 1);
        let request: Value = serde_json::from_str(&sent.borrow()[0]).unwrap();
        assert_eq!(request["type"], "automation");
        assert_eq!(request["method"], "input");
        assert_eq!(request["arguments"]["type"], 4);
        assert_eq!(request["arguments"]["display_id"], 2);
        let id = request["id"].as_i64().unwrap();
        assert!(!input.ready());

        // Input queues while the display switch is in flight.
        assert_eq!(
            input.send(&mut send, "{\"type\":\"mouse\"}", false, false, start),
            0
        );
        assert_eq!(sent.borrow().len(), 1);

        input.acknowledge(id, true);
        assert!(input.ready());
        input.flush(&mut send);
        assert_eq!(sent.borrow().len(), 2);
        assert_eq!(sent.borrow()[1], "{\"type\":\"mouse\"}");
        // Re-selecting the same applied slot is a no-op.
        assert!(input.select(&mut send, 2, start + Duration::from_millis(10)));
        assert_eq!(sent.borrow().len(), 2);
    }

    #[test]
    fn a_failed_switch_drops_queued_input() {
        let mut input = LegacyDisplayInput::new();
        let (sent, mut send) = sender();
        let start = Instant::now();
        assert!(input.select(&mut send, 1, start));
        let request = serde_json::from_str::<Value>(&sent.borrow()[0]).unwrap()["id"]
            .as_i64()
            .unwrap();
        assert_eq!(input.send(&mut send, "move", false, false, start), 0);
        input.acknowledge(request, false);
        assert!(!input.ready());
        assert_eq!(input.target(), 1);
        input.flush(&mut send);
        assert_eq!(sent.borrow().len(), 1);
        assert_eq!(input.send(&mut send, "move", false, false, start), -1);
    }

    #[test]
    fn hover_moves_coalesce_and_text_uses_the_input_rpc() {
        let mut input = LegacyDisplayInput::new();
        let (sent, mut send) = sender();
        let start = Instant::now();
        input.select(&mut send, 1, start);
        assert_eq!(input.send(&mut send, "a", false, true, start), 0);
        assert_eq!(input.send(&mut send, "b", false, true, start), 0);
        assert_eq!(
            input.send(
                &mut send,
                "{\"type\":\"keyboard\",\"text\":\"hi\"}",
                true,
                false,
                start
            ),
            0
        );
        input.acknowledge(2, true);
        input.flush(&mut send);
        assert_eq!(sent.borrow()[1], "b");
        let text: Value = serde_json::from_str(&sent.borrow()[2]).unwrap();
        assert_eq!(text["arguments"]["type"], "keyboard");
        assert_eq!(text["arguments"]["text"], "hi");
    }

    #[test]
    fn a_missing_ack_times_out_and_reset_clears_state() {
        let mut input = LegacyDisplayInput::new();
        let (sent, mut send) = sender();
        let start = Instant::now();
        assert!(input.select(&mut send, 1, start));
        assert_eq!(sent.borrow().len(), 1);
        assert_eq!(
            input.send(
                &mut send,
                "move",
                false,
                false,
                start + Duration::from_secs(3)
            ),
            -1
        );
        input.reset();
        assert_eq!(input.target(), -1);
        assert!(!input.ready());
    }

    #[test]
    fn the_pending_queue_is_bounded() {
        let mut input = LegacyDisplayInput::new();
        let (sent, mut send) = sender();
        let start = Instant::now();
        input.select(&mut send, 1, start);
        for index in 0..128 {
            assert_eq!(
                input.send(&mut send, &format!("move-{index}"), false, false, start),
                0
            );
        }
        assert_eq!(input.send(&mut send, "overflow", false, false, start), -1);
        input.flush(&mut send);
        assert_eq!(sent.borrow().len(), 1);
    }
}
