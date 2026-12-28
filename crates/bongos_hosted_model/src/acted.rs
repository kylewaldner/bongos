//! Who did a thing and why: the actor of an action on the shared records, kept with the time and
//! the reason it gave.
//!
//! Pure: the variables are looked up through a given function and the time is a given value, so
//! nothing here reads the process environment or the clock.

use bongos_approvals_model::job_run;
use serde::{Deserialize, Serialize};

use crate::alerts::format_utc;

/// The environment variable that names the agent of a chat or an agent step.
pub const AGENT_VARIABLE: &str = "BONGOS_CHAT_AGENT";

/// Who acted.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "by", rename_all = "snake_case")]
pub enum Actor {
    /// A person, by name.
    Person { name: String },
    /// An agent, by name.
    Agent { name: String },
    /// A hosted job, by run.
    Job { run: String },
    /// A command line with no run marker.
    CommandLine,
}

impl Actor {
    /// The actor of a process whose environment `var` looks up: a job when the hosted run
    /// agent variable is set, else a job when the hosted run variables are, else the command
    /// line.
    pub fn from_vars(var: &dyn Fn(&str) -> Option<String>) -> Self {
        let agent = var(AGENT_VARIABLE)
            .map(|name| name.trim().to_string())
            .filter(|name| !name.is_empty());
        if let Some(name) = agent {
            return Self::Agent { name };
        }
        match job_run(var) {
            Some(run) => Self::Job { run },
            None => Self::CommandLine,
        }
    }

    /// The actor in words.
    pub fn words(&self) -> String {
        match self {
            Self::Person { name } => name.clone(),
            Self::Agent { name } => format!("agent {name}"),
            Self::Job { run } => format!("job {run}"),
            Self::CommandLine => "the command line".to_string(),
        }
    }
}

/// Who acted, when and why.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActedBy {
    #[serde(flatten)]
    pub actor: Actor,
    /// When, in unix seconds.
    pub at: u64,
    #[serde(default)]
    pub reason: String,
}

impl ActedBy {
    /// `by <who> at <UTC> (<reason>)`; an empty reason reads "no reason given".
    pub fn line(&self) -> String {
        let reason = self.reason.trim();
        let reason = if reason.is_empty() {
            "no reason given"
        } else {
            reason
        };
        format!(
            "by {} at {} ({reason})",
            self.actor.words(),
            format_utc(self.at)
        )
    }
}
