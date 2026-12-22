//! The text of the three buffers, as pure functions of plain data. Nothing here reads a project,
//! the forge or the clock: the caller passes what was read and the time it was read at.

use bongos_hosted::dispatch::{PassRecord, StartEntry, VerifyRecord};
use bongos_hosted_model::HostedSettings;
use bongos_hosted_model::requirements::{Presence, Requirement};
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
    let seconds = now.saturating_sub(at);
    match seconds {
        0..=59 => format!("{seconds} s ago"),
        60..=3599 => format!("{} min ago", seconds / 60),
        3600..=86399 => format!("{} h ago", seconds / 3600),
        _ => format!("{} d ago", seconds / 86400),
    }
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

/// The requirements, each row with the label of where its presence comes from.
pub fn requirements_text(
    list: &[Requirement],
    provenance: &Provenance,
    now: UnixSeconds,
) -> String {
    if list.is_empty() {
        return NOTHING_REQUIRED.to_string();
    }
    let label = labeled(provenance, now);
    let mut out = String::new();
    for requirement in list {
        let presence = match requirement.presence {
            Presence::Present | Presence::Missing | Presence::AsksAgain => {
                format!("{}{label}", requirement.presence.text())
            }
            _ => requirement.presence.text(),
        };
        out.push_str(&format!(
            "[{presence}] {} {}\n",
            requirement.kind.label(),
            requirement.name
        ));
        out.push_str(&format!("    purpose: {}\n", requirement.purpose));
        out.push_str(&format!("    scope: {}\n", requirement.scope));
        out.push_str(&format!("    where: {}\n", requirement.location));
        if !requirement.nodes.is_empty() {
            out.push_str(&format!("    nodes: {}\n", requirement.nodes.join(", ")));
        }
        for note in &requirement.notes {
            out.push_str(&format!("    note: {note}\n"));
        }
    }
    out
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
    let label = labeled(&data.provenance, now);
    let caps = &data.settings.caps;
    // Lane runs plus the live fan jobs.
    let live_total: u32 =
        data.kinds.iter().map(|kind| kind.live).sum::<u32>() + data.fan.map_or(0, |fan| fan.live);
    let mut out = String::from("caps\n");
    out.push_str(&format!(
        "    account_jobs {}, reserve_jobs {}\n    total: {live_total} of {} live\n",
        caps.account_jobs, caps.reserve_jobs, caps.total
    ));
    for kind in &data.kinds {
        out.push_str(&format!(
            "    {}: {} of {} live\n",
            kind.name, kind.live, kind.cap
        ));
    }
    if let Some(fan) = data.fan {
        out.push_str(&format!("    fan_out: {} of {} live\n", fan.live, fan.cap));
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
