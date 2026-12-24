//! The dry-run buffer: what each lane would pick right now, the best-ranked other candidates and
//! why each waits, then the lines pick extensions add. Pure over what it is given: it takes the
//! picker's inputs by reference and writes nothing, so the store generation and every file stay
//! as they were.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::Arc;

use bongos_lanes_model::{
    AssignedWork, DryRun, LaneId, LaneTable, LanesState, PickGraph, PickOptions, PickOutcome,
    TaskId, WaitReason, Waiting, explain,
};
use bongos_work_engine::wait_arrival::ItemArrival;
use gpui::App;

use crate::pick_extension::{PickExtension, PickExtensions};
use crate::wait_text::WaitTextFormatters;

/// What the dry run reads.
pub struct DryRunInputs<'a> {
    /// The project whose lanes these are.
    pub project: &'a str,
    pub graph: &'a PickGraph,
    pub state: &'a LanesState,
    pub table: &'a LaneTable,
    pub options: &'a PickOptions,
}

/// What the wait graph says of a task: its verdict, or `None` for one it knows nothing of (and for
/// every task while the graph is off).
pub type Arrivals<'a> = &'a dyn Fn(&TaskId) -> Option<ItemArrival>;

/// The [`Arrivals`] of no graph: nothing is appended to any wait.
pub fn no_arrivals(_: &TaskId) -> Option<ItemArrival> {
    None
}

/// The buffer text of a dry run over `inputs`, with the lines of `extensions`.
pub fn dry_run_buffer(
    inputs: &DryRunInputs,
    extensions: &[Arc<dyn PickExtension>],
    wait_text: &WaitTextFormatters,
) -> String {
    dry_run_buffer_with(inputs, extensions, wait_text, &no_arrivals, &[])
}

/// [`dry_run_buffer`] with `arrivals` appended to each waiting task, and a line under the
/// lanes for each of the `hosted` waits ("hosted: cap build is full").
pub fn dry_run_buffer_with(
    inputs: &DryRunInputs,
    extensions: &[Arc<dyn PickExtension>],
    wait_text: &WaitTextFormatters,
    arrivals: Arrivals,
    hosted: &[HostedWait],
) -> String {
    let dry = explain(inputs.graph, inputs.state, inputs.table, inputs.options);
    let extension_lines: Vec<String> = extensions
        .iter()
        .flat_map(|extension| extension.explain(inputs.project, inputs.state, inputs.table))
        .chain(hosted.iter().map(|wait| format!("hosted: {}", wait.text())))
        .collect();
    dry_run_text_with(inputs.graph, &dry, &extension_lines, wait_text, arrivals)
}

/// [`dry_run_buffer`] with the extensions and formatters registered in `cx`.
/// With the graph on, each waiting task carries what the wait graph says of it.
pub fn dry_run_buffer_in(inputs: &DryRunInputs, cx: &App) -> String {
    dry_run_buffer_with(
        inputs,
        &PickExtensions::extensions(cx),
        &WaitTextFormatters::global(cx),
        &|task| bongos_work_engine::wait_arrival::task_arrival(inputs.project, &task.0, cx),
        &HostedWaits::get(cx),
    )
}

/// The reasons hosted lanes take no task now, set by whatever knows them; the dry run buffer
/// shows each as a line.
#[derive(Default, Clone)]
pub struct HostedWaits(pub Vec<HostedWait>);

impl gpui::Global for HostedWaits {}

impl HostedWaits {
    /// Records `waits` as the current hosted waits.
    pub fn set(waits: Vec<HostedWait>, cx: &mut App) {
        cx.set_global(Self(waits));
    }

    /// The recorded waits; empty when none were set.
    pub fn get(cx: &App) -> Vec<HostedWait> {
        cx.try_global::<Self>()
            .map(|waits| waits.0.clone())
            .unwrap_or_default()
    }
}

fn name_of(graph: &PickGraph, task: &bongos_lanes_model::TaskId) -> String {
    graph
        .task(task)
        .map_or_else(|| task.0.clone(), |task| task.name.clone())
}

/// Renders a finished [`DryRun`].
pub fn dry_run_text(
    graph: &PickGraph,
    dry: &DryRun,
    extension_lines: &[String],
    wait_text: &WaitTextFormatters,
) -> String {
    dry_run_text_with(graph, dry, extension_lines, wait_text, &no_arrivals)
}

/// [`dry_run_text`] with, after each waiting task's reason, its arrival and, for a task that
/// cannot arrive, the chain on a line under it.
pub fn dry_run_text_with(
    graph: &PickGraph,
    dry: &DryRun,
    extension_lines: &[String],
    wait_text: &WaitTextFormatters,
    arrivals: Arrivals,
) -> String {
    let mut out = String::new();
    for (lane, outcome) in &dry.per_lane {
        match outcome {
            PickOutcome::Assign(assignment) => {
                let work = match &assignment.work {
                    AssignedWork::Leaf { task, .. } => name_of(graph, task),
                    AssignedWork::Extension { kind, task, .. } => match task {
                        Some(task) => format!("{kind} {}", name_of(graph, task)),
                        None => kind.clone(),
                    },
                };
                // A lane takes the best-ranked candidate, so its pick is rank 1.
                writeln!(
                    out,
                    "{lane} would pick: {work}    workflow: {}    rank 1",
                    assignment.workflow
                )
                .ok();
                for exemption in &assignment.exemptions {
                    writeln!(out, "  {}", exemption.text(graph)).ok();
                }
            }
            PickOutcome::Nothing { .. } => {
                writeln!(out, "{lane} would pick: nothing").ok();
            }
            PickOutcome::Hold(hold) => {
                writeln!(
                    out,
                    "{lane} holds: {} {}",
                    name_of(graph, &hold.task),
                    hold.reason
                )
                .ok();
            }
        }
    }
    if !dry.waiting.is_empty() {
        writeln!(out, "waiting:").ok();
    }
    for waiting in &dry.waiting {
        let reason = wait_text.text(&waiting.reason);
        let reason = match arrivals(&waiting.task) {
            Some(arrival) => arrival.appended_to(&reason).replace('\n', "\n    "),
            None => reason,
        };
        writeln!(out, "  {}   {reason}", name_of(graph, &waiting.task)).ok();
    }
    for line in extension_lines {
        writeln!(out, "{line}").ok();
    }
    write!(
        out,
        "ready set: {}   critical path: {} jobs   lanes that can be busy at once: {}",
        dry.ready, dry.critical_path, dry.parallel
    )
    .ok();
    out
}

/// Why a lane finds nothing, in one phrase: "nothing eligible: 4 tasks wait for dependencies, 2
/// share area `editor` with a task in flight".
pub fn nothing_reason(reasons: &[Waiting], wait_text: &WaitTextFormatters) -> String {
    nothing_reason_with(reasons, wait_text, &no_arrivals)
}

/// [`nothing_reason`] with the worst arrival among the waiting tasks the graph knows (cannot
/// arrive, then needs you, then will arrive; the first of equals), and for one that cannot
/// arrive, its chain on a second line.
pub fn nothing_reason_with(
    reasons: &[Waiting],
    wait_text: &WaitTextFormatters,
    arrivals: Arrivals,
) -> String {
    if reasons.is_empty() {
        return "nothing to do".to_string();
    }
    let mut dependencies = 0;
    let mut areas: BTreeMap<&str, usize> = BTreeMap::new();
    let mut others: BTreeMap<String, usize> = BTreeMap::new();
    for waiting in reasons {
        match &waiting.reason {
            WaitReason::Dependency { .. } => dependencies += 1,
            WaitReason::Area { tag, .. } => *areas.entry(tag).or_insert(0) += 1,
            other => *others.entry(wait_text.text(other)).or_insert(0) += 1,
        }
    }
    let mut parts = Vec::new();
    if dependencies > 0 {
        parts.push(format!(
            "{dependencies} {} for dependencies",
            if dependencies == 1 {
                "task waits"
            } else {
                "tasks wait"
            }
        ));
    }
    for (tag, count) in areas {
        parts.push(format!("{count} share area `{tag}` with a task in flight"));
    }
    for (text, count) in others {
        parts.push(format!("{count} {text}"));
    }
    let reason = format!("nothing eligible: {}", parts.join(", "));
    // The worst arrival across the waiting tasks (the first of equals), so a task that cannot
    // arrive is never hidden behind one that will.
    let worst = reasons
        .iter()
        .filter_map(|waiting| arrivals(&waiting.task))
        .fold(None::<ItemArrival>, |worst, arrival| match worst {
            Some(worst) if worst.severity() >= arrival.severity() => Some(worst),
            _ => Some(arrival),
        });
    match worst {
        Some(arrival) => arrival.appended_to(&reason),
        None => reason,
    }
}

/// Why a hosted lane takes no task, one phrase each as `lanes: dry run` shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostedWait {
    /// The task is held by a lane of another engine's remote claim.
    RemoteClaim { engine: String },
    /// The holding lane halted and needs a person.
    Halted,
    /// A task's record names how its last stop ended (retried, healing, fix queued), or a
    /// halted task is held by a fix: the ending's own words.
    Ended(bongos_hosted_model::healing::Ending),
    /// The holder finished and its work waits to merge.
    FinishedWaitingToMerge,
    /// A cap (`total` or a kind) has no room.
    CapFull { name: String },
    /// A switch (`dispatch` or `health_actions`) is off.
    SwitchOff { name: String },
    /// A fan-out waits because a cap has no room for its jobs.
    FanCapFull { name: String },
}

impl HostedWait {
    /// The reason as the dry run writes it.
    pub fn text(&self) -> String {
        match self {
            HostedWait::RemoteClaim { engine } => format!("held by a remote claim of {engine}"),
            HostedWait::Halted => "halted, needs you".to_string(),
            HostedWait::Ended(ending) => ending.to_string(),
            HostedWait::FinishedWaitingToMerge => "finished, waiting to merge".to_string(),
            HostedWait::CapFull { name } => format!("cap {name} is full"),
            HostedWait::SwitchOff { name } => format!("switch {name} is off"),
            HostedWait::FanCapFull { name } => format!("fan-out waits: cap {name} is full"),
        }
    }
}

/// The idle reason of every lane the dry run found nothing for.
pub fn idle_reasons(dry: &DryRun, wait_text: &WaitTextFormatters) -> BTreeMap<LaneId, String> {
    idle_reasons_with(dry, wait_text, &no_arrivals)
}

/// [`idle_reasons`] with the arrivals of [`nothing_reason_with`].
pub fn idle_reasons_with(
    dry: &DryRun,
    wait_text: &WaitTextFormatters,
    arrivals: Arrivals,
) -> BTreeMap<LaneId, String> {
    dry.per_lane
        .iter()
        .filter_map(|(lane, outcome)| match outcome {
            PickOutcome::Nothing { reasons, .. } => Some((
                lane.clone(),
                nothing_reason_with(reasons, wait_text, arrivals),
            )),
            _ => None,
        })
        .collect()
}

#[cfg(test)]
mod hosted_tests;
