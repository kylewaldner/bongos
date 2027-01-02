//! The run view (D20): one run as a workspace item, key context `RunView`. A list of the nodes in
//! run order comes first; `g` switches to the graph, drawn with boxes and edges painted on a
//! canvas. Above them the header (workflow, layer, todo, state, time, cost, caps used); below, the
//! gate cards, the outcomes and a detail pane for the selected node. What it shows is a
//! [`Snapshot`] of [`bongos_workflow::run_view`], which needs no window; the engine reaches the
//! view only through [`bongos_workflow::ViewHooks`].

use bongos_work::Focus;
use bongos_work_model::PersonAtKeyboard;
use bongos_workflow_model::layout::{GraphLayout, LayoutNode, Status};
use bongos_workflow_model::record::{NodeKey, branch_label};
use gpui::{
    App, Context, EventEmitter, FocusHandle, Focusable, Global, Hsla, InteractiveElement as _,
    IntoElement, ParentElement as _, PathBuilder, Render, SharedString, Styled as _, WeakEntity,
    Window, canvas, div, point, px,
};
use settings::Settings as _;
use ui::{
    Button, ButtonCommon as _, ButtonStyle, Clickable as _, Color, Icon, IconName, Label,
    LabelCommon as _, LabelSize, h_flex, prelude::*, v_flex,
};
use workspace::item::{Item, ItemEvent};
use workspace::{MultiWorkspace, OpenOptions, OpenVisible, Workspace};

use crate::actions::{show_toast, workflow};
use crate::commands::{
    self, APPROVE_NEEDS_A_PERSON, GATE_NEEDS_A_PERSON, on, on_run, open_report, open_worktree,
};
use bongos_workflow::WorkflowsSettings;
use bongos_workflow::actions::OFF_MESSAGE;
use bongos_workflow::engine::WorkflowEngine;
use bongos_workflow::lifecycle::{RunId, RunStatus};
use bongos_workflow::remote::ALLOW_NEEDS_PERSON;
use bongos_workflow::run_view::{
    ALLOW_UNSANDBOXED_LABEL, Mode, NO_LOG, RunData, STOP_LABEL, Selection, Snapshot,
    TOOL_POLICY_OFF, dump, format_cost, format_ms, log_target, no_such_run, refresh_views,
    run_to_show, unattended_text,
};
use bongos_workflow::wait_arrival;
use bongos_workflow::worktrees::Git;

/// The views to refresh when the engine publishes.
#[derive(Default)]
struct RunViews(Vec<WeakEntity<RunView>>);

impl Global for RunViews {}

/// A workspace item showing one run.
pub struct RunView {
    engine: WorkflowEngine,
    run: RunId,
    mode: Mode,
    selected: Option<Selection>,
    focus_handle: FocusHandle,
    snapshot: Option<Snapshot>,
    /// The workspace the view was added to, which answers its consent question.
    workspace: Option<WeakEntity<Workspace>>,
}

impl EventEmitter<()> for RunView {}

impl RunView {
    pub fn new(engine: WorkflowEngine, run: RunId, cx: &mut Context<Self>) -> Self {
        let mut view = Self {
            engine,
            run,
            mode: Mode::List,
            selected: None,
            focus_handle: cx.focus_handle(),
            snapshot: None,
            workspace: None,
        };
        view.refresh(cx);
        view
    }

    pub fn run(&self) -> &RunId {
        &self.run
    }

    /// The box the detail pane is about.
    pub fn selected(&self) -> Option<&Selection> {
        self.selected.as_ref()
    }

    pub fn mode(&self) -> Mode {
        self.mode
    }

    pub fn snapshot(&self) -> Option<&Snapshot> {
        self.snapshot.as_ref()
    }

    /// The text the view shows now.
    pub fn text(&self) -> String {
        self.snapshot
            .as_ref()
            .map(|snapshot| snapshot.text(self.mode))
            .unwrap_or_else(|| "The run is no longer known".to_string())
    }

    /// Reads the run again.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        let limit = bongos_workflow::WorkflowsSettings::get_global(cx)
            .limits
            .session_limit();
        let arrival = wait_arrival::read(&self.engine, &self.run, cx);
        self.snapshot = RunData::read(&self.engine, &self.run, limit, cx)
            .map(|data| Snapshot::build_with(&data, self.selected.as_ref(), arrival.as_ref()));
        if let Some(snapshot) = &self.snapshot {
            self.selected = snapshot.selected.clone();
        }
        cx.notify();
    }

    /// `g`: the list and the graph swap places.
    pub fn toggle_graph(&mut self, cx: &mut Context<Self>) {
        self.mode = self.mode.toggled();
        cx.notify();
    }

    /// Moves the selection by `offset` boxes in the current mode.
    pub fn select_offset(&mut self, offset: isize, cx: &mut Context<Self>) {
        let Some(snapshot) = &self.snapshot else {
            return;
        };
        let order = snapshot.order(self.mode);
        if order.is_empty() {
            return;
        }
        let current = self
            .selected
            .as_ref()
            .and_then(|selected| order.iter().position(|entry| entry == selected))
            .unwrap_or(0) as isize;
        let next = (current + offset).clamp(0, order.len() as isize - 1) as usize;
        self.selected = Some(order[next].clone());
        self.refresh(cx);
    }

    /// Selects a box.
    pub fn select(&mut self, selection: Selection, cx: &mut Context<Self>) {
        self.selected = Some(selection);
        self.refresh(cx);
    }

    /// Approves the gate of a card: the same call `workflow: approve` makes. `person` is the
    /// marker of the click; a refused one (agent input, or a window an attached agent drives) is
    /// refused with [`APPROVE_NEEDS_A_PERSON`] and the gate stays open.
    pub fn approve_gate(
        &mut self,
        key: &NodeKey,
        person: PersonAtKeyboard,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        if person.is_refused() {
            return Err(APPROVE_NEEDS_A_PERSON.to_string());
        }
        let approved = self.engine.approve(&self.run, key, None, cx);
        self.refresh(cx);
        approved.map_err(|refusal| refusal.to_string())
    }

    /// Cancels the start gate of a card: the same call `workflow: cancel gate` makes. The step
    /// fails with `GateCancelled` and is not retried. `person` is the marker of the click; a
    /// refused one is refused with [`GATE_NEEDS_A_PERSON`] and the gate stays open.
    pub fn cancel_gate(
        &mut self,
        key: &NodeKey,
        person: PersonAtKeyboard,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        if person.is_refused() {
            return Err(GATE_NEEDS_A_PERSON.to_string());
        }
        let cancelled = self.engine.cancel_gate(&self.run, key, cx);
        self.refresh(cx);
        cancelled.map_err(|refusal| refusal.to_string())
    }

    /// "Run this once without a sandbox": the same call `workflow: allow unsandboxed once` makes.
    /// `person` is the marker of the press; a refused one is refused with [`ALLOW_NEEDS_PERSON`]
    /// and the run is not allowed.
    pub fn allow_unsandboxed(
        &mut self,
        person: PersonAtKeyboard,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        if person.is_refused() {
            return Err(ALLOW_NEEDS_PERSON.to_string());
        }
        self.answer_unsandboxed(true, cx)
    }

    /// "Stop": the same call `workflow: refuse unsandboxed` makes.
    pub fn refuse_unsandboxed(&mut self, cx: &mut Context<Self>) -> Result<(), String> {
        self.answer_unsandboxed(false, cx)
    }

    fn answer_unsandboxed(&mut self, allowed: bool, cx: &mut Context<Self>) -> Result<(), String> {
        let answered = self.engine.answer_unsandboxed(
            &self.run,
            allowed,
            bongos_workflow::lifecycle::BY_PERSON,
            cx,
        );
        self.refresh(cx);
        answered.map_err(|refusal| refusal.to_string())
    }

    /// A press of "Run once without a sandbox" (`allowed`) or "Stop": the command
    /// `workflow: allow unsandboxed once` or `workflow: refuse unsandboxed` with this view in
    /// front, so a run held by another process's writer is answered through the remote and a
    /// refusal or error shows as a toast, as for the command. It answers this view's run, which
    /// is not the active item's when the view is in an inactive pane. The answer runs once this
    /// view's update ends, since answering on the local engine refreshes this view.
    pub fn press_consent(&mut self, allowed: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(workspace) = self.workspace.clone() else {
            return;
        };
        let run = self.run.clone();
        window.defer(cx, move |window, cx| {
            workspace
                .update(cx, |workspace, cx| {
                    crate::commands::answer_consent(workspace, run, allowed, window, cx)
                })
                .ok();
        });
    }

    /// Shows `message` as a toast in the workspace the view was added to.
    fn toast(&self, message: String, cx: &mut Context<Self>) {
        if let Some(workspace) = self.workspace.as_ref().and_then(WeakEntity::upgrade) {
            workspace.update(cx, |workspace, cx| show_toast(workspace, message, cx));
        }
    }

    fn render_consent(&self, snapshot: &Snapshot, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.theme().colors();
        v_flex()
            .gap_2()
            .px_2()
            .children(snapshot.consent.as_ref().map(|question| {
                v_flex()
                    .gap_1()
                    .p_2()
                    .rounded_md()
                    .border_1()
                    .border_color(cx.theme().status().warning_border)
                    .bg(colors.surface_background)
                    .child(Label::new(question.clone()))
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                Button::new("run-view-allow-unsandboxed", ALLOW_UNSANDBOXED_LABEL)
                                    .style(ButtonStyle::Filled)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.press_consent(true, window, cx);
                                    })),
                            )
                            .child(
                                Button::new("run-view-stop-unsandboxed", STOP_LABEL).on_click(
                                    cx.listener(|this, _, window, cx| {
                                        this.press_consent(false, window, cx);
                                    }),
                                ),
                            ),
                    )
            }))
            .children(snapshot.consent_history.iter().map(|row| {
                Label::new(row.clone())
                    .size(LabelSize::Small)
                    .color(Color::Muted)
            }))
            .children(snapshot.work_ahead.iter().map(|row| {
                Label::new(row.clone())
                    .size(LabelSize::Small)
                    .color(Color::Muted)
            }))
    }

    fn render_header(&self, snapshot: &Snapshot, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.theme().colors();
        v_flex()
            .gap_1()
            .p_2()
            .border_b_1()
            .border_color(colors.border)
            .child(
                Label::new(format!(
                    "{} ({}) on {}",
                    snapshot.workflow, snapshot.layer, snapshot.todo
                ))
                .size(LabelSize::Large),
            )
            .child(
                Label::new(unattended_text(snapshot.unattended))
                    .size(LabelSize::Small)
                    .color(Color::Muted),
            )
            .child(
                Label::new(format!(
                    "{}  time {}  cost {}",
                    snapshot.status.label(),
                    format_ms(snapshot.elapsed_ms),
                    format_cost(snapshot.cost_usd)
                ))
                .color(status_color(snapshot.status)),
            )
            .child(
                Label::new(format!("caps used: {}", snapshot.caps.join("; ")))
                    .size(LabelSize::Small)
                    .color(Color::Muted),
            )
            .children(
                snapshot
                    .cap_reason
                    .as_ref()
                    .map(|reason| Label::new(reason.clone()).color(Color::Warning)),
            )
            .children(
                snapshot
                    .env_wait
                    .as_ref()
                    .map(|wait| Label::new(wait.clone()).color(Color::Warning)),
            )
            .children(snapshot.failure.as_ref().map(|failure| {
                let class = snapshot.failure_class.map_or("", |class| class.label());
                Label::new(format!("Failed ({class}): {failure}")).color(Color::Error)
            }))
            .children(snapshot.refusal.as_ref().map(|problems| {
                v_flex()
                    .child(
                        Label::new(bongos_workflow::start_preflight::cancelled_text(problems))
                            .color(Color::Error),
                    )
                    .children(
                        problems
                            .lines()
                            .filter(|line| !line.trim().is_empty())
                            .map(|problem| Label::new(problem.to_string()).size(LabelSize::Small)),
                    )
            }))
            .children(
                snapshot
                    .unsandboxed
                    .map(|note| Label::new(note).color(Color::Warning)),
            )
    }

    fn render_list(&self, snapshot: &Snapshot, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.theme().colors();
        let selected = self.selected.clone();
        v_flex()
            .p_1()
            .children(snapshot.rows.iter().enumerate().map(|(index, row)| {
                let is_selected = selected.as_ref() == Some(&row.selection());
                let selection = row.selection();
                let branch = if row.branch.is_empty() {
                    String::new()
                } else {
                    format!(" [{}]", branch_label(&row.branch))
                };
                v_flex()
                    .id(("run-view-row", index))
                    .px_2()
                    .py_0p5()
                    .when(is_selected, |row| row.bg(colors.element_selected))
                    .hover(|row| row.bg(colors.element_hover))
                    .on_click(cx.listener(move |this, _, _, cx| this.select(selection.clone(), cx)))
                    .child(
                        h_flex()
                            .gap_2()
                            .child(Label::new(format!("{}{branch}", row.name)))
                            .child(Label::new(row.status.label()).color(box_color(row.status)))
                            .child(
                                Label::new(format!("pass {}", row.passes.max(1)))
                                    .color(Color::Muted),
                            )
                            .child(Label::new(format_cost(row.cost_usd)).color(Color::Muted)),
                    )
                    .when_some(row.live.clone(), |row, live| {
                        row.child(Label::new(live).size(LabelSize::Small).color(Color::Muted))
                    })
            }))
    }

    fn render_graph(&self, snapshot: &Snapshot, cx: &mut Context<Self>) -> impl IntoElement {
        let graph = &snapshot.layout;
        let lanes = graph
            .nodes
            .iter()
            .map(|node| node.lane + 1)
            .max()
            .unwrap_or(1);
        let width = GRAPH_COLUMN * graph.columns.max(1) as f32;
        let height = GRAPH_ROW * lanes as f32 + GRAPH_ARC * (graph.arcs.len() as f32 + 1.0);
        let lines = graph_lines(graph);
        let line_color: Hsla = cx.theme().colors().border;
        let arc_color: Hsla = cx.theme().status().warning;
        let colors = cx.theme().colors();
        let selected = self.selected.clone();
        let boxes = graph.nodes.iter().enumerate().map(|(index, node)| {
            let origin = box_origin(node);
            let is_selected = selected.as_ref() == Some(&(node.name.clone(), node.branch.clone()));
            let selection = (node.name.clone(), node.branch.clone());
            let label = if node.passes > 1 {
                format!("{} (pass {})", node.name, node.passes)
            } else {
                node.name.clone()
            };
            let border = box_border(node.status, cx);
            v_flex()
                .id(("run-view-box", index))
                .absolute()
                .left(px(origin.0))
                .top(px(origin.1))
                .w(px(GRAPH_BOX_WIDTH))
                .h(px(GRAPH_BOX_HEIGHT))
                .px_2()
                .rounded_md()
                .border_1()
                .border_color(border)
                .bg(if is_selected {
                    colors.element_selected
                } else {
                    colors.element_background
                })
                .when(node.status.dimmed(), |element| element.opacity(0.5))
                .on_click(cx.listener(move |this, _, _, cx| this.select(selection.clone(), cx)))
                .child(Label::new(label).size(LabelSize::Small))
                .child(
                    Label::new(format!("{} {}", node.kind.label(), node.status.label()))
                        .size(LabelSize::XSmall)
                        .color(box_color(node.status)),
                )
        });
        let arc_labels = graph.arcs.iter().enumerate().filter_map(|(index, arc)| {
            let (x, _) = arc_span(graph, arc)?;
            Some(
                div()
                    .absolute()
                    .left(px(x))
                    .top(px(arc_y(graph, index) + 2.0))
                    .child(
                        Label::new(arc.label.clone())
                            .size(LabelSize::XSmall)
                            .color(Color::Warning),
                    ),
            )
        });
        let arcs: Vec<(f32, f32, f32)> = graph
            .arcs
            .iter()
            .enumerate()
            .filter_map(|(index, arc)| {
                let (from, to) = arc_span(graph, arc)?;
                Some((from, to, arc_y(graph, index)))
            })
            .collect();
        let arc_bottoms: Vec<(f32, f32)> = graph
            .arcs
            .iter()
            .filter_map(|arc| arc_ends(graph, arc))
            .collect();
        div()
            .relative()
            .w(px(width))
            .h(px(height))
            .m_2()
            .child(
                canvas(
                    |_, _, _| (),
                    move |bounds, _, window, _| {
                        let origin = bounds.origin;
                        let at = |x: f32, y: f32| point(origin.x + px(x), origin.y + px(y));
                        for (from, to) in &lines {
                            let mut path = PathBuilder::stroke(px(1.5));
                            path.move_to(at(from.0, from.1));
                            path.line_to(at(to.0, to.1));
                            if let Ok(path) = path.build() {
                                window.paint_path(path, line_color);
                            }
                        }
                        for ((from, to, y), (_, bottom)) in arcs.iter().zip(&arc_bottoms) {
                            let mut path = PathBuilder::stroke(px(1.5));
                            path.move_to(at(*from, *bottom));
                            path.line_to(at(*from, *y));
                            path.line_to(at(*to, *y));
                            path.line_to(at(*to, *bottom));
                            if let Ok(path) = path.build() {
                                window.paint_path(path, arc_color);
                            }
                        }
                    },
                )
                .absolute()
                .size_full(),
            )
            .children(boxes)
            .children(arc_labels)
    }

    fn render_gates(&self, snapshot: &Snapshot, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.theme().colors();
        v_flex()
            .gap_2()
            .p_2()
            .children(snapshot.gates.iter().enumerate().map(|(index, gate)| {
                let key = gate.key.clone();
                // A start gate asks about an exact text: it is cancelled, not revised.
                let second = if gate.start_gate {
                    let key = gate.key.clone();
                    Button::new(("run-view-cancel-gate", index), "Cancel step").on_click(
                        cx.listener(move |this, _, window, cx| {
                            let person = PersonAtKeyboard::from_action(window, cx);
                            if let Err(message) = this.cancel_gate(&key, person, cx) {
                                log::warn!("workflows: cancel gate from the run view: {message}");
                                this.toast(message, cx);
                            }
                        }),
                    )
                } else {
                    // `workflow: revise` refuses an agent-driven window itself.
                    Button::new(("run-view-revise", index), "Revise").on_click(cx.listener(
                        |this, _, window, cx| {
                            if commands::agent_drives(window, cx) {
                                this.toast(GATE_NEEDS_A_PERSON.to_string(), cx);
                                return;
                            }
                            window.dispatch_action(Box::new(workflow::Revise), cx)
                        },
                    ))
                };
                v_flex()
                    .gap_1()
                    .p_2()
                    .rounded_md()
                    .border_1()
                    .border_color(cx.theme().status().warning_border)
                    .bg(colors.surface_background)
                    .child(Label::new(format!("Gate at {}", gate.key.node)))
                    .child(Label::new(gate.question.clone()))
                    .children(gate.result.as_ref().map(|result| {
                        Label::new(result.clone())
                            .size(LabelSize::Small)
                            .color(Color::Muted)
                    }))
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                Button::new(("run-view-approve", index), "Approve")
                                    .style(ButtonStyle::Filled)
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        // Halted for an approval given in a verified window:
                                        // `workflow: approve` releases it (and refuses an
                                        // agent-driven window itself).
                                        if this.engine.refuse_deferred(&this.run, cx).is_err() {
                                            window.dispatch_action(Box::new(workflow::Approve), cx);
                                            return;
                                        }
                                        let person = PersonAtKeyboard::from_action(window, cx);
                                        if let Err(message) = this.approve_gate(&key, person, cx) {
                                            log::warn!(
                                                "workflows: approve from the run view: {message}"
                                            );
                                            this.toast(message, cx);
                                        }
                                    })),
                            )
                            .child(second),
                    )
            }))
    }

    fn render_detail(&self, snapshot: &Snapshot) -> impl IntoElement {
        let Some(detail) = &snapshot.detail else {
            return v_flex();
        };
        let section = |title: &str, text: String| {
            v_flex()
                .child(
                    Label::new(title.to_string())
                        .size(LabelSize::XSmall)
                        .color(Color::Muted),
                )
                .child(Label::new(text).size(LabelSize::Small))
        };
        let mut pane = v_flex().gap_1().p_2().child(
            Label::new(format!(
                "{} ({}, {})",
                detail.name, detail.kind, detail.status
            ))
            .size(LabelSize::Large),
        );
        if let Some(prompt) = &detail.prompt {
            pane = pane.child(section("Prompt", prompt.clone()));
        }
        if let Some(script) = &detail.script {
            pane = pane.child(section("Script", script.clone()));
        }
        if let Some(result) = &detail.result {
            pane = pane.child(section("Result", result.clone()));
        }
        if !detail.permissions.is_empty() {
            pane = pane.child(section("Permissions", detail.permissions.join("\n")));
        }
        if !detail.caps.is_empty() {
            pane = pane.child(section("Caps used", detail.caps.join(", ")));
        }
        if !detail.log.is_empty() {
            pane = pane.child(section("Log", detail.log.join("\n")));
        }
        pane
    }
}

const GRAPH_COLUMN: f32 = 190.0;
const GRAPH_ROW: f32 = 64.0;
const GRAPH_ARC: f32 = 26.0;
const GRAPH_BOX_WIDTH: f32 = 150.0;
const GRAPH_BOX_HEIGHT: f32 = 44.0;

fn box_origin(node: &LayoutNode) -> (f32, f32) {
    (
        node.column as f32 * GRAPH_COLUMN,
        node.lane as f32 * GRAPH_ROW,
    )
}

/// The segments joining boxes along forward edges: right edge of the source to the left edge of
/// the target, for every pair of boxes of the two nodes.
fn graph_lines(graph: &GraphLayout) -> Vec<((f32, f32), (f32, f32))> {
    let mut lines = Vec::new();
    for edge in &graph.edges {
        for from in graph.nodes.iter().filter(|node| node.name == edge.from) {
            for to in graph.nodes.iter().filter(|node| node.name == edge.to) {
                let (fx, fy) = box_origin(from);
                let (tx, ty) = box_origin(to);
                lines.push((
                    (fx + GRAPH_BOX_WIDTH, fy + GRAPH_BOX_HEIGHT / 2.0),
                    (tx, ty + GRAPH_BOX_HEIGHT / 2.0),
                ));
            }
        }
    }
    lines
}

/// The x of the middle of the boxes an arc leaves and enters.
fn arc_span(
    graph: &GraphLayout,
    arc: &bongos_workflow_model::layout::LayoutArc,
) -> Option<(f32, f32)> {
    let from = graph.nodes.iter().find(|node| node.name == arc.from)?;
    let to = graph.nodes.iter().find(|node| node.name == arc.to)?;
    Some((
        box_origin(from).0 + GRAPH_BOX_WIDTH / 2.0,
        box_origin(to).0 + GRAPH_BOX_WIDTH / 2.0,
    ))
}

/// The x and the bottom y of the box an arc leaves.
fn arc_ends(
    graph: &GraphLayout,
    arc: &bongos_workflow_model::layout::LayoutArc,
) -> Option<(f32, f32)> {
    let from = graph.nodes.iter().find(|node| node.name == arc.from)?;
    let (x, y) = box_origin(from);
    Some((x + GRAPH_BOX_WIDTH / 2.0, y + GRAPH_BOX_HEIGHT))
}

/// The height an arc runs at, one step lower for each arc.
fn arc_y(graph: &GraphLayout, index: usize) -> f32 {
    let lanes = graph
        .nodes
        .iter()
        .map(|node| node.lane + 1)
        .max()
        .unwrap_or(1);
    GRAPH_ROW * lanes as f32 + GRAPH_ARC * index as f32
}

fn status_color(status: RunStatus) -> Color {
    match status {
        RunStatus::Succeeded => Color::Success,
        RunStatus::Failed => Color::Error,
        RunStatus::WaitingOnYou | RunStatus::Halted => Color::Warning,
        RunStatus::Cancelled => Color::Muted,
        _ => Color::Default,
    }
}

fn box_color(status: Status) -> Color {
    match status {
        Status::Succeeded | Status::Reached => Color::Success,
        Status::Failed => Color::Error,
        Status::Waiting => Color::Warning,
        Status::Running => Color::Accent,
        Status::Pending | Status::Skipped => Color::Disabled,
    }
}

fn box_border(status: Status, cx: &App) -> Hsla {
    let theme = cx.theme();
    match status {
        Status::Succeeded | Status::Reached => theme.status().success_border,
        Status::Failed => theme.status().error_border,
        Status::Waiting => theme.status().warning_border,
        Status::Running => theme.status().info_border,
        Status::Pending | Status::Skipped => theme.colors().border_disabled,
    }
}

impl Focusable for RunView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for RunView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(snapshot) = self.snapshot.clone() else {
            return v_flex()
                .id("run-view")
                .key_context("RunView")
                .track_focus(&self.focus_handle)
                .size_full()
                .p_4()
                .child(Label::new("The run is no longer known").color(Color::Muted))
                .into_any_element();
        };
        let nodes = match self.mode {
            Mode::List => self.render_list(&snapshot, cx).into_any_element(),
            Mode::Graph => self.render_graph(&snapshot, cx).into_any_element(),
        };
        v_flex()
            .id("run-view")
            .key_context("RunView")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|this, _: &workflow::ToggleGraph, _, cx| {
                this.toggle_graph(cx);
                cx.stop_propagation();
            }))
            .on_action(cx.listener(|this, _: &menu::SelectNext, _, cx| this.select_offset(1, cx)))
            .on_action(
                cx.listener(|this, _: &menu::SelectPrevious, _, cx| this.select_offset(-1, cx)),
            )
            .size_full()
            .overflow_y_scroll()
            .child(self.render_header(&snapshot, cx))
            .child(nodes)
            .child(self.render_gates(&snapshot, cx))
            .child(self.render_consent(&snapshot, cx))
            .children((!snapshot.outcomes.is_empty()).then(|| {
                v_flex()
                    .p_2()
                    .child(Label::new("Outcomes").color(Color::Muted))
                    .children(
                        snapshot
                            .outcomes
                            .iter()
                            .map(|outcome| Label::new(outcome.clone())),
                    )
            }))
            .child(self.render_detail(&snapshot))
            .into_any_element()
    }
}

impl Item for RunView {
    type Event = ();

    fn tab_content_text(&self, _detail: usize, _cx: &App) -> SharedString {
        match &self.snapshot {
            Some(snapshot) => format!("Run: {}", snapshot.workflow).into(),
            None => "Run".into(),
        }
    }

    fn tab_icon(&self, _window: &Window, _cx: &App) -> Option<Icon> {
        Some(Icon::new(IconName::ListTree))
    }

    fn major_mode(&self, _cx: &App) -> Option<bongos_buffers_model::ModeName> {
        Some(bongos_buffers_model::ModeName::new(
            crate::surface::RUN_MODE,
        ))
    }

    fn to_item_events(_event: &(), _f: &mut dyn FnMut(ItemEvent)) {}

    fn added_to_workspace(
        &mut self,
        workspace: &mut Workspace,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
        self.workspace = Some(workspace.weak_handle());
    }
}

/// Shows `run` in the workspace: its open view when there is one, else a new item in the active
/// pane.
pub fn show(
    engine: WorkflowEngine,
    run: RunId,
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let existing = workspace
        .items_of_type::<RunView>(cx)
        .find(|view| view.read(cx).run == run);
    if let Some(view) = existing {
        view.update(cx, |view, cx| view.refresh(cx));
        workspace.activate_item(&view, true, true, window, cx);
        return;
    }
    watch_engine(cx);
    let view = cx.new(|cx| RunView::new(engine, run, cx));
    cx.default_global::<RunViews>().0.push(view.downgrade());
    workspace.add_item_to_active_pane(Box::new(view), None, true, window, cx);
}

/// Shows the run `id` in `workspace`, as `workflow: show run` shows the run in front. Says so in
/// a toast when workflows are off or the engine has no run with that id.
pub fn focus_run(
    id: &str,
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    if !WorkflowsSettings::get_global(cx).enabled {
        show_toast(workspace, OFF_MESSAGE.to_string(), cx);
        return;
    }
    let Some(engine) = WorkflowEngine::ensure(cx) else {
        return;
    };
    let known = engine.lifecycle().shown(id).is_some();
    if known {
        show(engine, id.to_string(), workspace, window, cx);
    } else {
        show_toast(workspace, no_such_run(id), cx);
    }
}

/// The run of the active run view of `workspace`, if it is showing one.
pub fn active_run(workspace: &Workspace, cx: &App) -> Option<RunId> {
    workspace
        .active_item_as::<RunView>(cx)
        .map(|view| view.read(cx).run.clone())
}

/// Registers, once, the observer that refreshes every open view when the engine publishes.
fn watch_engine<T>(cx: &mut Context<T>) {
    if cx.has_global::<RunViews>() {
        return;
    }
    crate::install_hooks(cx);
    cx.set_global(RunViews::default());
    WorkflowEngine::observe(cx, |_, cx| refresh_views(cx));
}

/// The view half of [`refresh_views`]: reads every open run view again.
pub(crate) fn refresh_open_views(cx: &mut App) {
    if !cx.has_global::<RunViews>() {
        return;
    }
    let views = std::mem::take(&mut cx.default_global::<RunViews>().0);
    let live: Vec<_> = views
        .into_iter()
        .filter(|view| view.update(cx, |view, cx| view.refresh(cx)).is_ok())
        .collect();
    cx.default_global::<RunViews>().0.extend(live);
}

pub(crate) fn register(workspace: &mut Workspace) {
    on::<workflow::ToggleGraph>(workspace, |_, workspace, _, cx| {
        match workspace.active_item_as::<RunView>(cx) {
            Some(view) => view.update(cx, |view, cx| view.toggle_graph(cx)),
            None => show_toast(workspace, "No run view is open".to_string(), cx),
        }
    });
    on_run::<workflow::ShowRun>(workspace, |engine, run, workspace, window, cx| {
        show(engine, run, workspace, window, cx);
    });
    on_run::<workflow::OpenRunWorktree>(workspace, |engine, run, workspace, window, cx| {
        let path = engine
            .lifecycle()
            .shown(&run)
            .map(|run| run.worktree().path.clone());
        match path {
            Some(path) => open_worktree(path, window, cx),
            None => show_toast(workspace, "The run has no worktree".to_string(), cx),
        }
    });
    on_run::<workflow::OpenLogs>(workspace, |engine, run, workspace, window, cx| {
        let selected = workspace
            .active_item_as::<RunView>(cx)
            .and_then(|view| view.read(cx).selected.clone());
        let Some(path) = log_target(&engine, &run, selected.as_ref()) else {
            show_toast(workspace, NO_LOG.to_string(), cx);
            return;
        };
        workspace
            .open_abs_path(
                path,
                OpenOptions {
                    visible: Some(OpenVisible::None),
                    ..OpenOptions::default()
                },
                window,
                cx,
            )
            .detach_and_log_err(cx);
    });
    on_run::<workflow::ShowRunDiff>(workspace, show_diff);
    on_run::<workflow::ToolPolicy>(workspace, show_tool_policy);
    on_run::<workflow::DumpRunView>(workspace, |engine, run, workspace, _, cx| {
        if !cfg!(debug_assertions) {
            show_toast(
                workspace,
                "The run view dump is for debug builds".to_string(),
                cx,
            );
            return;
        }
        let text = match workspace.active_item_as::<RunView>(cx) {
            Some(view) => view.read(cx).text(),
            None => match RunData::read(&engine, &run, 0, cx) {
                Some(data) => {
                    let arrival = wait_arrival::read(&engine, &run, cx);
                    Snapshot::build_with(&data, None, arrival.as_ref()).text(Mode::List)
                }
                None => "The run is no longer known".to_string(),
            },
        };
        let written = cx.background_spawn(async move { dump(paths::logs_dir(), &text) });
        cx.spawn(async move |workspace, cx| {
            let result = written.await;
            workspace
                .update(cx, |workspace, cx| {
                    let message = match result {
                        Ok(path) => format!("Wrote {}", path.display()),
                        Err(error) => format!("Could not write the run view: {error}"),
                    };
                    show_toast(workspace, message, cx)
                })
                .ok();
        })
        .detach();
    });
}

/// `workflow: tool policy`: the tool-call policy of the run in a read-only buffer
/// ([`bongos_workflow::tool_policy::report`]), read from its tries' `policy.json`, the refusals of finished tries from the ledger's rows and
/// those of running tries from `policy.jsonl`.
fn show_tool_policy(
    engine: WorkflowEngine,
    run: RunId,
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    if !WorkflowsSettings::get_global(cx).env_waits {
        show_toast(workspace, TOOL_POLICY_OFF.to_string(), cx);
        return;
    }
    let (definition, attempt, state) = {
        let lifecycle = engine.lifecycle();
        match lifecycle.shown(&run) {
            Some(shown) => (
                shown.definition().cloned(),
                Some(shown.attempt_dir()),
                Some(shown.into_state()),
            ),
            None => (None, None, None),
        }
    };
    let (Some(definition), Some(state), Some(attempt)) = (definition, state, attempt) else {
        show_toast(workspace, no_such_run(&run), cx);
        return;
    };
    let finished = bongos_workflow::tool_policy::LedgerRefusals::read(&run, cx);
    let tries = bongos_workflow::tool_policy::read_tries(&definition, &state, &attempt, &finished);
    let text = bongos_workflow::tool_policy::report(&run, &tries);
    open_report(format!("Tool policy {run}"), text, workspace, window, cx);
}

/// `workflow: show run diff`: `git diff <task branch>...<run branch>` in a read-only buffer.
fn show_diff(
    engine: WorkflowEngine,
    run: RunId,
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let (worktree, task_branch) = {
        let lifecycle = engine.lifecycle();
        match lifecycle.shown(&run) {
            Some(shown) => (
                Some(shown.worktree().clone()),
                shown.task_checkout().branch.clone(),
            ),
            None => (None, None),
        }
    };
    let (Some(worktree), Some(task_branch)) = (worktree, task_branch) else {
        show_toast(
            workspace,
            "The run has no branch to compare with its task".to_string(),
            cx,
        );
        return;
    };
    let range = format!("{task_branch}...{}", worktree.branch);
    let title = format!("Run diff {range}");
    let output = cx.background_spawn(async move {
        // The run tree is job-written: git gets the recorded git directory and, from `SafeGit`,
        // no external diff, text conversion or driver a job's config or attributes could name.
        Git::new("git")
            .run_at(worktree.at(), &["diff", "--no-color", &range])
            .await
    });
    cx.spawn_in(window, async move |workspace, cx| {
        let result = output.await;
        workspace
            .update_in(cx, |workspace, window, cx| match result {
                Ok(diff) if diff.is_empty() => {
                    show_toast(workspace, "The run changed nothing yet".to_string(), cx)
                }
                Ok(diff) => open_report(title, diff, workspace, window, cx),
                Err(error) => show_toast(workspace, format!("git diff failed: {error}"), cx),
            })
            .ok();
    })
    .detach();
}

/// Opens the run view of a focused task's active run in the window's active workspace. Does
/// nothing while no run is active, and while no window is.
fn open_for_focus(engine: &WorkflowEngine, task: &str, cx: &mut App) {
    let Some(run) = run_to_show(engine, Some(task)) else {
        return;
    };
    let Some(window) = cx
        .active_window()
        .and_then(|window| window.downcast::<MultiWorkspace>())
    else {
        return;
    };
    let engine = engine.clone();
    // `task: focus` records the focus once the window switched to the task's workspace, so the
    // active workspace is the one to show the run in; the update runs after the focus update.
    cx.defer(move |cx| {
        window
            .update(cx, |multi, window, cx| {
                let workspace = multi.workspace().clone();
                workspace.update(cx, |workspace, cx| show(engine, run, workspace, window, cx));
            })
            .ok();
    });
}

/// The view half of [`bongos_workflow::run_view::observe_focus`]: opens the run view of the task that gets
/// the focus.
pub(crate) fn watch_focus(engine: &WorkflowEngine, cx: &mut App) {
    let Some(focus) = Focus::global(cx) else {
        return;
    };
    let engine = engine.clone();
    let last = std::rc::Rc::new(std::cell::RefCell::new(None::<String>));
    cx.observe(&focus, move |focus, cx| {
        let task = focus.read(cx).task_id().map(str::to_string);
        if *last.borrow() == task {
            return;
        }
        *last.borrow_mut() = task.clone();
        if let Some(task) = task {
            open_for_focus(&engine, &task, cx);
        }
    })
    .detach();
}
