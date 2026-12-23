//! `bongos checks ...`: the words of task checks. `checks flaky [--json]` lists the registered
//! flaky tests with their fix queue item and recent flakes. The writer of the project answers it
//! as the `checks` extension command; its answer is printed as it is.

use clap::Subcommand;
use serde_json::json;

use super::{Command, extension};

#[derive(Subcommand, Debug)]
pub(super) enum ChecksWord {
    /// The registered flaky tests: key, check, first seen, recent flakes, item and its state.
    Flaky {
        /// Print the list as a `flaky-tests 1` document.
        #[arg(long)]
        json: bool,
    },
}

impl ChecksWord {
    /// The command to send to the writer; `project` is the id of the project it is for.
    pub(super) fn command(&self, project: Option<&str>) -> Command {
        match self {
            ChecksWord::Flaky { json } => {
                let mut payload = json!({ "json": json });
                if let Some(project) = project {
                    payload["project"] = json!(project);
                }
                extension("checks", "flaky", payload)
            }
        }
    }
}
