//! The answers of the `github` command line word: `requirements`, `status`, `prepare` and the
//! verbs that start, run, finish and verify a hosted job.
//!
//! This module is the part with no app in it: the process that serves the word loads what the
//! answers read ([`Loaded`]) and passes it in, so every answer is a plain function of its inputs.
//! Every verb first checks the project's authority and refuses under local authority, where the
//! shared state is written in the project's own transaction.

use bongos_forge::Forge;
use bongos_hosted_model::HostedSettings;
use bongos_hosted_model::plan::HostedPlan;
use bongos_hosted_model::requirements::{
    Kind, Presence, Requirement, mark_gate_rules, render_json, render_text,
};

use crate::requirements::{PresenceOptions, with_presence_options};

/// What every verb says under local authority.
pub const AUTHORITY_REFUSAL: &str =
    "hosted lanes need GitHub authority; run project: hand over authority first";

/// What a verb that only the engine host of the project serves says when no host runs.
pub const HOST_ONLY: &str =
    "runs inside the project's engine host; start one with lanes start --project <checkout>";

/// What `job` says when it reaches the read mode: it is a process mode of its own.
pub const JOB_PROCESS: &str =
    "runs as bongos-headless github job --project <checkout> --kind <kind>";

/// What `dispatch` says when it reaches the read mode: it is a process mode of its own.
pub const DISPATCH_PROCESS: &str =
    "runs as bongos-headless github dispatch --project <checkout> [--report]";

/// What `verify-job` says when it reaches the read mode: it is a process mode of its own.
pub const VERIFY_JOB_PROCESS: &str =
    "runs as bongos-headless github verify-job --project <checkout> --nonce <nonce>";

/// What `finish` says when it reaches the read mode: it is a process mode of its own.
pub const FINISH_PROCESS: &str =
    "runs as bongos-headless github finish --project <checkout> [--kind <kind>] [--class <class>]";

/// What `branch` says when it reaches the read mode: it is a process mode of its own.
pub const BRANCH_PROCESS: &str = "runs as bongos-headless github branch --project <checkout> --request <id> --round <round> --index <index>";

/// The note on the timer environment: its protection rules cannot be read.
pub const ENVIRONMENT_NOTE: &str =
    "not checked: bongos does not read the protection rules of an environment";

/// The verbs of the word.
pub const VERBS: [&str; 8] = [
    "requirements",
    "status",
    "dispatch",
    "job",
    "finish",
    "prepare",
    "verify-job",
    "branch",
];

/// A verb that did not answer: the text for standard error and the exit code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    pub code: i32,
    pub message: String,
}

impl Refusal {
    fn refused(message: impl Into<String>) -> Self {
        Self {
            code: 1,
            message: message.into(),
        }
    }

    fn usage(message: impl Into<String>) -> Self {
        Self {
            code: 2,
            message: message.into(),
        }
    }
}

/// What `requirements` and `status` read, loaded by the process that serves the word.
pub struct Loaded {
    /// `github_lanes.enabled`.
    pub enabled: bool,
    /// `definitions/github/github.toml`; the defaults when the project has none.
    pub hosted: HostedSettings,
    pub plan: HostedPlan,
    pub options: PresenceOptions,
    /// The current hash of a workflow's definition, by workflow and layer; `None` when it is not
    /// known.
    pub current_hash: Box<dyn Fn(&str, &str) -> Option<String>>,
}

/// Answers `verb` with `args`. `in_transaction` is whether the project's shared writes are made
/// in its own transaction (local authority); it is asked before anything else, and `load` runs
/// only for the verbs that read the project.
pub fn answer(
    verb: &str,
    args: &[String],
    in_transaction: bool,
    load: impl FnOnce() -> Result<Loaded, String>,
    forge: &dyn Forge,
) -> Result<String, Refusal> {
    if in_transaction {
        return Err(Refusal::refused(AUTHORITY_REFUSAL));
    }
    match verb {
        "requirements" | "status" => {
            let json = parse_json_flag(verb, args)?;
            let loaded = load().map_err(Refusal::refused)?;
            if verb == "requirements" {
                requirements_answer(&loaded, forge, json)
            } else {
                Ok(status_text(&loaded, json))
            }
        }
        "prepare" | "give-back" | "preflight" | "progress" | "cancel-check" | "firing" => {
            Err(Refusal::refused(format!("github {verb} {HOST_ONLY}")))
        }
        "job" => Err(Refusal::refused(format!("github job {JOB_PROCESS}"))),
        "dispatch" => Err(Refusal::refused(format!(
            "github dispatch {DISPATCH_PROCESS}"
        ))),
        "verify-job" => Err(Refusal::refused(format!(
            "github verify-job {VERIFY_JOB_PROCESS}"
        ))),
        "finish" => Err(Refusal::refused(format!("github finish {FINISH_PROCESS}"))),
        "branch" => Err(Refusal::refused(format!("github branch {BRANCH_PROCESS}"))),
        other => Err(Refusal::usage(format!(
            "github {other} is not a verb; try {}",
            VERBS.join(", ")
        ))),
    }
}

fn parse_json_flag(verb: &str, args: &[String]) -> Result<bool, Refusal> {
    let mut json = false;
    for arg in args {
        match arg.as_str() {
            "--json" => json = true,
            other => {
                return Err(Refusal::usage(format!(
                    "github {verb}: unknown argument {other}"
                )));
            }
        }
    }
    Ok(json)
}

/// The requirements of the plan with their presence from the forge.
pub fn requirements_list(loaded: &Loaded, forge: &dyn Forge) -> Vec<Requirement> {
    let mut list = with_presence_options(&loaded.plan, forge, &loaded.options);
    mark_gate_rules(&mut list, &loaded.current_hash);
    for requirement in &mut list {
        if requirement.kind == Kind::Environment && requirement.presence == Presence::NotChecked {
            requirement.notes.push(ENVIRONMENT_NOTE.to_string());
        }
    }
    list
}

fn requirements_answer(loaded: &Loaded, forge: &dyn Forge, json: bool) -> Result<String, Refusal> {
    let list = requirements_list(loaded, forge);
    Ok(if json {
        render_json(&list)
    } else if list.is_empty() {
        "no hosted lane kind is declared; nothing is required\n".to_string()
    } else {
        render_text(&list)
    })
}

/// The switches and caps of the hosted settings, as text or as JSON.
pub fn status_text(loaded: &Loaded, json: bool) -> String {
    let hosted = &loaded.hosted;
    let switches = hosted.switches;
    let kinds: std::collections::BTreeMap<_, _> = hosted.caps.kinds.iter().collect();
    if json {
        let doc = serde_json::json!({
            "enabled": loaded.enabled,
            "switches": {
                "dispatch": switches.dispatch,
                "health_actions": switches.health_actions,
                "two_lanes": switches.two_lanes,
                "stacking": switches.stacking,
                "cancel": switches.cancel,
            },
            "caps": {
                "account_jobs": hosted.caps.account_jobs,
                "reserve_jobs": hosted.caps.reserve_jobs,
                "total": hosted.caps.total,
                "kind": kinds,
            },
            "timing": {
                "provider_job_limit_minutes": hosted.timing.provider_job_limit_minutes,
                "job_minutes": hosted.timing.job_minutes,
                "stop_new_work_minutes": hosted.timing.stop_new_work_minutes,
                "idle_exit_seconds": hosted.timing.idle_exit_seconds,
            },
        });
        return serde_json::to_string_pretty(&doc).unwrap_or_default();
    }
    let on = |value: bool| if value { "on" } else { "off" };
    let mut out = format!("github lanes: {}\n", on(loaded.enabled));
    out.push_str(&format!(
        "switches: dispatch {}, health_actions {}, two_lanes {}, stacking {}, cancel {}\n",
        on(switches.dispatch),
        on(switches.health_actions),
        on(switches.two_lanes),
        on(switches.stacking),
        on(switches.cancel),
    ));
    out.push_str(&format!(
        "caps: account_jobs {}, reserve_jobs {}, total {}\n",
        hosted.caps.account_jobs, hosted.caps.reserve_jobs, hosted.caps.total
    ));
    for (kind, cap) in kinds {
        out.push_str(&format!("cap of {kind}: {cap}\n"));
    }
    out.push_str(&format!(
        "limits: provider job {} min, job {} min, no new work after {} min\n",
        hosted.timing.provider_job_limit_minutes,
        hosted.timing.job_minutes,
        hosted.timing.stop_new_work_minutes
    ));
    out
}
