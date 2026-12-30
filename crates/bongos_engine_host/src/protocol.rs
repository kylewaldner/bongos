//! The engine host's protocol, version 1: serde JSON, one object per line, over the project's
//! Unix socket. A client says `Hello` first and the server answers `Welcome` (or `Refused` when
//! the protocol or the bongos version differ); then the client sends `Request`s, each answered
//! by a `Reply` with its id, and may `Subscribe` to the stream of `HostEvent`s. The wire types
//! live in `bongos_engine_protocol`; this module adds the host's own commands.

use bongos_project_repo::{RepoCommand, StateOp};
use bongos_project_repo_model::Author;
use serde::{Deserialize, Serialize};

pub use bongos_engine_protocol::wire::{
    HostCtl, HostEvent, HostMode, HostResult, HostTopic, LanesVerb, MAX_LINE_BYTES,
    PROTOCOL_VERSION, ServerMessage, encode_line, version_refusal,
};
/// The workflow engine's commands, defined with the engine.
pub use bongos_workflow::WorkflowVerb;

/// A line from a client.
pub type ClientMessage = bongos_engine_protocol::wire::ClientMessage<HostCommand>;

/// A request to the process that holds the writer.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum HostCommand {
    /// State ops applied in one transaction through the host boundary. `origin` only labels
    /// history and is taken as received: at most a claimed person.
    WorkWrite {
        state_ops: Vec<StateOp>,
        origin: Author,
    },
    /// A repository command through the host boundary, which trusts its person claim only from
    /// a window of the same executable.
    Repo(RepoCommand),
    /// A command of the workflow engine; `payload` is the command's own arguments.
    Workflow {
        verb: WorkflowVerb,
        payload: serde_json::Value,
    },
    /// A `lanes:` command; `payload` is the command's own arguments.
    Lanes {
        verb: LanesVerb,
        payload: serde_json::Value,
    },
    /// A command another feature registered with `HostCommands::register`.
    Extension {
        namespace: String,
        payload: serde_json::Value,
    },
    Host(HostCtl),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_over_host_command_has_the_wire_bytes_of_the_protocol_crate() {
        let message = ClientMessage::Request {
            id: 7,
            command: HostCommand::Host(HostCtl::Status),
        };
        let golden = r#"{"message":"request","id":7,"command":{"host":"status"}}"#;
        assert_eq!(serde_json::to_string(&message).unwrap(), golden);
        assert_eq!(
            String::from_utf8(encode_line(&message).unwrap()).unwrap(),
            format!("{golden}\n")
        );
        assert_eq!(
            serde_json::from_str::<ClientMessage>(golden).unwrap(),
            message
        );
    }
}
