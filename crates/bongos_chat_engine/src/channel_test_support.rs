//! Helpers for tests that talk to the report server over real sockets: the server's own tests here
//! and the channel tests of `bongos_chat` that run it against live chats.

use std::fs;
use std::io::{Read as _, Write as _};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};

use tempfile::TempDir;

use crate::channel_server::SocketDirInputs;

/// The effective uid of the test process.
pub fn uid() -> u32 {
    nix::unistd::geteuid().as_raw()
}

/// Socket directory inputs for this process with `temp_dir` and an optional `XDG_RUNTIME_DIR`.
pub fn inputs(temp_dir: &Path, xdg: Option<&Path>) -> SocketDirInputs {
    SocketDirInputs {
        xdg_runtime_dir: xdg.map(Path::to_path_buf),
        temp_dir: temp_dir.to_path_buf(),
        uid: uid(),
        pid: std::process::id(),
    }
}

/// A temporary directory short enough for socket paths under it (`sun_path` is about 100 bytes): the
/// system temp directory when it is short, else `/tmp`. It is removed when dropped.
pub fn temp() -> (TempDir, PathBuf) {
    let system = std::env::temp_dir();
    let root = if system.as_os_str().len() <= 32 {
        system
    } else {
        PathBuf::from("/tmp")
    };
    let temp = tempfile::Builder::new()
        .prefix("bcs")
        .tempdir_in(root)
        .unwrap();
    let base = fs::canonicalize(temp.path()).unwrap();
    assert!(
        base.as_os_str().len() <= 40,
        "{base:?} is too long for the socket tests"
    );
    (temp, base)
}

/// Reads until the first newline, the end of the connection or a read error.
pub fn read_reply(stream: &mut UnixStream) -> String {
    let mut reply = Vec::new();
    let mut byte = [0u8; 1];
    while let Ok(1) = stream.read(&mut byte) {
        reply.push(byte[0]);
        if byte[0] == b'\n' {
            break;
        }
    }
    String::from_utf8(reply).unwrap()
}

/// Connects, writes `request` and returns what the server replied before closing ("" when it
/// closed without a reply), from a helper thread.
pub async fn exchange(path: &Path, request: Vec<u8>) -> String {
    let path = path.to_path_buf();
    let (sender, receiver) = futures::channel::oneshot::channel();
    std::thread::spawn(move || {
        let mut stream = UnixStream::connect(&path).unwrap();
        // A server that already closed refuses the write; the reply read still tells.
        stream.write_all(&request).ok();
        sender.send(read_reply(&mut stream)).ok();
    });
    receiver.await.unwrap()
}

/// The server's reply to an accepted line.
pub const OK: &str = "{\"ok\":true}\n";

/// The server's reply to a line it refused with `error`.
pub fn refused(error: &str) -> String {
    format!("{{\"ok\":false,\"error\":\"{error}\"}}\n")
}
