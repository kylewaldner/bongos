//! The answers of the `github` command line word: `requirements`, `status`, `prepare` and the
//! verbs that start, run, finish and verify a hosted job.
//!
//! This module is the part with no app in it: the process that serves the word loads what the
//! answers read ([`Loaded`]) and passes it in, so every answer is a plain function of its inputs.
//! Every verb first checks the project's authority and refuses under local authority, where the
//! shared state is written in the project's own transaction.

use std::collections::BTreeMap;

use bongos_engine_protocol::exit::ExitClass;
use bongos_forge::Forge;
use bongos_hosted_model::alerts::{ALERTS_RECORD, AlertsRecord, OpenIssue, SyncOutcome};
use bongos_hosted_model::budget::{Derived, Source, Value, derive};
use bongos_hosted_model::dispatch::fair_rule;
use bongos_hosted_model::generate::{GenerateOptions, fan_file, generate, header_hash, is_edited};
use bongos_hosted_model::github_request::GithubVerb;
use bongos_hosted_model::healing::Ending;
use bongos_hosted_model::note::HostedNote;
use bongos_hosted_model::plan::HostedPlan;
use bongos_hosted_model::requirements::{Kind, Presence, Requirement, mark_gate_rules};
use bongos_hosted_model::{Alerts, HostedSettings, KindShare, WaitPolicy};
use bongos_project_repo_model::authority::RecordKey;

use crate::alert_needs::HeldView;
use crate::dispatch::{PASS_RECORD, PassRecord, Records, VERIFY_RECORD, high_water, lane_key};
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

/// The verbs of the word: the names of [`GithubVerb::LISTED`], in its order.
pub const VERBS: [&str; GithubVerb::LISTED.len()] = {
    let mut verbs = [""; GithubVerb::LISTED.len()];
    let mut at = 0;
    while at < verbs.len() {
        verbs[at] = GithubVerb::LISTED[at].as_str();
        at += 1;
    }
    verbs
};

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
            code: ExitClass::Refused.code(),
            message: message.into(),
            report: false,
        }
    }

    fn usage(message: impl Into<String>) -> Self {
        Self {
            code: ExitClass::Usage.code(),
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
    /// What the job budget block of `status` shows; off by default.
    pub budget: BudgetStatus,
    /// The caller's clock, in seconds since the epoch; every age `status` shows counts from it.
    pub now: u64,
    /// The alert repository's cached state; `None` when none was read.
    pub alerts: Option<AlertsView>,
    /// The held tasks and the pause, from the one fresh read of `status`; `None` when none was
    /// read.
    pub held: Option<HeldView>,
    /// The token section of the requirements ([`bongos_hosted_model::requirements::token_requirements`],
    /// rendered), filled only while `workflows.scoped_tokens` is on; `None` leaves the output as
    /// it was.
    pub token_section: Option<String>,
}

/// The name prefix of a released-hold decision record (`hosted/released-...`).
pub const RELEASED_PREFIX: &str = "released-";

/// The text of the one line `status` shows with the job budget off.
pub const BUDGET_OFF: &str = "budget: not in effect: github_lanes.job_budget is off";

/// A hold the pass released, as its decision record says.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReleasedRecord {
    pub pool: String,
    pub engine: String,
    pub ticket: String,
    pub since: String,
    pub reason: String,
    /// `run <id> (<status>)` or `no run`.
    pub run: String,
    pub at: String,
}

impl ReleasedRecord {
    /// The record in `body`; a field that is a number reads as its text.
    pub fn parse(body: &str) -> Option<Self> {
        let table: toml::Table = body.parse().ok()?;
        let text = |key: &str| match table.get(key) {
            Some(toml::Value::String(text)) => text.clone(),
            Some(other) => other.to_string(),
            None => String::new(),
        };
        Some(Self {
            pool: text("pool"),
            engine: text("engine"),
            ticket: text("ticket"),
            since: text("since"),
            reason: text("reason"),
            run: text("run"),
            at: text("at"),
        })
    }
}

/// The released-hold records in `records`, in the order of their names.
pub fn released_records(records: &Records) -> Vec<ReleasedRecord> {
    let mut named: Vec<(&String, ReleasedRecord)> = records
        .iter()
        .filter_map(|(key, stored)| match key {
            RecordKey::Hosted(name) if name.starts_with(RELEASED_PREFIX) => {
                Some((name, ReleasedRecord::parse(&stored.body)?))
            }
            _ => None,
        })
        .collect();
    named.sort_by(|a, b| a.0.cmp(b.0));
    named.into_iter().map(|(_, record)| record).collect()
}

/// What the job budget block of `status` reads besides the settings: the flag, the time, the
/// last pass, the released holds and whether the fan file waits for a regeneration.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BudgetStatus {
    /// `github_lanes.job_budget`.
    pub on: bool,
    /// Unix seconds, for the age of a wait.
    pub now: u64,
    pub pass: Option<PassRecord>,
    pub released: Vec<ReleasedRecord>,
    /// The fan file on disk is not the generated one (see [`fan_file_pending`]).
    pub fan_file_pending: bool,
    /// Paths of generated workflow files on disk older than the generator (see [`stale_files`]).
    pub stale_workflows: Vec<String>,
    /// The side indexes of the fan requests read that wait for a hosted job.
    pub sides: Vec<WaitingSide>,
}

/// A side index of a fan request that waits for a hosted job: `requested` or `retry`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WaitingSide {
    pub request: String,
    pub index: u32,
    /// The side node it runs.
    pub node: String,
    /// `requested` or `retry`.
    pub state: String,
}

/// The waiting side indexes of the fan requests among `records`, oldest request first.
pub fn waiting_sides(records: &Records) -> Vec<WaitingSide> {
    listed_fans(records)
        .0
        .iter()
        .flat_map(|fan| {
            let request = &fan.request;
            let items = request.items.len();
            request
                .indexes
                .iter()
                .enumerate()
                .skip(items)
                .filter(|(_, state)| {
                    matches!(
                        state,
                        bongos_hosted_model::fan::IndexState::Requested
                            | bongos_hosted_model::fan::IndexState::Retry
                    )
                })
                .filter_map(move |(index, state)| {
                    Some(WaitingSide {
                        request: fan.id.clone(),
                        index: u32::try_from(index).ok()?,
                        node: request.sides.get(index - items)?.clone(),
                        state: state.to_string(),
                    })
                })
        })
        .collect()
}

impl BudgetStatus {
    /// The status inputs from one read of `records`.
    pub fn read(
        on: bool,
        now: u64,
        records: &Records,
        fan_file_pending: bool,
        stale_workflows: Vec<String>,
    ) -> Self {
        Self {
            on,
            now,
            pass: records
                .get(&RecordKey::Hosted(PASS_RECORD.to_string()))
                .and_then(|stored| PassRecord::parse(&stored.body)),
            released: released_records(records),
            fan_file_pending,
            stale_workflows,
            sides: waiting_sides(records),
        }
    }
}

/// The files the plan generates. Line 1 (generator version and commit) is never compared, so the
/// commit is a dummy.
pub fn generated_files(plan: &HostedPlan) -> Vec<bongos_hosted_model::generate::GeneratedFile> {
    generate(
        plan,
        &GenerateOptions {
            definitions_commit: "0".repeat(40),
        },
    )
}

/// Whether the fan file `on_disk` still has `max-parallel` or is not the file the plan generates.
pub fn fan_file_pending(plan: &HostedPlan, on_disk: &str) -> bool {
    if on_disk.contains("max-parallel") {
        return true;
    }
    let path = fan_file();
    generated_files(plan)
        .into_iter()
        .find(|file| file.path == path)
        .is_some_and(|file| header_hash(&file.content) != header_hash(on_disk))
}

/// The paths of generated files whose unedited copy on disk (`read` gives it, `None` for a file
/// that is missing) has another body hash than the plan generates now. A hand-edited file is not
/// listed: bongos keeps it as it is.
pub fn stale_files(plan: &HostedPlan, read: impl Fn(&str) -> Option<String>) -> Vec<String> {
    generated_files(plan)
        .into_iter()
        .filter(|file| {
            read(&file.path).is_some_and(|text| {
                !is_edited(&text) && header_hash(&file.content) != header_hash(&text)
            })
        })
        .map(|file| file.path)
        .collect()
}

/// The status line about `stale` files, `None` when there are none.
pub fn stale_line(stale: &[String]) -> Option<String> {
    (!stale.is_empty()).then(|| {
        format!(
            "workflows out of date: {} (github: regenerate workflows)",
            stale.join(", ")
        )
    })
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
/// lane slot of `planned` (kind and cap), up to the higher of the cap and the kind's `high` water.
pub fn status_keys(planned: &[(String, u32)], high: &BTreeMap<String, u32>) -> Vec<RecordKey> {
    let mut keys = vec![
        RecordKey::Hosted(PASS_RECORD.to_string()),
        RecordKey::Hosted(VERIFY_RECORD.to_string()),
        RecordKey::Hosted(ALERTS_RECORD.to_string()),
    ];
    for (kind, cap) in planned {
        let slots = (*cap).max(high.get(kind).copied().unwrap_or(0));
        keys.extend((1..=slots).filter_map(|slot| lane_key(kind, slot)));
    }
    keys
}

impl LiveCounts {
    /// The live counts in `records`: a lane slot is live when its record holds a task, a fan job
    /// when its index is `dispatched` with no result ([`crate::fan_pass::live`]). The fan is
    /// counted only with a `fan_cap` above 0.
    pub fn from_records(planned: &[(String, u32)], fan_cap: u32, records: &Records) -> Self {
        let names: Vec<String> = planned.iter().map(|(name, _)| name.clone()).collect();
        let high = high_water(records, &[], &names);
        let kinds = planned
            .iter()
            .map(|(name, cap)| {
                let slots = (*cap).max(high.get(name).copied().unwrap_or(0));
                let live = (1..=slots)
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
    match GithubVerb::parse(verb) {
        Some(GithubVerb::Requirements | GithubVerb::Status) => {
            let json = parse_json_flag(verb, args)?;
            let loaded = load().map_err(Refusal::refused)?;
            if verb == "requirements" {
                requirements_answer(&loaded, forge, json)
            } else {
                Ok(status_text(&loaded, json))
            }
        }
        Some(
            GithubVerb::Prepare
            | GithubVerb::GiveBack
            | GithubVerb::Preflight
            | GithubVerb::Progress
            | GithubVerb::EvidenceWrite
            | GithubVerb::CancelCheck
            | GithubVerb::Firing
            | GithubVerb::PlannedPick
            | GithubVerb::Release
            | GithubVerb::ClearPause,
        ) => Err(Refusal::refused(format!("github {verb} {HOST_ONLY}"))),
        Some(GithubVerb::Job) => Err(Refusal::refused(format!("github job {JOB_PROCESS}"))),
        Some(GithubVerb::Dispatch) => Err(Refusal::refused(format!(
            "github dispatch {DISPATCH_PROCESS}"
        ))),
        Some(GithubVerb::VerifyJob) => Err(Refusal::refused(format!(
            "github verify-job {VERIFY_JOB_PROCESS}"
        ))),
        Some(GithubVerb::Finish) => {
            Err(Refusal::refused(format!("github finish {FINISH_PROCESS}")))
        }
        Some(GithubVerb::Branch) => {
            Err(Refusal::refused(format!("github branch {BRANCH_PROCESS}")))
        }
        Some(GithubVerb::CacheKey) => Err(Refusal::refused(format!(
            "github cache-key {}",
            crate::cache_words::CACHE_KEY_PROCESS
        ))),
        Some(GithubVerb::Warm) => Err(Refusal::refused(format!(
            "github warm {}",
            crate::warm_job::WARM_PROCESS
        ))),
        Some(GithubVerb::CacheBudget) => Err(Refusal::refused(format!(
            "github cache-budget {}",
            crate::cache_words::CACHE_BUDGET_PROCESS
        ))),
        Some(GithubVerb::CachePrune) => Err(Refusal::refused(format!(
            "github cache-prune {}",
            crate::cache_words::CACHE_PRUNE_PROCESS
        ))),
        Some(GithubVerb::CachePlace) => Err(Refusal::refused(format!(
            "github cache-place {}",
            crate::cache_words::CACHE_PLACE_PROCESS
        ))),
        Some(GithubVerb::CacheFit) => Err(Refusal::refused(format!(
            "github cache-fit {}",
            crate::cache_words::CACHE_FIT_PROCESS
        ))),
        // The verbs the host serves on its own (`evidence`, `healing`, `run-live`) and any other
        // name are not verbs of the word.
        Some(GithubVerb::Evidence | GithubVerb::Healing | GithubVerb::RunLive) | None => {
            Err(Refusal::usage(format!(
                "github {verb} is not a verb; try {}",
                VERBS.join(", ")
            )))
        }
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
        let mut empty = "no hosted lane kind is declared; nothing is required\n".to_string();
        if let Some(section) = &loaded.token_section {
            empty.push_str(section);
        }
        empty
    } else {
        let mut grouped = bongos_hosted_model::requirements::render_grouped(&list);
        if let Some(section) = &loaded.token_section {
            grouped.push_str(section);
        }
        grouped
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
            code: ExitClass::Refused.code(),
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
    let derived = derived_of(loaded);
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
                "unit_minutes": hosted.timing.unit_minutes,
                "max_limit_ends": hosted.timing.max_limit_ends,
                "max_give_backs": hosted.timing.max_give_backs,
                "max_failed_starts": hosted.timing.max_failed_starts,
            },
            "self_healing": {
                "enabled": hosted.self_healing.enabled,
                "heal_wait_minutes": hosted.self_healing.heal_wait_minutes,
            },
        });
        if !hosted.timing.unit_minutes_by_kind.is_empty() {
            doc["timing"]["unit_minutes_by_kind"] =
                serde_json::json!(hosted.timing.unit_minutes_by_kind);
        }
        if hosted.caps.fan_out > 0 {
            doc["caps"]["fan_out"] = hosted.caps.fan_out.into();
        }
        if let Some(derived) = &derived {
            doc["caps"]["reserve_jobs"] = derived.reserve.number.into();
            doc["caps"]["total"] = derived.total.number.into();
            doc["caps"]["kind"] = derived
                .shares
                .iter()
                .map(|(kind, _, cap)| (kind.clone(), serde_json::json!(cap)))
                .collect::<serde_json::Map<_, _>>()
                .into();
            if derived.fan_out.number > 0 {
                doc["caps"]["fan_out"] = derived.fan_out.number.into();
            }
        }
        doc["budget"] = budget_json(loaded, derived.as_ref());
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
        let waits = fix_waits(loaded);
        if !waits.is_empty() {
            doc["fix_waits"] = serde_json::json!(waits);
        }
        let holds = kind_holds(loaded);
        if !holds.is_empty() {
            doc["kind_holds"] = holds
                .iter()
                .map(|hold| {
                    serde_json::json!({
                        "kind": hold.kind,
                        "reason": hold.reason,
                        "failed": hold.failed,
                        "text": hold.text(),
                    })
                })
                .collect::<Vec<_>>()
                .into();
        }
        if !loaded.budget.sides.is_empty() {
            doc["side_waits"] = loaded
                .budget
                .sides
                .iter()
                .map(|side| {
                    serde_json::json!({
                        "request": side.request,
                        "index": side.index,
                        "node": side.node,
                        "state": side.state,
                    })
                })
                .collect::<Vec<_>>()
                .into();
        }
        doc["alerts"] = alerts_json(loaded);
        if let Some(held) = &loaded.held
            && let Some(extra) = held
                .json(hosted.timing.max_pause_minutes, loaded.now)
                .as_object()
        {
            for (key, value) in extra {
                doc[key] = value.clone();
            }
        }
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
    match &derived {
        Some(derived) => {
            out.push_str(&budget_text(loaded, derived));
            for (kind, _, cap) in &derived.shares {
                out.push_str(&format!("cap of {kind}: {cap}\n"));
            }
            if derived.fan_out.number > 0 {
                out.push_str(&format!("cap of fan_out: {}\n", derived.fan_out.number));
            }
        }
        None => {
            out.push_str(&format!("{BUDGET_OFF}\n"));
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
        }
    }
    if let Some(live) = &loaded.live {
        out.push_str(&format!(
            "live: total {} of {} live\n",
            live.total(),
            derived
                .as_ref()
                .map_or(hosted.caps.total, |derived| derived.total.number)
        ));
        for kind in &live.kinds {
            let cap = derived
                .as_ref()
                .and_then(|derived| derived.shares.iter().find(|share| share.0 == kind.name))
                .map_or(kind.cap, |share| share.2);
            out.push_str(&format!(
                "live: {}: {} of {} live\n",
                kind.name, kind.live, cap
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
    for side in &loaded.budget.sides {
        out.push_str(&format!(
            "waits: fan {} side {} (index {}): {}\n",
            side.request, side.node, side.index, side.state
        ));
    }
    out.push_str(&format!(
        "limits: provider job {} min, job {} min, no new work after {} min\n",
        hosted.timing.provider_job_limit_minutes,
        hosted.timing.job_minutes,
        hosted.timing.stop_new_work_minutes
    ));
    for wait in fix_waits(loaded) {
        out.push_str(&format!("fix {wait}\n"));
    }
    for hold in kind_holds(loaded) {
        out.push_str(&format!("held: {}\n", hold.text()));
    }
    out.push_str(&alerts_text(loaded));
    if let Some(held) = &loaded.held {
        for line in held.lines(hosted.timing.max_pause_minutes, loaded.now) {
            out.push_str(&line);
            out.push('\n');
        }
    }
    out
}

/// What each waiting fix waits on, as the last pass recorded it.
fn fix_waits(loaded: &Loaded) -> &[String] {
    loaded
        .budget
        .pass
        .as_ref()
        .map_or(&[], |pass| pass.fix_waits.as_slice())
}

/// The kinds the last pass held by their own runs' failures.
fn kind_holds(loaded: &Loaded) -> &[bongos_hosted_model::dispatch::KindHold] {
    loaded
        .budget
        .pass
        .as_ref()
        .map_or(&[], |pass| pass.kind_holds.as_slice())
}

/// The derived caps of the plan's kinds, when the job budget is on.
fn derived_of(loaded: &Loaded) -> Option<Derived> {
    if !loaded.budget.on {
        return None;
    }
    let kinds: Vec<String> = loaded
        .plan
        .kinds
        .iter()
        .map(|kind| kind.name.clone())
        .collect();
    Some(derive(&loaded.hosted, &kinds))
}

fn source_text(source: Source) -> String {
    match source {
        Source::Written => "written".to_string(),
        Source::Derived => "derived".to_string(),
        Source::Default => "default".to_string(),
        Source::Clamped { from } => format!("clamped from {from}"),
    }
}

fn value_text(name: &str, value: Value) -> String {
    format!("{name} {} ({})", value.number, source_text(value.source))
}

fn share_form(share: KindShare) -> String {
    match share {
        KindShare::Rest => "rest".to_string(),
        KindShare::Min(count) => format!("min {count}"),
        KindShare::Fixed(count) => count.to_string(),
    }
}

/// The setting that limits the spread of a fan: the one whose number is the smallest.
fn spread_setting(derived: &Derived) -> &'static str {
    let spread = derived.spread_limit.number;
    if derived.fan_out.number == spread {
        "caps.fan_out"
    } else if derived.max_branches.number == spread {
        "fan.max_branches"
    } else {
        "caps.total"
    }
}

fn wait_policy_text(hosted: &HostedSettings) -> String {
    let minutes = hosted.fan.wait_minutes;
    match hosted.fan.wait_policy {
        WaitPolicy::Wait => format!("keep waiting after {minutes} minutes (fan.wait_policy)"),
        WaitPolicy::GiveBack => {
            format!("give the jobs back after {minutes} minutes (fan.wait_policy)")
        }
        WaitPolicy::Local => {
            format!("run the branches on this machine after {minutes} minutes (fan.wait_policy)")
        }
    }
}

/// The jobs live as the last pass counted them, else as this read counted them.
fn budget_live(loaded: &Loaded) -> Option<u32> {
    loaded
        .budget
        .pass
        .as_ref()
        .and_then(|pass| pass.live)
        .or_else(|| loaded.live.as_ref().map(LiveCounts::total))
}

fn hosted_jobs_path(settings: &HostedSettings) -> &'static str {
    if settings.written("caps.hosted_jobs") {
        "caps.hosted_jobs"
    } else {
        "caps.account_jobs"
    }
}

fn budget_line(loaded: &Loaded, derived: &Derived) -> String {
    let n = derived.account.number;
    let head = format!(
        "budget: {n} hosted jobs ({})",
        hosted_jobs_path(&loaded.hosted)
    );
    match budget_live(loaded) {
        None => format!("{head}, running count not read"),
        Some(live) if live > n => {
            format!("{head}, {live} running: {} over, no new starts", live - n)
        }
        Some(live) => format!("{head}, {live} running: {} left", n - live),
    }
}

/// The age in whole minutes of a wait that began at `since`.
fn wait_minutes(since: Option<u64>, now: u64) -> Option<u64> {
    since.map(|since| now.saturating_sub(since) / 60)
}

fn wait_label(wait: &crate::dispatch::Waiting) -> String {
    if wait.kind.is_some() {
        format!("{} {}", wait.class, wait.id)
    } else {
        format!("fan {}", wait.id)
    }
}

fn released_text(record: &ReleasedRecord) -> String {
    format!(
        "hold of pool {} ticket {} ({}): {}",
        record.pool, record.ticket, record.engine, record.reason
    )
}

/// The budget block of the text answer, one line after another.
fn budget_text(loaded: &Loaded, derived: &Derived) -> String {
    let hosted = &loaded.hosted;
    let mut out = format!("{}\n", budget_line(loaded, derived));
    out.push_str(&format!(
        "caps: {}, {}, {}, {}, {}, spread limit {} ({})\n",
        value_text("reserve", derived.reserve),
        value_text("total", derived.total),
        value_text("fan room", derived.fan_room),
        value_text("fan_out", derived.fan_out),
        value_text("max_branches", derived.max_branches),
        derived.spread_limit.number,
        spread_setting(derived),
    ));
    for (kind, share, cap) in &derived.shares {
        let written = hosted.caps.shares.contains_key(kind);
        let source = if written { "written" } else { "default" };
        let form = share_form(*share);
        match share {
            KindShare::Fixed(_) => out.push_str(&format!("share {kind}: {form} ({source})\n")),
            _ if written => out.push_str(&format!("share {kind}: {form} ({source}), {cap} now\n")),
            _ => out.push_str(&format!("share {kind}: {form}, {cap} now\n")),
        }
    }
    out.push_str(&format!(
        "order: {}\n",
        fair_rule(hosted.caps.aging_minutes)
    ));
    out.push_str(&format!("fan wait: {}\n", wait_policy_text(hosted)));
    if let Some(pass) = &loaded.budget.pass {
        for wait in &pass.waiting {
            let age = wait_minutes(wait.since, loaded.budget.now)
                .map(|minutes| format!(", {minutes} min"))
                .unwrap_or_default();
            out.push_str(&format!(
                "waits: {} ({}{age}): {}\n",
                wait_label(wait),
                wait.class,
                wait.reason
            ));
        }
    }
    for record in &loaded.budget.released {
        out.push_str(&format!("released: {}\n", released_text(record)));
    }
    for warning in &derived.warnings {
        out.push_str(&format!("warning: {warning}\n"));
    }
    if loaded.budget.fan_file_pending {
        out.push_str("fan file: regeneration pending (github: regenerate workflows)\n");
    }
    if let Some(line) = stale_line(&loaded.budget.stale_workflows) {
        out.push_str(&line);
        out.push('\n');
    }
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

fn core_age(now: u64, then: u64, style: bongos_core::time::AgeStyle) -> String {
    let timestamp = |seconds: u64| {
        bongos_core::time::Timestamp::from_unix_seconds(i64::try_from(seconds).unwrap_or(i64::MAX))
    };
    bongos_core::time::format_age(timestamp(then), timestamp(now), style)
}

fn minutes_ago(now: u64, at: u64) -> String {
    core_age(now, at, bongos_core::time::AgeStyle::Minutes)
}

/// How long an issue has been open: whole hours, or minutes under an hour.
fn open_for(now: u64, opened_at: u64) -> String {
    core_age(now, opened_at, bongos_core::time::AgeStyle::HoursOrMinutes)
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

fn value_json(value: Value) -> serde_json::Value {
    serde_json::json!({ "number": value.number, "source": source_text(value.source) })
}

/// The budget block as JSON: the facts of [`budget_text`].
fn budget_json(loaded: &Loaded, derived: Option<&Derived>) -> serde_json::Value {
    let Some(derived) = derived else {
        return serde_json::json!({
            "in_effect": false,
            "reason": "github_lanes.job_budget is off",
        });
    };
    let hosted = &loaded.hosted;
    let live = budget_live(loaded);
    let n = derived.account.number;
    let shares: Vec<serde_json::Value> = derived
        .shares
        .iter()
        .map(|(kind, share, cap)| {
            let written = hosted.caps.shares.contains_key(kind);
            serde_json::json!({
                "kind": kind,
                "form": share_form(*share),
                "source": if written { "written" } else { "default" },
                "now": cap,
            })
        })
        .collect();
    let waits: Vec<serde_json::Value> = loaded
        .budget
        .pass
        .iter()
        .flat_map(|pass| pass.waiting.iter())
        .map(|wait| {
            serde_json::json!({
                "unit": wait_label(wait),
                "class": wait.class,
                "minutes": wait_minutes(wait.since, loaded.budget.now),
                "reason": wait.reason,
            })
        })
        .collect();
    let released: Vec<serde_json::Value> = loaded
        .budget
        .released
        .iter()
        .map(|record| {
            serde_json::json!({
                "pool": record.pool,
                "engine": record.engine,
                "ticket": record.ticket,
                "since": record.since,
                "reason": record.reason,
                "run": record.run,
                "at": record.at,
                "text": released_text(record),
            })
        })
        .collect();
    serde_json::json!({
        "in_effect": true,
        "hosted_jobs": { "number": n, "setting": hosted_jobs_path(hosted) },
        "live": live,
        "over": live.map(|live| live.saturating_sub(n)),
        "left": live.map(|live| n.saturating_sub(live)),
        "no_new_starts": live.is_some_and(|live| live > n),
        "caps": {
            "reserve": value_json(derived.reserve),
            "total": value_json(derived.total),
            "fan_room": value_json(derived.fan_room),
            "fan_out": value_json(derived.fan_out),
            "max_branches": value_json(derived.max_branches),
            "spread_limit": {
                "number": derived.spread_limit.number,
                "setting": spread_setting(derived),
            },
        },
        "shares": shares,
        "order": fair_rule(hosted.caps.aging_minutes),
        "fan_wait": {
            "setting": "fan.wait_policy",
            "policy": hosted.fan.wait_policy.as_str(),
            "minutes": hosted.fan.wait_minutes,
            "text": wait_policy_text(hosted),
        },
        "waits": waits,
        "released": released,
        "warnings": derived.warnings,
        "fan_file": if loaded.budget.fan_file_pending { "regeneration pending" } else { "current" },
        "stale_workflows": loaded.budget.stale_workflows,
    })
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
