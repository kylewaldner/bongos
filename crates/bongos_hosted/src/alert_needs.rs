//! The needs of one pass: what only a person can answer, gathered from what the pass read.
//!
//! [`collect`] is pure: every input, the clock included, is passed in through [`NeedInputs`].
//! It finds seven kinds of need ([`NeedKind`]):
//!
//! - needs you: a task record kept halted whose note no fix item holds, or held by a fix item
//!   only a person can answer;
//! - repair out of attempts: a fix item exhausted at the full repair depth;
//! - verify failed: the verify record says the verify failed (one need, the failing checks as
//!   its evidence);
//! - dispatch held: the plan holds dispatch because the verify has not passed while the verify
//!   record did not fail (no record, or a verified file changed), a pause still running past its
//!   limit, and a kind held because its runs failed before claiming work (or because the provider
//!   refused to start its run), one need per kind;
//! - watcher: a hard watcher line the pass may not cancel (`cancel` off), or a deadline overrun;
//! - job time limit: an open or claimed fix item whose stop is a run that hit the job time limit
//!   (with `github_lanes.run_reporting` on); several stops folded into one item are one need;
//! - stale claim: a fix item claimed longer than a hosted job can run
//!   (`timing.provider_job_limit_minutes` plus `timing.unknown_run_grace_minutes`), which no
//!   pass gave back (a desktop holder, or a run the pass cannot judge).
//!
//! Automatic stops (a run the pass cancels), problems self-healing answers, a single killed job
//! and stall retries are never needs; jobs that keep failing before a claim are, once their kind
//! is held (`timing.max_failed_starts`).
//!
//! [`Collected::complete`] names the kinds the read saw whole: a kind left out of it may have
//! needs the pass could not see, so an open alert of that kind is never closed on this pass.

use std::collections::{BTreeMap, BTreeSet};

use bongos_hosted_model::HostedSettings;
use bongos_hosted_model::acted::ActedBy;
use bongos_hosted_model::alerts::{
    AGENT_LOGGED_OUT, Need, NeedKind, PAUSE_OVER_LIMIT, VERIFY_SUBJECT, format_utc,
};
use bongos_hosted_model::dispatch::{Hold, KindHold, KindHoldReason, PauseInput, workflow_file};
use bongos_hosted_model::healing::is_time_limit;
use bongos_hosted_model::note::{HostedNote, HostedRun};
use bongos_pools_model::ItemState;
use bongos_project_repo_model::authority::RecordKey;
use bongos_supervision_model::overrun;

use crate::dispatch::{
    PASS_RECORD, PAUSE_CLEARED_RECORD, PAUSE_RECORD, PassRecord, PauseCleared, PauseRecord,
    Records, VERIFY_RECORD, VerifyRecord,
};
use crate::evidence::{EVIDENCE_PREFIX, evidence_name};
use crate::finish::class_word;

/// How many of the newest events of an evidence record a need quotes.
pub const EVIDENCE_EVENTS: usize = 3;

/// Whether a need tells the window routes for releasing a task and clearing a pause, before the
/// command line.
pub const WINDOW_ROUTES: bool = true;

/// The window route that releases a task, when the routes are on (`on`, [`WINDOW_ROUTES`] for a
/// pass).
pub fn release_route(on: bool) -> Option<&'static str> {
    on.then_some("`github: release task` (C-c f G l)")
}

/// The window route that clears a pause, when the routes are on (`on`, [`WINDOW_ROUTES`] for a
/// pass).
pub fn clear_pause_route(on: bool) -> Option<&'static str> {
    on.then_some("`github: clear pause` (C-c f G p)")
}

/// The window route that closes a fix item.
pub const QUEUE_CLOSE_ROUTE: &str = "`queue: close`";
/// The window route that sets up the hosted files and runs their verify.
pub const SET_UP_ROUTE: &str = "`github: set up`";
/// The window route that cancels a run.
pub const CANCEL_RUN_ROUTE: &str = "`github: cancel run`";

/// `need` with `route` as its window command, when there is one.
fn routed(need: Need, route: Option<&str>) -> Need {
    match route {
        Some(route) => need.with_window(route),
        None => need,
    }
}

/// The command that clears a need a fix item answers: the item is closed once the person acted.
fn queue_close(item: &str) -> String {
    format!("bongos queue close {item} --reason \"<what you did>\"")
}

/// One item of the fix queue, as the pass read it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FixItem {
    /// `<queue>#<seq>`, as a held record's `held_by` names it.
    pub name: String,
    pub state: ItemState,
    /// How many repairs deep the item is (1 for a first repair).
    pub depth: u32,
    /// Whether only a person can answer the item's stop.
    pub person: bool,
    /// The tasks the item holds (held before it ended).
    pub before_tasks: Vec<String>,
    /// The failure reason of the item's stop.
    pub reason: String,
    /// The reason of the stop the item was filed for (its `reason` field), empty when it has none.
    /// Unlike `reason`, a later failed repair does not change it.
    pub stop_reason: String,
    /// How many stops the item gathered.
    pub stops: u32,
    /// The id of the run the item's stop is about, when the item names one.
    pub run: Option<String>,
    /// The name of that run, when the item names it.
    pub run_name: Option<String>,
    /// When the item was claimed, in unix seconds, while it is claimed and the time is known.
    pub claimed_at: Option<u64>,
    /// The words of the item's retry record ([`bongos_pools_model::Item::retry_text`]): what it
    /// waits for and when. Read from the queue record only, and `None` while retries are off.
    pub retry: Option<String>,
    /// Whether the item is parked: exhausted by a diagnosis that blamed the engine or the
    /// definitions, so it waits for a release or a definitions change at any repair depth. Only
    /// set while retries are on.
    pub parked: bool,
    /// The `<queue>#<seq>` name of the item this one repairs, `None` for a first fix.
    pub subject: Option<String>,
}

/// One line a watcher said this pass.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WatcherLine {
    /// The watcher's name (`overrun`, `stall`).
    pub watcher: String,
    /// The run id the line is about.
    pub run: String,
    /// The task of the run, when known.
    pub task: Option<String>,
    /// The line's key.
    pub key: String,
    pub text: String,
    /// Whether the line is one of the hard tests (a wait or a silence), the only ones the pass
    /// may cancel a run for.
    pub hard: bool,
}

impl WatcherLine {
    /// Whether the line is the overrun watcher's deadline line (`overrun:<run>:job`).
    fn is_deadline(&self) -> bool {
        self.watcher == overrun::WATCHER
            && self.key == format!("{}{}:job", overrun::KEY_PREFIX, self.run)
    }
}

/// What the pass read, for [`collect`].
#[derive(Debug, Clone)]
pub struct NeedInputs<'a> {
    /// The records of the pass's one fresh read.
    pub records: &'a Records,
    pub settings: &'a HostedSettings,
    /// Why the plan starts nothing, if it holds.
    pub hold: Option<Hold>,
    /// The verify record of the read when it failed (`passed = false`); a passed record reads as
    /// no failure. The caller passes it for every record with `passed = false`.
    pub verify_failed: Option<&'a VerifyRecord>,
    /// The recorded pause, as the plan sees it.
    pub pause_seen: Option<PauseInput>,
    /// The pass's `now`, in unix seconds.
    pub now: u64,
    /// The lines the watchers said this pass.
    pub watch: &'a [WatcherLine],
    /// The fix queue's items: `None` with self-healing off (or no queue record), `Err` when the
    /// queue's record cannot be read.
    pub fix_items: Option<Result<Vec<FixItem>, String>>,
    /// Whether the provider's runs were all listed (the plan and the watchers saw them all).
    pub runs_complete: bool,
    /// Whether the watchers judged every run.
    pub watch_complete: bool,
    /// Whether a run at the job time limit is reported (`github_lanes.run_reporting`).
    pub time_limits: bool,
    /// The kinds the plan held by their own runs' failures.
    pub kind_holds: &'a [KindHold],
}

/// The needs of one pass, and the kinds the pass saw whole.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Collected {
    /// Sorted by kind, then subject; one need per key.
    pub needs: Vec<Need>,
    pub complete: BTreeSet<NeedKind>,
}

fn str_field<'a>(table: &'a toml::Table, key: &str) -> Option<&'a str> {
    table.get(key).and_then(|value| value.as_str())
}

/// A task record released and kept halted: no lane owns it and its state is `halted`.
#[derive(Debug, Clone, PartialEq)]
pub struct HeldTask {
    pub task: String,
    pub note: Option<HostedNote>,
    pub run: Option<HostedRun>,
    /// The failure reason of the holding fix item, when one holds the task and is in the read.
    pub reason: Option<String>,
    /// When the task halted. Always `None` for now: a task record and an evidence record carry
    /// no time.
    pub halted_at: Option<u64>,
    /// The fix item that holds the task, when one does.
    pub held_by: Option<String>,
    /// Whether the holding fix item is in the read and only a person can answer it.
    pub person_fix: bool,
    /// Whether the task is held by an item the read does not have (no fix items at all, or none
    /// of that name), so whether a person must answer is unknown.
    pub fix_unseen: bool,
    /// Who released the task, when the record says so.
    pub released: Option<ActedBy>,
    /// The retry words of the holding fix item ([`FixItem::retry`]), when it has a retry record.
    pub retry: Option<String>,
}

impl HeldTask {
    /// Whether a person may release the task: no fix item holds it.
    pub fn may_release(&self) -> bool {
        self.held_by.is_none()
    }
}

/// The halted task records, and whether a task record's body did not parse (it could be a halted
/// one the read cannot see).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct HeldRead {
    /// Sorted by task name.
    pub tasks: Vec<HeldTask>,
    /// The released records no lane took yet (no owner, not halted), with the task name, newest
    /// first.
    pub released: Vec<(String, ActedBy)>,
    pub unparsable: bool,
}

/// The tasks in state `halted` with no lane, sorted by name, judged against `fix_items`.
pub fn held_tasks(records: &Records, fix_items: Option<&[FixItem]>) -> HeldRead {
    let mut unparsable = false;
    let mut released: Vec<(String, ActedBy)> = Vec::new();
    let mut tasks: Vec<HeldTask> = records
        .iter()
        .filter_map(|(key, stored)| {
            let RecordKey::Task(task) = key else {
                return None;
            };
            let Ok(table) = stored.body.parse::<toml::Table>() else {
                unparsable = true;
                return None;
            };
            if table.contains_key("lane") {
                return None;
            }
            if str_field(&table, "state") != Some("halted") {
                if let Some(acted) = released_of(&table) {
                    released.push((task.clone(), acted));
                }
                return None;
            }
            let note: Option<HostedNote> = table
                .get("note")
                .cloned()
                .and_then(|note| note.try_into().ok());
            let held_by = note.as_ref().and_then(|note| note.held_by.clone());
            let fix = held_by.as_deref().and_then(|name| {
                fix_items.and_then(|items| items.iter().find(|fix| fix.name == name))
            });
            Some(HeldTask {
                task: task.clone(),
                run: table
                    .get("run")
                    .cloned()
                    .and_then(|run| run.try_into().ok()),
                reason: fix.map(|fix| fix.reason.clone()),
                halted_at: None,
                person_fix: fix.is_some_and(|fix| fix.person),
                fix_unseen: held_by.is_some() && fix.is_none(),
                retry: fix.and_then(|fix| fix.retry.clone()),
                released: released_of(&table),
                held_by,
                note,
            })
        })
        .collect();
    tasks.sort_by(|a, b| a.task.cmp(&b.task));
    released.sort_by(|a, b| b.1.at.cmp(&a.1.at).then_with(|| a.0.cmp(&b.0)));
    HeldRead {
        tasks,
        released,
        unparsable,
    }
}

/// What the hosted statuses show of held tasks and the pause, taken from one fresh read.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct HeldView {
    /// The held tasks and the released records no lane took yet.
    pub held: HeldRead,
    /// The evidence lines of each held task ([`halted_evidence`]), by task, in task order.
    pub evidence: Vec<(String, Vec<String>)>,
    /// The recorded pause; `None` with no record or one that does not parse.
    pub pause: Option<PauseRecord>,
    /// When a pass first saw this version of the pause, from the pass record.
    pub pause_seen_at: Option<u64>,
    /// The last pause cleared before it ended.
    pub pause_cleared: Option<PauseCleared>,
}

impl HeldView {
    /// The view of `records` (task records, `hosted/pause`, `hosted/pause-cleared`, `hosted/pass`
    /// and the evidence records of the held tasks' runs), judging holds against `fix_items`.
    pub fn from_records(records: &Records, fix_items: Option<&[FixItem]>) -> Self {
        let held = held_tasks(records, fix_items);
        let evidence = held
            .tasks
            .iter()
            .map(|task| (task.task.clone(), halted_evidence(records, task)))
            .collect();
        let stored = |name: &str| records.get(&RecordKey::Hosted(name.to_string()));
        let pause_stored = stored(PAUSE_RECORD);
        let pause =
            pause_stored.and_then(|stored| toml::from_str::<PauseRecord>(&stored.body).ok());
        let pause_seen_at = pause_stored
            .zip(stored(PASS_RECORD))
            .and_then(|(pause, pass)| {
                PassRecord::parse(&pass.body)?
                    .pause_seen
                    .filter(|seen| seen.version == pause.version)
                    .map(|seen| seen.at)
            });
        let pause_cleared = stored(PAUSE_CLEARED_RECORD)
            .and_then(|stored| toml::from_str::<PauseCleared>(&stored.body).ok());
        Self {
            held,
            evidence,
            pause,
            pause_seen_at,
            pause_cleared,
        }
    }

    /// The evidence lines of `task`, empty when it is not held.
    pub fn evidence_of(&self, task: &str) -> &[String] {
        self.evidence
            .iter()
            .find(|(name, _)| name == task)
            .map_or(&[], |(_, lines)| lines.as_slice())
    }

    /// The reason a task is held: its holding fix item's failure, else the reason of its evidence.
    fn reason_of(&self, task: &HeldTask) -> Option<String> {
        task.reason.clone().or_else(|| {
            self.evidence_of(&task.task)
                .iter()
                .find_map(|line| line.strip_prefix("reason: ").map(str::to_string))
        })
    }

    /// The lines of the "pause" section, indented four spaces: when it ends and the minutes
    /// left, its age against `max_pause_minutes`, its reason; or that none is recorded.
    pub fn pause_lines(&self, max_pause_minutes: u32, now: u64) -> Vec<String> {
        let mut lines = Vec::new();
        match &self.pause {
            Some(pause) => {
                let left = pause.until.saturating_sub(now).div_ceil(60);
                if pause.until > now {
                    lines.push(format!(
                        "    ends {}, {left} minutes left",
                        format_utc(pause.until)
                    ));
                } else {
                    lines.push(format!("    ended {}", format_utc(pause.until)));
                }
                let age = pause
                    .since
                    .map(|at| (at, "since it was set"))
                    .or(self
                        .pause_seen_at
                        .map(|at| (at, "since a pass first saw it")))
                    .map(|(at, from)| (now.saturating_sub(at) / 60, from));
                match age {
                    Some((minutes, from)) => lines.push(format!(
                        "    age {minutes} minutes {from}, {} the limit of {max_pause_minutes} minutes",
                        if minutes > u64::from(max_pause_minutes) {
                            "past"
                        } else {
                            "within"
                        }
                    )),
                    None => lines.push(format!(
                        "    age not known, limit {max_pause_minutes} minutes"
                    )),
                }
                lines.push(format!(
                    "    reason: {}",
                    pause.reason.as_deref().unwrap_or("no reason recorded")
                ));
            }
            None => {
                lines.push("    no pause recorded".to_string());
                if let Some(cleared) = &self.pause_cleared {
                    lines.push(format!(
                        "    last cleared: the pause until {} ({}), cleared {}",
                        format_utc(cleared.until),
                        cleared.reason.as_deref().unwrap_or("no reason recorded"),
                        cleared.cleared_by.line()
                    ));
                }
            }
        }
        lines
    }

    /// The sections "held", "released" (only with released records) and "pause", each line
    /// indented four spaces under its heading; `max_pause_minutes` is `timing.max_pause_minutes`
    /// and `now` the caller's clock.
    pub fn lines(&self, max_pause_minutes: u32, now: u64) -> Vec<String> {
        let mut out = vec!["held".to_string()];
        if self.held.tasks.is_empty() {
            out.push("    no task is kept halted".to_string());
        }
        for task in &self.held.tasks {
            let (class, attempts) = task.note.as_ref().map_or_else(
                || ("class unknown".to_string(), "attempts unknown".to_string()),
                |note| {
                    (
                        format!("class {}", class_word(note.class)),
                        format!("attempts {}", note.attempts),
                    )
                },
            );
            let reason = self
                .reason_of(task)
                .unwrap_or_else(|| "no reason recorded".to_string());
            let hold = match (&task.held_by, task.fix_unseen) {
                (Some(item), true) => format!("held by fix {item} (not in the read)"),
                (Some(item), false) => format!("held by fix {item}"),
                (None, _) => "may be released".to_string(),
            };
            let hold = match &task.retry {
                Some(retry) => format!("{hold}, {retry}"),
                None => hold,
            };
            out.push(format!(
                "    {}: {class}, {attempts}, reason: {reason}, {hold}",
                task.task
            ));
            if let Some(acted) = &task.released {
                out.push(format!("        released earlier {}", acted.line()));
            }
        }
        if !self.held.released.is_empty() {
            out.push("released".to_string());
            for (task, acted) in &self.held.released {
                out.push(format!("    {task} released {}", acted.line()));
            }
        }
        out.push("pause".to_string());
        out.extend(self.pause_lines(max_pause_minutes, now));
        out
    }

    /// The keys `status --json` appends: `held`, `released`, `pause` and `pause_cleared`.
    pub fn json(&self, max_pause_minutes: u32, now: u64) -> serde_json::Value {
        let held: Vec<serde_json::Value> = self
            .held
            .tasks
            .iter()
            .map(|task| {
                serde_json::json!({
                    "task": task.task,
                    "class": task.note.as_ref().map(|note| class_word(note.class)),
                    "attempts": task.note.as_ref().map(|note| note.attempts),
                    "reason": self.reason_of(task),
                    "held_by": task.held_by,
                    "may_release": task.may_release(),
                    "released": task.released,
                })
            })
            .collect();
        let released: Vec<serde_json::Value> = self
            .held
            .released
            .iter()
            .map(|(task, acted)| serde_json::json!({ "task": task, "released": acted }))
            .collect();
        let pause = self.pause.as_ref().map(|pause| {
            let age = pause
                .since
                .or(self.pause_seen_at)
                .map(|at| now.saturating_sub(at) / 60);
            serde_json::json!({
                "until": pause.until,
                "minutes_left": pause.until.saturating_sub(now).div_ceil(60),
                "since": pause.since,
                "age_minutes": age,
                "past_limit": age.map(|minutes| minutes > u64::from(max_pause_minutes)),
                "reason": pause.reason,
            })
        });
        serde_json::json!({
            "held": held,
            "released": released,
            "pause": pause,
            "pause_cleared": self.pause_cleared,
        })
    }
}

/// The released key of a task record, when it parses.
fn released_of(table: &toml::Table) -> Option<ActedBy> {
    table
        .get("released")
        .cloned()
        .and_then(|value| value.try_into().ok())
}

/// The evidence record of `task` in the read: the one of its recorded run when there is one,
/// else the last (by name) whose `task` is `task`.
fn evidence_of(records: &Records, task: &str, run: Option<&HostedRun>) -> Option<toml::Table> {
    let parse = |body: &str| body.parse::<toml::Table>().ok();
    if let Some(run) = run
        && let Some(stored) = records.get(&RecordKey::Hosted(evidence_name(&run.run_id)))
        && let Some(table) = parse(&stored.body)
    {
        return Some(table);
    }
    let mut found: Vec<(&String, toml::Table)> = records
        .iter()
        .filter_map(|(key, stored)| {
            let RecordKey::Hosted(name) = key else {
                return None;
            };
            if !name.starts_with(EVIDENCE_PREFIX) {
                return None;
            }
            let table = parse(&stored.body)?;
            (str_field(&table, "task") == Some(task)).then_some((name, table))
        })
        .collect();
    found.sort_by(|a, b| a.0.cmp(b.0));
    found.pop().map(|(_, table)| table)
}

/// The evidence of a halted task: the stop's reason, the note's class and attempts, and the
/// newest events of its evidence record when that record is in the read.
fn halted_evidence(records: &Records, halted: &HeldTask) -> Vec<String> {
    let mut lines = Vec::new();
    let evidence = evidence_of(records, &halted.task, halted.run.as_ref());
    if let Some(reason) = evidence
        .as_ref()
        .and_then(|table| str_field(table, "reason"))
        .filter(|reason| !reason.is_empty())
    {
        lines.push(format!("reason: {reason}"));
    }
    if let Some(note) = &halted.note {
        lines.push(format!("class: {}", class_word(note.class)));
        lines.push(format!("attempts: {}", note.attempts));
    }
    if let Some(events) = evidence
        .as_ref()
        .and_then(|table| table.get("events"))
        .and_then(|events| events.as_array())
    {
        let events: Vec<&str> = events.iter().filter_map(|event| event.as_str()).collect();
        let from = events.len().saturating_sub(EVIDENCE_EVENTS);
        lines.extend(events[from..].iter().map(|event| event.to_string()));
    }
    lines
}

/// Pushes the needs of the halted tasks; returns false when a halted task's need could not be
/// judged (its holding item is not in the read, or a task record did not parse), so the kind is
/// not whole.
fn needs_you(input: &NeedInputs, items: Option<&[FixItem]>, needs: &mut Vec<Need>) -> bool {
    let held = held_tasks(input.records, items);
    let mut whole = !held.unparsable;
    for halted in held.tasks {
        let (reason, clear, route) = match halted.held_by.as_deref() {
            None => (
                format!(
                    "Task {} is halted on GitHub-hosted lanes and no fix holds it",
                    halted.task
                ),
                format!("bongos github release {}", halted.task),
                release_route(WINDOW_ROUTES),
            ),
            Some(item) => {
                // Held by an item a person must answer; an item that heals by itself is no need,
                // and one the read could not see leaves the kind not whole.
                if halted.fix_unseen {
                    whole = false;
                    continue;
                }
                if !halted.person_fix {
                    continue;
                }
                (
                    format!(
                        "Task {} is held by fix {item}, which only a person can answer",
                        halted.task
                    ),
                    queue_close(item),
                    Some(QUEUE_CLOSE_ROUTE),
                )
            }
        };
        let evidence = halted_evidence(input.records, &halted);
        needs.push(routed(
            Need::new(
                NeedKind::NeedsYou,
                halted.task.clone(),
                reason,
                evidence,
                clear,
            ),
            route,
        ));
    }
    whole
}

/// A need for each fix item that ran out of repair attempts at the deepest repair depth, and for
/// each parked item (whatever its depth). With a retry record ([`FixItem::retry`]) the need says
/// what happens next and when, and names how to free each held task now; without one the need is
/// the plain text.
fn repair_exhausted(input: &NeedInputs, items: &[FixItem], needs: &mut Vec<Need>) {
    let depth = input.settings.self_healing.repair_depth;
    for item in items
        .iter()
        .filter(|item| item.state == ItemState::Exhausted && (item.depth == depth || item.parked))
    {
        let mut evidence = vec![
            format!("reason: {}", item.reason),
            format!("stops: {}", item.stops),
        ];
        // The tasks are held by the root of the repair chain, not by the repair: closing the
        // root is what frees them.
        let mut root = item;
        let mut steps = 0;
        while let Some(subject) = root.subject.as_deref() {
            let Some(next) = items.iter().find(|other| other.name == subject) else {
                break;
            };
            root = next;
            steps += 1;
            if steps > depth {
                break;
            }
        }
        let repaired = !std::ptr::eq(root, item);
        if repaired && matches!(root.state, ItemState::Done | ItemState::Closed) {
            continue;
        }
        if !root.before_tasks.is_empty() {
            evidence.push(format!("holds tasks: {}", root.before_tasks.join(", ")));
        }
        let mut reason = if repaired {
            let tasks = if root.before_tasks.is_empty() {
                String::new()
            } else {
                format!(" holds tasks {}", root.before_tasks.join(", "))
            };
            format!(
                "Fix {}, a repair of {}, ran out of repair attempts at depth {}; {}{tasks}",
                item.name,
                item.subject.as_deref().unwrap_or_default(),
                item.depth,
                root.name
            )
        } else {
            format!(
                "Fix {} ran out of repair attempts at depth {}",
                item.name, item.depth
            )
        };
        // The retry schedule is written on the root of the chain.
        if let Some(retry) = root.retry.as_ref().or(item.retry.as_ref()) {
            reason.push_str(&format!("; {retry}"));
            evidence.push(format!("retry: {retry}"));
            if !root.before_tasks.is_empty() {
                // One line for every held task (the "holds tasks" line names them), so the
                // bounded evidence never cuts a later task's route.
                evidence.push(format!(
                    "Free it now: {} or `bongos github release <task>` for each held task",
                    release_route(WINDOW_ROUTES).unwrap_or("`github: release task`")
                ));
            }
        }
        needs.push(
            Need::new(
                NeedKind::RepairExhausted,
                item.name.clone(),
                reason,
                evidence,
                queue_close(&root.name),
            )
            .with_window(QUEUE_CLOSE_ROUTE),
        );
    }
}

/// A need for each open or claimed fix item whose stop is a run at the job time limit.
fn time_limits(items: &[FixItem], needs: &mut Vec<Need>) {
    for item in items.iter().filter(|item| {
        matches!(item.state, ItemState::Open | ItemState::Claimed)
            && is_time_limit(&item.stop_reason)
    }) {
        let run = item.run.as_deref().unwrap_or("unknown");
        let run_name = item.run_name.as_deref().filter(|name| !name.is_empty());
        let reason = match run_name {
            Some(name) => format!("job time limit reached: run {name} ({run})"),
            None => format!("job time limit reached: run {run}"),
        };
        needs.push(
            Need::new(
                NeedKind::TimeLimit,
                item.name.clone(),
                reason,
                vec![format!("run: {run}"), format!("stops: {}", item.stops)],
                queue_close(&item.name),
            )
            .with_window(QUEUE_CLOSE_ROUTE),
        );
    }
}

/// The age past which a claimed fix item is stale, in seconds: the provider's job limit plus the
/// grace for a run the provider does not list. No hosted run holds an item that long.
fn stale_claim_bound(settings: &HostedSettings) -> u64 {
    (u64::from(settings.timing.provider_job_limit_minutes)
        + u64::from(settings.timing.unknown_run_grace_minutes))
        * 60
}

/// A need for each claimed fix item whose claim is older than [`stale_claim_bound`]; an item
/// with no known claim time is never stale.
fn stale_claims(input: &NeedInputs, items: &[FixItem], needs: &mut Vec<Need>) {
    let bound = stale_claim_bound(input.settings);
    for item in items.iter().filter(|item| item.state == ItemState::Claimed) {
        let Some(at) = item.claimed_at else {
            continue;
        };
        let age = input.now.saturating_sub(at);
        if age <= bound {
            continue;
        }
        needs.push(
            Need::new(
                NeedKind::StaleClaim,
                item.name.clone(),
                format!(
                    "Fix {} has been claimed for {} minutes, longer than a hosted job can run",
                    item.name,
                    age / 60
                ),
                vec![
                    format!("claimed: {}", format_utc(at)),
                    format!("bound: {} minutes", bound / 60),
                ],
                queue_close(&item.name),
            )
            .with_window(QUEUE_CLOSE_ROUTE),
        );
    }
}

/// The need a failed verify record makes.
fn verify_failed_need(record: &VerifyRecord) -> Need {
    let evidence = record
        .checks
        .iter()
        .filter(|check| !check.passed)
        .map(|check| format!("{}: {}", check.name, check.reason))
        .collect();
    Need::new(
        NeedKind::VerifyFailed,
        VERIFY_SUBJECT,
        "The verify run of the hosted files failed",
        evidence,
        "bongos github set-up",
    )
    .with_window(SET_UP_ROUTE)
}

/// What the verify job itself knows: the failed-verify need when `record` failed, and only that
/// kind seen whole, so a pass closes the failed-verify issue and no other kind's.
pub fn verify_collected(record: &VerifyRecord) -> Collected {
    Collected {
        needs: if record.passed {
            Vec::new()
        } else {
            vec![verify_failed_need(record)]
        },
        complete: BTreeSet::from([NeedKind::VerifyFailed]),
    }
}

fn verify(input: &NeedInputs, needs: &mut Vec<Need>) {
    let failed = input.verify_failed.filter(|record| !record.passed);
    if let Some(record) = failed {
        needs.push(verify_failed_need(record));
        return;
    }
    // A failed verify is told once, as a failed verify; only a hold with no failure behind it is
    // a held dispatch.
    if input.settings.switches.dispatch && input.hold == Some(Hold::VerifyNotPassed) {
        let why = match input
            .records
            .get(&RecordKey::Hosted(VERIFY_RECORD.to_string()))
        {
            None => "no verify record",
            Some(_) => "a hosted file changed since it was verified",
        };
        needs.push(
            Need::new(
                NeedKind::DispatchHeld,
                VERIFY_SUBJECT,
                "Dispatch is held: the hosted files have not passed a verify",
                vec![why.to_string()],
                "bongos github set-up",
            )
            .with_window(SET_UP_ROUTE),
        );
    }
}

fn pause(input: &NeedInputs, needs: &mut Vec<Need>) {
    let Some(pause) = input.pause_seen else {
        return;
    };
    if pause.agent_logged_out {
        if pause.ends_in_minutes > 0 {
            needs.push(Need::new(
                NeedKind::DispatchHeld,
                AGENT_LOGGED_OUT,
                "The agent token was refused: lane starts are paused; replace the agent token",
                vec![format!(
                    "the pause ends in {} minutes, and a new job refused again would renew it",
                    pause.ends_in_minutes
                )],
                "replace the agent token secret, then bongos github clear-pause",
            ));
        }
        return;
    }
    let limit = input.settings.timing.max_pause_minutes;
    if pause.ends_in_minutes <= 0 || pause.stated_reset || pause.first_seen_age_minutes <= limit {
        return;
    }
    let ends_at = input
        .now
        .saturating_add((pause.ends_in_minutes as u64).saturating_mul(60));
    let need = Need::new(
        NeedKind::DispatchHeld,
        PAUSE_OVER_LIMIT,
        format!(
            "A pause has run {} minutes, past its limit of {limit} minutes",
            pause.first_seen_age_minutes
        ),
        vec![format!(
            "the pause ends in {} minutes, at {}",
            pause.ends_in_minutes,
            format_utc(ends_at)
        )],
        "bongos github clear-pause",
    );
    needs.push(routed(need, clear_pause_route(WINDOW_ROUTES)));
}

fn kind_holds(input: &NeedInputs, needs: &mut Vec<Need>) {
    for hold in input.kind_holds {
        let file = workflow_file(&hold.kind);
        let (reason, clear) = match hold.reason {
            KindHoldReason::FailedBeforeClaim => (
                format!(
                    "Kind {} is held: its runs keep failing before they claim work",
                    hold.kind
                ),
                format!(
                    "gh run list --workflow {file}; once fixed, gh workflow run {file} -f slot=1 (a manual run is a probe: one that claims work clears the hold), or wait for the automatic probe"
                ),
            ),
            KindHoldReason::AuthRefused => (
                format!(
                    "The provider refused to start a run of kind {}: authentication",
                    hold.kind
                ),
                "check the dispatcher's actions token".to_string(),
            ),
        };
        needs.push(Need::new(
            NeedKind::DispatchHeld,
            format!("kind-{}", hold.kind),
            reason,
            vec![hold.text()],
            clear,
        ));
    }
}

fn watchers(input: &NeedInputs, needs: &mut Vec<Need>) {
    let cancel = input.settings.switches.cancel;
    // Lines of one watcher about one run are one need.
    let mut by_subject: BTreeMap<String, Vec<&WatcherLine>> = BTreeMap::new();
    for line in input.watch {
        // A hard line with `cancel` on is canceled by the pass itself; a stall line is retried.
        let need = (line.hard && !cancel) || line.is_deadline();
        if need {
            by_subject
                .entry(format!("{}:{}", line.watcher, line.run))
                .or_default()
                .push(line);
        }
    }
    for (subject, mut lines) in by_subject {
        lines.sort_by(|a, b| a.key.cmp(&b.key));
        let first = lines[0];
        let deadline_only = lines.iter().all(|line| line.is_deadline());
        let reason = if deadline_only {
            format!("Run {} is past its deadline", first.run)
        } else {
            format!(
                "The {} watcher found run {} stuck and the pass may not cancel it",
                first.watcher, first.run
            )
        };
        let mut evidence: Vec<String> = Vec::new();
        if let Some(task) = lines.iter().find_map(|line| line.task.as_deref()) {
            evidence.push(format!("task: {task}"));
        }
        evidence.extend(lines.iter().map(|line| line.text.clone()));
        needs.push(
            Need::new(
                NeedKind::WatcherAlert,
                subject,
                reason,
                evidence,
                format!("gh run cancel {}", first.run),
            )
            .with_window(CANCEL_RUN_ROUTE),
        );
    }
}

/// The needs of the pass that read `input`, and the kinds it saw whole (see the module
/// documentation).
pub fn collect(input: &NeedInputs) -> Collected {
    let mut complete: BTreeSet<NeedKind> = NeedKind::ALL.into_iter().collect();
    let healing = input.settings.self_healing.enabled;
    let items: Option<&[FixItem]> = match input.fix_items.as_ref().filter(|_| healing) {
        Some(Ok(items)) => Some(items.as_slice()),
        Some(Err(_)) => {
            complete.remove(&NeedKind::NeedsYou);
            complete.remove(&NeedKind::RepairExhausted);
            complete.remove(&NeedKind::TimeLimit);
            complete.remove(&NeedKind::StaleClaim);
            None
        }
        None => None,
    };
    if !input.runs_complete {
        // A plan made without every run listed may hide a hold.
        complete.remove(&NeedKind::DispatchHeld);
        complete.remove(&NeedKind::WatcherAlert);
    }
    if !input.watch_complete {
        complete.remove(&NeedKind::WatcherAlert);
    }

    let mut needs = Vec::new();
    if !needs_you(input, items, &mut needs) {
        complete.remove(&NeedKind::NeedsYou);
    }
    if let Some(items) = items {
        repair_exhausted(input, items, &mut needs);
        if input.time_limits {
            time_limits(items, &mut needs);
        }
        stale_claims(input, items, &mut needs);
    }
    verify(input, &mut needs);
    pause(input, &mut needs);
    kind_holds(input, &mut needs);
    watchers(input, &mut needs);

    needs.sort_by(|a, b| (a.kind, &a.subject).cmp(&(b.kind, &b.subject)));
    needs.dedup_by(|a, b| a.kind == b.kind && a.subject == b.subject);
    Collected { needs, complete }
}
