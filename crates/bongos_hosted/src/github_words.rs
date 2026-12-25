//! The answers of the `github` command line word: `requirements`, `status`, `prepare` and the
//! verbs that start, run, finish and verify a hosted job.
//!
//! This module is the part with no app in it: the process that serves the word loads what the
//! answers read ([`Loaded`]) and passes it in, so every answer is a plain function of its inputs.
//! Every verb first checks the project's authority and refuses under local authority, where the
//! shared state is written in the project's own transaction.

use bongos_forge::Forge;
use bongos_hosted_model::alerts::{ALERTS_RECORD, AlertsRecord, OpenIssue, SyncOutcome};
use bongos_hosted_model::healing::Ending;
use bongos_hosted_model::note::HostedNote;
use bongos_hosted_model::plan::HostedPlan;
use bongos_hosted_model::requirements::{Kind, Presence, Requirement, mark_gate_rules};
use bongos_hosted_model::{Alerts, HostedSettings};
use bongos_project_repo_model::authority::RecordKey;

use crate::dispatch::{PASS_RECORD, Records, VERIFY_RECORD, lane_key};
use crate::fan_pass::{listed_fans, live as fan_live};
use crate::requirements::PresenceOptions;
use crate::requirements_api::{ApiLimits, checked_list};
use crate::retry::SystemClock;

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
pub const VERBS: [&str; 15] = [
    "requirements",
    "status",
    "dispatch",
    "job",
    "finish",
    "prepare",
    "verify-job",
    "branch",
    "cache-key",
    "warm",
    "cache-budget",
    "cache-prune",
    "cache-place",
    "release",
    "clear-pause",
];

/// A verb that did not answer: the text for standard error and the exit code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    pub code: i32,
    pub message: String,
    /// Whether the message is an answer for standard output (a requirements report that found
    /// something failing) and not an error for standard error.
    pub report: bool,
}

impl Refusal {
    fn refused(message: impl Into<String>) -> Self {
        Self {
            code: 1,
            message: message.into(),
            report: false,
        }
    }

    fn usage(message: impl Into<String>) -> Self {
        Self {
            code: 2,
            message: message.into(),
            report: false,
        }
    }
}

/// What `requirements` and `status` read, loaded by the process that serves the word.
pub struct Loaded {
    /// `github_lanes.enabled`.
    pub enabled: bool,
    /// `github_lanes.run_reporting`.
    pub run_reporting: bool,
    /// `definitions/github/github.toml`; the defaults when the project has none.
    pub hosted: HostedSettings,
    pub plan: HostedPlan,
    pub options: PresenceOptions,
    /// The current hash of a workflow's definition, by workflow and layer; `None` when it is not
    /// known.
    pub current_hash: Box<dyn Fn(&str, &str) -> Option<String>>,
    /// How many jobs are live, from one fresh read of the shared state; `None` when none was read
    /// (the `status` answer then shows no live count).
    pub live: Option<LiveCounts>,
    /// How often and how long one forge call is tried (`github_lanes.setup`).
    pub limits: ApiLimits,
    /// The caller's clock, in seconds since the epoch; every age `status` shows counts from it.
    pub now: u64,
    /// The alert repository's cached state; `None` when none was read.
    pub alerts: Option<AlertsView>,
}

/// What `status` shows of the alerts: the repository the settings name and the cached record
/// about it, if any.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AlertsView {
    pub repository: String,
    pub record: Option<AlertsRecord>,
}

impl AlertsView {
    /// The view of `settings` and the `record` read from the shared state; `None` with alerts off.
    /// A record about another repository is ignored.
    pub fn build(settings: &Alerts, record: Option<&AlertsRecord>) -> Option<Self> {
        let repository = settings.issue_repository.clone()?;
        let record = record
            .filter(|record| record.repository == repository)
            .cloned();
        Some(Self { repository, record })
    }
}

/// One hosted kind with its cap and how many of its slots hold a task now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KindLive {
    pub name: String,
    pub cap: u32,
    pub live: u32,
}

/// The branch jobs of spread fans: how many are live and the `caps.fan_out` that limits them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FanLive {
    pub live: u32,
    pub cap: u32,
}

/// What `status` shows as live, computed once from one read and shown by both the word and the
/// window, so the two agree.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LiveCounts {
    pub kinds: Vec<KindLive>,
    /// `None` without a `caps.fan_out`.
    pub fan: Option<FanLive>,
    /// How the last stop of each task that names an ending ended, by task, in task order.
    pub endings: Vec<(String, Ending)>,
}

/// How the stop `note` belongs to ended: its ending, or a fix queued for the item that holds
/// the task; `None` for a note that names neither.
pub fn note_ending(note: &HostedNote) -> Option<Ending> {
    note.ending
        .clone()
        .or_else(|| note.held_by.clone().map(|item| Ending::FixQueued { item }))
}

/// The records `status` reads besides the fan records: the last pass, the last verify and every
/// lane slot of `planned` (kind and cap).
pub fn status_keys(planned: &[(String, u32)]) -> Vec<RecordKey> {
    let mut keys = vec![
        RecordKey::Hosted(PASS_RECORD.to_string()),
        RecordKey::Hosted(VERIFY_RECORD.to_string()),
        RecordKey::Hosted(ALERTS_RECORD.to_string()),
    ];
    for (kind, cap) in planned {
        keys.extend((1..=*cap).filter_map(|slot| lane_key(kind, slot)));
    }
    keys
}

impl LiveCounts {
    /// The live counts in `records`: a lane slot is live when its record holds a task, a fan job
    /// when its index is `dispatched` with no result ([`crate::fan_pass::live`]). The fan is
    /// counted only with a `fan_cap` above 0.
    pub fn from_records(planned: &[(String, u32)], fan_cap: u32, records: &Records) -> Self {
        let kinds = planned
            .iter()
            .map(|(name, cap)| {
                let live = (1..=*cap)
                    .filter(|slot| {
                        lane_key(name, *slot)
                            .and_then(|key| records.get(&key))
                            .and_then(|record| record.body.parse::<toml::Table>().ok())
                            .is_some_and(|table| {
                                table.get("task").and_then(|v| v.as_str()).is_some()
                            })
                    })
                    .count() as u32;
                KindLive {
                    name: name.clone(),
                    cap: *cap,
                    live,
                }
            })
            .collect();
        let fan = (fan_cap > 0).then(|| FanLive {
            live: fan_live(&listed_fans(records).0),
            cap: fan_cap,
        });
        let endings = records
            .iter()
            .filter_map(|(key, record)| {
                let RecordKey::Task(task) = key else {
                    return None;
                };
                let table = record.body.parse::<toml::Table>().ok()?;
                let note: HostedNote = table.get("note")?.clone().try_into().ok()?;
                Some((task.clone(), note_ending(&note)?))
            })
            .collect();
        Self {
            kinds,
            fan,
            endings,
        }
    }

    /// The live lane runs.
    pub fn lane_runs(&self) -> u32 {
        self.kinds.iter().map(|kind| kind.live).sum()
    }

    /// The live count of `total`: lane runs plus fan jobs.
    pub fn total(&self) -> u32 {
        self.lane_runs() + self.fan.map_or(0, |fan| fan.live)
    }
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
        "prepare" | "give-back" | "preflight" | "progress" | "evidence-write" | "cancel-check"
        | "firing" | "release" | "clear-pause" => {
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
        "cache-key" => Err(Refusal::refused(format!(
            "github cache-key {}",
            crate::cache_words::CACHE_KEY_PROCESS
        ))),
        "warm" => Err(Refusal::refused(format!(
            "github warm {}",
            crate::warm_job::WARM_PROCESS
        ))),
        "cache-budget" => Err(Refusal::refused(format!(
            "github cache-budget {}",
            crate::cache_words::CACHE_BUDGET_PROCESS
        ))),
        "cache-prune" => Err(Refusal::refused(format!(
            "github cache-prune {}",
            crate::cache_words::CACHE_PRUNE_PROCESS
        ))),
        "cache-place" => Err(Refusal::refused(format!(
            "github cache-place {}",
            crate::cache_words::CACHE_PLACE_PROCESS
        ))),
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
    let mut list = checked_list(
        &loaded.plan,
        forge,
        &loaded.options,
        loaded.limits,
        &SystemClock::new(),
    );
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
    let scrub = crate::scrub::for_plan(
        &loaded.plan,
        loaded.options.project_repository.as_ref(),
        |name| std::env::var(name).ok(),
    );
    let text = scrub.text(&if json {
        render_json_by_hand(&list)
    } else if list.is_empty() {
        "no hosted lane kind is declared; nothing is required\n".to_string()
    } else {
        bongos_hosted_model::requirements::render_grouped(&list)
    });
    // The last verify is not read here (no record of it is passed in), so it never decides.
    let decided: Vec<Requirement> = list
        .iter()
        .filter(|requirement| requirement.kind != Kind::Verify)
        .cloned()
        .collect();
    if bongos_hosted_model::requirements::exit_class(&decided)
        == bongos_hosted_model::requirements::ExitClass::Fail
    {
        return Err(Refusal {
            code: 1,
            message: text,
            report: true,
        });
    }
    Ok(text)
}

/// The switches and caps of the hosted settings, as text or as JSON.
pub fn status_text(loaded: &Loaded, json: bool) -> String {
    let hosted = &loaded.hosted;
    let switches = hosted.switches;
    let kinds: std::collections::BTreeMap<_, _> = hosted.caps.kinds.iter().collect();
    if json {
        let mut doc = serde_json::json!({
            "enabled": loaded.enabled,
            "run_reporting": loaded.run_reporting,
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
            "self_healing": {
                "enabled": hosted.self_healing.enabled,
                "heal_wait_minutes": hosted.self_healing.heal_wait_minutes,
            },
        });
        if hosted.caps.fan_out > 0 {
            doc["caps"]["fan_out"] = hosted.caps.fan_out.into();
        }
        if let Some(live) = &loaded.live {
            let mut value = serde_json::json!({
                "total": live.total(),
                "lane_runs": live.lane_runs(),
                "kind": live
                    .kinds
                    .iter()
                    .map(|kind| (kind.name.clone(), kind.live))
                    .collect::<std::collections::BTreeMap<_, _>>(),
            });
            if let Some(fan) = live.fan {
                value["fan_out"] = serde_json::json!({ "live": fan.live, "cap": fan.cap });
            }
            if hosted.self_healing.enabled && !live.endings.is_empty() {
                value["endings"] = live
                    .endings
                    .iter()
                    .map(|(task, ending)| (task.clone(), serde_json::json!(ending.to_string())))
                    .collect::<serde_json::Map<_, _>>()
                    .into();
            }
            doc["live"] = value;
        }
        doc["alerts"] = alerts_json(loaded);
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
    if hosted.caps.fan_out > 0 {
        out.push_str(&format!("cap of fan_out: {}\n", hosted.caps.fan_out));
    }
    if let Some(live) = &loaded.live {
        out.push_str(&format!(
            "live: total {} of {} live\n",
            live.total(),
            hosted.caps.total
        ));
        for kind in &live.kinds {
            out.push_str(&format!(
                "live: {}: {} of {} live\n",
                kind.name, kind.live, kind.cap
            ));
        }
        if let Some(fan) = live.fan {
            out.push_str(&format!(
                "live: fan_out: {} of {} live\n",
                fan.live, fan.cap
            ));
        }
        if hosted.self_healing.enabled {
            for (task, ending) in &live.endings {
                out.push_str(&format!("ending: {task}: {ending}\n"));
            }
        }
    }
    out.push_str(&format!(
        "limits: provider job {} min, job {} min, no new work after {} min\n",
        hosted.timing.provider_job_limit_minutes,
        hosted.timing.job_minutes,
        hosted.timing.stop_new_work_minutes
    ));
    out.push_str(&alerts_text(loaded));
    out
}

/// The alerts of `loaded` as the record names them: the repository and its record, `None` with
/// alerts off.
fn alerts_of(loaded: &Loaded) -> Option<(String, Option<&AlertsRecord>)> {
    let repository = loaded.hosted.alerts.issue_repository.clone()?;
    let record = loaded
        .alerts
        .as_ref()
        .filter(|view| view.repository == repository)
        .and_then(|view| view.record.as_ref())
        .filter(|record| record.repository == repository);
    Some((repository, record))
}

fn minutes_ago(now: u64, at: u64) -> String {
    format!("{} min ago", now.saturating_sub(at) / 60)
}

/// How long an issue has been open: whole hours, or minutes under an hour.
fn open_for(now: u64, opened_at: u64) -> String {
    let seconds = now.saturating_sub(opened_at);
    if seconds >= 3600 {
        format!("{} h", seconds / 3600)
    } else {
        format!("{} min", seconds / 60)
    }
}

fn alert_line(issue: &OpenIssue, now: u64) -> String {
    format!(
        "alert: {}, open {}, {}, clear: {}\n",
        issue.title,
        open_for(now, issue.opened_at),
        issue.url,
        issue.clear
    )
}

/// The reason the alert token was refused: the token check's, else the sync's.
fn refusal_reason(record: &AlertsRecord) -> &str {
    if record.token.reason.is_empty() {
        &record.sync.reason
    } else {
        &record.token.reason
    }
}

/// The alerts lines of `status`, after every other line.
fn alerts_text(loaded: &Loaded) -> String {
    let now = loaded.now;
    let Some((repository, record)) = alerts_of(loaded) else {
        return "alerts: off\n".to_string();
    };
    let Some(record) = record else {
        return "alerts: not synced yet\n".to_string();
    };
    let mut out = String::new();
    match record.sync.outcome {
        SyncOutcome::Ok => {
            let synced = minutes_ago(now, record.sync.at);
            if record.open.is_empty() {
                out.push_str(&format!(
                    "alerts: none open ({repository}, synced {synced})\n"
                ));
            } else {
                out.push_str(&format!(
                    "alerts: {} open ({repository}, synced {synced})\n",
                    record.open.len()
                ));
            }
        }
        SyncOutcome::Unreachable => out.push_str(&format!(
            "alerts: unreachable ({repository}, since {}): {}\n",
            minutes_ago(now, record.sync.at),
            record.sync.reason
        )),
        SyncOutcome::Refused => out.push_str(&format!(
            "alerts: refused ({repository}): {}\n",
            refusal_reason(record)
        )),
    }
    if record.sync.outcome != SyncOutcome::Refused {
        for issue in &record.open {
            out.push_str(&alert_line(issue, now));
        }
    }
    if let Some(warning) = alerts_warning(&repository, record) {
        out.push_str(&format!("alerts: warning: {warning}\n"));
    }
    out
}

/// The warning for a public alert repository beside a private project repository.
fn alerts_warning(repository: &str, record: &AlertsRecord) -> Option<String> {
    (record.visibility.alert_public && record.visibility.project_private).then(|| {
        format!(
            "{repository} is public and the project repository is private; issues show task names"
        )
    })
}

fn alerts_json(loaded: &Loaded) -> serde_json::Value {
    let now = loaded.now;
    let Some((repository, record)) = alerts_of(loaded) else {
        return serde_json::json!({
            "state": "off",
            "repository": null,
            "synced_at": null,
            "open": [],
            "token": null,
            "warning": null,
        });
    };
    let Some(record) = record else {
        return serde_json::json!({
            "state": "not_synced",
            "repository": repository,
            "synced_at": null,
            "open": [],
            "token": null,
            "warning": null,
        });
    };
    let state = match record.sync.outcome {
        SyncOutcome::Ok => "ok",
        SyncOutcome::Unreachable => "unreachable",
        SyncOutcome::Refused => "refused",
    };
    let open: Vec<serde_json::Value> = if record.sync.outcome == SyncOutcome::Refused {
        Vec::new()
    } else {
        record
            .open
            .iter()
            .map(|issue| {
                serde_json::json!({
                    "key": issue.key,
                    "number": issue.number,
                    "title": issue.title,
                    "url": issue.url,
                    "opened_at": issue.opened_at,
                    "age_seconds": now.saturating_sub(issue.opened_at),
                    "clear": issue.clear,
                })
            })
            .collect()
    };
    let token = match record.sync.outcome {
        SyncOutcome::Refused => Some(refusal_reason(record).to_string()),
        SyncOutcome::Unreachable => Some(record.sync.reason.clone()),
        SyncOutcome::Ok => None,
    };
    serde_json::json!({
        "state": state,
        "repository": repository,
        "synced_at": record.sync.at,
        "open": open,
        "token": token,
        "warning": alerts_warning(&repository, record),
    })
}

/// The requirements as JSON: the plain JSON list with a `by_hand` flag on each item.
fn render_json_by_hand(list: &[Requirement]) -> String {
    let mut items = serde_json::to_value(list).unwrap_or_else(|_| serde_json::json!([]));
    if let Some(items) = items.as_array_mut() {
        for (item, requirement) in items.iter_mut().zip(list) {
            item["by_hand"] =
                serde_json::Value::Bool(bongos_hosted_model::requirements::is_by_hand(requirement));
        }
    }
    serde_json::to_string_pretty(&items).unwrap_or_else(|_| "[]".into())
}
