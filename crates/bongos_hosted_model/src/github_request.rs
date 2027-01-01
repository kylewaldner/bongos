//! The `github` host commands as types: [`GithubVerb`], every name of the `github` word and of its
//! wire verbs, and [`GithubRequest`], one variant per verb the engine host serves, with the
//! payload's fields typed.
//!
//! [`GithubRequest::payload`] writes the same bytes the senders write today: the workspace keeps
//! the key order of a JSON object, so each variant declares its fields in the order its sender
//! inserts them, `verb` comes last (the command line's extension sets it after the payload), and
//! a give-back lays its keys out as [`GiveBackOrder`] says.

use std::time::Duration;

use bongos_engine_protocol::wire::{ANSWER_TIMEOUT, SLOW_ANSWER_TIMEOUT};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

use crate::acted::Actor;

/// The longest a branch job may run, in minutes: `fan.job_minutes` is held within
/// `timing.provider_job_limit_minutes`, whose default (the provider's own job limit) is this.
pub const BRANCH_JOB_LIMIT_MINUTES: u64 = 360;

/// How long the host's answer to `github branch` is waited for: past the longest a branch job
/// may run ([`BRANCH_JOB_LIMIT_MINUTES`]), where the provider ends the job, with a margin for the
/// fetch, push and write around the node. A node at its full `max_minutes` (150 minutes, with
/// its grace) is answered long before.
pub const BRANCH_ANSWER_TIMEOUT: Duration =
    Duration::from_secs((BRANCH_JOB_LIMIT_MINUTES + 30) * 60);

macro_rules! github_verbs {
    ($($variant:ident => $name:literal,)*) => {
        /// A name of the `github` word or of one of its wire verbs.
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        pub enum GithubVerb {
            $($variant,)*
        }

        impl GithubVerb {
            /// Every name: the [`LISTED`](Self::LISTED) verbs, then `evidence`, then the verbs
            /// only a hosted job's process sends.
            pub const NAMES: [GithubVerb; 26] = [$(GithubVerb::$variant,)*];

            pub const fn as_str(self) -> &'static str {
                match self {
                    $(GithubVerb::$variant => $name,)*
                }
            }

            pub fn parse(name: &str) -> Option<Self> {
                match name {
                    $($name => Some(GithubVerb::$variant),)*
                    _ => None,
                }
            }
        }
    };
}

github_verbs! {
    Requirements => "requirements",
    Status => "status",
    Dispatch => "dispatch",
    Job => "job",
    Finish => "finish",
    Prepare => "prepare",
    VerifyJob => "verify-job",
    Branch => "branch",
    CacheKey => "cache-key",
    Warm => "warm",
    CacheBudget => "cache-budget",
    CachePrune => "cache-prune",
    CachePlace => "cache-place",
    CacheFit => "cache-fit",
    Release => "release",
    ClearPause => "clear-pause",
    Evidence => "evidence",
    GiveBack => "give-back",
    Preflight => "preflight",
    Progress => "progress",
    EvidenceWrite => "evidence-write",
    Healing => "healing",
    CancelCheck => "cancel-check",
    RunLive => "run-live",
    Firing => "firing",
    PlannedPick => "planned-pick",
}

impl GithubVerb {
    /// The verbs the word lists, in the order it lists them.
    pub const LISTED: [GithubVerb; 16] = [
        GithubVerb::Requirements,
        GithubVerb::Status,
        GithubVerb::Dispatch,
        GithubVerb::Job,
        GithubVerb::Finish,
        GithubVerb::Prepare,
        GithubVerb::VerifyJob,
        GithubVerb::Branch,
        GithubVerb::CacheKey,
        GithubVerb::Warm,
        GithubVerb::CacheBudget,
        GithubVerb::CachePrune,
        GithubVerb::CachePlace,
        GithubVerb::CacheFit,
        GithubVerb::Release,
        GithubVerb::ClearPause,
    ];
}

/// How a give-back lays out its keys, which differs by sender. Not part of the request's value:
/// a parsed give-back is always [`GiveBackOrder::Job`], and two give-backs that differ only here
/// are equal.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum GiveBackOrder {
    /// A hosted job's process: `kind`, `caller`, `outcome`, `until`.
    #[default]
    Job,
    /// `github finish`: `caller` and `outcome` first, then `kind` and `until` in the order their
    /// flags first appear on the command line; `until_first` when `--until` came before `--kind`.
    Argv { until_first: bool },
}

/// One `github` host command, as its payload carries it.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "verb", rename_all = "kebab-case")]
pub enum GithubRequest {
    Requirements {
        json: bool,
    },
    Status {
        json: bool,
    },
    Prepare,
    Preflight,
    Dispatch {
        report: bool,
    },
    VerifyJob {
        nonce: String,
    },
    CacheKey {
        profile: String,
    },
    CacheBudget {
        profile: String,
    },
    CachePrune {
        profile: String,
    },
    CachePlace {
        profile: String,
    },
    CacheFit {
        profile: String,
    },
    Warm {
        profile: String,
    },
    /// `until`: absent, `null` (a job with no pause), or unix seconds.
    GiveBack {
        #[serde(skip_serializing_if = "Option::is_none", default)]
        kind: Option<String>,
        caller: String,
        outcome: String,
        #[serde(
            skip_serializing_if = "Option::is_none",
            default,
            deserialize_with = "double_option"
        )]
        until: Option<Option<u64>>,
        #[serde(skip)]
        order: GiveBackOrder,
    },
    Progress {
        kind: String,
    },
    EvidenceWrite {
        kind: String,
    },
    Healing {
        kind: String,
    },
    PlannedPick {
        kind: String,
    },
    Evidence {
        run: String,
    },
    RunLive {
        run: String,
    },
    CancelCheck,
    Release {
        #[serde(default = "command_line")]
        actor: Actor,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        reason: Option<String>,
        task: String,
    },
    ClearPause {
        #[serde(default = "command_line")]
        actor: Actor,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        reason: Option<String>,
    },
    Firing {
        firing: String,
    },
    Branch {
        request: String,
        round: u32,
        index: u32,
    },
}

/// The verb a routed payload names: one the wire knows, or a name only the command's fallthrough
/// reads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RoutedVerb {
    Known(GithubVerb),
    Unknown(String),
}

/// Why a payload cannot be routed or lacks a field its verb needs.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum GithubRefusal {
    #[error("the github command names no verb")]
    NoVerb,
    #[error("github verify-job names no nonce")]
    NoNonce,
    #[error("github {verb} names no profile")]
    NoProfile { verb: &'static str },
    #[error("github run-live names no run")]
    NoRun,
}

/// What the host's router reads of a `github` payload.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GithubRoute {
    pub verb: RoutedVerb,
    pub json: bool,
    pub report: bool,
    nonce: Option<String>,
    profile: Option<String>,
    run: Option<String>,
}

impl GithubRoute {
    /// Reads the verb and the fields the router reads; a missing or non-string field is `None`
    /// and a missing or non-boolean flag is `false`.
    pub fn decode(payload: &Value) -> Result<Self, GithubRefusal> {
        let name = payload["verb"].as_str().ok_or(GithubRefusal::NoVerb)?;
        let text = |key: &str| payload[key].as_str().map(str::to_string);
        Ok(GithubRoute {
            verb: match GithubVerb::parse(name) {
                Some(verb) => RoutedVerb::Known(verb),
                None => RoutedVerb::Unknown(name.to_string()),
            },
            json: payload["json"].as_bool().unwrap_or(false),
            report: payload["report"].as_bool().unwrap_or(false),
            nonce: text("nonce"),
            profile: text("profile"),
            run: text("run"),
        })
    }

    /// The verb's name, known or not.
    pub fn name(&self) -> &str {
        match &self.verb {
            RoutedVerb::Known(verb) => verb.as_str(),
            RoutedVerb::Unknown(name) => name,
        }
    }

    /// The nonce a verify-job needs.
    pub fn require_nonce(&self) -> Result<String, GithubRefusal> {
        self.nonce.clone().ok_or(GithubRefusal::NoNonce)
    }

    /// The profile a cache verb or a warm needs.
    pub fn require_profile(&self, verb: GithubVerb) -> Result<String, GithubRefusal> {
        self.profile.clone().ok_or(GithubRefusal::NoProfile {
            verb: verb.as_str(),
        })
    }

    /// The run a run-live needs.
    pub fn require_run(&self) -> Result<String, GithubRefusal> {
        self.run.clone().ok_or(GithubRefusal::NoRun)
    }
}

/// The actor of a payload that names none: an older command line.
fn command_line() -> Actor {
    Actor::CommandLine
}

/// Reads a present `null` as `Some(None)`; an absent key stays `None` by the field's default.
fn double_option<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Option<u64>>, D::Error> {
    Option::<u64>::deserialize(deserializer).map(Some)
}

impl PartialEq for GithubRequest {
    /// Equal when the payloads hold the same keys and values: a give-back's [`GiveBackOrder`]
    /// is not serialized, and an object's comparison ignores its key order.
    fn eq(&self, other: &Self) -> bool {
        serde_json::to_value(self).ok() == serde_json::to_value(other).ok()
    }
}

impl Eq for GithubRequest {}

impl GithubRequest {
    pub fn verb(&self) -> GithubVerb {
        match self {
            GithubRequest::Requirements { .. } => GithubVerb::Requirements,
            GithubRequest::Status { .. } => GithubVerb::Status,
            GithubRequest::Prepare => GithubVerb::Prepare,
            GithubRequest::Preflight => GithubVerb::Preflight,
            GithubRequest::Dispatch { .. } => GithubVerb::Dispatch,
            GithubRequest::VerifyJob { .. } => GithubVerb::VerifyJob,
            GithubRequest::CacheKey { .. } => GithubVerb::CacheKey,
            GithubRequest::CacheBudget { .. } => GithubVerb::CacheBudget,
            GithubRequest::CachePrune { .. } => GithubVerb::CachePrune,
            GithubRequest::CachePlace { .. } => GithubVerb::CachePlace,
            GithubRequest::CacheFit { .. } => GithubVerb::CacheFit,
            GithubRequest::Warm { .. } => GithubVerb::Warm,
            GithubRequest::GiveBack { .. } => GithubVerb::GiveBack,
            GithubRequest::Progress { .. } => GithubVerb::Progress,
            GithubRequest::EvidenceWrite { .. } => GithubVerb::EvidenceWrite,
            GithubRequest::Healing { .. } => GithubVerb::Healing,
            GithubRequest::PlannedPick { .. } => GithubVerb::PlannedPick,
            GithubRequest::Evidence { .. } => GithubVerb::Evidence,
            GithubRequest::RunLive { .. } => GithubVerb::RunLive,
            GithubRequest::CancelCheck => GithubVerb::CancelCheck,
            GithubRequest::Release { .. } => GithubVerb::Release,
            GithubRequest::ClearPause { .. } => GithubVerb::ClearPause,
            GithubRequest::Firing { .. } => GithubVerb::Firing,
            GithubRequest::Branch { .. } => GithubVerb::Branch,
        }
    }

    /// The payload as the host command carries it, with `verb` as its last key.
    pub fn payload(&self) -> Value {
        let value = serde_json::to_value(self)
            .expect("a github request serializes: its fields are strings, numbers and the actor");
        let Value::Object(mut map) = value else {
            unreachable!(
                "a github request serializes to an object: each variant is tagged by `verb`"
            )
        };
        if let GithubRequest::GiveBack { order, .. } = self {
            let keys: &[&str] = match order {
                GiveBackOrder::Job => &["kind", "caller", "outcome", "until"],
                GiveBackOrder::Argv { until_first: false } => {
                    &["caller", "outcome", "kind", "until"]
                }
                GiveBackOrder::Argv { until_first: true } => {
                    &["caller", "outcome", "until", "kind"]
                }
            };
            for key in keys {
                if let Some(value) = map.shift_remove(*key) {
                    map.insert(key.to_string(), value);
                }
            }
        }
        if let Some(verb) = map.shift_remove("verb") {
            map.insert("verb".to_string(), verb);
        }
        Value::Object(map)
    }

    /// How long the request waits for the host's answer.
    pub fn answer_timeout(&self) -> Duration {
        match self {
            // A branch job runs for as long as the provider lets a job run; a verify job runs the
            // profile's install steps and a preflight checks the same work, inside the one request.
            GithubRequest::Branch { .. }
            | GithubRequest::VerifyJob { .. }
            | GithubRequest::Preflight => BRANCH_ANSWER_TIMEOUT,
            GithubRequest::GiveBack { .. }
            | GithubRequest::Prepare
            | GithubRequest::Dispatch { .. }
            | GithubRequest::Warm { .. }
            | GithubRequest::CacheKey { .. }
            | GithubRequest::CacheBudget { .. }
            | GithubRequest::CachePrune { .. }
            | GithubRequest::CachePlace { .. }
            | GithubRequest::CacheFit { .. }
            | GithubRequest::EvidenceWrite { .. }
            | GithubRequest::Firing { .. }
            | GithubRequest::Release { .. }
            | GithubRequest::ClearPause { .. } => SLOW_ANSWER_TIMEOUT,
            GithubRequest::Requirements { .. }
            | GithubRequest::Status { .. }
            | GithubRequest::Progress { .. }
            | GithubRequest::Healing { .. }
            | GithubRequest::PlannedPick { .. }
            | GithubRequest::Evidence { .. }
            | GithubRequest::RunLive { .. }
            | GithubRequest::CancelCheck => ANSWER_TIMEOUT,
        }
    }
}
