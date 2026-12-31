//! The commands the command line sends to the writer: the subset of the host's commands it
//! uses, with the serde shape of the host's own command type, so a line either side writes the
//! other reads.

use serde::{Deserialize, Serialize};

use crate::wire::{HostCtl, LanesVerb};

/// The workflow commands the command line sends; serialized as the host's workflow verbs are.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CliWorkflowVerb {
    Start,
    Cancel,
}

/// A request from the command line to the process that holds the writer.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CliCommand {
    /// A command of the workflow engine; `payload` is the command's own arguments.
    Workflow {
        verb: CliWorkflowVerb,
        payload: serde_json::Value,
    },
    /// A `lanes:` command; `payload` is the command's own arguments.
    Lanes {
        verb: LanesVerb,
        payload: serde_json::Value,
    },
    /// A command another feature registered with the host.
    Extension {
        namespace: String,
        payload: serde_json::Value,
    },
    Host(HostCtl),
}

impl CliCommand {
    /// An extension command of `namespace`.
    pub fn extension(namespace: impl Into<String>, payload: serde_json::Value) -> Self {
        Self::Extension {
            namespace: namespace.into(),
            payload,
        }
    }
}
