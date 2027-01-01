//! The text of the three buffers, as pure functions of plain data. Nothing here reads a project,
//! the forge or the clock: the caller passes what was read and the time it was read at.

use bongos_hosted::alert_needs::HeldView;
use bongos_hosted::dispatch::{PassRecord, StartEntry, VerifyRecord};
use bongos_hosted_model::HostedSettings;
use bongos_hosted_model::budget::derive;
use bongos_hosted_model::requirements::{Requirement, render_grouped_labeled};
use bongos_project_repo_model::authority::{Provenance, UnixSeconds};

/// The title of the requirements buffer.
pub const REQUIREMENTS_TITLE: &str = "GitHub requirements";
/// The title of the status buffer.
pub const STATUS_TITLE: &str = "GitHub status";
/// The title of the sync buffer.
pub const SYNC_TITLE: &str = "GitHub sync";
/// The title of a buffer that holds a refusal.
pub const REFUSAL_TITLE: &str = "GitHub";

/// What the requirements buffer shows when no hosted lane kind is declared.
pub const NOTHING_REQUIRED: &str = "no hosted lane kind is declared; nothing is required\n";

pub use bongos_hosted::github_words::{FanLive, KindLive};

/// What the status buffer shows.
#[derive(Clone, Debug)]
pub struct StatusData {
    pub settings: HostedSettings,
    pub kinds: Vec<KindLive>,
    /// The live fan jobs and their cap; `None` without a `caps.fan_out`.
    pub fan: Option<FanLive>,
    /// Each task's ending, read only with self-healing on.
    pub endings: Vec<(String, bongos_hosted_model::healing::Ending)>,
    /// The last `hosted/pass` record; `None` when none was written.
    pub pass: Option<PassRecord>,
    /// The last `hosted/verify` record; `None` when none was written.
    pub verify: Option<VerifyRecord>,
    /// Where the records come from.
    pub provenance: Provenance,
    /// The last failed refresh from the remote and when; `None` once one succeeded.
    pub refresh_error: Option<(UnixSeconds, String)>,
    /// `github_lanes.job_budget`: the caps shown are the derived ones.
    pub job_budget: bool,
    /// The held tasks and the pause, from the same fresh read as the counts; `None` when none
    /// was read.
    pub held: Option<HeldView>,
}

/// One workflow's runs as the forge listed them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkflowRuns {
    pub workflow: String,
    /// How many runs were listed.
    pub listed: u32,
    /// How many of them are not completed.
    pub live: u32,
    /// Why the listing failed, when it did.
    pub error: Option<String>,
}

/// What a sync did.
#[derive(Clone, Debug)]
pub struct SyncData {
    /// The names of the records whose value changed in the refresh.
    pub changed: Vec<String>,
    /// When the remote was read; `None` when nothing was read.
    pub read_at: Option<UnixSeconds>,
    pub runs: Vec<WorkflowRuns>,
}

/// The age of `at` as of `now`, in words ("4 s ago", "3 min ago", "2 h ago", "5 d ago").
pub fn ago(at: UnixSeconds, now: UnixSeconds) -> String {
    bongos_core::time::format_age(
        bongos_core::time::Timestamp::from_unix_seconds(i64::try_from(at).unwrap_or(i64::MAX)),
        bongos_core::time::Timestamp::from_unix_seconds(i64::try_from(now).unwrap_or(i64::MAX)),
        bongos_core::time::AgeStyle::SpacedUnits,
    )
}

/// ` (<label>)` when the provenance has a label, else nothing.
fn labeled(provenance: &Provenance, now: UnixSeconds) -> String {
    let label = provenance.label(now);
    if label.is_empty() {
        String::new()
    } else {
        format!(" ({label})")
    }
}

/// ` (<label>; last refresh failed <age> ago: <reason>)`: the label of `provenance` with the
/// last refresh failure, when there was one, else as [`labeled`].
fn labeled_with_failure(
    provenance: &Provenance,
    refresh_error: Option<&(UnixSeconds, String)>,
    now: UnixSeconds,
) -> String {
    let Some((at, reason)) = refresh_error else {
        return labeled(provenance, now);
    };
    let label = provenance.label(now);
    let failure = format!("last refresh failed {}: {reason}", ago(*at, now));
    if label.is_empty() {
        format!(" ({failure})")
    } else {
        format!(" ({label}; {failure})")
    }
}

/// The requirements, each row with the label of where its presence comes from.
pub fn requirements_text(
    list: &[Requirement],
    provenance: &Provenance,
    now: UnixSeconds,
) -> String {
    if list.is_empty() {
        return NOTHING_REQUIRED.to_string();
    }
    render_grouped_labeled(list, &labeled(provenance, now))
}

/// What a switch that is off holds back.
pub fn holds_back(switch: &str) -> &'static str {
    match switch {
        "dispatch" => "no hosted lane job is started",
        "health_actions" => "no lane is given back or canceled for being unhealthy",
        "two_lanes" => "a job takes no second lane",
        "stacking" => "no work is stacked on a pull request that is not merged",
        "cancel" => "no run is canceled",
        _ => "",
    }
}

/// The status: caps with live counts, each switch with what it holds back, the last pass and the
/// last verify.
pub fn status_text(data: &StatusData, now: UnixSeconds) -> String {
    let label = labeled_with_failure(&data.provenance, data.refresh_error.as_ref(), now);
    let caps = &data.settings.caps;
    let derived = data.job_budget.then(|| {
        let names: Vec<String> = data.kinds.iter().map(|kind| kind.name.clone()).collect();
        derive(&data.settings, &names)
    });
    let (reserve, total) = derived
        .as_ref()
        .map_or((caps.reserve_jobs, caps.total), |d| {
            (d.reserve.number, d.total.number)
        });
    // Lane runs plus the live fan jobs.
    let live_total: u32 =
        data.kinds.iter().map(|kind| kind.live).sum::<u32>() + data.fan.map_or(0, |fan| fan.live);
    let mut out = String::from("caps\n");
    out.push_str(&format!(
        "    account_jobs {}, reserve_jobs {reserve}\n    total: {live_total} of {total} live\n",
        derived
            .as_ref()
            .map_or(caps.account_jobs, |d| d.account.number)
    ));
    for kind in &data.kinds {
        let cap = derived
            .as_ref()
            .and_then(|d| d.shares.iter().find(|share| share.0 == kind.name))
            .map_or(kind.cap, |share| share.2);
        out.push_str(&format!("    {}: {} of {cap} live\n", kind.name, kind.live));
    }
    if let Some(fan) = data.fan {
        let cap = derived.as_ref().map_or(fan.cap, |d| d.fan_out.number);
        out.push_str(&format!("    fan_out: {} of {cap} live\n", fan.live));
    }
    if data.settings.self_healing.enabled {
        for (task, ending) in &data.endings {
            out.push_str(&format!("ending: {task}: {ending}\n"));
        }
    }
    out.push_str("switches\n");
    let switches = data.settings.switches;
    for (name, on) in [
        ("dispatch", switches.dispatch),
        ("health_actions", switches.health_actions),
        ("two_lanes", switches.two_lanes),
        ("stacking", switches.stacking),
        ("cancel", switches.cancel),
    ] {
        if on {
            out.push_str(&format!("    {name}: on, holds back nothing\n"));
        } else {
            out.push_str(&format!(
                "    {name}: off, holds back: {}\n",
                holds_back(name)
            ));
        }
    }
    out.push_str(&format!("last pass{label}\n"));
    match &data.pass {
        None => out.push_str("    no pass was recorded\n"),
        Some(pass) => pass_lines(&mut out, pass, now),
    }
    out.push_str(&format!("last verify{label}\n"));
    match &data.verify {
        None => out.push_str("    no verify was recorded\n"),
        Some(verify) => {
            out.push_str(&format!(
                "    {}\n",
                if verify.passed { "passed" } else { "failed" }
            ));
            for (path, hash) in &verify.hashes {
                out.push_str(&format!("    {path}: {hash}\n"));
            }
        }
    }
    if let Some(held) = &data.held {
        for line in held.lines(data.settings.timing.max_pause_minutes, now) {
            out.push_str(&line);
            out.push('\n');
        }
    }
    out
}

fn start_text(entry: &StartEntry) -> String {
    format!("{}-{}", entry.kind, entry.slot)
}

fn list_text(entries: &[StartEntry]) -> String {
    if entries.is_empty() {
        "none".to_string()
    } else {
        entries
            .iter()
            .map(start_text)
            .collect::<Vec<_>>()
            .join(", ")
    }
}

fn pass_lines(out: &mut String, pass: &PassRecord, now: UnixSeconds) {
    out.push_str(&format!("    ran {}\n", ago(pass.at, now)));
    out.push_str(&format!("    started: {}\n", list_text(&pass.started)));
    out.push_str(&format!("    pending: {}\n", list_text(&pass.pending)));
    for (name, list) in [
        ("gave back", &pass.gave_back),
        ("canceled", &pass.canceled),
        ("skipped", &pass.skipped),
    ] {
        if !list.is_empty() {
            out.push_str(&format!("    {name}: {}\n", list.join(", ")));
        }
    }
    if let Some(failure) = &pass.failure {
        out.push_str(&format!("    ended early: {failure}\n"));
    }
}

/// What a sync did: the records that changed, and the runs of each workflow.
pub fn sync_text(data: &SyncData, now: UnixSeconds) -> String {
    let mut out = String::new();
    match data.read_at {
        Some(at) => out.push_str(&format!(
            "refreshed the remote state (read {})\n",
            ago(at, now)
        )),
        None => out.push_str("refreshed: nothing was read from the remote\n"),
    }
    if data.changed.is_empty() {
        out.push_str("no record changed\n");
    } else {
        out.push_str(&format!("{} record(s) changed\n", data.changed.len()));
        for name in &data.changed {
            out.push_str(&format!("    {name}\n"));
        }
    }
    out.push_str("runs\n");
    if data.runs.is_empty() {
        out.push_str("    no workflow to list\n");
    }
    for runs in &data.runs {
        match &runs.error {
            Some(error) => out.push_str(&format!(
                "    {}: could not be listed: {error}\n",
                runs.workflow
            )),
            None => out.push_str(&format!(
                "    {}: {} listed, {} live\n",
                runs.workflow, runs.listed, runs.live
            )),
        }
    }
    out
}
