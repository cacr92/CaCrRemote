//! LAN session protocol state, from `network/lan/lan_session_manager.cpp`.
//!
//! The portable half of one session: phase transitions, sequencing, deferred
//! answer/candidate queuing and the auth/ready edges. Transport I/O, MiniRTC
//! peers and worker threads stay with the LAN manager.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::lan_identity::random_hex;
use crate::lan_signal::{
    message_type, parse_auth_error, parse_auth_request, parse_auth_result, parse_envelope,
    AuthRequest, CAPABILITIES, INVALID_MESSAGE,
};

pub const MAX_SESSIONS: usize = 24;
pub const MAX_PENDING_SIGNALS: usize = 128;
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
pub const AUTH_TIMEOUT: Duration = Duration::from_secs(8);
pub const OFFER_TIMEOUT: Duration = Duration::from_secs(5);
pub const ANSWER_TIMEOUT: Duration = Duration::from_secs(15);
pub const NEGOTIATE_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Phase {
    Connecting,
    AwaitAuth,
    Authenticating,
    Preparing,
    AwaitAuthResult,
    AwaitOffer,
    AwaitAnswer,
    Negotiating,
    Connected,
    Closing,
    Closed,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    Send {
        message: Value,
        sequenced: bool,
    },
    Authenticate {
        request_id: String,
        password: String,
    },
    Prepare,
    DeliverToPeer(String),
    Close {
        reason: String,
        retry_after: Option<u64>,
    },
}

fn peer_phase(phase: Phase) -> bool {
    matches!(
        phase,
        Phase::AwaitOffer | Phase::AwaitAnswer | Phase::Negotiating | Phase::Connected
    )
}

fn before_offer(phase: Phase) -> bool {
    matches!(
        phase,
        Phase::Connecting
            | Phase::AwaitAuth
            | Phase::Authenticating
            | Phase::Preparing
            | Phase::AwaitAuthResult
    )
}

pub struct LanSession {
    pub phase: Phase,
    pub incoming: bool,
    pub session_id: String,
    pub local_id: String,
    pub remote_id: String,
    pub auth_request: String,
    pub target_device_id: Option<String>,
    pub epoch: u64,
    pub receive_seq: u64,
    pub send_seq: u64,
    pub deadline: Option<Instant>,
    pub authorized: bool,
    pub ready: bool,
    pub ipv6: bool,
    pub error: String,
    pending_receive: VecDeque<String>,
    password: Option<String>,
    peer_ready: bool,
}

impl LanSession {
    pub fn new(incoming: bool) -> Self {
        Self {
            phase: Phase::Connecting,
            incoming,
            session_id: String::new(),
            local_id: String::new(),
            remote_id: String::new(),
            auth_request: String::new(),
            target_device_id: None,
            epoch: 0,
            receive_seq: 0,
            send_seq: 0,
            deadline: None,
            authorized: false,
            ready: false,
            ipv6: false,
            error: String::new(),
            pending_receive: VecDeque::new(),
            password: None,
            peer_ready: false,
        }
    }

    pub fn set_password(&mut self, password: String) {
        self.password = Some(password);
    }

    pub fn pending_receive(&self) -> &VecDeque<String> {
        &self.pending_receive
    }

    /// The transport opened; outgoing sessions send their auth request now.
    pub fn on_open(&mut self, now: Instant) -> Result<Vec<Action>, &'static str> {
        self.deadline = Some(now + CONNECT_TIMEOUT);
        if self.incoming {
            self.phase = Phase::AwaitAuth;
            return Ok(Vec::new());
        }
        self.phase = Phase::AwaitAuthResult;
        self.auth_request = random_hex(16).map_err(|_| INVALID_MESSAGE)?;
        let password = self.password.take().unwrap_or_default();
        let message = json!({
            "version": 2,
            "type": "auth",
            "request_id": self.auth_request,
            "password": password,
            "capabilities": CAPABILITIES,
        });
        Ok(vec![Action::Send {
            message,
            sequenced: false,
        }])
    }

    /// Called by the manager after admitting an `auth` request.
    pub fn begin_authentication(&mut self) {
        self.phase = Phase::Authenticating;
    }

    /// Peer preparation finished: `auth_result` for the incoming side.
    pub fn prepare_ready(&mut self, now: Instant) -> Vec<Action> {
        self.peer_ready = true;
        if !self.incoming {
            self.phase = Phase::AwaitAnswer;
            self.deadline = Some(now + ANSWER_TIMEOUT);
            return Vec::new();
        }
        self.phase = Phase::AwaitOffer;
        self.deadline = Some(now + OFFER_TIMEOUT);
        vec![Action::Send {
            message: json!({
                "version": 2,
                "type": "auth_result",
                "request_id": self.auth_request,
                "success": true,
                "session_id": self.session_id,
                "host_peer_id": self.local_id,
                "controller_peer_id": self.remote_id,
            }),
            sequenced: false,
        }]
    }

    /// Incoming sessions learn their ids before peer preparation.
    pub fn set_session_ids(&mut self, session_id: String, local_id: String, remote_id: String) {
        self.session_id = session_id;
        self.local_id = local_id;
        self.remote_id = remote_id;
    }

    /// Drains answer/candidate messages queued while the peer was starting.
    pub fn take_pending(&mut self) -> Vec<String> {
        self.pending_receive.drain(..).collect()
    }

    /// Pops one queued signal so early close/byes stop the replay.
    pub fn pop_pending(&mut self) -> Option<String> {
        self.pending_receive.pop_front()
    }

    /// Peer reports connected. Only a negotiating session may become ready.
    pub fn mark_ready(&mut self) -> Result<(), &'static str> {
        self.ready = true;
        if self.phase != Phase::Negotiating {
            return Err("CredentialsChanged");
        }
        self.phase = Phase::Connected;
        self.authorized = true;
        Ok(())
    }

    pub fn close(&mut self, reason: &str) {
        self.phase = Phase::Closing;
        self.authorized = false;
        self.password.take();
        self.error = reason.to_string();
    }

    pub fn is_established(&self) -> bool {
        peer_phase(self.phase) && !self.session_id.is_empty()
    }

    /// A timeout only applies before connection (DNS dialing is exempted by
    /// the manager).
    pub fn timeout_error(&self, now: Instant) -> Option<&'static str> {
        if self.phase == Phase::Connected || self.phase == Phase::Closing {
            return None;
        }
        if self.deadline.is_some_and(|deadline| now >= deadline) {
            return Some(if self.phase == Phase::Negotiating {
                "IceConnectionTimeout"
            } else {
                "Timeout"
            });
        }
        None
    }

    pub fn on_text(&mut self, text: &str, now: Instant) -> Result<Vec<Action>, &'static str> {
        let value = parse_envelope(text)?;
        let kind = message_type(&value).unwrap_or_default().to_string();
        if kind == "error"
            && (self.session_id.is_empty() || (self.incoming && before_offer(self.phase)))
        {
            let error = parse_auth_error(&value, &self.auth_request, !self.incoming)?;
            self.close(&error.error);
            return Ok(vec![Action::Close {
                reason: error.error,
                retry_after: error.retry_after,
            }]);
        }
        match self.phase {
            Phase::AwaitAuth => {
                if !self.incoming {
                    return Err(INVALID_MESSAGE);
                }
                let AuthRequest {
                    request_id,
                    password,
                } = parse_auth_request(&value, self.ipv6)?;
                self.auth_request = request_id.clone();
                Ok(vec![Action::Authenticate {
                    request_id,
                    password,
                }])
            }
            Phase::AwaitAuthResult => {
                if self.incoming {
                    return Err(INVALID_MESSAGE);
                }
                let result = parse_auth_result(&value, &self.auth_request)?;
                self.target_device_id = Some(result.host_peer_id.clone());
                self.session_id = result.session_id;
                self.local_id = result.controller_peer_id;
                self.remote_id = result.host_peer_id;
                Ok(vec![Action::Prepare])
            }
            Phase::Preparing if !self.incoming => {
                self.check_pending_sequence(&value)?;
                if kind == "bye" || kind == "error" {
                    let reason = close_reason(&value, &kind)?;
                    self.close(&reason);
                    return Ok(vec![Action::Close {
                        reason,
                        retry_after: None,
                    }]);
                }
                if kind != "answer" && kind != "candidate" {
                    return Err(INVALID_MESSAGE);
                }
                if self.pending_receive.len() >= MAX_PENDING_SIGNALS {
                    return Err(INVALID_MESSAGE);
                }
                self.pending_receive.push_back(text.to_string());
                Ok(Vec::new())
            }
            phase if peer_phase(phase) => {
                if !self.peer_ready {
                    return Err(INVALID_MESSAGE);
                }
                self.check_sequence(&value)?;
                self.receive_seq += 1;
                if kind == "bye" || kind == "error" {
                    let reason = close_reason(&value, &kind)?;
                    self.close(&reason);
                    return Ok(vec![Action::Close {
                        reason,
                        retry_after: None,
                    }]);
                }
                match kind.as_str() {
                    "offer" => {
                        if !self.incoming || self.phase != Phase::AwaitOffer {
                            return Err(INVALID_MESSAGE);
                        }
                        self.phase = Phase::Negotiating;
                        self.deadline = Some(now + NEGOTIATE_TIMEOUT);
                    }
                    "answer" => {
                        if self.incoming || self.phase != Phase::AwaitAnswer {
                            return Err(INVALID_MESSAGE);
                        }
                        self.phase = Phase::Negotiating;
                    }
                    "candidate" => {
                        if !matches!(
                            self.phase,
                            Phase::AwaitAnswer | Phase::Negotiating | Phase::Connected
                        ) {
                            return Err(INVALID_MESSAGE);
                        }
                    }
                    _ => return Err(INVALID_MESSAGE),
                }
                Ok(vec![Action::DeliverToPeer(text.to_string())])
            }
            _ => Err(INVALID_MESSAGE),
        }
    }

    fn check_pending_sequence(&self, value: &Value) -> Result<(), &'static str> {
        if value.get("session_id").and_then(Value::as_str) != Some(self.session_id.as_str())
            || value.get("request_id").is_some()
            || value.get("seq").and_then(Value::as_u64)
                != Some(self.receive_seq + self.pending_receive.len() as u64 + 1)
        {
            return Err(INVALID_MESSAGE);
        }
        Ok(())
    }

    fn check_sequence(&self, value: &Value) -> Result<(), &'static str> {
        if value.get("session_id").and_then(Value::as_str) != Some(self.session_id.as_str())
            || value.get("request_id").is_some()
            || value.get("seq").and_then(Value::as_u64) != Some(self.receive_seq + 1)
        {
            return Err(INVALID_MESSAGE);
        }
        Ok(())
    }
}

fn close_reason(value: &Value, kind: &str) -> Result<String, &'static str> {
    if kind == "bye" {
        return Ok("RemoteClosed".into());
    }
    value
        .get("error")
        .and_then(Value::as_str)
        .filter(|error| !error.is_empty() && error.len() <= 80)
        .map(str::to_string)
        .ok_or(INVALID_MESSAGE)
}

#[cfg(test)]
mod tests {
    use super::*;

    const REQUEST: &str = "0123456789abcdef0123456789abcdef";

    fn incoming_awaiting_auth() -> LanSession {
        let mut session = LanSession::new(true);
        session.on_open(Instant::now()).unwrap();
        session
    }

    fn outgoing_awaiting_result() -> LanSession {
        let mut session = LanSession::new(false);
        session.set_password("Ab3d9Z".into());
        session.on_open(Instant::now()).unwrap();
        session
    }

    fn auth_result(request: &str) -> Value {
        json!({
            "version": 2,
            "type": "auth_result",
            "request_id": request,
            "success": true,
            "session_id": "a".repeat(32),
            "host_peer_id": "b".repeat(32),
            "controller_peer_id": "c".repeat(32),
        })
    }

    fn sequenced(kind: &str, seq: u64, extra: Value) -> String {
        let mut message = json!({
            "version": 2,
            "type": kind,
            "session_id": "a".repeat(32),
            "seq": seq,
        });
        for (key, value) in extra.as_object().unwrap() {
            message[key] = value.clone();
        }
        message.to_string()
    }

    #[test]
    fn outgoing_open_sends_auth_and_consumes_the_password() {
        let mut session = LanSession::new(false);
        session.set_password("Ab3d9Z".into());
        let actions = session.on_open(Instant::now()).unwrap();
        assert_eq!(session.phase, Phase::AwaitAuthResult);
        assert_eq!(actions.len(), 1);
        let Action::Send { message, sequenced } = &actions[0] else {
            panic!("expected send");
        };
        assert!(!sequenced);
        assert_eq!(message["type"], "auth");
        assert_eq!(message["password"], "Ab3d9Z");
        assert_eq!(message["capabilities"], json!(CAPABILITIES));
        assert_eq!(message["request_id"].as_str().map(str::len), Some(32));
    }

    #[test]
    fn incoming_auth_request_is_surfaced_for_admission() {
        let mut session = incoming_awaiting_auth();
        let message = json!({
            "version": 2,
            "type": "auth",
            "request_id": REQUEST,
            "password": "Ab3d9Z",
            "capabilities": CAPABILITIES,
        });
        let actions = session
            .on_text(&message.to_string(), Instant::now())
            .unwrap();
        assert_eq!(
            actions,
            vec![Action::Authenticate {
                request_id: REQUEST.into(),
                password: "Ab3d9Z".into()
            }]
        );
        // A message in Authenticating needs a peer and is rejected.
        session.begin_authentication();
        assert_eq!(
            session.on_text(&message.to_string(), Instant::now()),
            Err(INVALID_MESSAGE)
        );
    }

    #[test]
    fn incoming_auth_errors_ignore_retry_after() {
        let mut session = incoming_awaiting_auth();
        let auth = json!({
            "version": 2,
            "type": "auth",
            "request_id": REQUEST,
            "password": "Ab3d9Z",
            "capabilities": CAPABILITIES,
        });
        session
            .on_text(&auth.to_string(), Instant::now())
            .expect("auth request");
        let error = json!({
            "version": 2,
            "type": "error",
            "request_id": REQUEST,
            "error": "AuthenticationRateLimited",
            "retry_after": "invalid",
        });
        assert_eq!(
            session.on_text(&error.to_string(), Instant::now()),
            Ok(vec![Action::Close {
                reason: "AuthenticationRateLimited".into(),
                retry_after: None,
            }])
        );
    }

    #[test]
    fn successful_auth_result_starts_peer_preparation() {
        let mut session = outgoing_awaiting_result();
        let request = session.auth_request.clone();
        let actions = session
            .on_text(&auth_result(&request).to_string(), Instant::now())
            .unwrap();
        assert_eq!(actions, vec![Action::Prepare]);
        assert_eq!(session.session_id, "a".repeat(32));
        assert_eq!(session.local_id, "c".repeat(32));
        assert_eq!(session.remote_id, "b".repeat(32));
        assert_eq!(session.target_device_id, Some("b".repeat(32)));

        let mut rejected = outgoing_awaiting_result();
        let request = rejected.auth_request.clone();
        let mut message = auth_result(&request);
        message["request_id"] = json!("0".repeat(32));
        assert_eq!(
            rejected.on_text(&message.to_string(), Instant::now()),
            Err(INVALID_MESSAGE)
        );
        let mut failed = auth_result(&request);
        failed["success"] = json!(false);
        assert_eq!(
            rejected.on_text(&failed.to_string(), Instant::now()),
            Err("InvalidCredentials")
        );
    }

    #[test]
    fn prepared_offer_is_accepted_and_candidates_continue() {
        let mut session = incoming_awaiting_auth();
        session.set_session_ids("a".repeat(32), "b".repeat(32), "c".repeat(32));
        let actions = session.prepare_ready(Instant::now());
        assert_eq!(session.phase, Phase::AwaitOffer);
        assert!(
            matches!(&actions[0], Action::Send { message, .. } if message["type"] == "auth_result")
        );

        let offer = sequenced("offer", 1, json!({"sdp": "v=0"}));
        let actions = session.on_text(&offer, Instant::now()).unwrap();
        assert_eq!(session.phase, Phase::Negotiating);
        assert_eq!(actions, vec![Action::DeliverToPeer(offer)]);
        let candidate = sequenced("candidate", 2, json!({"candidate": "x"}));
        assert_eq!(
            session.on_text(&candidate, Instant::now()).unwrap(),
            vec![Action::DeliverToPeer(candidate)]
        );
        assert_eq!(session.receive_seq, 2);
    }

    #[test]
    fn outgoing_preparation_queues_answer_and_checks_sequence() {
        let mut session = outgoing_awaiting_result();
        let request = session.auth_request.clone();
        session
            .on_text(&auth_result(&request).to_string(), Instant::now())
            .unwrap();
        session.phase = Phase::Preparing;
        let first = sequenced("answer", 1, json!({"sdp": "v=0"}));
        assert!(session.on_text(&first, Instant::now()).unwrap().is_empty());
        assert_eq!(session.pending_receive().len(), 1);
        // The next expected sequence accounts for the queued message.
        let second = sequenced("candidate", 2, json!({"candidate": "y"}));
        assert!(session.on_text(&second, Instant::now()).unwrap().is_empty());
        assert_eq!(session.take_pending(), vec![first, second]);

        let mut skipped = LanSession::new(false);
        skipped.phase = Phase::Preparing;
        let wrong = sequenced("answer", 2, json!({"sdp": "v=0"}));
        assert_eq!(
            skipped.on_text(&wrong, Instant::now()),
            Err(INVALID_MESSAGE)
        );
    }

    #[test]
    fn auth_error_before_a_session_is_returned_with_retry() {
        let mut session = outgoing_awaiting_result();
        let request = session.auth_request.clone();
        let message = json!({
            "version": 2,
            "type": "error",
            "request_id": request,
            "error": "AuthenticationRateLimited",
            "retry_after": 30,
        });
        assert_eq!(
            session
                .on_text(&message.to_string(), Instant::now())
                .unwrap(),
            vec![Action::Close {
                reason: "AuthenticationRateLimited".into(),
                retry_after: Some(30),
            }]
        );
        assert_eq!(session.phase, Phase::Closing);
    }

    #[test]
    fn ready_requires_a_negotiating_session() {
        let mut session = LanSession::new(false);
        assert_eq!(session.mark_ready(), Err("CredentialsChanged"));
        session.phase = Phase::Negotiating;
        assert_eq!(session.mark_ready(), Ok(()));
        assert_eq!(session.phase, Phase::Connected);
        assert!(session.authorized);
        assert!(session.is_established() || session.session_id.is_empty());
    }

    #[test]
    fn timeouts_name_the_negotiation_stage() {
        let now = Instant::now();
        let mut session = LanSession::new(false);
        session.on_open(now).unwrap();
        assert_eq!(session.timeout_error(now), None);
        assert_eq!(
            session.timeout_error(now + CONNECT_TIMEOUT),
            Some("Timeout")
        );
        session.phase = Phase::Negotiating;
        session.deadline = Some(now);
        assert_eq!(session.timeout_error(now), Some("IceConnectionTimeout"));
        session.phase = Phase::Connected;
        assert_eq!(session.timeout_error(now), None);
    }
}
