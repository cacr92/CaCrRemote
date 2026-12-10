//! File-transfer and file-browser integration tests over the public
//! `FileReceiver`, transfer session and browser APIs.

use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use cacrremote_controller::file_browser::{Callbacks, FileBrowser};
use cacrremote_controller::file_transfer_core::{
    Options, ReceiveState, ReceiveStatus, Session, Status,
};
use cacrremote_core::file_receiver::FileReceiver;
use cacrremote_wire::constants::{FILE_FEEDBACK_STREAM, FILE_STREAM};
use cacrremote_wire::file_transfer::decode_file_transfer_ack;

type Acks = Arc<Mutex<Vec<Vec<u8>>>>;
type Progress = Arc<Mutex<Vec<ReceiveState>>>;

fn temp_root(tag: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!(
        "cacrremote-integration-files-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock before the epoch")
            .as_nanos()
    ));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).expect("temp root");
    root
}

#[test]
fn chunks_and_feedback_acks_complete_a_file_transfer() {
    let root = temp_root("transfer");
    let output = root.join("output");
    fs::create_dir_all(&output).expect("output directory");
    let source = root.join("payload.bin");
    let content: Vec<u8> = (0..300_000).map(|index| (index % 251) as u8).collect();
    fs::write(&source, &content).expect("source file");

    let acks: Acks = Arc::new(Mutex::new(Vec::new()));
    let progress: Progress = Arc::new(Mutex::new(Vec::new()));
    let receiver_acks = acks.clone();
    let receiver_progress = progress.clone();
    let receiver = Arc::new(FileReceiver::with_directory(
        output.clone(),
        Some(Arc::new(move |stream: &str, bytes: &[u8]| {
            if stream == FILE_FEEDBACK_STREAM {
                receiver_acks.lock().unwrap().push(bytes.to_vec());
            }
            0
        })),
        Some(Arc::new(move |state: &ReceiveState| {
            receiver_progress.lock().unwrap().push(state.clone());
        })),
    ));

    let sender_receiver = receiver.clone();
    let sender = Session::new(
        Some(Arc::new(move |stream: &str, bytes: &[u8]| {
            if stream == FILE_STREAM {
                assert!(sender_receiver.on_data(bytes, Instant::now()));
            }
            0
        })),
        None,
        None,
        Options::default(),
    );
    assert!(sender.start(&source, b"payload.bin", Instant::now()));

    let mut now = Instant::now();
    let mut feedback = 0usize;
    for _ in 0..4000 {
        receiver.poll(now);
        sender.pump(now);
        for ack in std::mem::take(&mut *acks.lock().unwrap()) {
            assert!(
                decode_file_transfer_ack(&ack).is_some(),
                "malformed feedback"
            );
            sender.ack(&ack, now);
            feedback += 1;
        }
        let complete = progress
            .lock()
            .unwrap()
            .last()
            .is_some_and(|state| state.status == ReceiveStatus::Completed);
        if complete {
            break;
        }
        now += Duration::from_millis(10);
        std::thread::sleep(Duration::from_millis(1));
    }

    let states = progress.lock().unwrap();
    let last = states.last().expect("progress callbacks");
    assert_eq!(last.status, ReceiveStatus::Completed);
    assert_eq!(last.total, content.len() as u64);
    assert_eq!(last.received, content.len() as u64);
    assert!(states
        .iter()
        .any(|state| state.status == ReceiveStatus::Receiving));
    drop(states);

    assert!(feedback > 0, "the receiver must feedback chunk ACKs");
    assert_eq!(sender.snapshot().status, Status::Completed);
    assert_eq!(sender.snapshot().acknowledged, content.len() as u64);
    assert_eq!(
        fs::read(output.join("payload.bin")).expect("received file"),
        content
    );
}

#[test]
fn file_browser_lists_a_local_directory_and_emits_an_event() {
    let root = temp_root("browser");
    fs::write(root.join("one.txt"), b"payload").expect("listed file");

    let browser = FileBrowser::new(Callbacks {
        send: Arc::new(|_: &str, _: &serde_json::Value| true),
        enqueue: Arc::new(|_: &str, _: &str, _: u32, _: &str, _: bool| false),
        reserve: Arc::new(|_: &str, _: u32, _: &std::path::Path| false),
        cancel: None,
        drop_directory: None,
        observe: None,
    });
    let id = browser.list("controller", root.to_str().expect("UTF-8 temp path"), true);

    let deadline = Instant::now() + Duration::from_secs(5);
    let events = loop {
        let events = browser.take_events("controller");
        if !events.is_empty() {
            break events;
        }
        assert!(Instant::now() < deadline, "file browser listing timed out");
        std::thread::sleep(Duration::from_millis(10));
    };
    browser.stop();

    assert_eq!(events.len(), 1);
    assert_eq!(events[0].id, id);
    assert_eq!(events[0].result["ok"], serde_json::Value::Bool(true));
    let entries = events[0].result["entries"]
        .as_array()
        .expect("entries array");
    assert!(entries.iter().any(|entry| entry["name"] == "one.txt"));
}
