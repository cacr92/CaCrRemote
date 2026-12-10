//! LAN manager end-to-end flow over a real loopback TLS signaling channel.
//!
//! The fake peers only exchange MiniRTC-native offers/answers and report the
//! connected edge, so the host and controller state machines exercise the
//! real auth, TLS and listener paths.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use cacrremote_core::lan_identity::{DialEndpoint, DialKind, ALL_INTERFACES};
use cacrremote_core::lan_identity_store::LanIdentity;
use cacrremote_core::lan_manager::{
    DirectCallbacks, DirectPeerOptions, Hooks, LanPeer, PeerConnectionStatus, SessionManager,
};

#[derive(Default)]
struct FakePeer {
    options: Mutex<Option<DirectPeerOptions>>,
    callbacks: Mutex<Option<Arc<dyn DirectCallbacks>>>,
}

impl FakePeer {
    fn signal(&self, kind: &str, extra: Value) {
        let options = self.options.lock().unwrap().clone();
        let callbacks = self.callbacks.lock().unwrap().clone();
        let (Some(options), Some(callbacks)) = (options, callbacks) else {
            return;
        };
        let mut message = json!({
            "transmission_id": options.session_id,
            "user_id": options.local_id,
            "remote_user_id": options.remote_id,
            "type": kind,
        });
        if let Some(extra) = extra.as_object() {
            for (key, value) in extra {
                message[key] = value.clone();
            }
        }
        let _ = callbacks.send_signal(message.to_string().as_bytes());
    }

    fn connected(&self) {
        if let Some(callbacks) = self.callbacks.lock().unwrap().clone() {
            callbacks.connection_status(PeerConnectionStatus::Connected);
        }
    }
}

impl LanPeer for FakePeer {
    fn init_direct(
        &self,
        options: &DirectPeerOptions,
        callbacks: Arc<dyn DirectCallbacks>,
    ) -> bool {
        *self.callbacks.lock().unwrap() = Some(callbacks);
        *self.options.lock().unwrap() = Some(options.clone());
        true
    }

    fn start_direct_session(&self, offerer: bool) -> bool {
        if offerer {
            self.signal("offer", json!({"sdp": "v=0"}));
        }
        true
    }

    fn receive_direct_signal(&self, message: &str) -> bool {
        let Ok(value) = serde_json::from_str::<Value>(message) else {
            return false;
        };
        match value.get("type").and_then(Value::as_str) {
            Some("offer") => {
                self.signal("answer", json!({"sdp": "v=0"}));
                self.connected();
            }
            Some("answer") => self.connected(),
            _ => {}
        }
        true
    }

    fn close_direct_session(&self) {}
}

#[derive(Default)]
struct Recorder {
    connected: Mutex<Vec<(Option<String>, String)>>,
    closed: Mutex<Vec<String>>,
    errors: Mutex<Vec<String>>,
}

impl Recorder {
    fn connected(&self) -> usize {
        self.connected.lock().unwrap().len()
    }

    fn closed_with(&self, error: &str) -> bool {
        self.closed.lock().unwrap().iter().any(|item| item == error)
    }

    fn errored_with(&self, error: &str) -> bool {
        self.errors.lock().unwrap().iter().any(|item| item == error)
    }
}

fn hooks(recorder: &Arc<Recorder>) -> Hooks {
    let connected = recorder.clone();
    let closed = recorder.clone();
    let errors = recorder.clone();
    Hooks {
        connected: Some(Box::new(move |info| {
            connected
                .connected
                .lock()
                .unwrap()
                .push((info.device_id.clone(), info.channel.peer_fingerprint()));
        })),
        closed: Some(Box::new(move |info| {
            closed.closed.lock().unwrap().push(info.error.clone());
        })),
        error: Some(Box::new(move |error| {
            errors.errors.lock().unwrap().push(error.to_string());
        })),
        ..Hooks::default()
    }
}

fn host_hooks(recorder: &Arc<Recorder>) -> Hooks {
    let mut hooks = hooks(recorder);
    hooks.prepare = Some(Box::new(|_| {
        Some(Box::new(|| {
            Some(Arc::new(FakePeer::default()) as Arc<dyn LanPeer>)
        }))
    }));
    hooks
}

fn directory(name: &str) -> PathBuf {
    static SERIAL: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let path = std::env::temp_dir().join(format!(
        "cacrremote-lan-flow-{name}-{}-{}",
        std::process::id(),
        SERIAL.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&path);
    std::fs::create_dir_all(&path).unwrap();
    path
}

fn free_port() -> u32 {
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    u32::from(listener.local_addr().unwrap().port())
}

fn fingerprint(host: &SessionManager) -> String {
    let identity = host.identity().expect("host identity");
    let pem = cacrremote_core::private_file::read(&identity.certificate()).unwrap();
    let certificate = openssl::x509::X509::from_pem(pem.as_bytes()).unwrap();
    cacrremote_core::lan_certificate::certificate_fingerprint(&certificate)
}

fn open_host(directory: PathBuf, recorder: Arc<Recorder>) -> SessionManager {
    let mut host = SessionManager::host(directory, host_hooks(&recorder)).expect("host manager");
    let deadline = Instant::now() + Duration::from_secs(10);
    while host.password_pending() {
        assert!(Instant::now() < deadline, "initial LAN password stalled");
        host.tick();
        thread::sleep(Duration::from_millis(2));
    }
    host.set_password("Ab3d9Z".into())
        .expect("set LAN password");
    while host.password_pending() {
        assert!(Instant::now() < deadline, "LAN password change stalled");
        host.tick();
        thread::sleep(Duration::from_millis(2));
    }
    let verifier = host.identity().expect("host identity").verifier().clone();
    assert!(LanIdentity::verify_password(&verifier, "Ab3d9Z"));
    host
}

fn controller(recorder: Arc<Recorder>) -> SessionManager {
    SessionManager::controller(Arc::new(FakePeer::default()), hooks(&recorder))
        .expect("controller manager")
}

fn wait(managers: &mut [&mut SessionManager], timeout: Duration, done: impl Fn() -> bool) {
    let deadline = Instant::now() + timeout;
    loop {
        for manager in managers.iter_mut() {
            manager.tick();
        }
        if done() {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "session flow did not finish within {timeout:?}"
        );
        thread::sleep(Duration::from_millis(5));
    }
}

fn loopback(port: u32) -> DialEndpoint {
    DialEndpoint {
        kind: DialKind::IpLiteral,
        host: "::1".into(),
        port,
    }
}

#[test]
fn a_host_and_controller_reach_connected_over_loopback_tls() {
    let host_recorder = Arc::new(Recorder::default());
    let mut host = open_host(directory("connected-host"), host_recorder.clone());
    let port = free_port();
    host.configure(ALL_INTERFACES, port).expect("configure");
    let host_fingerprint = fingerprint(&host);

    let controller_recorder = Arc::new(Recorder::default());
    let mut controller = controller(controller_recorder.clone());
    controller
        .connect_endpoint(loopback(port), "Ab3d9Z".into(), &host_fingerprint, false)
        .expect("connect");

    wait(
        &mut [&mut host, &mut controller],
        Duration::from_secs(15),
        || host_recorder.connected() > 0 && controller_recorder.connected() > 0,
    );

    let host_id = host.identity().expect("identity").id().to_string();
    let connected = controller_recorder.connected.lock().unwrap().clone();
    assert_eq!(connected.len(), 1);
    assert_eq!(connected[0].0.as_deref(), Some(host_id.as_str()));
    assert_eq!(connected[0].1, host_fingerprint);
    assert_eq!(host_recorder.connected(), 1);
    assert!(host.has_incoming_session());
}

#[test]
fn a_wrong_password_closes_the_controller_session() {
    let host_recorder = Arc::new(Recorder::default());
    let mut host = open_host(directory("wrong-password-host"), host_recorder.clone());
    let port = free_port();
    host.configure(ALL_INTERFACES, port).expect("configure");
    let host_fingerprint = fingerprint(&host);

    let controller_recorder = Arc::new(Recorder::default());
    let mut controller = controller(controller_recorder.clone());
    controller
        .connect_endpoint(loopback(port), "Zz9x8Y".into(), &host_fingerprint, false)
        .expect("connect");

    wait(
        &mut [&mut host, &mut controller],
        Duration::from_secs(15),
        || {
            controller_recorder.closed_with("InvalidCredentials")
                || controller_recorder.errored_with("InvalidCredentials")
        },
    );
    assert!(controller_recorder.closed_with("InvalidCredentials"));
    assert_eq!(host_recorder.connected(), 0);
}

#[test]
fn two_controllers_connect_to_one_host_concurrently() {
    let host_recorder = Arc::new(Recorder::default());
    let mut host = open_host(directory("concurrent-host"), host_recorder.clone());
    let port = free_port();
    host.configure(ALL_INTERFACES, port).expect("configure");
    let host_fingerprint = fingerprint(&host);

    let first_recorder = Arc::new(Recorder::default());
    let second_recorder = Arc::new(Recorder::default());
    let mut first = controller(first_recorder.clone());
    let mut second = controller(second_recorder.clone());
    first
        .connect_endpoint(loopback(port), "Ab3d9Z".into(), &host_fingerprint, false)
        .expect("first connect");
    second
        .connect_endpoint(loopback(port), "Ab3d9Z".into(), &host_fingerprint, false)
        .expect("second connect");

    wait(
        &mut [&mut host, &mut first, &mut second],
        Duration::from_secs(20),
        || {
            host_recorder.connected() == 2
                && first_recorder.connected() == 1
                && second_recorder.connected() == 1
        },
    );
    assert_eq!(host_recorder.connected(), 2);
    assert_eq!(first_recorder.connected(), 1);
    assert_eq!(second_recorder.connected(), 1);
}
