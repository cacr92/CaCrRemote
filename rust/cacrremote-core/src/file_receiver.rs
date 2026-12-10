//! Desktop file receiver, from `apps/desktop/src/tools/file_transfer.{h,cpp}`.
//!
//! Chunk validation, assembly, ACKs, timeouts and cleanup live in
//! [`Session`]; this adapter owns the desktop destination policy
//! (`$HOME/Desktop`, created on first use) and the per-connection entry
//! points the host and the browser call.

use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard};
use std::time::Instant;

use cacrremote_controller::file_transfer_core::{Options, ReceiveProgressFn, SendFn, Session};

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    // INFALLIBLE: no code panics while holding these mutexes.
    mutex.lock().unwrap_or_else(|poison| poison.into_inner())
}

pub struct FileReceiver {
    directory: Mutex<PathBuf>,
    session: Session,
}

impl FileReceiver {
    /// Receives into [`Self::default_desktop_path`].
    pub fn new(send: Option<SendFn>, receive_progress: Option<ReceiveProgressFn>) -> Self {
        Self::with_directory(Self::default_desktop_path(), send, receive_progress)
    }

    pub fn with_directory(
        directory: PathBuf,
        send: Option<SendFn>,
        receive_progress: Option<ReceiveProgressFn>,
    ) -> Self {
        let session = Session::new(send, None, receive_progress, Options::default());
        session.set_directory(directory.clone());
        Self {
            directory: Mutex::new(directory),
            session,
        }
    }

    /// `$HOME/Desktop` on desktop platforms; empty when `HOME` is unset.
    /// Creation failure only logs: the session reports the write error later.
    pub fn default_desktop_path() -> PathBuf {
        desktop_path(std::env::var_os("HOME").map(PathBuf::from))
    }

    pub fn output_dir(&self) -> PathBuf {
        lock(&self.directory).clone()
    }

    pub fn set_output_dir(&self, directory: PathBuf) {
        *lock(&self.directory) = directory.clone();
        self.session.set_directory(directory);
    }

    pub fn on_data(&self, data: &[u8], now: Instant) -> bool {
        self.session.receive(data, now)
    }

    pub fn poll(&self, now: Instant) {
        self.session.pump(now);
    }

    pub fn cancel(&self) {
        self.session.cancel();
    }

    pub fn cancel_receive(&self, id: u32) {
        self.session.cancel_receive(id);
    }

    pub fn reserve_directory(&self, id: u32, directory: PathBuf) -> bool {
        self.session.reserve_directory(id, directory)
    }
}

fn desktop_path(home: Option<PathBuf>) -> PathBuf {
    let Some(home) = home else {
        return PathBuf::new();
    };
    let desktop = home.join("Desktop");
    if let Err(error) = std::fs::create_dir_all(&desktop) {
        crate::log_error!(
            "FileReceiver: failed to create desktop directory: {}",
            error
        );
    }
    desktop
}

#[cfg(test)]
mod tests {
    use super::*;
    use cacrremote_controller::file_transfer_core::{ReceiveState, ReceiveStatus};
    use std::fs;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::Arc;
    use std::time::Duration;

    fn tmp_root(tag: &str) -> PathBuf {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let root = std::env::temp_dir().join(format!(
            "cacrremote-receiver-{}-{tag}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("temp root");
        root
    }

    type Acks = Arc<Mutex<Vec<Vec<u8>>>>;
    type Receives = Arc<Mutex<Vec<ReceiveState>>>;

    fn receiver(directory: PathBuf, acks: &Acks, receives: &Receives) -> Arc<FileReceiver> {
        let acks = acks.clone();
        let receives = receives.clone();
        Arc::new(FileReceiver::with_directory(
            directory,
            Some(Arc::new(move |stream: &str, bytes: &[u8]| {
                if stream == cacrremote_wire::constants::FILE_FEEDBACK_STREAM {
                    acks.lock().unwrap().push(bytes.to_vec());
                }
                0
            })),
            Some(Arc::new(move |state: &ReceiveState| {
                receives.lock().unwrap().push(state.clone())
            })),
        ))
    }

    fn sender(receiver: &Arc<FileReceiver>) -> Session {
        let receiver = receiver.clone();
        Session::new(
            Some(Arc::new(move |stream: &str, bytes: &[u8]| {
                if stream == cacrremote_wire::constants::FILE_STREAM {
                    receiver.on_data(bytes, Instant::now());
                }
                0
            })),
            None,
            None,
            Options::default(),
        )
    }

    fn drive(sender: &Session, receiver: &FileReceiver, acks: &Acks, receives: &Receives) {
        let mut now = Instant::now();
        for _ in 0..4000 {
            receiver.poll(now);
            sender.pump(now);
            for ack in std::mem::take(&mut *acks.lock().unwrap()) {
                sender.ack(&ack, now);
            }
            if receives
                .lock()
                .unwrap()
                .last()
                .is_some_and(|state| state.status == ReceiveStatus::Completed)
            {
                return;
            }
            now += Duration::from_millis(10);
            std::thread::sleep(Duration::from_millis(1));
        }
        panic!("transfer did not complete");
    }

    #[test]
    fn default_desktop_path_is_created_under_home() {
        let home = tmp_root("home");
        let desktop = desktop_path(Some(home.clone()));
        assert_eq!(desktop, home.join("Desktop"));
        assert!(desktop.is_dir());
        assert_eq!(desktop_path(None), PathBuf::new());
    }

    #[test]
    fn chunks_reach_the_output_directory_and_progress() {
        let root = tmp_root("ack");
        let source = root.join("send.bin");
        fs::write(&source, vec![7u8; 300_000]).expect("source");
        let acks: Acks = Arc::new(Mutex::new(Vec::new()));
        let receives: Receives = Arc::new(Mutex::new(Vec::new()));
        let receiver = receiver(root.join("out"), &acks, &receives);
        let sender = sender(&receiver);
        assert!(sender.start(&source, b"send.bin", Instant::now()));
        drive(&sender, &receiver, &acks, &receives);
        let states = receives.lock().unwrap();
        assert_eq!(states.last().expect("progress").total, 300_000);
        drop(states);
        assert_eq!(
            fs::read(root.join("out").join("send.bin")).expect("received file"),
            vec![7u8; 300_000]
        );
    }

    #[test]
    fn reserved_directory_overrides_the_default() {
        let root = tmp_root("reserve");
        let source = root.join("pick.bin");
        fs::write(&source, b"reserved").expect("source");
        let acks: Acks = Arc::new(Mutex::new(Vec::new()));
        let receives: Receives = Arc::new(Mutex::new(Vec::new()));
        let receiver = receiver(root.join("default"), &acks, &receives);
        assert!(receiver.reserve_directory(9, root.join("chosen")));
        let sender = sender(&receiver);
        assert!(sender.start_with_id(&source, b"pick.bin", Instant::now(), 9));
        drive(&sender, &receiver, &acks, &receives);
        assert_eq!(
            fs::read(root.join("chosen").join("pick.bin")).expect("reserved file"),
            b"reserved"
        );
        assert!(!root.join("default").join("pick.bin").exists());
    }
}
