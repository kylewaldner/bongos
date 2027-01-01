//! The engine host's protocol, version 1: serde JSON, one object per line, over the project's
//! Unix socket. A client says `Hello` first and the server answers `Welcome` (or `Refused` when
//! the protocol or the bongos version differ); then the client sends `Request`s, each answered
//! by a `Reply` with its id, and may `Subscribe` to the stream of `HostEvent`s.

use std::time::Duration;

use serde::{Deserialize, Serialize};

/// The protocol this build speaks.
pub const PROTOCOL_VERSION: u32 = bongos_version::ENGINE_HOST_PROTOCOL;

/// The longest line either side reads; a longer one ends the connection.
pub const MAX_LINE_BYTES: usize = 64 * 1024 * 1024;

/// How long a request waits for the writer's answer.
pub const ANSWER_TIMEOUT: Duration = Duration::from_secs(10);

/// How long a hosted job's `github give-back` or `github prepare` waits for its answer: each
/// pushes with git and writes the remote's shared state, and a write there waits for a slot of
/// the write budget (a sliding minute) behind the job's own queued writes, its ledger appends
/// among them, which takes minutes rather than [`ANSWER_TIMEOUT`]. A job's deadline leaves its
/// give-back 20 minutes.
pub const SLOW_ANSWER_TIMEOUT: Duration = Duration::from_secs(600);

/// How long a client waits between two tries while the writer moves.
pub const MOVING_RETRY: Duration = Duration::from_millis(50);

/// What the writer answers every request with while it hands itself over to another process.
pub const MOVING_REFUSAL: &str = "the writer is moving; retry";

/// What the server answers to a client whose protocol or bongos version differs from its own.
pub fn version_refusal(server_version: &str) -> String {
    format!(
        "the engine host runs bongos {server_version}; stop it with bongos host stop when its jobs end"
    )
}

/// Which kind of process holds the writer, as `host.json` records it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum HostMode {
    /// A window that opened the project first.
    Window,
    /// A separate host process.
    Host,
}

/// What a client of the project's socket says it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ClientKind {
    /// A bongos window.
    Window,
    /// The command-line client, which has no way to send a person's claim.
    Cli,
}

/// A line from a client; `C` is the type of the commands a `Request` carries.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "message", rename_all = "kebab-case")]
pub enum ClientMessage<C> {
    Hello {
        protocol: u32,
        bongos_version: String,
        client: ClientKind,
    },
    Request {
        id: u64,
        command: C,
    },
    /// From now on the server sends the events of `topics`; an empty list is every topic.
    Subscribe {
        topics: Vec<HostTopic>,
    },
}

/// A line from the server.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "message", rename_all = "kebab-case")]
pub enum ServerMessage {
    Welcome {
        protocol: u32,
        bongos_version: String,
        writer_pid: u32,
        mode: HostMode,
        generation: u64,
    },
    /// The answer to a `Hello` the server does not take; the connection ends after it.
    Refused {
        text: String,
    },
    Reply {
        id: u64,
        result: HostResult,
    },
    Event {
        event: HostEvent,
    },
}

/// The outcome of one request.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum HostResult {
    Ok(serde_json::Value),
    Refused(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum LanesVerb {
    Start,
    Stop,
    Pause,
    Resume,
    Adopt,
    DryRun,
    Pick,
    Status,
    AcceptGraph,
    /// A person's choice for a worked-ahead task whose parent changed.
    ResolveParentChange,
}

/// What a request to the writer ended in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RequestError {
    /// The writer refused, with its text.
    Refused(String),
    /// The protocol or the version differs, or the writer's answer cannot be read.
    Protocol(String),
    /// The writer cannot be reached.
    Unreachable(String),
}

/// Control of the host itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum HostCtl {
    Status,
    Stop { at_job_boundary: bool },
    Handover,
}

/// The kinds of event a client can subscribe to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum HostTopic {
    State,
    Runs,
    Lanes,
    Notices,
    Writer,
    /// Notification events; only a client that names it explicitly hears them (an empty topic
    /// list, which means every other topic, never includes it).
    Notifications,
}

/// Something that changed in the writer; a client re-reads the store when it hears of it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "kebab-case")]
pub enum HostEvent {
    StateChanged {
        generation: u64,
        task_ids: Vec<String>,
        namespaces: Vec<String>,
    },
    RunChanged {
        run: String,
        subject: String,
        lifecycle: String,
    },
    LanesChanged,
    Notice {
        text: String,
    },
    WriterMoving {
        to_pid: u32,
    },
    WriterStopping {
        reason: String,
    },
    /// Something that may deserve a notification, for the clients that named `Notifications`.
    Notify {
        /// Named `notification` on the wire: `event` is the tag of the enum itself.
        #[serde(rename = "notification")]
        event: bongos_notify_model::Event,
    },
}

impl HostEvent {
    pub fn topic(&self) -> HostTopic {
        match self {
            HostEvent::StateChanged { .. } => HostTopic::State,
            HostEvent::RunChanged { .. } => HostTopic::Runs,
            HostEvent::LanesChanged => HostTopic::Lanes,
            HostEvent::Notice { .. } => HostTopic::Notices,
            HostEvent::WriterMoving { .. } | HostEvent::WriterStopping { .. } => HostTopic::Writer,
            HostEvent::Notify { .. } => HostTopic::Notifications,
        }
    }
}

/// `message` as one line, newline included.
pub fn encode_line<T: Serialize>(message: &T) -> anyhow::Result<Vec<u8>> {
    let mut line = serde_json::to_vec(message)?;
    line.push(b'\n');
    Ok(line)
}

#[cfg(test)]
#[path = "wire_tests.rs"]
mod tests;
