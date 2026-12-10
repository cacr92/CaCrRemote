//! LAN direct session orchestration, from
//! `network/lan/lan_session_manager.cpp`.
//!
//! The manager owns the listener set and the WebSocket signaling channels. It
//! runs on the caller's thread: public methods and [`SessionManager::tick`]
//! must be called from one thread, while MiniRTC workers only touch the
//! bounded, atomic session callback state. MiniRTC itself is injected through
//! [`LanPeer`], keeping this module free of Tauri and RTC types.

use std::collections::{BTreeMap, HashSet};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::lan_auth_limiter::{CredentialWorkLimiter, DeviceAuthLimiter, VerifyResult};
use crate::lan_identity::{
    format_endpoint, is_dns_name, parse_dial_endpoint, parse_endpoint, random_hex,
    valid_fingerprint, valid_password, DialEndpoint, DialKind, ALL_INTERFACES,
};
use crate::lan_identity_store::LanIdentity;
use crate::lan_session::{LanSession, Phase, AUTH_TIMEOUT, MAX_SESSIONS};
use crate::lan_signal::{failure_reply, SignalQueue};
use crate::lan_transport::{
    local_ip_interfaces, Channel, Event, EventKind, Interface, Listener, Transport,
};

/// Interval between interface snapshots.
const INTERFACE_REFRESH: Duration = Duration::from_secs(2);
/// Maximum accepted sessions, matching the transport channel budget.
pub const MAX_ADMITTED_SESSIONS: usize = 8;
/// Concurrent device-password verifications.
pub const MAX_AUTH_JOBS: usize = 2;
/// Concurrent peer preparations.
pub const MAX_PREPARE_JOBS: usize = 2;

pub type SessionId = u64;

/// Error reported by an authenticated direct session; mirrors
/// `MiniRtcDirectError`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DirectError {
    /// The native signal was malformed.
    InvalidSignal,
    /// The native layer could not enqueue a signal.
    SignalSendFailed,
    /// DTLS handshake failed.
    DtlsHandshakeFailed,
    /// The required crypto suite is unavailable.
    RequiredCryptoUnsupported,
    /// SRTP installation failed.
    SrtpInstallFailed,
    /// The selected network path violates policy.
    NetworkPolicyFailed,
    /// The peer has no certificate fingerprint.
    FingerprintMissing,
    /// The peer certificate fingerprint differs from the pin.
    FingerprintMismatch,
    /// SRTP key export failed.
    SrtpKeyExportFailed,
}

impl DirectError {
    /// Raw `MiniRtcDirectError` value.
    pub fn code(self) -> i32 {
        match self {
            Self::InvalidSignal => 1,
            Self::SignalSendFailed => 2,
            Self::DtlsHandshakeFailed => 3,
            Self::RequiredCryptoUnsupported => 4,
            Self::SrtpInstallFailed => 5,
            Self::NetworkPolicyFailed => 6,
            Self::FingerprintMissing => 7,
            Self::FingerprintMismatch => 8,
            Self::SrtpKeyExportFailed => 9,
        }
    }
}

/// Direct connection status exposed to the session state machine. Only
/// `Connected`, `Disconnected`, `Failed` and `Closed` change the session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PeerConnectionStatus {
    /// ICE is still dialing.
    Connecting,
    /// The direct path is usable.
    Connected,
    /// ICE is collecting candidates.
    Gathering,
    /// An established path was lost.
    Disconnected,
    /// The direct session failed.
    Failed,
    /// The direct session was closed.
    Closed,
    /// A status without session impact.
    Other,
}

/// Callbacks installed into the native direct session.
///
/// `send_signal` runs on RTC worker threads and must copy or enqueue the
/// borrowed JSON before returning; `false` reports a send failure. Callback
/// state stays valid until `close_direct_session` returns.
pub trait DirectCallbacks: Send + Sync + 'static {
    /// Queues one native signaling message; `false` reports a send failure.
    fn send_signal(&self, message: &[u8]) -> bool;
    /// Records the first native direct-session error.
    fn on_error(&self, error: DirectError);
    /// Reports a native connection-status edge.
    fn connection_status(&self, status: PeerConnectionStatus);
}

/// Identities and addresses for one direct session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DirectPeerOptions {
    /// This side's peer id.
    pub local_id: String,
    /// The other side's peer id.
    pub remote_id: String,
    /// Shared signaling session id.
    pub session_id: String,
    /// Local signaling-channel address.
    pub local_address: String,
    /// Remote signaling-channel address.
    pub remote_address: String,
    /// True when this side creates the offer.
    pub offerer: bool,
}

/// Injected MiniRTC peer. The caller (Tauri host/controller) implements this
/// over `cacrremote-minirtc::Peer`; the manager never depends on it directly.
///
/// Implementations must map their native connection-status events into
/// [`DirectCallbacks::connection_status`].
pub trait LanPeer: Send + Sync + 'static {
    /// Installs the direct-session callbacks and identities.
    fn init_direct(&self, options: &DirectPeerOptions, callbacks: Arc<dyn DirectCallbacks>)
        -> bool;
    /// Starts media; `offerer` selects the offer/answer role.
    fn start_direct_session(&self, offerer: bool) -> bool;
    /// Feeds one native or normalized signaling message.
    fn receive_direct_signal(&self, message: &str) -> bool;
    /// Tears the native session down; callbacks stop before it returns.
    fn close_direct_session(&self);
}

/// Work returned by [`Hooks::prepare`]; runs on a worker thread, creates the
/// peer and returns it (the manager then initializes the direct session).
pub type PrepareWork = Box<dyn FnOnce() -> Option<Arc<dyn LanPeer>> + Send + 'static>;

/// Takes device snapshots on the manager thread and returns the off-thread
/// peer creation.
pub type PrepareHook = Box<dyn Fn(&SessionInfo) -> Option<PrepareWork> + Send + Sync + 'static>;

/// Manager-thread session notification.
pub type SessionHook = Box<dyn Fn(&SessionInfo) + Send + Sync + 'static>;

/// Manager-thread text notification (`error`, `diagnostic`).
pub type MessageHook = Box<dyn Fn(&str) + Send + Sync + 'static>;

/// Caller callbacks; every hook is optional.
#[derive(Default)]
pub struct Hooks {
    /// Creates the peer off the manager thread; required for hosts.
    pub prepare: Option<PrepareHook>,
    /// Runs when peer preparation completed, before `auth_result`.
    pub attached: Option<SessionHook>,
    /// Runs once the direct session reports connected.
    pub connected: Option<SessionHook>,
    /// Runs when a session closes, with the final error in the snapshot.
    pub closed: Option<SessionHook>,
    /// Outgoing or manager-level errors, including credential problems.
    pub error: Option<MessageHook>,
    /// Dial diagnostics for outgoing channels.
    pub diagnostic: Option<MessageHook>,
}

/// Immutable session snapshot handed to hooks.
#[derive(Clone)]
pub struct SessionInfo {
    /// Transport channel id used by the manager.
    pub id: SessionId,
    /// True for a session accepted by a listener.
    pub incoming: bool,
    /// Shared signaling session id; empty before `auth_result`.
    pub session_id: String,
    /// This side's peer id.
    pub local_id: String,
    /// The other side's peer id.
    pub remote_id: String,
    /// Host device id learned from `auth_result`.
    pub device_id: Option<String>,
    /// Host key observed during a failed pin check.
    pub observed_host_key: String,
    /// Final close reason.
    pub error: String,
    /// Current protocol phase.
    pub phase: Phase,
    /// Prepared peer, if any.
    pub peer: Option<Arc<dyn LanPeer>>,
    /// Signaling channel handle.
    pub channel: Channel,
    /// Dialed endpoint; empty for incoming sessions.
    pub target: DialEndpoint,
}

/// One listener problem, surfaced once through
/// [`SessionManager::take_listener_warning`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ListenerIssue {
    /// Listener address, or the wildcard.
    pub address: String,
    /// Requested port.
    pub port: u32,
    /// Stable bind failure code.
    pub error: String,
}

#[derive(Default)]
struct SessionSignals {
    closing: AtomicBool,
    ready: AtomicBool,
    failed: AtomicBool,
    failure_code: AtomicI32,
    signals: Mutex<SignalQueue>,
}

impl SessionSignals {
    fn enqueue(&self, message: &[u8]) -> bool {
        if self.closing.load(Ordering::SeqCst) {
            return false;
        }
        lock(&self.signals).push(message)
    }

    fn report_error(&self, error: DirectError) {
        let code = error.code();
        let _ = self
            .failure_code
            .compare_exchange(-1, code, Ordering::SeqCst, Ordering::SeqCst);
        self.failed.store(true, Ordering::SeqCst);
    }

    fn report_status(&self, status: PeerConnectionStatus) {
        if self.closing.load(Ordering::SeqCst) {
            return;
        }
        match status {
            PeerConnectionStatus::Connected => self.ready.store(true, Ordering::SeqCst),
            PeerConnectionStatus::Closed
            | PeerConnectionStatus::Failed
            | PeerConnectionStatus::Disconnected => self.failed.store(true, Ordering::SeqCst),
            _ => {}
        }
    }

    fn close(&self) {
        self.closing.store(true, Ordering::SeqCst);
        lock(&self.signals).close();
    }

    fn is_closing(&self) -> bool {
        self.closing.load(Ordering::SeqCst)
    }

    fn take_ready(&self) -> bool {
        self.ready.swap(false, Ordering::SeqCst)
    }

    fn has_failed(&self) -> bool {
        self.failed.load(Ordering::SeqCst)
    }

    fn failure_code(&self) -> i32 {
        self.failure_code.load(Ordering::SeqCst)
    }
}

impl DirectCallbacks for SessionSignals {
    fn send_signal(&self, message: &[u8]) -> bool {
        self.enqueue(message)
    }

    fn on_error(&self, error: DirectError) {
        self.report_error(error);
    }

    fn connection_status(&self, status: PeerConnectionStatus) {
        self.report_status(status);
    }
}

struct Session {
    state: LanSession,
    channel: Channel,
    target: DialEndpoint,
    observed_host_key: String,
    signals: Arc<SessionSignals>,
    peer: Option<Arc<dyn LanPeer>>,
}

impl Session {
    fn closing(&self) -> bool {
        self.signals.is_closing() || self.state.phase == Phase::Closing
    }

    fn info(&self, id: SessionId) -> SessionInfo {
        SessionInfo {
            id,
            incoming: self.state.incoming,
            session_id: self.state.session_id.clone(),
            local_id: self.state.local_id.clone(),
            remote_id: self.state.remote_id.clone(),
            device_id: self.state.target_device_id.clone(),
            observed_host_key: self.observed_host_key.clone(),
            error: self.state.error.clone(),
            phase: self.state.phase,
            peer: self.peer.clone(),
            channel: self.channel.clone(),
            target: self.target.clone(),
        }
    }
}

struct AuthJob {
    session: SessionId,
    result: Receiver<Result<VerifyResult, ()>>,
}

struct PrepareJob {
    session: SessionId,
    result: Receiver<Prepared>,
}

struct Prepared {
    peer: Option<Arc<dyn LanPeer>>,
    failed: bool,
}

/// LAN session manager. All methods must run on one manager thread; worker
/// callbacks only use the bounded session callback state.
pub struct SessionManager {
    identity: Option<LanIdentity>,
    controller_peer: Option<Arc<dyn LanPeer>>,
    hooks: Hooks,
    transport: Transport,
    interfaces: Vec<Interface>,
    sessions: BTreeMap<SessionId, Session>,
    auth_jobs: Vec<AuthJob>,
    prepare_jobs: Vec<PrepareJob>,
    cleanup_jobs: Vec<Receiver<()>>,
    auth_limiter: Arc<DeviceAuthLimiter>,
    credential_limiter: CredentialWorkLimiter,
    retry: crate::lan_signal::RetryTable,
    listeners: BTreeMap<String, Listener>,
    listener_errors: BTreeMap<String, ListenerIssue>,
    listener_warnings: BTreeMap<String, ListenerIssue>,
    epoch: u64,
    accepting: bool,
    stopping: bool,
    network_drained: bool,
    interface_check: Option<Instant>,
    reset_job: Option<Receiver<Result<(String, Value), String>>>,
    new_password: String,
    access_password: String,
}

impl SessionManager {
    /// Host manager owning the LAN identity and listeners.
    pub fn host(directory: impl Into<PathBuf>, hooks: Hooks) -> Result<Self, String> {
        let identity = LanIdentity::open(directory)?;
        let access = identity.read_password()?;
        let mut manager = Self::base(None, hooks, access)?;
        let ready = LanIdentity::current_verifier(identity.verifier());
        let verifier_is_null = identity.verifier().is_null();
        manager.identity = Some(identity);
        if !ready {
            if !manager.access_password.is_empty() {
                // Migrate the saved password, retaining its value and identity.
                let password = manager.access_password.clone();
                manager.set_password(password)?;
            } else if verifier_is_null {
                // Generate the initial password before accepting connections.
                manager.reset_password();
            } else {
                manager.emit_error("LAN password is not ready");
            }
        }
        Ok(manager)
    }

    /// Outgoing-only manager over a caller-owned peer.
    pub fn controller(peer: Arc<dyn LanPeer>, hooks: Hooks) -> Result<Self, String> {
        let mut hooks = hooks;
        let shared = peer.clone();
        hooks.prepare = Some(Box::new(move |_| {
            let shared = shared.clone();
            Some(Box::new(move || Some(shared.clone())))
        }));
        Self::base(Some(peer), hooks, String::new())
    }

    fn base(
        controller_peer: Option<Arc<dyn LanPeer>>,
        hooks: Hooks,
        access_password: String,
    ) -> Result<Self, String> {
        Ok(Self {
            identity: None,
            controller_peer,
            hooks,
            transport: Transport::new(),
            interfaces: Vec::new(),
            sessions: BTreeMap::new(),
            auth_jobs: Vec::new(),
            prepare_jobs: Vec::new(),
            cleanup_jobs: Vec::new(),
            auth_limiter: Arc::new(DeviceAuthLimiter::new().map_err(|error| error.to_string())?),
            credential_limiter: CredentialWorkLimiter::new().map_err(|error| error.to_string())?,
            retry: crate::lan_signal::RetryTable::default(),
            listeners: BTreeMap::new(),
            listener_errors: BTreeMap::new(),
            listener_warnings: BTreeMap::new(),
            epoch: 1,
            accepting: true,
            stopping: false,
            network_drained: false,
            interface_check: None,
            reset_job: None,
            new_password: access_password.clone(),
            access_password,
        })
    }

    /// Host identity backing the listeners and credentials; `None` for a
    /// controller manager.
    pub fn identity(&self) -> Option<&LanIdentity> {
        self.identity.as_ref()
    }

    /// Latest interface snapshot; includes the wildcard in listen-all mode.
    pub fn interfaces(&self) -> &[Interface] {
        &self.interfaces
    }

    /// True while a credential worker is running.
    pub fn password_pending(&self) -> bool {
        self.reset_job.is_some()
    }

    /// True when at least one listener is bound.
    pub fn listening(&self) -> bool {
        !self.listeners.is_empty()
    }

    /// Configured port for `address`, honoring listen-all mode.
    pub fn port_for(&self, address: &str) -> u32 {
        self.identity.as_ref().map_or(0, |identity| {
            identity.port_for(if identity.listen_all() {
                ALL_INTERFACES
            } else {
                address
            })
        })
    }

    /// Binds `address:port` and persists it. Fails when the port is taken.
    pub fn configure(&mut self, address: &str, port: u32) -> Result<(), String> {
        if self.stopping {
            return Ok(());
        }
        if !self.can_bind_listeners() {
            return Err("LanPortInUse".into());
        }
        if port == 0 || port > 65535 {
            return Err("Invalid LAN port".into());
        }
        let Some(identity) = self.identity.as_ref() else {
            return Err("LAN password is not ready".into());
        };
        if !LanIdentity::current_verifier(identity.verifier()) {
            return Err("LAN password is not ready".into());
        }
        let address = if identity.listen_all() {
            ALL_INTERFACES
        } else {
            address
        };
        self.replace_listener(address, port, true, false)
    }

    /// Switches between the wildcard listener and one listener per interface.
    pub fn set_listen_all(&mut self, enabled: bool) -> Result<(), String> {
        let Some(identity) = self.identity.as_ref() else {
            return Err("LAN password is not ready".into());
        };
        if self.stopping || enabled == identity.listen_all() {
            return Ok(());
        }
        if !self.can_bind_listeners() {
            return Err("LanPortInUse".into());
        }
        if !LanIdentity::current_verifier(identity.verifier()) {
            return Err("LAN password is not ready".into());
        }
        let interfaces = local_ip_interfaces(!enabled);
        let previous: Vec<(String, u32)> = self
            .listeners
            .iter()
            .map(|(address, listener)| (address.clone(), listener.port))
            .collect();
        // Wildcard and per-address listeners can overlap on the same port.
        // Retire acceptors before rebinding; authenticated channels keep their
        // sockets.
        let old: Vec<u64> = self
            .listeners
            .values()
            .map(|listener| listener.id)
            .collect();
        for id in old {
            self.retire_listener(id);
        }
        self.listeners.clear();
        let addresses: Vec<String> = if enabled {
            vec![ALL_INTERFACES.to_string()]
        } else {
            interfaces
                .iter()
                .map(|interface| interface.address.clone())
                .collect()
        };
        let mut ports = Vec::new();
        let result = (|| -> Result<(), String> {
            for address in &addresses {
                let Some(identity) = self.identity.as_ref() else {
                    return Err("LAN password is not ready".into());
                };
                let port = identity.port_for(address);
                let fallback = !identity.has_port_for(address);
                self.replace_listener(address, port, false, fallback)?;
                let Some(listener) = self.listeners.get(address) else {
                    continue;
                };
                ports.push((address.clone(), listener.port));
            }
            let ports: Vec<(&str, u32)> = ports
                .iter()
                .map(|(address, port)| (address.as_str(), *port))
                .collect();
            let Some(identity) = self.identity.as_mut() else {
                return Err("LAN password is not ready".into());
            };
            identity.save_listener_mode(enabled, &ports)
        })();
        if let Err(error) = result {
            let broken: Vec<u64> = self
                .listeners
                .values()
                .map(|listener| listener.id)
                .collect();
            for id in broken {
                self.retire_listener(id);
            }
            self.listeners.clear();
            // Keep the original configuration and restore its exact ports.
            for (address, port) in previous {
                if let Err(restore) = self.replace_listener(&address, port, false, false) {
                    self.set_listener_error(&address, port, &restore);
                }
            }
            return Err(error);
        }
        self.interfaces = interfaces;
        self.listener_errors.clear();
        self.listener_warnings.clear();
        Ok(())
    }

    /// Latest bind failure for `address`, or an empty string.
    pub fn listener_error(&self, address: &str) -> String {
        let key = self.identity.as_ref().map_or(address, |identity| {
            if identity.listen_all() {
                ALL_INTERFACES
            } else {
                address
            }
        });
        self.listener_errors
            .get(key)
            .map(|issue| issue.error.clone())
            .unwrap_or_default()
    }

    /// Pops one listener warning, oldest address first.
    pub fn take_listener_warning(&mut self) -> Option<ListenerIssue> {
        let key = self.listener_warnings.keys().next().cloned()?;
        self.listener_warnings.remove(&key)
    }

    /// Returns and clears the newly assigned LAN password.
    pub fn take_new_password(&mut self) -> String {
        std::mem::take(&mut self.new_password)
    }

    /// Seconds until `address:port` may be dialed again after a throttle.
    pub fn retry_after(&self, address: &str, port: u32) -> i32 {
        let Ok((host, port)) = parse_endpoint(address, port) else {
            return 0;
        };
        i32::try_from(
            self.retry
                .retry_after(&format_endpoint(&host, port), Instant::now()),
        )
        .unwrap_or(i32::MAX)
    }

    /// Starts generating a fresh LAN password off the manager thread.
    pub fn reset_password(&mut self) {
        if self.stopping || self.reset_job.is_some() {
            return;
        }
        let current = self.access_password.clone();
        let (sender, receiver) = mpsc::channel();
        self.reset_job = Some(receiver);
        thread::spawn(move || {
            let result = loop {
                match LanIdentity::generate_password() {
                    Ok((password, _verifier)) if password == current => continue,
                    Ok((password, verifier)) => break Ok((password, verifier)),
                    Err(error) => break Err(error),
                }
            };
            let _ = sender.send(result);
        });
    }

    /// Starts registering `password` with the identity off the manager thread.
    pub fn set_password(&mut self, password: String) -> Result<(), String> {
        if !valid_password(&password) {
            return Err("LAN password must contain exactly 6 ASCII letters or digits".into());
        }
        let unchanged = self.identity.as_ref().is_some_and(|identity| {
            password == self.access_password && LanIdentity::current_verifier(identity.verifier())
        });
        if self.stopping || self.reset_job.is_some() || unchanged {
            return Ok(());
        }
        let (sender, receiver) = mpsc::channel();
        self.reset_job = Some(receiver);
        thread::spawn(move || {
            let result =
                LanIdentity::register_password(&password).map(|verifier| (password, verifier));
            let _ = sender.send(result);
        });
        Ok(())
    }

    /// Applies a finished password change. Returns without waiting while the
    /// worker is still running.
    pub fn finish_password_change(&mut self) {
        let result = {
            let Some(receiver) = self.reset_job.as_ref() else {
                return;
            };
            match receiver.try_recv() {
                Ok(result) => result,
                Err(TryRecvError::Empty) => return,
                Err(TryRecvError::Disconnected) => Err("LAN password change failed".into()),
            }
        };
        self.reset_job = None;
        let (password, verifier) = match result {
            Ok(change) => change,
            Err(error) => {
                self.emit_error(&error);
                return;
            }
        };
        if self.stopping {
            return;
        }
        let Some(identity) = self.identity.as_mut() else {
            return;
        };
        let changed = verifier != *identity.verifier();
        if let Err(error) = identity.set_password(&password, &verifier) {
            self.emit_error(&error);
            return;
        }
        if changed {
            self.epoch += 1;
        }
        self.new_password = password.clone();
        self.access_password = password;
        let stale: Vec<SessionId> = self
            .sessions
            .iter()
            .filter(|(_, session)| {
                session.state.incoming
                    && !session.state.authorized
                    && session.state.epoch != self.epoch
            })
            .map(|(id, _)| *id)
            .collect();
        for id in stale {
            self.fail(id, "CredentialsChanged", 0);
        }
        // Start listening as soon as credentials are ready.
        self.interface_check = None;
    }

    /// Reloads the identity when accepting and retires listeners when not.
    pub fn set_accepting(&mut self, accepting: bool) -> Result<(), String> {
        if self.accepting == accepting || self.stopping {
            return Ok(());
        }
        if accepting {
            let Some(identity) = self.identity.as_ref() else {
                return Err("LAN password is not ready".into());
            };
            let directory = identity.directory().to_path_buf();
            let latest = LanIdentity::open(directory)?;
            let password = latest.read_password()?;
            if !LanIdentity::current_verifier(latest.verifier()) || !valid_password(&password) {
                return Err("LAN password is not ready".into());
            }
            self.access_password = password;
            self.identity = Some(latest);
            self.interface_check = None;
        } else {
            let listeners: Vec<u64> = self
                .listeners
                .values()
                .map(|listener| listener.id)
                .collect();
            for id in listeners {
                self.retire_listener(id);
            }
            self.listeners.clear();
            self.listener_errors.clear();
            self.listener_warnings.clear();
        }
        self.accepting = accepting;
        Ok(())
    }

    /// Dials a LAN endpoint. DNS targets require a valid pinned fingerprint.
    pub fn connect(
        &mut self,
        address: &str,
        port: u32,
        password: String,
        expected_key: &str,
        saved_password: bool,
    ) -> Result<SessionId, String> {
        self.admit_connection(&password)?;
        let target = parse_dial_endpoint(address, port)?;
        self.connect_target(target, password, expected_key, saved_password)
    }

    /// Dials a pre-parsed endpoint. [`Self::connect`] is the production entry
    /// point; this variant keeps loopback endpoints usable by tests because
    /// the shared dial parser rejects them.
    pub fn connect_endpoint(
        &mut self,
        target: DialEndpoint,
        password: String,
        expected_key: &str,
        saved_password: bool,
    ) -> Result<SessionId, String> {
        self.admit_connection(&password)?;
        self.connect_target(target, password, expected_key, saved_password)
    }

    fn admit_connection(&self, password: &str) -> Result<(), String> {
        if self.stopping
            || self.sessions.len() >= MAX_SESSIONS
            || (self.controller_peer.is_some() && !self.sessions.is_empty())
        {
            return Err("LAN connection limit reached".into());
        }
        if !valid_password(password) {
            return Err("LAN password must contain exactly 6 ASCII letters or digits".into());
        }
        Ok(())
    }

    fn connect_target(
        &mut self,
        target: DialEndpoint,
        password: String,
        expected_key: &str,
        saved_password: bool,
    ) -> Result<SessionId, String> {
        if target.kind == DialKind::DnsName
            && (saved_password || !expected_key.is_empty())
            && !valid_fingerprint(expected_key)
        {
            return Err("FingerprintMissing".into());
        }
        let endpoint = format_endpoint(&target.host, target.port);
        if self.retry.retry_after(&endpoint, Instant::now()) > 0 {
            return Err("AuthenticationRateLimited".into());
        }
        let now = Instant::now();
        let channel = self.transport.connect(&target, expected_key);
        let mut state = LanSession::new(false);
        state.set_password(password);
        state.epoch = self.epoch;
        state.deadline = Some(now + AUTH_TIMEOUT);
        let id = channel.id();
        self.sessions.insert(
            id,
            Session {
                state,
                channel,
                target,
                observed_host_key: String::new(),
                signals: Arc::new(SessionSignals::default()),
                peer: None,
            },
        );
        Ok(id)
    }

    /// Closes one session, sending a bye when it was established.
    pub fn close(&mut self, session: SessionId, error: &str) {
        self.close_session(session, error);
    }

    /// True while any incoming session exists.
    pub fn has_incoming_session(&self) -> bool {
        self.sessions.values().any(|session| session.state.incoming)
    }

    /// True when no session, worker, reset or network work remains.
    pub fn quiescent(&self) -> bool {
        (!self.stopping || self.network_drained)
            && self.sessions.is_empty()
            && self.auth_jobs.is_empty()
            && self.prepare_jobs.is_empty()
            && self.cleanup_jobs.is_empty()
            && self.reset_job.is_none()
    }

    /// Diagnostic counters for outstanding work.
    pub fn pending_work(&self) -> String {
        format!(
            "sessions={}, auth={}, preparing={}, cleanup={}, reset={}, network_drained={}",
            self.sessions.len(),
            self.auth_jobs.len(),
            self.prepare_jobs.len(),
            self.cleanup_jobs.len(),
            u8::from(self.reset_job.is_some()),
            u8::from(self.network_drained)
        )
    }

    /// Stops listeners and closes every session.
    pub fn stop(&mut self) {
        if self.stopping {
            return;
        }
        self.stopping = true;
        let listeners: Vec<u64> = self
            .listeners
            .values()
            .map(|listener| listener.id)
            .collect();
        for id in listeners {
            self.transport.stop_accept(id);
        }
        self.listeners.clear();
        self.listener_errors.clear();
        self.listener_warnings.clear();
        let sessions: Vec<SessionId> = self.sessions.keys().copied().collect();
        for id in sessions {
            self.close_session(id, "");
        }
    }

    /// One manager turn: password completion, worker results, transport
    /// events, deadlines, signals, connected edges, interfaces and cleanup.
    pub fn tick(&mut self) {
        self.finish_password_change();
        self.poll_auth_jobs();
        self.poll_prepare_jobs();
        let events = self.transport.poll();
        for event in events {
            self.handle_event(event);
        }
        let now = Instant::now();
        self.check_sessions(now);
        self.refresh_interfaces(now);
        self.poll_cleanup_jobs();
        self.erase_closed_sessions();
        self.maybe_shutdown_network();
    }

    fn can_bind_listeners(&self) -> bool {
        self.accepting
    }

    fn emit_error(&self, message: &str) {
        if let Some(hook) = &self.hooks.error {
            hook(message);
        }
    }

    fn emit_attached(&self, id: SessionId) {
        if let (Some(hook), Some(info)) = (&self.hooks.attached, self.session_info(id)) {
            hook(&info);
        }
    }

    fn emit_connected(&self, id: SessionId) {
        if let (Some(hook), Some(info)) = (&self.hooks.connected, self.session_info(id)) {
            hook(&info);
        }
    }

    fn session_info(&self, id: SessionId) -> Option<SessionInfo> {
        self.sessions.get(&id).map(|session| session.info(id))
    }

    fn set_listener_error(&mut self, address: &str, port: u32, error: &str) {
        if error.is_empty() {
            self.listener_errors.remove(address);
            self.listener_warnings.remove(address);
            return;
        }
        if let Some(previous) = self.listener_errors.get(address) {
            if previous.port == port && previous.error == error {
                return;
            }
        }
        let issue = ListenerIssue {
            address: address.to_string(),
            port,
            error: error.to_string(),
        };
        self.listener_errors
            .insert(address.to_string(), issue.clone());
        self.listener_warnings.insert(address.to_string(), issue);
    }

    fn replace_listener(
        &mut self,
        address: &str,
        port: u32,
        save: bool,
        allow_fallback: bool,
    ) -> Result<(), String> {
        if let Some(previous) = self.listeners.get(address) {
            if previous.port == port {
                return Ok(());
            }
        }
        let Some(identity) = self.identity.as_ref() else {
            return Err("LAN password is not ready".into());
        };
        let next = match self.transport.listen(identity, address, port) {
            Ok(listener) => listener,
            Err(error)
                if allow_fallback
                    && matches!(
                        error.as_str(),
                        "LanPortInUse" | "LanPortPermissionDenied" | "LanPortCheckFailed"
                    ) =>
            {
                // Keep the OS-assigned socket bound through persistence;
                // probing then releasing a free port would race.
                self.transport.listen(identity, address, 0)?
            }
            Err(error) => return Err(error),
        };
        if save {
            let interfaces: Vec<String> = local_ip_interfaces(false)
                .into_iter()
                .map(|interface| interface.address)
                .collect();
            if let Some(identity) = self.identity.as_mut() {
                if let Err(error) = identity.save_settings(address, next.port, &interfaces) {
                    self.transport.stop_accept(next.id);
                    return Err(error);
                }
            }
        }
        let old = self.listeners.insert(
            address.to_string(),
            Listener {
                id: next.id,
                port: next.port,
            },
        );
        self.set_listener_error(address, next.port, "");
        if let Some(old) = old {
            self.retire_listener(old.id);
        }
        Ok(())
    }

    fn retire_listener(&mut self, id: u64) {
        self.transport.stop_accept(id);
        // Only cancel unfinished authentication on this retired endpoint.
        // Other addresses and authenticated sessions keep their channels.
        let pending: Vec<SessionId> = self
            .sessions
            .iter()
            .filter(|(_, session)| {
                session.state.incoming
                    && session.channel.listener() == id
                    && session.state.phase < Phase::AwaitOffer
            })
            .map(|(session, _)| *session)
            .collect();
        for session in pending {
            self.close_session(session, "ListenerChanged");
        }
    }

    fn refresh_listeners(&mut self) {
        if !self.accepting || self.stopping || !self.can_bind_listeners() {
            return;
        }
        let Some(identity) = self.identity.as_ref() else {
            return;
        };
        if !LanIdentity::current_verifier(identity.verifier()) {
            return;
        }
        let listen_all = identity.listen_all();
        let available: HashSet<String> = if listen_all {
            HashSet::from([ALL_INTERFACES.to_string()])
        } else {
            self.interfaces
                .iter()
                .map(|interface| interface.address.clone())
                .collect()
        };
        let desired: Vec<(String, u32, bool)> = if listen_all {
            vec![ALL_INTERFACES.to_string()]
        } else {
            self.interfaces
                .iter()
                .map(|interface| interface.address.clone())
                .collect()
        }
        .into_iter()
        .map(|address| {
            let port = identity.port_for(&address);
            let initialize = !identity.has_port_for(&address);
            (address, port, initialize)
        })
        .collect();
        let stale: Vec<String> = self
            .listeners
            .keys()
            .filter(|address| !available.contains(*address))
            .cloned()
            .collect();
        for address in stale {
            let id = self.listeners.get(&address).map(|listener| listener.id);
            if let Some(id) = id {
                self.retire_listener(id);
            }
            self.listeners.remove(&address);
        }
        let stale_errors: Vec<String> = self
            .listener_errors
            .keys()
            .filter(|address| !available.contains(*address))
            .cloned()
            .collect();
        for address in stale_errors {
            self.listener_errors.remove(&address);
            self.listener_warnings.remove(&address);
        }
        for (address, port, initialize) in desired {
            if let Err(error) = self.replace_listener(&address, port, initialize, initialize) {
                self.set_listener_error(&address, port, &error);
            }
        }
    }

    fn handle_event(&mut self, event: Event) {
        let id = event.channel.id();
        if !self.sessions.contains_key(&id) {
            let listener_known = self
                .listeners
                .values()
                .any(|listener| listener.id == event.channel.listener());
            if event.kind != EventKind::Open
                || !event.channel.incoming()
                || self.stopping
                || !listener_known
            {
                self.transport.close(&event.channel);
                return;
            }
            let mut state = LanSession::new(true);
            state.epoch = self.epoch;
            self.sessions.insert(
                id,
                Session {
                    state,
                    channel: event.channel.clone(),
                    target: DialEndpoint {
                        kind: DialKind::IpLiteral,
                        host: String::new(),
                        port: 0,
                    },
                    observed_host_key: String::new(),
                    signals: Arc::new(SessionSignals::default()),
                    peer: None,
                },
            );
        }
        let Some(session) = self.sessions.get_mut(&id) else {
            return;
        };
        if session.closing() {
            return;
        }
        if let Some(hook) = &self.hooks.diagnostic {
            let diagnostic = session.channel.dial_diagnostic();
            if !diagnostic.is_empty() && session.state.phase == Phase::Connecting {
                let outcome = match event.kind {
                    EventKind::Open => "open".to_string(),
                    _ => event
                        .payload
                        .split(':')
                        .next()
                        .unwrap_or_default()
                        .to_string(),
                };
                hook(&format!("{diagnostic} result={outcome}"));
            }
        }
        match event.kind {
            EventKind::Open => {
                let actions = session.state.on_open(Instant::now());
                match actions {
                    Ok(actions) => {
                        for action in actions {
                            self.apply(id, action);
                        }
                    }
                    Err(_) => self.fail(id, "InvalidSignal", 0),
                }
            }
            EventKind::Closed => {
                let reason = if let Some(fingerprint) = event
                    .payload
                    .strip_prefix("HostKeyChanged:")
                    .filter(|fingerprint| valid_fingerprint(fingerprint))
                {
                    if let Some(session) = self.sessions.get_mut(&id) {
                        session.observed_host_key = fingerprint.to_string();
                    }
                    "HostKeyChanged".to_string()
                } else if event.payload.is_empty() {
                    "ConnectionClosed".to_string()
                } else {
                    event.payload.clone()
                };
                self.close_session(id, &reason);
            }
            EventKind::Message => self.message(id, &event.payload),
        }
    }

    fn message(&mut self, id: SessionId, text: &str) {
        let now = Instant::now();
        let result = {
            let Some(session) = self.sessions.get_mut(&id) else {
                return;
            };
            if session.state.phase == Phase::AwaitAuth {
                session.state.ipv6 = session.channel.remote_address().contains(':');
            }
            session.state.on_text(text, now)
        };
        match result {
            Ok(actions) => {
                for action in actions {
                    self.apply(id, action);
                }
            }
            Err("InvalidCredentials") => self.close_session(id, "InvalidCredentials"),
            Err(_) => self.fail(id, "InvalidSignal", 0),
        }
    }

    fn apply(&mut self, id: SessionId, action: crate::lan_session::Action) {
        use crate::lan_session::Action;
        match action {
            Action::Send { message, sequenced } => {
                self.send(id, message, sequenced);
            }
            Action::Authenticate {
                request_id: _,
                password,
            } => self.authenticate(id, password),
            Action::Prepare => {
                if self.prepare(id).is_err() {
                    self.fail(id, "InvalidSignal", 0);
                }
            }
            Action::DeliverToPeer(text) => {
                let delivered = self
                    .sessions
                    .get(&id)
                    .and_then(|session| {
                        session
                            .peer
                            .as_ref()
                            .map(|peer| peer.receive_direct_signal(&text))
                    })
                    .unwrap_or(false);
                if !delivered {
                    self.fail(id, "InvalidSignal", 0);
                }
            }
            Action::Close {
                reason,
                retry_after,
            } => {
                if let (Some(retry), Some(session)) = (retry_after, self.sessions.get(&id)) {
                    if !session.state.incoming
                        && matches!(reason.as_str(), "AuthenticationRateLimited" | "Busy")
                    {
                        let endpoint = format_endpoint(&session.target.host, session.target.port);
                        self.retry.defer(&endpoint, retry, Instant::now());
                    }
                }
                self.close_session(id, &reason);
            }
        }
    }

    fn fail(&mut self, id: SessionId, error: &str, retry_after: i32) {
        let Some(session) = self.sessions.get(&id) else {
            return;
        };
        if session.closing() {
            return;
        }
        // A peer that has not seen the offer cannot know the session id yet.
        let unsequenced = session.state.session_id.is_empty()
            || (session.state.incoming && session.state.phase < Phase::AwaitOffer);
        let request_id = session.state.auth_request.clone();
        let mut reply = failure_reply(error, retry_after);
        if unsequenced {
            reply["request_id"] = Value::String(request_id);
        }
        self.send(id, reply, !unsequenced);
        self.close_session(id, error);
    }

    fn send(&mut self, id: SessionId, mut message: Value, sequenced: bool) -> bool {
        message["version"] = json!(2);
        if sequenced {
            let Some(session) = self.sessions.get(&id) else {
                return false;
            };
            message["session_id"] = Value::String(session.state.session_id.clone());
            message["seq"] = json!(session.state.send_seq + 1);
        }
        let Some(session) = self.sessions.get(&id) else {
            return false;
        };
        let discard_on_close = message.get("type").and_then(Value::as_str) == Some("auth");
        let channel = session.channel.clone();
        let closing = session.closing();
        let text = message.to_string();
        if closing || !self.transport.send(&channel, &text, discard_on_close) {
            self.close_session(id, "SignalSendFailed");
            return false;
        }
        if sequenced {
            if let Some(session) = self.sessions.get_mut(&id) {
                session.state.send_seq += 1;
            }
        }
        true
    }

    fn authenticate(&mut self, id: SessionId, password: String) {
        if !valid_password(&password) {
            self.fail(id, "InvalidCredentials", 0);
            return;
        }
        if self.auth_jobs.len() >= MAX_AUTH_JOBS {
            self.fail(id, "Busy", 1);
            return;
        }
        let Some(session) = self.sessions.get(&id) else {
            return;
        };
        let source = session.channel.remote_address();
        let delay = self.credential_limiter.admit(&source);
        if delay > 0 {
            self.fail(id, "AuthenticationRateLimited", delay);
            return;
        }
        let Some(identity) = self.identity.as_ref() else {
            self.fail(id, "Busy", 1);
            return;
        };
        let record = identity.verifier().clone();
        let target = identity.id().to_string();
        if let Some(session) = self.sessions.get_mut(&id) {
            session.state.begin_authentication();
        }
        let limiter = self.auth_limiter.clone();
        let (sender, receiver) = mpsc::channel();
        self.auth_jobs.push(AuthJob {
            session: id,
            result: receiver,
        });
        thread::spawn(move || {
            let outcome = catch_unwind(AssertUnwindSafe(|| {
                limiter.verify(&source, &target, || {
                    LanIdentity::verify_password(&record, &password)
                })
            }));
            let result = match outcome {
                Ok(Ok(result)) => Ok(result),
                Ok(Err(_)) | Err(_) => Err(()),
            };
            let _ = sender.send(result);
        });
    }

    fn prepare(&mut self, id: SessionId) -> Result<(), ()> {
        let admitted = self
            .sessions
            .values()
            .filter(|session| {
                !session.closing()
                    && (session.state.phase == Phase::Preparing
                        || session.state.phase >= Phase::AwaitOffer)
            })
            .count();
        if admitted >= MAX_ADMITTED_SESSIONS || self.prepare_jobs.len() >= MAX_PREPARE_JOBS {
            self.fail(id, "Busy", 0);
            return Ok(());
        }
        let info = {
            let session = self.sessions.get_mut(&id).ok_or(())?;
            session.state.phase = Phase::Preparing;
            if session.state.incoming {
                let local_id = self
                    .identity
                    .as_ref()
                    .map(|identity| identity.id().to_string())
                    .ok_or(())?;
                let session_id = random_hex(16).map_err(|_| ())?;
                let remote_id = random_hex(16).map_err(|_| ())?;
                session
                    .state
                    .set_session_ids(session_id, local_id, remote_id);
            }
            session.info(id)
        };
        let work = {
            let Some(hook) = self.hooks.prepare.as_ref() else {
                return Err(());
            };
            // A panicking hook fails preparation like a throwing one did.
            catch_unwind(AssertUnwindSafe(|| hook(&info)))
                .ok()
                .flatten()
                .ok_or(())?
        };
        let Some(session) = self.sessions.get(&id) else {
            return Err(());
        };
        let options = DirectPeerOptions {
            local_id: session.state.local_id.clone(),
            remote_id: session.state.remote_id.clone(),
            session_id: session.state.session_id.clone(),
            local_address: session.channel.local_address(),
            remote_address: session.channel.remote_address(),
            offerer: !session.state.incoming,
        };
        let incoming = session.state.incoming;
        let signals = session.signals.clone();
        let (sender, receiver) = mpsc::channel();
        self.prepare_jobs.push(PrepareJob {
            session: id,
            result: receiver,
        });
        thread::spawn(move || {
            let prepared = run_prepare(work, options, incoming, signals);
            let _ = sender.send(prepared);
        });
        Ok(())
    }

    fn poll_auth_jobs(&mut self) {
        loop {
            let mut found = None;
            for (index, job) in self.auth_jobs.iter_mut().enumerate() {
                match job.result.try_recv() {
                    Ok(result) => {
                        found = Some((index, job.session, result));
                        break;
                    }
                    Err(TryRecvError::Disconnected) => {
                        found = Some((index, job.session, Err(())));
                        break;
                    }
                    Err(TryRecvError::Empty) => {}
                }
            }
            let Some((index, id, result)) = found else {
                break;
            };
            self.auth_jobs.swap_remove(index);
            let Some(session) = self.sessions.get(&id) else {
                continue;
            };
            if session.closing() || self.stopping || session.state.epoch != self.epoch {
                continue;
            }
            match result {
                Err(()) => self.fail(id, "Busy", 1),
                Ok(result) if result.retry_after > 0 => {
                    self.fail(id, "AuthenticationRateLimited", result.retry_after);
                }
                Ok(result) if !result.authenticated => {
                    self.fail(id, "InvalidCredentials", 0);
                }
                Ok(_) => {
                    if self.prepare(id).is_err() {
                        self.fail(id, "PeerPreparationFailed", 0);
                    }
                }
            }
        }
    }

    fn poll_prepare_jobs(&mut self) {
        loop {
            let mut found = None;
            for (index, job) in self.prepare_jobs.iter_mut().enumerate() {
                match job.result.try_recv() {
                    Ok(prepared) => {
                        found = Some((index, job.session, prepared));
                        break;
                    }
                    Err(TryRecvError::Disconnected) => {
                        found = Some((
                            index,
                            job.session,
                            Prepared {
                                peer: None,
                                failed: true,
                            },
                        ));
                        break;
                    }
                    Err(TryRecvError::Empty) => {}
                }
            }
            let Some((index, id, prepared)) = found else {
                break;
            };
            self.prepare_jobs.swap_remove(index);
            let Some(session) = self.sessions.get_mut(&id) else {
                continue;
            };
            if let Some(peer) = prepared.peer {
                session.peer = Some(peer);
            }
            if prepared.failed {
                session.signals.failed.store(true, Ordering::SeqCst);
            }
            let incoming = session.state.incoming;
            let epoch_changed = incoming && session.state.epoch != self.epoch;
            if session.closing() || self.stopping || epoch_changed {
                self.dispose(id);
                continue;
            }
            if session.peer.is_none() || session.signals.has_failed() {
                let reason = failure_reason(session.signals.failure_code())
                    .unwrap_or("PeerPreparationFailed");
                self.fail(id, reason, 0);
                continue;
            }
            let channel = session.channel.clone();
            let now = Instant::now();
            self.emit_attached(id);
            self.transport.authenticated(&channel);
            let actions = {
                let Some(session) = self.sessions.get_mut(&id) else {
                    continue;
                };
                session.state.prepare_ready(now)
            };
            for action in actions {
                self.apply(id, action);
            }
            if !incoming {
                loop {
                    let next = {
                        let Some(session) = self.sessions.get_mut(&id) else {
                            break;
                        };
                        if session.closing() {
                            None
                        } else {
                            session.state.pop_pending()
                        }
                    };
                    let Some(text) = next else {
                        break;
                    };
                    self.message(id, &text);
                }
            }
        }
    }

    fn check_sessions(&mut self, now: Instant) {
        let ids: Vec<SessionId> = self.sessions.keys().copied().collect();
        for id in ids {
            let Some(session) = self.sessions.get(&id) else {
                continue;
            };
            if session.closing() {
                continue;
            }
            if session.signals.has_failed() {
                let reason = failure_reason(session.signals.failure_code())
                    .unwrap_or("SecureTransportFailed");
                self.fail(id, reason, 0);
                continue;
            }
            if let Some(reason) = timeout_error(session, now) {
                self.fail(id, reason, 0);
                continue;
            }
            let (messages, invalid) = local_signals(session);
            for message in messages {
                if !self.send(id, message, true) {
                    break;
                }
            }
            if invalid {
                self.fail(id, "InvalidLocalSignal", 0);
                continue;
            }
            let ready = self.sessions.get(&id).is_some_and(|session| {
                !session.closing() && session.signals.take_ready() && !session.signals.has_failed()
            });
            if !ready {
                continue;
            }
            let Some(session) = self.sessions.get(&id) else {
                continue;
            };
            let credentials_changed = session.state.phase != Phase::Negotiating
                || self.stopping
                || (session.state.incoming && session.state.epoch != self.epoch);
            if credentials_changed {
                self.fail(id, "CredentialsChanged", 0);
                continue;
            }
            if let Some(session) = self.sessions.get_mut(&id) {
                let _ = session.state.mark_ready();
            }
            self.emit_connected(id);
        }
    }

    fn refresh_interfaces(&mut self, now: Instant) {
        let due = !self.stopping
            && self.interface_check.map_or(true, |checked| {
                now.duration_since(checked) >= INTERFACE_REFRESH
            });
        if !due {
            return;
        }
        self.interface_check = Some(now);
        let local = local_ip_interfaces(false);
        if self.controller_peer.is_none() {
            let listen_all = self.identity.as_ref().is_some_and(LanIdentity::listen_all);
            self.interfaces = if listen_all {
                local.clone()
            } else {
                local_ip_interfaces(true)
            };
            self.refresh_listeners();
        }
        let available: HashSet<String> = local
            .iter()
            .map(|interface| interface.address.clone())
            .collect();
        let stale: Vec<SessionId> = self
            .sessions
            .iter()
            .filter(|(_, session)| {
                let address = session.channel.local_address();
                // shortcut: loopback channels exist only in tests (the dial
                // parser and MiniRTC reject loopback) and loopback is never an
                // interface, so keep them out of removed-interface teardown.
                let loopback = address
                    .parse::<std::net::IpAddr>()
                    .is_ok_and(|ip| ip.is_loopback());
                session.state.phase != Phase::Connecting
                    && !address.is_empty()
                    && !loopback
                    && !available.contains(&address)
            })
            .map(|(id, _)| *id)
            .collect();
        for id in stale {
            self.close_session(id, "InterfaceRemoved");
        }
    }

    fn poll_cleanup_jobs(&mut self) {
        let mut index = 0;
        while index < self.cleanup_jobs.len() {
            match self.cleanup_jobs[index].try_recv() {
                Ok(()) | Err(TryRecvError::Disconnected) => {
                    self.cleanup_jobs.swap_remove(index);
                }
                Err(TryRecvError::Empty) => index += 1,
            }
        }
    }

    fn erase_closed_sessions(&mut self) {
        let pending: HashSet<SessionId> = self
            .auth_jobs
            .iter()
            .map(|job| job.session)
            .chain(self.prepare_jobs.iter().map(|job| job.session))
            .collect();
        let finished: Vec<SessionId> = self
            .sessions
            .iter()
            .filter(|(id, session)| session.closing() && !pending.contains(id))
            .map(|(id, _)| *id)
            .collect();
        for id in finished {
            if let Some(mut session) = self.sessions.remove(&id) {
                session.state.phase = Phase::Closed;
            }
        }
    }

    fn maybe_shutdown_network(&mut self) {
        if self.stopping
            && !self.network_drained
            && self.sessions.is_empty()
            && self.auth_jobs.is_empty()
            && self.prepare_jobs.is_empty()
            && self.cleanup_jobs.is_empty()
            && self.reset_job.is_none()
        {
            self.transport.shutdown();
            self.network_drained = true;
        }
    }

    fn close_session(&mut self, id: SessionId, error: &str) {
        let Some(session) = self.sessions.get_mut(&id) else {
            return;
        };
        // The session itself may already have recorded a pre-session error
        // while the manager still owes the socket teardown and hooks.
        if session.signals.is_closing() {
            return;
        }
        let incoming = session.state.incoming;
        let channel = session.channel.clone();
        let session_id = session.state.session_id.clone();
        let established = !session_id.is_empty() && session.state.phase >= Phase::AwaitOffer;
        session.signals.close();
        if error.is_empty() && established {
            session.state.send_seq += 1;
            let bye = json!({
                "version": 2,
                "type": "bye",
                "session_id": session_id,
                "seq": session.state.send_seq,
            })
            .to_string();
            let _ = self.transport.send(&channel, &bye, false);
        }
        session.state.close(error);
        self.transport.close(&channel);
        if let (Some(hook), info) = (&self.hooks.closed, session.info(id)) {
            hook(&info);
        }
        self.dispose(id);
        if !error.is_empty() && !incoming && !self.stopping {
            self.emit_error(error);
        }
    }

    fn dispose(&mut self, id: SessionId) {
        let Some(session) = self.sessions.get_mut(&id) else {
            return;
        };
        let Some(peer) = session.peer.take() else {
            return;
        };
        if self.controller_peer.is_some() {
            // The caller owns the controller peer and closes it after draining
            // the manager.
            return;
        }
        let (sender, receiver) = mpsc::channel();
        self.cleanup_jobs.push(receiver);
        thread::spawn(move || {
            peer.close_direct_session();
            drop(peer);
            let _ = sender.send(());
        });
    }
}

impl Drop for SessionManager {
    fn drop(&mut self) {
        self.stop();
        while !self.quiescent() {
            self.tick();
            thread::sleep(Duration::from_millis(2));
        }
        self.transport.shutdown();
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn run_prepare(
    work: PrepareWork,
    options: DirectPeerOptions,
    incoming: bool,
    signals: Arc<SessionSignals>,
) -> Prepared {
    if signals.is_closing() {
        return Prepared {
            peer: None,
            failed: false,
        };
    }
    let Some(peer) = work() else {
        return Prepared {
            peer: None,
            failed: false,
        };
    };
    if signals.is_closing() {
        return Prepared {
            peer: Some(peer),
            failed: false,
        };
    }
    let callbacks: Arc<dyn DirectCallbacks> = signals.clone();
    let failed = if peer.init_direct(&options, callbacks) {
        !signals.is_closing() && !peer.start_direct_session(!incoming)
    } else {
        true
    };
    Prepared {
        peer: Some(peer),
        failed,
    }
}

fn failure_reason(code: i32) -> Option<&'static str> {
    match code {
        1 => Some("InvalidSignal"),
        2 => Some("SignalSendFailed"),
        3 => Some("DtlsHandshakeFailed"),
        4 => Some("RequiredCryptoUnsupported"),
        5 => Some("SrtpInstallFailed"),
        6 => Some("NetworkPolicyFailed"),
        7 => Some("FingerprintMissing"),
        8 => Some("FingerprintMismatch"),
        9 => Some("SrtpKeyExportFailed"),
        _ => None,
    }
}

fn timeout_error(session: &Session, now: Instant) -> Option<&'static str> {
    let phase = session.state.phase;
    if phase == Phase::Connected || phase == Phase::Closing {
        return None;
    }
    let deadline = session.state.deadline?;
    if now < deadline {
        return None;
    }
    if phase == Phase::Connecting && is_dns_name(&session.target.host) {
        return None;
    }
    Some(if phase == Phase::Negotiating {
        "IceConnectionTimeout"
    } else {
        "Timeout"
    })
}

fn local_signals(session: &Session) -> (Vec<Value>, bool) {
    let mut queue = lock(&session.signals.signals);
    let mut messages = Vec::new();
    while let Some(raw) = queue.pop() {
        let Ok(text) = String::from_utf8(raw) else {
            return (messages, true);
        };
        match local_signal(
            &text,
            &session.state.session_id,
            &session.state.local_id,
            &session.state.remote_id,
        ) {
            Ok(message) => messages.push(message),
            Err(()) => return (messages, true),
        }
    }
    (messages, false)
}

fn local_signal(raw: &str, session_id: &str, local_id: &str, remote_id: &str) -> Result<Value, ()> {
    let value: Value = serde_json::from_str(raw).map_err(|_| ())?;
    if value.get("transmission_id").and_then(Value::as_str) != Some(session_id)
        || value.get("user_id").and_then(Value::as_str) != Some(local_id)
        || value.get("remote_user_id").and_then(Value::as_str) != Some(remote_id)
    {
        return Err(());
    }
    let kind = value.get("type").and_then(Value::as_str).ok_or(())?;
    match kind {
        "offer" | "answer" => {
            let sdp = value.get("sdp").cloned().ok_or(())?;
            Ok(json!({"type": kind, "sdp": sdp}))
        }
        "new_candidate" => {
            let ufrag = value.get("ufrag").cloned().ok_or(())?;
            let sdp = value.get("sdp").and_then(Value::as_str).ok_or(())?;
            let mut out = json!({"type": "candidate", "ufrag": ufrag});
            if sdp == "a=end-of-candidates\r\n" {
                out["end_of_candidates"] = json!(true);
            } else {
                out["candidate"] = json!(sdp);
            }
            Ok(out)
        }
        _ => Err(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    struct NoopPeer;

    impl LanPeer for NoopPeer {
        fn init_direct(
            &self,
            _options: &DirectPeerOptions,
            _callbacks: Arc<dyn DirectCallbacks>,
        ) -> bool {
            true
        }

        fn start_direct_session(&self, _offerer: bool) -> bool {
            true
        }

        fn receive_direct_signal(&self, _message: &str) -> bool {
            true
        }

        fn close_direct_session(&self) {}
    }

    fn directory(name: &str) -> PathBuf {
        static SERIAL: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "cacrremote-lan-manager-{name}-{}-{}",
            std::process::id(),
            SERIAL.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        path
    }

    fn free_port() -> u32 {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        u32::from(listener.local_addr().unwrap().port())
    }

    fn host_fingerprint(manager: &SessionManager) -> String {
        let identity = manager.identity().expect("host identity");
        let pem = crate::private_file::read(&identity.certificate()).unwrap();
        let certificate = openssl::x509::X509::from_pem(pem.as_bytes()).unwrap();
        crate::lan_certificate::certificate_fingerprint(&certificate)
    }

    #[test]
    fn direct_error_codes_match_the_native_enumeration() {
        assert_eq!(DirectError::InvalidSignal.code(), 1);
        assert_eq!(DirectError::SrtpKeyExportFailed.code(), 9);
        assert_eq!(failure_reason(0), None);
        assert_eq!(failure_reason(8), Some("FingerprintMismatch"));
    }

    #[test]
    fn local_signals_are_validated_and_rewritten() {
        let offer = json!({
            "transmission_id": "a".repeat(32),
            "user_id": "b".repeat(32),
            "remote_user_id": "c".repeat(32),
            "type": "offer",
            "sdp": "v=0",
        })
        .to_string();
        assert_eq!(
            local_signal(&offer, &"a".repeat(32), &"b".repeat(32), &"c".repeat(32)).unwrap(),
            json!({"type": "offer", "sdp": "v=0"})
        );
        let end = json!({
            "transmission_id": "a".repeat(32),
            "user_id": "b".repeat(32),
            "remote_user_id": "c".repeat(32),
            "type": "new_candidate",
            "ufrag": "u",
            "sdp": "a=end-of-candidates\r\n",
        })
        .to_string();
        assert_eq!(
            local_signal(&end, &"a".repeat(32), &"b".repeat(32), &"c".repeat(32)).unwrap(),
            json!({"type": "candidate", "ufrag": "u", "end_of_candidates": true})
        );
        let wrong_user = offer.replace(&"b".repeat(32), &"d".repeat(32));
        assert!(local_signal(
            &wrong_user,
            &"a".repeat(32),
            &"b".repeat(32),
            &"c".repeat(32)
        )
        .is_err());
        assert!(local_signal("not json", "", "", "").is_err());
    }

    #[test]
    fn an_open_session_times_out_with_the_original_reason() {
        let host_directory = directory("timeout-host");
        let mut host = SessionManager::host(&host_directory, Hooks::default()).expect("host");
        let ready_deadline = Instant::now() + Duration::from_secs(10);
        while host.take_new_password().is_empty() {
            assert!(
                Instant::now() < ready_deadline,
                "password generation stalled"
            );
            host.tick();
            thread::sleep(Duration::from_millis(2));
        }
        let port = free_port();
        host.configure(ALL_INTERFACES, port).expect("configure");
        let fingerprint = host_fingerprint(&host);

        let errors = Arc::new(Mutex::new(Vec::<String>::new()));
        let captured = errors.clone();
        let hooks = Hooks {
            error: Some(Box::new(move |error| {
                captured.lock().unwrap().push(error.to_string());
            })),
            ..Hooks::default()
        };
        let mut controller =
            SessionManager::controller(Arc::new(NoopPeer), hooks).expect("controller");
        controller
            .connect_endpoint(
                DialEndpoint {
                    kind: DialKind::IpLiteral,
                    host: "::1".into(),
                    port,
                },
                "Ab3d9Z".into(),
                &fingerprint,
                false,
            )
            .expect("connect");

        // The host manager is never ticked, so the auth result never arrives.
        let open_deadline = Instant::now() + Duration::from_secs(10);
        while !controller
            .sessions
            .values()
            .any(|session| session.state.phase == Phase::AwaitAuthResult)
        {
            assert!(Instant::now() < open_deadline, "channel never opened");
            controller.tick();
            thread::sleep(Duration::from_millis(5));
        }
        for session in controller.sessions.values_mut() {
            session.state.deadline = Some(Instant::now());
        }
        controller.tick();
        assert!(controller.sessions.is_empty());
        assert!(errors
            .lock()
            .unwrap()
            .iter()
            .any(|error| error == "Timeout"));
    }
}
