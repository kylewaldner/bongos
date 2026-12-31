//! A blocking client of a project's socket for the command line: one client per command, which
//! says `Hello` as the command-line client, sends requests one at a time, and tries a request
//! again while the writer moves.

use std::io::{BufRead as _, BufReader, Write as _};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::command::CliCommand;
use crate::wire::{
    ANSWER_TIMEOUT, ClientKind, ClientMessage, HostResult, MOVING_REFUSAL, MOVING_RETRY,
    PROTOCOL_VERSION, ServerMessage, encode_line,
};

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

type Streams = (BufReader<UnixStream>, UnixStream);

/// A connection to the project's socket.
pub struct BlockingClient {
    socket: PathBuf,
    version: String,
    moving_timeout: Duration,
    stream: Mutex<Streams>,
}

fn open(socket: &Path, version: &str) -> Result<Streams, RequestError> {
    let stream = UnixStream::connect(socket).map_err(|error| {
        RequestError::Unreachable(format!("connecting to {}: {error}", socket.display()))
    })?;
    stream.set_read_timeout(Some(ANSWER_TIMEOUT)).ok();
    let mut writer = stream
        .try_clone()
        .map_err(|error| RequestError::Unreachable(error.to_string()))?;
    let hello = encode_line(&ClientMessage::<CliCommand>::Hello {
        protocol: PROTOCOL_VERSION,
        bongos_version: version.to_string(),
        client: ClientKind::Cli,
    })
    .map_err(|error| RequestError::Protocol(error.to_string()))?;
    writer
        .write_all(&hello)
        .map_err(|error| RequestError::Unreachable(error.to_string()))?;
    let mut reader = BufReader::new(stream);
    let mut text = String::new();
    reader.read_line(&mut text).map_err(|error| {
        RequestError::Unreachable(format!("the engine host did not answer: {error}"))
    })?;
    let answer: ServerMessage = serde_json::from_str(&text).map_err(|error| {
        RequestError::Protocol(format!("reading the engine host's answer: {error}"))
    })?;
    match answer {
        ServerMessage::Welcome { .. } => Ok((reader, writer)),
        ServerMessage::Refused { text } => Err(RequestError::Protocol(text)),
        other => Err(RequestError::Protocol(format!(
            "the engine host answered {} to hello",
            serde_json::to_value(&other).unwrap_or_default()
        ))),
    }
}

impl BlockingClient {
    /// Connects to `socket` and says `Hello` as bongos `version`.
    pub fn connect(
        socket: &Path,
        version: &str,
        moving_timeout: Duration,
    ) -> Result<Self, RequestError> {
        Ok(Self {
            socket: socket.to_path_buf(),
            version: version.to_string(),
            moving_timeout,
            stream: Mutex::new(open(socket, version)?),
        })
    }

    fn ask(
        &self,
        id: u64,
        command: &CliCommand,
        timeout: Duration,
    ) -> Result<Result<serde_json::Value, String>, RequestError> {
        let mut guard = self
            .stream
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (reader, writer) = &mut *guard;
        reader.get_ref().set_read_timeout(Some(timeout)).ok();
        let line = encode_line(&ClientMessage::Request { id, command })
            .map_err(|error| RequestError::Protocol(error.to_string()))?;
        writer
            .write_all(&line)
            .map_err(|error| RequestError::Unreachable(error.to_string()))?;
        loop {
            let mut text = String::new();
            let read = reader.read_line(&mut text).map_err(|error| {
                RequestError::Unreachable(format!("the engine host did not answer: {error}"))
            })?;
            if read == 0 {
                return Err(RequestError::Unreachable(
                    "the engine host closed the connection".to_string(),
                ));
            }
            let message: serde_json::Value = serde_json::from_str(&text).map_err(|error| {
                RequestError::Protocol(format!("reading the engine host's answer: {error}"))
            })?;
            if message["message"] != "reply" || message["id"] != id {
                continue;
            }
            return match serde_json::from_value::<ServerMessage>(message.clone()) {
                Ok(ServerMessage::Reply { result, .. }) => Ok(match result {
                    HostResult::Ok(value) => Ok(value),
                    HostResult::Refused(text) => Err(text),
                }),
                _ => Err(RequestError::Protocol(format!(
                    "unreadable reply {message}"
                ))),
            };
        }
    }

    /// Sends `command` and returns the writer's answer, waiting `timeout` for it. While the
    /// writer moves, or cannot be reached, the request is tried again (on a new connection) until
    /// the moving timeout passes; a protocol error is not tried again.
    pub fn request(
        &self,
        command: &CliCommand,
        timeout: Duration,
    ) -> Result<serde_json::Value, RequestError> {
        let deadline = Instant::now() + self.moving_timeout;
        let mut id = 1;
        loop {
            match self.ask(id, command, timeout) {
                Ok(Ok(value)) => return Ok(value),
                Ok(Err(text)) if text == MOVING_REFUSAL && Instant::now() < deadline => {}
                Ok(Err(text)) => return Err(RequestError::Refused(text)),
                Err(error @ RequestError::Protocol(_)) => return Err(error),
                Err(error) => {
                    if Instant::now() >= deadline {
                        return Err(error);
                    }
                }
            }
            std::thread::sleep(MOVING_RETRY);
            // The old writer stops serving and the next binds the same path.
            if let Ok(next) = open(&self.socket, &self.version) {
                *self
                    .stream
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = next;
            }
            id += 1;
        }
    }
}
