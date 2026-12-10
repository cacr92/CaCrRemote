//! The crash-recovery watcher is the same binary started with a control
//! socket on descriptor 3; this drives the real binary through its protocol.
#![cfg(target_os = "macos")]

use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

struct Daemon(Child);

impl Drop for Daemon {
    fn drop(&mut self) {
        // A watcher left behind would restart the GUI after the test process.
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn read_command(stream: &mut UnixStream) -> Option<u8> {
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .ok()?;
    let mut byte = [0u8; 1];
    stream.read_exact(&mut byte).ok().map(|()| byte[0])
}

#[test]
fn the_watcher_acknowledges_and_stops_on_quit() {
    let executable = std::fs::canonicalize(env!("CARGO_BIN_EXE_cacrremote-desktop")).unwrap();
    let (mut gui, child_end) = UnixStream::pair().unwrap();
    let socket = child_end.as_raw_fd();
    let mut command = Command::new(&executable);
    command
        .arg("--mac-daemon")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // SAFETY: `socket` stays open until the child starts, and moving it to the
    // fixed descriptor the watcher validates is the only change to the child.
    unsafe {
        command.pre_exec(move || {
            if libc::dup2(socket, 3) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut daemon = Daemon(command.spawn().unwrap());

    assert_eq!(read_command(&mut gui), Some(b'R'));
    gui.write_all(b"A").unwrap();
    // The second acknowledgement means the watcher armed its restart.
    assert_eq!(read_command(&mut gui), Some(b'A'));

    gui.write_all(b"S").unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    let status = loop {
        if let Some(status) = daemon.0.try_wait().unwrap() {
            break status;
        }
        assert!(Instant::now() < deadline, "watcher did not stop");
        std::thread::sleep(Duration::from_millis(20));
    };
    assert!(status.success(), "watcher exited with {status}");
}
