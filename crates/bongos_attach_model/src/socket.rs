use std::os::unix::fs::FileTypeExt;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;

pub use bongos_mcp_model::SocketDirInputs;
use bongos_mcp_model::bridge::{Discovery, TokenSource};

/// How the attach bridge finds the app: the single live `attach-<pid>.sock` and the
/// `attach-<pid>.token` beside it. The MCP socket and token overrides are never read, so an agent
/// whose environment points at the MCP server still reaches the attach socket.
pub const ATTACH_DISCOVERY: Discovery = Discovery {
    socket_prefix: "attach-",
    token_source: TokenSource::BesideSocket("token"),
    env_overrides: false,
};

/// The socket file name of process `pid`: `attach-<pid>.sock`.
pub fn attach_socket_name(pid: i32) -> String {
    format!("attach-{pid}.sock")
}

/// The token file name of process `pid`: `attach-<pid>.token`.
pub fn attach_token_name(pid: i32) -> String {
    format!("attach-{pid}.token")
}

/// The process id in a socket file name made by [`attach_socket_name`].
pub fn attach_socket_pid(name: &str) -> Option<i32> {
    let digits = name.strip_prefix("attach-")?.strip_suffix(".sock")?;
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

/// The path of the live attach socket of process `pid`, searched in the socket directories of
/// `inputs`. A file that is not a socket, or that nothing listens on, does not count.
pub fn live_attach_socket(inputs: &SocketDirInputs, pid: i32) -> Option<PathBuf> {
    let name = attach_socket_name(pid);
    inputs
        .candidates()
        .into_iter()
        .filter_map(Result::ok)
        .map(|dir| dir.join(&name))
        .find(|path| {
            std::fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_socket())
                && UnixStream::connect(path).is_ok()
        })
}

/// What a launch made with attach on does when another process is already the instance.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunningInstance {
    /// The instance listens on its own attach socket: hand this launch to it.
    HandOff,
    /// The instance is not attachable: refuse with [`crate::NOT_ATTACHABLE_RUNNING`] and send it
    /// nothing.
    Refuse,
}

/// Decides [`RunningInstance`] from the pid the instance wrote into its lock file (`None` when
/// there is none) and the socket directories of `inputs`. Only that pid's own live attach socket
/// counts; another process's attach socket, or a stale one, does not.
pub fn running_instance(holder_pid: Option<i32>, inputs: &SocketDirInputs) -> RunningInstance {
    match holder_pid {
        Some(pid) if live_attach_socket(inputs, pid).is_some() => RunningInstance::HandOff,
        _ => RunningInstance::Refuse,
    }
}
