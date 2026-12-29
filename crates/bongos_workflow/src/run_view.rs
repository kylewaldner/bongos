//! What the run view (D20) shows of a run, which needs no window. What a [`Snapshot`] holds comes
//! from the run's record (state, definition, logs of the nodes), and [`Snapshot::text`] is the
//! debug dump. The view itself and its commands are views, outside this crate; the engine asks
//! the open views to read again ([`refresh_views`]) and to watch the focus ([`observe_focus`])
//! through [`crate::ViewHooks`].
//!
//! The view never shows what is in the worktree: no file contents and no diffs. Reading code is
//! `workflow: show run diff` or `workflow: open run worktree`, a deliberate step.
//!
//! A running node whose `use` has a registered [`NodeStatusSource`](crate::node_status) shows that
//! source's line under it (a check waiting for a pool, or the part it runs).

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use bongos_workflow_model::definition::{Definition, NodeKind};
use bongos_workflow_model::layout::{GraphLayout, Status, layout};
use bongos_workflow_model::record::{CapReached, NodeKey, RunState, branch_label};
use bongos_workflow_model::{UnattendedChoice, UnattendedSource};
use gpui::App;

use crate::engine::WorkflowEngine;
use crate::lifecycle::{RunId, RunStatus, definition_copy_dir};
use crate::node_status::{NodeStatus, NodeStatusSources};
use crate::outcomes::{self, RunOutcome};
use crate::run_sections::{RunSection, RunSections};
use crate::runner_claude::STREAM_FILE;
use crate::runner_program::{STDERR_FILE, STDOUT_FILE};
use crate::wait_arrival::{RunArrival, with_arrival};

/// How many log lines the detail pane shows.
pub const LOG_LINES: usize = 200;
/// How many lines of a prompt or script the detail pane shows.
const SOURCE_LINES: usize = 40;

/// The two ways the nodes are shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Mode {
    /// The nodes in the order they ran.
    #[default]
    List,
    /// The graph of the definition.
    Graph,
}

impl Mode {
    pub fn toggled(self) -> Self {
        match self {
            Self::List => Self::Graph,
            Self::Graph => Self::List,
        }
    }
}

/// A node box chosen in the view: its node and its fan-out branch, whatever the pass.
pub type Selection = (String, Vec<(String, u32)>);

/// What the view reads of a run, taken from the engine.
#[derive(Debug, Clone)]
pub struct RunData {
    pub run: RunId,
    pub workflow: String,
    pub layer: String,
    pub todo: String,
    pub definition: Definition,
    pub state: RunState,
    pub worktree: Option<PathBuf>,
    pub attempt_dir: Option<PathBuf>,
    /// The sessions the settings allow at once.
    pub session_limit: usize,
    /// The live status of each running key whose node has a status source.
    pub node_status: BTreeMap<NodeKey, NodeStatus>,
    /// Whether a person's grant to run without the OS sandbox is live for the run.
    pub unsandboxed: bool,
    /// Whether the run is unattended and why; `None` for a record that predates the field.
    pub unattended: Option<UnattendedChoice>,
    /// The extra sections the registered sources add, in registration order.
    pub sections: Vec<RunSection>,
}

/// The run's unattended setting as a line: `unattended: on (project setting)`, or
/// `unattended: not recorded` for a run whose record has none (it counts as attended).
pub fn unattended_text(choice: Option<UnattendedChoice>) -> String {
    match choice {
        None => "unattended: not recorded".to_string(),
        Some(choice) => format!(
            "unattended: {} ({})",
            if choice.value { "on" } else { "off" },
            source_text(choice.source)
        ),
    }
}

/// How a source of the unattended setting reads.
pub fn source_text(source: UnattendedSource) -> &'static str {
    match source {
        UnattendedSource::Start => "your choice",
        UnattendedSource::Queue => "queue setting",
        UnattendedSource::Lane => "lane setting",
        UnattendedSource::Project => "project setting",
        UnattendedSource::Trigger => "trigger setting",
    }
}

impl RunData {
    /// The data of `run`, or `None` when the engine does not know it.
    pub fn of(engine: &WorkflowEngine, run: &str, session_limit: usize) -> Option<Self> {
        let lifecycle = engine.lifecycle();
        let state = lifecycle.shown_state(run)?;
        let definition = lifecycle.shown_definition(run)?.clone();
        let record = lifecycle.shown_record(run)?;
        Some(Self {
            run: run.to_string(),
            workflow: record.workflow.clone(),
            layer: record.layer.clone(),
            todo: record
                .todo
                .as_ref()
                .map(|todo| todo.name.clone())
                .unwrap_or_default(),
            definition,
            state,
            worktree: lifecycle
                .shown_worktree(run)
                .map(|worktree| worktree.path.clone()),
            attempt_dir: lifecycle.shown_attempt_dir(run),
            session_limit,
            node_status: BTreeMap::new(),
            unsandboxed: lifecycle.consent_grant(run).is_some(),
            unattended: record.unattended,
            sections: Vec::new(),
        })
    }

    /// [`Self::of`] with the live status of its keys in flight read from the registered sources.
    pub fn read(
        engine: &WorkflowEngine,
        run: &str,
        session_limit: usize,
        cx: &App,
    ) -> Option<Self> {
        let mut data = Self::of(engine, run, session_limit)?;
        let (in_flight, landing, waiting) = {
            let lifecycle = engine.lifecycle();
            let runtime = lifecycle.runtime();
            let waiting: Vec<NodeKey> = runtime
                .pool_waiting(run)
                .into_iter()
                .map(|(key, _)| key)
                .collect();
            (
                runtime.in_flight(run),
                runtime.landing_graph_edits(run),
                waiting,
            )
        };
        data.node_status = NodeStatusSources::running(&data.definition, &data.run, &in_flight, cx);
        data.node_status
            .extend(NodeStatusSources::landing(&data.run, &landing, cx));
        data.node_status
            .extend(NodeStatusSources::waiting(&data.run, &waiting, cx));
        data.sections = RunSections::all(&data.run, cx);
        Some(data)
    }
}

/// A node in the list.
#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    pub name: String,
    pub branch: Vec<(String, u32)>,
    pub status: Status,
    pub passes: u32,
    pub tries: u32,
    pub cost_usd: f64,
    /// What the node's running try is doing now, from its status source.
    pub live: Option<String>,
}

impl Row {
    pub fn selection(&self) -> Selection {
        (self.name.clone(), self.branch.clone())
    }
}

/// A gate waiting for Kyle.
#[derive(Debug, Clone, PartialEq)]
pub struct GateCard {
    pub key: NodeKey,
    pub question: String,
    /// The typed result the gate holds, when it is an `after` gate.
    pub result: Option<String>,
    /// A built-in's start gate: approved as is or cancelled, never revised.
    pub start_gate: bool,
}

/// What the detail pane shows about one node.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Detail {
    pub name: String,
    pub kind: String,
    pub status: String,
    pub prompt: Option<String>,
    pub script: Option<String>,
    pub result: Option<String>,
    pub permissions: Vec<String>,
    pub caps: Vec<String>,
    /// The running try's status line and detail, from its status source.
    pub live: Vec<String>,
    pub log: Vec<String>,
}

/// Everything the view shows of a run.
#[derive(Debug, Clone, PartialEq)]
pub struct Snapshot {
    pub run: RunId,
    pub workflow: String,
    pub layer: String,
    pub todo: String,
    /// Whether the run is unattended and why.
    pub unattended: Option<UnattendedChoice>,
    pub status: RunStatus,
    pub elapsed_ms: u64,
    pub cost_usd: f64,
    pub caps: Vec<String>,
    pub rows: Vec<Row>,
    pub layout: GraphLayout,
    pub gates: Vec<GateCard>,
    pub outcomes: Vec<String>,
    pub failure: Option<String>,
    /// The class of the run's failure.
    pub failure_class: Option<bongos_workflow_model::FailureClass>,
    /// The problems, one per line, that the start preflight refused the run with.
    pub refusal: Option<String>,
    /// What the run waits on the environment for, while it does: no session, no tokens, the
    /// reason and what it waits for.
    pub env_wait: Option<String>,
    /// Why the run is halted by the cost cap, naming the node that crossed it.
    pub cap_reason: Option<String>,
    pub detail: Option<Detail>,
    /// The box the detail pane is about.
    pub selected: Option<Selection>,
    /// The pending ask to run without the OS sandbox.
    pub consent: Option<String>,
    /// The note while a grant to run without the OS sandbox is live.
    pub unsandboxed: Option<&'static str>,
    /// One row per answer to a sandbox ask: what, who and when.
    pub consent_history: Vec<String>,
    /// The flaky tests the run's checks nodes cleared, as one line (D13); `None` when none did.
    pub cleared_flakes: Option<String>,
    /// For a worked-ahead child: one line per forward merge of its parent and per work-ahead
    /// notice given to the agent, in log order.
    pub work_ahead: Vec<String>,
    /// The extra sections other crates add, shown after the cleared-flakes line.
    pub sections: Vec<RunSection>,
}

/// The lines for a worked-ahead child's run: each forward merge of its parent (what came in,
/// what conflicted, why it waited) and each notice the agent was given.
pub fn work_ahead_lines(state: &RunState) -> Vec<String> {
    let mut lines = Vec::new();
    for merge in &state.forward_merges {
        let mut line = format!(
            "forward merge of {} at {}: {} commit(s), {} file(s)",
            merge.parent,
            merge.merged_at,
            merge.commits,
            merge.files.len()
        );
        if !merge.conflicts.is_empty() {
            line.push_str(&format!(", conflicts: {}", merge.conflicts.join(", ")));
        }
        if let Some(delayed) = &merge.delayed {
            line.push_str(&format!(", delayed: {delayed}"));
        }
        if let Some(told) = &merge.told_at {
            line.push_str(&format!(", agent told at {told}"));
        }
        lines.push(line);
    }
    for (n, at) in &state.work_ahead_notices {
        lines.push(format!("work-ahead notice {n} given to the agent at {at}"));
    }
    lines
}

/// The "flaky tests cleared" line from the last finish of every checks key of the run, its
/// branches included; `None` when no checks node cleared a test.
pub fn cleared_flakes(definition: &Definition, state: &RunState) -> Option<String> {
    let mut keys: Vec<&NodeKey> = Vec::new();
    for finished in &state.finished {
        let checks = definition
            .node(&finished.key.node)
            .is_some_and(|node| node.is_checks());
        if checks && !keys.contains(&&finished.key) {
            keys.push(&finished.key);
        }
    }
    crate::summary::cleared_flakes_line(
        keys.into_iter()
            .filter_map(|key| state.last_finish(key))
            .filter(|finished| finished.succeeded())
            .filter_map(|finished| finished.result.as_ref()),
    )
}

/// The status note while a grant to run without the OS sandbox is live.
pub const UNSANDBOXED_NOTE: &str = "unsandboxed (approved)";
/// The label of the button that lets the run go without the OS sandbox.
pub const ALLOW_UNSANDBOXED_LABEL: &str = "Run this once without a sandbox";
/// The label of the button that stops the run instead.
pub const STOP_LABEL: &str = "Stop";

impl Snapshot {
    /// Builds the snapshot of `data` with `selected` in the detail pane (the first row when it is
    /// `None` or not in the run).
    pub fn build(data: &RunData, selected: Option<&Selection>) -> Self {
        Self::build_with(data, selected, None)
    }

    /// [`Self::build`] with the wait graph's verdict on the run appended to its wait text.
    pub fn build_with(
        data: &RunData,
        selected: Option<&Selection>,
        arrival: Option<&RunArrival>,
    ) -> Self {
        let state = &data.state;
        let graph = layout(&data.definition, state);
        let rows = rows(state, &graph, &data.node_status);
        let selected = selected
            .filter(|selected| {
                graph
                    .nodes
                    .iter()
                    .any(|node| (&node.name, &node.branch) == (&selected.0, &selected.1))
            })
            .cloned()
            .or_else(|| rows.first().map(Row::selection));
        let detail = selected
            .as_ref()
            .map(|selected| detail(data, &graph, selected));
        let gates = state
            .open_gates
            .iter()
            .map(|(key, question)| GateCard {
                key: key.clone(),
                question: question.clone(),
                result: state
                    .last_finish(key)
                    .and_then(|finished| finished.result.as_ref())
                    .map(pretty),
                start_gate: state.person_only_gates.contains(key),
            })
            .collect();
        let outcomes = outcomes::collect(&data.definition, state)
            .iter()
            .map(|reported| format!("{}: {}", reported.key.node, outcome_text(&reported.outcome)))
            .collect();
        let refusal = crate::start_preflight::refused_problems(state);
        let failure = match &state.ended {
            _ if refusal.is_some() => None,
            Some((_, Some(failure))) => Some(failure.to_string()),
            _ => None,
        };
        let failure_class = match &state.ended {
            _ if refusal.is_some() => None,
            Some((_, Some(failure))) => Some(failure.class),
            _ => None,
        };
        Self {
            run: data.run.clone(),
            workflow: data.workflow.clone(),
            layer: data.layer.clone(),
            todo: data.todo.clone(),
            unattended: data.unattended,
            status: RunStatus::of(state),
            elapsed_ms: state
                .finished
                .iter()
                .map(|finished| finished.elapsed_ms)
                .sum(),
            cost_usd: state.cost_usd,
            caps: caps_used(data, &graph),
            rows,
            layout: graph,
            gates,
            outcomes,
            failure,
            failure_class,
            refusal,
            env_wait: with_arrival(crate::runs_panel::env_wait_text(state), arrival),
            cap_reason: state.cap_reached.as_ref().map(CapReached::reason),
            detail,
            selected,
            consent: crate::consent::question(state),
            unsandboxed: data.unsandboxed.then_some(UNSANDBOXED_NOTE),
            consent_history: state
                .consent_history
                .iter()
                .map(|answer| {
                    let what = if answer.allowed {
                        "allowed to run without a sandbox"
                    } else {
                        "stopped"
                    };
                    format!("{what} by {} at {}", answer.by, answer.at)
                })
                .collect(),
            cleared_flakes: cleared_flakes(&data.definition, state),
            work_ahead: work_ahead_lines(state),
            sections: data.sections.clone(),
        }
    }

    /// The boxes in the order a key press walks them in `mode`.
    pub fn order(&self, mode: Mode) -> Vec<Selection> {
        match mode {
            Mode::List => self.rows.iter().map(Row::selection).collect(),
            Mode::Graph => self
                .layout
                .nodes
                .iter()
                .map(|node| (node.name.clone(), node.branch.clone()))
                .collect(),
        }
    }

    /// The text form of the view: what the dump writes and the tests read.
    pub fn text(&self, mode: Mode) -> String {
        let mut out = String::new();
        let _ = writeln!(
            out,
            "Run {} ({}) of {}",
            self.workflow, self.layer, self.todo
        );
        let _ = writeln!(out, "{}", unattended_text(self.unattended));
        let _ = writeln!(
            out,
            "state: {}  time: {}  cost: {}",
            self.status.label(),
            format_ms(self.elapsed_ms),
            format_cost(self.cost_usd)
        );
        if !self.caps.is_empty() {
            let _ = writeln!(out, "caps: {}", self.caps.join("; "));
        }
        if let Some(reason) = &self.cap_reason {
            let _ = writeln!(out, "halted: {reason}");
        }
        if let Some(wait) = &self.env_wait {
            let _ = writeln!(out, "{wait}");
        }
        if let Some(failure) = &self.failure {
            let class = self.failure_class.map_or("", |class| class.label());
            let _ = writeln!(out, "failure ({class}): {failure}");
        }
        if let Some(problems) = &self.refusal {
            let _ = writeln!(out, "{}", crate::start_preflight::cancelled_text(problems));
            for problem in problems.lines().filter(|line| !line.trim().is_empty()) {
                let _ = writeln!(out, "problem: {problem}");
            }
        }
        if let Some(note) = self.unsandboxed {
            let _ = writeln!(out, "{note}");
        }
        match mode {
            Mode::List => {
                let _ = writeln!(out, "nodes (run order)");
                for row in &self.rows {
                    let branch = if row.branch.is_empty() {
                        String::new()
                    } else {
                        format!(" [{}]", branch_label(&row.branch))
                    };
                    let _ = writeln!(
                        out,
                        "  {}{branch}  {}  pass {}  tries {}  {}",
                        row.name,
                        row.status.label(),
                        row.passes.max(1),
                        row.tries,
                        format_cost(row.cost_usd)
                    );
                    if let Some(live) = &row.live {
                        let _ = writeln!(out, "    {live}");
                    }
                }
            }
            Mode::Graph => {
                let _ = writeln!(out, "graph");
                out.push_str(&self.layout.text());
            }
        }
        for gate in &self.gates {
            let _ = writeln!(out, "gate at {}: {}", gate.key.node, gate.question);
            if let Some(result) = &gate.result {
                let _ = writeln!(out, "  result: {result}");
            }
        }
        if let Some(question) = &self.consent {
            let _ = writeln!(out, "sandbox ask: {question}");
            let _ = writeln!(out, "  [{ALLOW_UNSANDBOXED_LABEL}] [{STOP_LABEL}]");
        }
        for row in &self.consent_history {
            let _ = writeln!(out, "sandbox answer: {row}");
        }
        if let Some(line) = &self.cleared_flakes {
            let _ = writeln!(out, "{line}");
        }
        for line in &self.work_ahead {
            let _ = writeln!(out, "{line}");
        }
        for section in &self.sections {
            let _ = writeln!(out, "{}", section.title);
            for line in &section.lines {
                let _ = writeln!(out, "  {line}");
            }
        }
        if !self.outcomes.is_empty() {
            let _ = writeln!(out, "outcomes");
            for outcome in &self.outcomes {
                let _ = writeln!(out, "  {outcome}");
            }
        }
        if let Some(detail) = &self.detail {
            let _ = writeln!(
                out,
                "node {} ({}, {})",
                detail.name, detail.kind, detail.status
            );
            if let Some(prompt) = &detail.prompt {
                let _ = writeln!(out, "  prompt: {prompt}");
            }
            if let Some(script) = &detail.script {
                let _ = writeln!(out, "  script: {script}");
            }
            if let Some(result) = &detail.result {
                let _ = writeln!(out, "  result: {result}");
            }
            if !detail.permissions.is_empty() {
                let _ = writeln!(out, "  permissions: {}", detail.permissions.join("; "));
            }
            if !detail.caps.is_empty() {
                let _ = writeln!(out, "  caps: {}", detail.caps.join("; "));
            }
            for live in &detail.live {
                let _ = writeln!(out, "  live: {live}");
            }
            if !detail.log.is_empty() {
                let _ = writeln!(out, "  log (last {} lines)", detail.log.len());
                for line in &detail.log {
                    let _ = writeln!(out, "    {line}");
                }
            }
        }
        out
    }
}

fn outcome_text(outcome: &RunOutcome) -> String {
    match outcome {
        RunOutcome::Pr { url, .. } => format!("pr {url}"),
        RunOutcome::Document { path } => format!("document {path}"),
        RunOutcome::Tasks { path } => format!("tasks {path}"),
        RunOutcome::MergedPr { url } => format!("merged pr {url}"),
    }
}

fn pretty(value: &serde_json::Value) -> String {
    serde_json::to_string(value).unwrap_or_default()
}

/// The status of the running key of `name` in `branch`, if it has one.
fn live_status<'a>(
    statuses: &'a BTreeMap<NodeKey, NodeStatus>,
    name: &str,
    branch: &[(String, u32)],
) -> Option<&'a NodeStatus> {
    statuses
        .iter()
        .filter(|(key, _)| key.node == name && key.branch == branch)
        .map(|(_, status)| status)
        .next_back()
}

/// The nodes that started, in the order they first appeared in the log.
fn rows(
    state: &RunState,
    graph: &GraphLayout,
    statuses: &BTreeMap<NodeKey, NodeStatus>,
) -> Vec<Row> {
    let mut order: Vec<Selection> = Vec::new();
    let keys = state
        .finished
        .iter()
        .map(|finished| &finished.key)
        .chain(state.running.keys())
        .chain(state.open_gates.keys())
        // A key waiting for its pools has a status line and no try yet.
        .chain(statuses.keys());
    for key in keys {
        let entry = (key.node.clone(), key.branch.clone());
        if !order.contains(&entry) {
            order.push(entry);
        }
    }
    order
        .into_iter()
        .filter_map(|(name, branch)| {
            let node = graph
                .nodes
                .iter()
                .find(|node| node.name == name && node.branch == branch)?;
            let own = |key: &NodeKey| key.node == name && key.branch == branch;
            let finished = state.finished.iter().filter(|finished| own(&finished.key));
            Some(Row {
                tries: finished.clone().count() as u32
                    + state.running.keys().filter(|key| own(key)).count() as u32,
                cost_usd: finished.map(|finished| finished.cost_usd).sum(),
                live: live_status(statuses, &name, &branch).map(|status| status.line.clone()),
                name,
                branch,
                status: node.status,
                passes: node.passes,
            })
        })
        .collect()
}

fn caps_used(data: &RunData, graph: &GraphLayout) -> Vec<String> {
    let mut caps = vec![format!("cost {}", format_cost(data.state.cost_usd))];
    let sessions = data
        .state
        .running
        .keys()
        .filter(|key| crate::runtime::holds_session(&data.definition, key))
        .count();
    caps.push(format!("sessions {sessions} of {}", data.session_limit));
    for arc in &graph.arcs {
        caps.push(format!("{} -> {} {}", arc.from, arc.to, arc.label));
    }
    caps
}

fn detail(data: &RunData, graph: &GraphLayout, selected: &Selection) -> Detail {
    let Some(laid) = graph
        .nodes
        .iter()
        .find(|node| node.name == selected.0 && node.branch == selected.1)
    else {
        return Detail::default();
    };
    let mut detail = Detail {
        name: laid.name.clone(),
        kind: laid.kind.label().to_string(),
        status: laid.status.label().to_string(),
        ..Detail::default()
    };
    let Some(node) = data.definition.node(&laid.name) else {
        return detail;
    };
    let rev = data.state.definition_rev.unwrap_or(0);
    let source_dir = data
        .attempt_dir
        .as_deref()
        .map(|dir| definition_copy_dir(dir, rev));
    let source = |name: &str| {
        let text = source_dir
            .as_deref()
            .and_then(|dir| read_definition_file(dir, name))
            .map(|text| head_lines(&text, SOURCE_LINES));
        match text {
            Some(text) => format!("{name}\n{text}"),
            None => name.to_string(),
        }
    };
    detail.prompt = node.prompt.as_ref().map(|prompt| source(&prompt.value));
    detail.script = node
        .script
        .as_ref()
        .map(|script| source(&script.value))
        .or_else(|| {
            node.use_node
                .as_ref()
                .map(|used| format!("shipped: {}", used.value))
        });
    if let Some(permissions) = &node.permissions {
        for (label, list) in [
            ("commands", &permissions.commands),
            ("network", &permissions.network),
            ("mcp", &permissions.mcp),
        ] {
            if !list.is_empty() {
                detail
                    .permissions
                    .push(format!("{label}: {}", list.join(", ")));
            }
        }
    } else if node.kind.value == NodeKind::Program {
        detail.permissions.push("none declared".to_string());
    }
    let key = laid.key();
    let last = key.as_ref().and_then(|key| {
        data.state
            .finished
            .iter()
            .rev()
            .find(|finished| finished.key.node == key.node && finished.key.branch == key.branch)
    });
    if let Some(last) = last {
        detail.result = last.result.as_ref().map(pretty);
        detail
            .caps
            .push(format!("cost {}", format_cost(last.cost_usd)));
        detail
            .caps
            .push(format!("time {}", format_ms(last.elapsed_ms)));
        if let Some(turns) = last.turns {
            detail.caps.push(format!("turns {turns}"));
        }
        detail.caps.push(format!("try {}", last.try_number));
        if let Some(failure) = &last.failure {
            detail.caps.push(format!("failed: {failure}"));
        }
    }
    // The log is the running try's, else the last finished one's.
    let running = key.as_ref().and_then(|key| {
        data.state
            .running
            .iter()
            .filter(|(running, _)| running.node == key.node && running.branch == key.branch)
            .map(|(running, node)| (running.clone(), node.try_number))
            .next_back()
    });
    if let Some(status) = live_status(&data.node_status, &laid.name, &laid.branch) {
        detail.live.push(status.line.clone());
        detail.live.extend(status.detail.clone());
    }
    let logged = running.or_else(|| last.map(|last| (last.key.clone(), last.try_number)));
    if let (Some(dir), Some((key, try_number))) = (&data.attempt_dir, logged) {
        detail.log = try_log(dir, &key, try_number);
    }
    detail
}

/// A file of the definition's copy, by a name that stays inside the copy.
fn read_definition_file(dir: &Path, name: &str) -> Option<String> {
    let relative = Path::new(name);
    if relative.is_absolute()
        || relative
            .components()
            .any(|part| !matches!(part, std::path::Component::Normal(_)))
    {
        return None;
    }
    fs::read_to_string(dir.join(relative)).ok()
}

fn head_lines(text: &str, count: usize) -> String {
    text.lines().take(count).collect::<Vec<_>>().join("\n")
}

/// The record directory of a try, `<attempt>/nodes/<node>/<branch>/<pass>-<try>`.
pub fn try_dir(attempt: &Path, key: &NodeKey, try_number: u32) -> PathBuf {
    let base = attempt.join("nodes").join(&key.node);
    let leaf = format!("{}-{try_number}", key.pass);
    let with_branch = base.join(key.branch_label()).join(&leaf);
    if with_branch.exists() || !key.branch.is_empty() {
        with_branch
    } else {
        base.join(leaf)
    }
}

/// The last [`LOG_LINES`] lines of the output of a try (stdout, or the agent's stream, then
/// stderr). These are files of the run's record, never of the worktree.
fn try_log(attempt: &Path, key: &NodeKey, try_number: u32) -> Vec<String> {
    let dir = try_dir(attempt, key, try_number);
    let mut lines: Vec<String> = Vec::new();
    for file in [STDOUT_FILE, STREAM_FILE, STDERR_FILE] {
        if let Ok(text) = fs::read_to_string(dir.join(file)) {
            lines.extend(text.lines().map(str::to_string));
        }
    }
    let skip = lines.len().saturating_sub(LOG_LINES);
    lines.split_off(skip)
}

/// The file `workflow: open logs` opens for a try: its stdout or stream.
pub fn log_file(attempt: &Path, key: &NodeKey, try_number: u32) -> Option<PathBuf> {
    let dir = try_dir(attempt, key, try_number);
    [STDOUT_FILE, STREAM_FILE, STDERR_FILE]
        .iter()
        .map(|file| dir.join(file))
        .find(|path| path.exists())
}

pub fn format_cost(cost: f64) -> String {
    format!("${cost:.2}")
}

pub fn format_ms(ms: u64) -> String {
    let seconds = ms / 1000;
    match (seconds / 3600, seconds / 60 % 60, seconds % 60) {
        (0, 0, seconds) => format!("{seconds}s"),
        (0, minutes, seconds) => format!("{minutes}m {seconds}s"),
        (hours, minutes, _) => format!("{hours}h {minutes}m"),
    }
}

/// The toast when no run has the id `focus_run` was given.
pub fn no_such_run(id: &str) -> String {
    format!("No workflow run {id}")
}

/// Reads every open run view's run again.
pub fn refresh_views(cx: &mut App) {
    crate::view_hooks::ViewHooks::call_refresh_views(cx);
}

/// The file `workflow: dump run view` writes in the logs directory.
pub const DUMP_FILE: &str = "workflow-run-view.txt";

/// Writes the text of `view` to `<dir>/workflow-run-view.txt`.
pub fn dump(dir: &Path, text: &str) -> std::io::Result<PathBuf> {
    fs::create_dir_all(dir)?;
    let path = dir.join(DUMP_FILE);
    fs::write(&path, text)?;
    Ok(path)
}

/// The toast when there is no log to open yet.
pub const NO_LOG: &str = "The run has no log yet";

/// The file `workflow: open logs` opens: the log of the selected node's last try, else of the
/// last try that started.
pub fn log_target(
    engine: &WorkflowEngine,
    run: &str,
    selected: Option<&Selection>,
) -> Option<PathBuf> {
    let lifecycle = engine.lifecycle();
    let state = lifecycle.shown_state(run)?;
    let attempt = lifecycle.shown_attempt_dir(run)?;
    let matches = |key: &NodeKey| {
        selected.is_none_or(|(node, branch)| &key.node == node && &key.branch == branch)
    };
    let running = state
        .running
        .iter()
        .filter(|(key, _)| matches(key))
        .map(|(key, node)| (key.clone(), node.try_number))
        .next_back();
    let finished = state
        .finished
        .iter()
        .rfind(|finished| matches(&finished.key))
        .or_else(|| state.finished.last())
        .map(|finished| (finished.key.clone(), finished.try_number));
    let (key, try_number) = running.or(finished)?;
    log_file(&attempt, &key, try_number)
}

/// What `workflow: tool policy` says while `unattended_runs.enabled` is false.
pub const TOOL_POLICY_OFF: &str = "Tool-call policies are off (unattended_runs.enabled)";

/// The run `task: focus` on `task` opens a run view of: the task's active run, if it has one.
pub fn run_to_show(engine: &WorkflowEngine, task: Option<&str>) -> Option<RunId> {
    engine.active_run_id(task?)
}

/// Makes `task: focus` on a leaf with an active run open its run view: observes the focus
/// of `bongos_work`, which exists once that crate is initialized, and shows the run when the
/// focused task changes. Quietly does nothing when the focus is not there.
pub(crate) fn observe_focus(engine: &WorkflowEngine, cx: &mut App) {
    crate::view_hooks::ViewHooks::call_observe_focus(engine, cx);
}
