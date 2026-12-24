//! Focus mode: one box of a diagram with its code and its note side by side.
//!
//! `diagram: focus` (RET, or a double click on a box) on the selected box of the canvas records
//! the workspace's active pane, the canvas pane and the sizes of the split that holds it, then
//! splits the canvas pane twice with [`bongos_window::split_pane`]: the code pane on the left and
//! the note pane on the right of it. The canvas pane narrows and its tab shows the strip (the
//! box and its neighbors) instead of the whole canvas; `diagram: toggle strip` (`s`) switches.
//!
//! The code pane opens the box's bound file with the bound rows highlighted, editable. A stale
//! binding, a box bound to no code, or a file that cannot be opened shows the last known text of
//! the binding (its snippet) under a banner that says why and offers `diagram: rebind` (`b`); the
//! note pane opens anyway. The note pane opens the box's note (its `bongos.note`, else
//! `notes/<slug>/<box id>.md`). A box with no note gets an empty editor and no file: the note is
//! written by `diagram: add note` on the first keystroke there, and what was typed goes into it.
//!
//! `diagram: focus next` and `previous` (`]`, `[`) move along the diagram's primary flow, `focus
//! parent` and `child` (`^`, `v`) along its groups; both panes follow, reusing an editor of the
//! same file. `diagram: exit focus` (`Esc`) closes only the two panes focus mode made and only the
//! clean tabs it put in them: a tab with unsaved changes, or one the user opened there, is moved
//! to the pane that was active on entry (or, when no other pane is left, the code pane stays). A
//! double click enters on the diagram clicked, even when its pane is not the active one. The
//! canvas pane gets its size back and keeps the last box selected. The shares of the three panes
//! and whether the strip shows are written to the task's view state in one write, and restored on
//! the next entry. Each workspace (window) has its own focus mode.

use std::any::Any;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use bongos_diagram_model::nav;
use bongos_diagram_model::{BindingState, Diagram, Node};
use editor::scroll::Autoscroll;
use editor::{Editor, EditorEvent, RowHighlightOptions, SelectionEffects};
use gpui::{
    App, AppContext as _, Context, Entity, EntityId, EventEmitter, FocusHandle, Focusable, Global,
    SharedString, Subscription, Task, WeakEntity, Window, div, prelude::*,
};
use language::Buffer;
use project::{Project, ProjectPath};
use text::Point as TextPoint;
use theme::ActiveTheme as _;
use util::rel_path::RelPath;
use workspace::item::{Item, ItemHandle};
use workspace::{Pane, SplitDirection, Workspace};

use crate::actions::{
    ExitFocus, Focus, FocusChild, FocusNext, FocusParent, FocusPrevious, ToggleStrip, show_toast,
};
use crate::notes::{self, Target};
use crate::view::DiagramView;
use crate::view_state;

/// The actions of focus mode, by name.
pub const FOCUS_ACTIONS: &[&str] = &[
    "diagram::Focus",
    "diagram::FocusNext",
    "diagram::FocusPrevious",
    "diagram::FocusParent",
    "diagram::FocusChild",
    "diagram::ToggleStrip",
    "diagram::ExitFocus",
];

/// What the echo area says when a focus command needs a selected box.
pub const SELECT_FIRST: &str = "Select a box first";
/// What the echo area says when focus is asked for away from a diagram.
pub const NO_CANVAS: &str = "No diagram in this pane";
/// What the echo area says when a focus command runs outside focus mode.
pub const NOT_FOCUSED: &str = "Not in focus mode";
/// The banner of a box bound to no code.
pub const UNBOUND: &str = "This box is not bound to code";

/// The type the rows of the bound range are highlighted under in the code pane.
pub enum FocusRows {}

/// Where a focus command moves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FocusMove {
    /// The next box of the primary flow (`]`).
    Next,
    /// The previous box of the primary flow (`[`).
    Previous,
    /// The group the box is in (`^`).
    Parent,
    /// The first box in the group (`v`).
    Child,
}

/// Where `step` goes from `current`; `None` when it goes nowhere.
pub fn moved(diagram: &Diagram, current: &str, step: FocusMove) -> Option<String> {
    match step {
        FocusMove::Next | FocusMove::Previous => {
            let flow = nav::primary_flow(diagram);
            let index = flow.iter().position(|id| id == current)?;
            let next = if step == FocusMove::Next {
                index.checked_add(1)
            } else {
                index.checked_sub(1)
            };
            flow.get(next?).cloned()
        }
        FocusMove::Parent => nav::parent(diagram, current),
        FocusMove::Child => nav::first_child(diagram, current),
    }
}

/// What a box of the strip is to the box in focus.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StripRole {
    Parent,
    Previous,
    Current,
    Next,
    Child,
}

/// One box of the strip.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StripEntry {
    pub id: String,
    pub title: String,
    pub role: StripRole,
}

/// The strip of `current`: its group, the boxes before and after it on the primary flow, itself,
/// and its first child, each that exists.
pub fn strip(diagram: &Diagram, current: &str) -> Vec<StripEntry> {
    let entry = |id: String, role| StripEntry {
        title: crate::select::title_of(diagram, &id),
        id,
        role,
    };
    let mut entries = Vec::new();
    if let Some(parent) = nav::parent(diagram, current) {
        entries.push(entry(parent, StripRole::Parent));
    }
    if let Some(previous) = moved(diagram, current, FocusMove::Previous) {
        entries.push(entry(previous, StripRole::Previous));
    }
    entries.push(entry(current.to_string(), StripRole::Current));
    if let Some(next) = moved(diagram, current, FocusMove::Next) {
        entries.push(entry(next, StripRole::Next));
    }
    if let Some(child) = nav::first_child(diagram, current) {
        entries.push(entry(child, StripRole::Child));
    }
    entries
}

/// What the code pane shows for a box.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CodeTarget {
    /// The bound file, rows `start` to `end` (1-based, inclusive). `snippet` is shown when the
    /// file cannot be opened.
    File {
        path: String,
        start: u32,
        end: u32,
        snippet: Vec<String>,
    },
    /// No file: a banner saying why over the last known text.
    Banner { reason: String, text: String },
}

/// What the code pane shows for `node`.
pub fn code_target(node: &Node) -> CodeTarget {
    let Some(code) = node.bongos.as_ref().and_then(|meta| meta.code.as_ref()) else {
        return CodeTarget::Banner {
            reason: UNBOUND.to_string(),
            text: String::new(),
        };
    };
    let snippet = code.snippet().to_vec();
    if code.state() == BindingState::Stale {
        return CodeTarget::Banner {
            reason: format!(
                "The binding to {}:{}-{} is stale: the code was not found again",
                code.path, code.start_line, code.end_line
            ),
            text: snippet.join("\n"),
        };
    }
    CodeTarget::File {
        path: code.path.clone(),
        start: code.start_line.max(1),
        end: code.end_line.max(code.start_line).max(1),
        snippet,
    }
}

/// The shares of three flexes, summing to 1.
pub fn shares(flexes: [f32; 3]) -> Option<[f64; 3]> {
    let sum: f64 = flexes.iter().map(|flex| f64::from(*flex)).sum();
    (sum.is_finite() && sum > 0.0).then(|| flexes.map(|flex| f64::from(flex) / sum))
}

/// The banner of the code pane, over the last known text of the binding.
pub struct FocusBanner {
    reason: String,
    text: String,
    focus_handle: FocusHandle,
}

impl FocusBanner {
    pub fn reason(&self) -> &str {
        &self.reason
    }

    pub fn text(&self) -> &str {
        &self.text
    }
}

impl EventEmitter<()> for FocusBanner {}

impl Focusable for FocusBanner {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for FocusBanner {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.theme().colors();
        let status = cx.theme().status();
        div()
            .key_context("DiagramFocusBanner")
            .track_focus(&self.focus_handle)
            .size_full()
            .flex()
            .flex_col()
            .bg(colors.editor_background)
            .child(
                div()
                    .px_2()
                    .py_1()
                    .bg(status.warning_background)
                    .text_color(status.warning)
                    .text_sm()
                    .child(format!("{}. Press b to rebind.", self.reason)),
            )
            .child(
                div()
                    .p_2()
                    .text_color(colors.text_muted)
                    .font_family(theme::theme_settings(cx).buffer_font(cx).family.clone())
                    .children(
                        self.text
                            .lines()
                            .map(|line| div().child(SharedString::from(line.to_string()))),
                    ),
            )
    }
}

impl Item for FocusBanner {
    type Event = ();

    fn major_mode(&self, _: &gpui::App) -> Option<bongos_buffers_model::ModeName> {
        Some(bongos_buffers_model::ModeName::new("focus-banner-mode"))
    }

    fn tab_content_text(&self, _detail: usize, _cx: &App) -> SharedString {
        "Code".into()
    }
}

/// What focus mode put in the code pane.
enum CodeItem {
    Editor(Entity<Editor>),
    Banner(Entity<FocusBanner>),
}

/// What focus mode put in the note pane.
enum NoteItem {
    Editor {
        editor: Entity<Editor>,
        key: String,
    },
    /// An empty editor of no file: the first keystroke writes the note.
    Placeholder {
        editor: Entity<Editor>,
        creating: bool,
        /// The note's path once it is written, so a failed open retries only the open.
        written: Option<String>,
        _edits: Subscription,
    },
}

struct FocusSession {
    view: WeakEntity<DiagramView>,
    canvas_pane: WeakEntity<Pane>,
    previous_pane: WeakEntity<Pane>,
    code_pane: WeakEntity<Pane>,
    note_pane: WeakEntity<Pane>,
    /// The flexes of the split that held the canvas pane on entry.
    saved_flexes: Option<Vec<f32>>,
    state_file: PathBuf,
    strip_shown: bool,
    box_id: String,
    /// Counts the boxes shown, so a slow open for a box left already is dropped.
    generation: u64,
    code: Option<CodeItem>,
    note: Option<NoteItem>,
    /// The tabs focus mode put in its two panes; only these are ever closed by it.
    added: HashSet<EntityId>,
}

#[derive(Default)]
struct FocusSessions {
    sessions: HashMap<EntityId, FocusSession>,
    entering: HashSet<EntityId>,
}

impl Global for FocusSessions {}

fn session_of(cx: &App, workspace: EntityId) -> Option<&FocusSession> {
    cx.try_global::<FocusSessions>()?.sessions.get(&workspace)
}

fn session_mut(cx: &mut App, workspace: EntityId) -> Option<&mut FocusSession> {
    cx.default_global::<FocusSessions>()
        .sessions
        .get_mut(&workspace)
}

/// Focus mode of a workspace, as tests and other parts see it.
pub struct FocusInfo {
    pub canvas_pane: Option<Entity<Pane>>,
    pub previous_pane: Option<Entity<Pane>>,
    pub code_pane: Option<Entity<Pane>>,
    pub note_pane: Option<Entity<Pane>>,
    pub box_id: String,
    pub strip_shown: bool,
    /// The editor of the bound file, when it opened.
    pub code_editor: Option<Entity<Editor>>,
    /// The banner shown instead, and why.
    pub banner: Option<Entity<FocusBanner>>,
    /// The editor of the note, and the note's path in the task.
    pub note_editor: Option<(Entity<Editor>, String)>,
    /// The empty editor shown while the box has no note.
    pub note_placeholder: Option<Entity<Editor>>,
}

/// Focus mode of `workspace`, `None` outside it.
pub fn info(workspace: &Entity<Workspace>, cx: &App) -> Option<FocusInfo> {
    let session = session_of(cx, workspace.entity_id())?;
    let (code_editor, banner) = match &session.code {
        Some(CodeItem::Editor(editor)) => (Some(editor.clone()), None),
        Some(CodeItem::Banner(banner)) => (None, Some(banner.clone())),
        None => (None, None),
    };
    let (note_editor, note_placeholder) = match &session.note {
        Some(NoteItem::Editor { editor, key }) => (Some((editor.clone(), key.clone())), None),
        Some(NoteItem::Placeholder { editor, .. }) => (None, Some(editor.clone())),
        None => (None, None),
    };
    Some(FocusInfo {
        canvas_pane: session.canvas_pane.upgrade(),
        previous_pane: session.previous_pane.upgrade(),
        code_pane: session.code_pane.upgrade(),
        note_pane: session.note_pane.upgrade(),
        box_id: session.box_id.clone(),
        strip_shown: session.strip_shown,
        code_editor,
        banner,
        note_editor,
        note_placeholder,
    })
}

/// Runs the focus action `action` on `workspace`; false when it is not one.
pub(crate) fn handle(
    workspace: &mut Workspace,
    action: &dyn Any,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> bool {
    if action.is::<Focus>() {
        enter(workspace, window, cx);
    } else if let Some(action) = action.downcast_ref::<FocusNext>() {
        step(workspace, FocusMove::Next, action.count, window, cx);
    } else if let Some(action) = action.downcast_ref::<FocusPrevious>() {
        step(workspace, FocusMove::Previous, action.count, window, cx);
    } else if let Some(action) = action.downcast_ref::<FocusParent>() {
        step(workspace, FocusMove::Parent, action.count, window, cx);
    } else if let Some(action) = action.downcast_ref::<FocusChild>() {
        step(workspace, FocusMove::Child, action.count, window, cx);
    } else if action.is::<ToggleStrip>() {
        toggle_strip(workspace, cx);
    } else if action.is::<ExitFocus>() {
        exit(workspace, window, cx);
    } else {
        return false;
    }
    true
}

/// `diagram: focus`: enters focus mode on the selected box of the diagram in the active pane. In
/// focus mode it moves both panes to the box selected on the canvas.
pub fn enter(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    enter_on(workspace, None, window, cx);
}

/// `diagram: focus` on the diagram `clicked` (a double click on one of its boxes), wherever its
/// pane is, or with `None` on the diagram in the active pane.
pub fn enter_on(
    workspace: &mut Workspace,
    clicked: Option<Entity<DiagramView>>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let workspace_id = cx.entity_id();
    if let Some(session) = session_of(cx, workspace_id) {
        let view = session.view.upgrade();
        if clicked.is_some() && clicked != view {
            // A double click on another diagram while one is in focus.
            return;
        }
        let selected = view.and_then(|view| view.read(cx).selected().map(str::to_string));
        match selected {
            Some(id) => show_box(workspace, id, window, cx),
            None => show_toast(workspace, SELECT_FIRST.to_string(), cx),
        }
        return;
    }
    if cx
        .default_global::<FocusSessions>()
        .entering
        .contains(&workspace_id)
    {
        return;
    }
    let clicked_none = clicked.is_none();
    let found = match clicked {
        Some(view) => workspace.pane_for(&view).map(|pane| (pane, view)),
        None => {
            let canvas = workspace.active_pane().clone();
            let view = canvas
                .read(cx)
                .active_item()
                .and_then(|item| item.downcast::<DiagramView>());
            view.map(|view| (canvas, view))
        }
    };
    let Some((canvas, view)) = found else {
        show_toast(workspace, NO_CANVAS.to_string(), cx);
        return;
    };
    // RET in a review opens the box by the click mode. A double click (`clicked` is `Some`) does
    // not come here: in a review its first click has already opened the box and the second one
    // enters focus mode on it.
    if clicked_none && crate::review_clicks::in_review(&view.read(cx).row().task_id, cx) {
        view.update(cx, |view, cx| view.open_selected(None, window, cx));
        return;
    }
    let Some(id) = view.read(cx).selected().map(str::to_string) else {
        show_toast(workspace, SELECT_FIRST.to_string(), cx);
        return;
    };
    let state_file = view.read(cx).state_file(cx);
    let saved_flexes = bongos_window::split_flexes(workspace, &canvas)
        .map(|members| members.into_iter().map(|(_, flex)| flex).collect());
    cx.default_global::<FocusSessions>()
        .entering
        .insert(workspace_id);
    let read = cx.background_spawn({
        let path = state_file.clone();
        async move { view_state::read_focus(&path) }
    });
    cx.spawn_in(window, async move |this, cx| {
        let saved = read.await;
        let code = this
            .update_in(cx, |workspace, window, cx| {
                bongos_window::split_pane(
                    workspace,
                    canvas.clone(),
                    SplitDirection::Right,
                    true,
                    window,
                    cx,
                )
            })
            .ok();
        let code = match code {
            Some(code) => code.await,
            None => None,
        };
        let note = match &code {
            Some(code) => this
                .update_in(cx, |workspace, window, cx| {
                    bongos_window::split_pane(
                        workspace,
                        code.clone(),
                        SplitDirection::Right,
                        true,
                        window,
                        cx,
                    )
                })
                .ok(),
            None => None,
        };
        let note = match note {
            Some(note) => note.await,
            None => None,
        };
        this.update_in(cx, |workspace, window, cx| {
            cx.default_global::<FocusSessions>()
                .entering
                .remove(&workspace_id);
            let (Some(code), Some(note)) = (code.clone(), note) else {
                // A pane left the center meanwhile: take back what was made.
                if let Some(code) = code {
                    remove_items(&code, window, cx);
                    let centers = workspace.center_panes();
                    let into = if centers.contains(&canvas) {
                        Some(canvas.clone())
                    } else {
                        centers.into_iter().find(|pane| *pane != code)
                    };
                    if let Some(into) = into {
                        workspace
                            .close_pane_keeping_tabs(&code, &into, window, cx)
                            .ok();
                    }
                }
                return;
            };
            remove_items(&code, window, cx);
            remove_items(&note, window, cx);
            let proportions = saved.proportions();
            apply_proportions(workspace, &canvas, &code, &note, proportions, cx);
            let session = FocusSession {
                view: view.downgrade(),
                canvas_pane: canvas.downgrade(),
                previous_pane: canvas.downgrade(),
                code_pane: code.downgrade(),
                note_pane: note.downgrade(),
                saved_flexes,
                state_file,
                strip_shown: saved.strip_shown,
                box_id: id.clone(),
                generation: 0,
                code: None,
                note: None,
                added: HashSet::new(),
            };
            cx.default_global::<FocusSessions>()
                .sessions
                .insert(workspace_id, session);
            let strip_shown = saved.strip_shown;
            view.update(cx, |view, cx| view.set_focus_strip(Some(strip_shown), cx));
            show_box(workspace, id, window, cx);
            // The diagram tab itself takes the keys, not its pane: after the two splits, focusing
            // the canvas pane could leave the keys on the bare pane, where the canvas keys (`n`,
            // `]`, ...) do nothing.
            window.focus(&view.focus_handle(cx), cx);
        })
        .ok();
    })
    .detach();
}

/// Takes every tab out of `pane`, which focus mode just made: the clones a split puts there.
fn remove_items(pane: &Entity<Pane>, window: &mut Window, cx: &mut App) {
    let ids: Vec<EntityId> = pane.read(cx).items().map(|item| item.item_id()).collect();
    pane.update(cx, |pane, cx| {
        for id in ids {
            pane.remove_item(id, false, false, window, cx);
        }
    });
}

/// Gives the canvas, code and note panes `proportions` of what the three have together.
fn apply_proportions(
    workspace: &mut Workspace,
    canvas: &Entity<Pane>,
    code: &Entity<Pane>,
    note: &Entity<Pane>,
    proportions: [f64; 3],
    cx: &mut Context<Workspace>,
) {
    let Some(members) = bongos_window::split_flexes(workspace, canvas) else {
        return;
    };
    let ids = [canvas.entity_id(), code.entity_id(), note.entity_id()];
    let positions: Vec<usize> = ids
        .iter()
        .filter_map(|id| members.iter().position(|(pane, _)| *pane == Some(*id)))
        .collect();
    if positions.len() != 3 {
        return;
    }
    let total: f32 = positions.iter().map(|&index| members[index].1).sum();
    let mut flexes: Vec<f32> = members.iter().map(|(_, flex)| *flex).collect();
    for (&index, share) in positions.iter().zip(proportions) {
        flexes[index] = total * share as f32;
    }
    bongos_window::set_split_flexes(workspace, canvas, &flexes, cx);
}

/// The shares of the canvas, code and note panes now; `None` when they are no longer side by
/// side in one split.
fn current_proportions(
    workspace: &Workspace,
    canvas: &Entity<Pane>,
    code: &Entity<Pane>,
    note: &Entity<Pane>,
) -> Option<[f64; 3]> {
    let members = bongos_window::split_flexes(workspace, canvas)?;
    let flex_of = |pane: &Entity<Pane>| {
        members
            .iter()
            .find(|(id, _)| *id == Some(pane.entity_id()))
            .map(|(_, flex)| *flex)
    };
    shares([flex_of(canvas)?, flex_of(code)?, flex_of(note)?])
}

/// `]`, `[`, `^` and `v`: moves focus mode `count` boxes that way.
fn step(
    workspace: &mut Workspace,
    direction: FocusMove,
    count: Option<u32>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let workspace_id = cx.entity_id();
    let Some(session) = session_of(cx, workspace_id) else {
        show_toast(workspace, NOT_FOCUSED.to_string(), cx);
        return;
    };
    let Some(diagram) = session
        .view
        .upgrade()
        .and_then(|view| view.read(cx).shown().cloned())
    else {
        return;
    };
    let mut current = session.box_id.clone();
    for _ in 0..count.unwrap_or(1).max(1) {
        match moved(&diagram, &current, direction) {
            Some(next) => current = next,
            None => break,
        }
    }
    if current != session.box_id {
        show_box(workspace, current, window, cx);
    }
}

/// `s`: shows the strip in the canvas pane, or the whole canvas.
fn toggle_strip(workspace: &mut Workspace, cx: &mut Context<Workspace>) {
    let workspace_id = cx.entity_id();
    let Some(session) = session_mut(cx, workspace_id) else {
        show_toast(workspace, NOT_FOCUSED.to_string(), cx);
        return;
    };
    session.strip_shown = !session.strip_shown;
    let (view, shown) = (session.view.clone(), session.strip_shown);
    view.update(cx, |view, cx| view.set_focus_strip(Some(shown), cx))
        .ok();
}

/// The bound file `path` in the project, in the first visible worktree that has it.
pub(crate) fn project_path_of(
    project: &Entity<Project>,
    path: &str,
    cx: &App,
) -> Option<ProjectPath> {
    let relative = RelPath::unix(path).ok()?;
    let project = project.read(cx);
    let worktree = project
        .visible_worktrees(cx)
        .find(|worktree| worktree.read(cx).entry_for_path(relative).is_some())?;
    Some(ProjectPath {
        worktree_id: worktree.read(cx).id(),
        path: relative.into_arc(),
    })
}

/// What the code pane gets once opened.
enum CodeShown {
    File {
        buffer: Entity<Buffer>,
        start: u32,
        end: u32,
    },
    Banner {
        reason: String,
        text: String,
    },
}

/// What the note pane gets once opened.
enum NoteShown {
    File { buffer: Entity<Buffer>, key: String },
    Placeholder,
}

/// Shows the box `id` in both panes and selects it on the canvas.
fn show_box(
    workspace: &mut Workspace,
    id: String,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let workspace_id = cx.entity_id();
    let project = workspace.project().clone();
    let Some(session) = session_mut(cx, workspace_id) else {
        return;
    };
    session.generation += 1;
    session.box_id = id.clone();
    let generation = session.generation;
    let Some(view) = session.view.upgrade() else {
        return;
    };
    view.update(cx, |view, cx| view.select_box(Some(id.clone()), true, cx));
    let (diagram, task_dir, slug) = {
        let view = view.read(cx);
        (
            view.shown().cloned(),
            view.task_dir().clone(),
            view.row().slug,
        )
    };
    let Some(node) = diagram
        .as_deref()
        .and_then(|diagram| diagram.nodes.iter().find(|node| node.id == id))
        .cloned()
    else {
        return;
    };
    let code: Task<CodeShown> = match code_target(&node) {
        CodeTarget::Banner { reason, text } => Task::ready(CodeShown::Banner { reason, text }),
        CodeTarget::File {
            path,
            start,
            end,
            snippet,
        } => {
            let text = snippet.join("\n");
            match project_path_of(&project, &path, cx) {
                None => Task::ready(CodeShown::Banner {
                    reason: format!("Could not open {path}: it is not in the project"),
                    text,
                }),
                Some(project_path) => {
                    let open =
                        project.update(cx, |project, cx| project.open_buffer(project_path, cx));
                    cx.background_spawn(async move {
                        match open.await {
                            Ok(buffer) => CodeShown::File { buffer, start, end },
                            Err(error) => CodeShown::Banner {
                                reason: format!("Could not open {path}: {error}"),
                                text,
                            },
                        }
                    })
                }
            }
        }
    };
    let note: Task<NoteShown> = match notes::target_of(&task_dir, &slug, &node) {
        Target::New(_) => Task::ready(NoteShown::Placeholder),
        Target::Existing(key) => match notes::note_file(&task_dir, &key) {
            None => Task::ready(NoteShown::Placeholder),
            Some(file) => {
                let open = project.update(cx, |project, cx| project.open_local_buffer(file, cx));
                cx.background_spawn(async move {
                    match open.await {
                        Ok(buffer) => NoteShown::File { buffer, key },
                        Err(error) => {
                            log::warn!("could not open the note {key}: {error}");
                            NoteShown::Placeholder
                        }
                    }
                })
            }
        },
    };
    cx.spawn_in(window, async move |this, cx| {
        let (code, note) = (code.await, note.await);
        this.update_in(cx, |workspace, window, cx| {
            if session_of(cx, workspace_id).is_none_or(|session| session.generation != generation) {
                return;
            }
            show_code(workspace, code, window, cx);
            show_note(workspace, note, window, cx);
        })
        .ok();
    })
    .detach();
}

/// The editor of `buffer` in `pane`, when there is one.
fn editor_of(pane: &Entity<Pane>, buffer: &Entity<Buffer>, cx: &App) -> Option<Entity<Editor>> {
    pane.read(cx)
        .items()
        .filter_map(|item| item.downcast::<Editor>())
        .find(|editor| editor.read(cx).buffer().read(cx).as_singleton().as_ref() == Some(buffer))
}

/// Takes `item` out of `pane` when focus mode put it there, unless it has unsaved changes, which
/// keep it there as a tab. A tab the user opened stays.
fn drop_unless_dirty(
    workspace_id: EntityId,
    pane: &Entity<Pane>,
    item: &dyn ItemHandle,
    window: &mut Window,
    cx: &mut App,
) {
    let id = item.item_id();
    let added = session_of(cx, workspace_id).is_some_and(|session| session.added.contains(&id));
    if !added || item.is_dirty(cx) {
        return;
    }
    if let Some(session) = session_mut(cx, workspace_id) {
        session.added.remove(&id);
    }
    pane.update(cx, |pane, cx| {
        pane.remove_item(id, false, false, window, cx)
    });
}

/// Notes `id` as a tab focus mode put in one of its panes.
fn mark_added(workspace_id: EntityId, id: Option<EntityId>, cx: &mut App) {
    if let (Some(id), Some(session)) = (id, session_mut(cx, workspace_id)) {
        session.added.insert(id);
    }
}

fn show_code(
    workspace: &mut Workspace,
    shown: CodeShown,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let workspace_id = cx.entity_id();
    let project = workspace.project().clone();
    let Some(session) = session_mut(cx, workspace_id) else {
        return;
    };
    let Some(pane) = session.code_pane.upgrade() else {
        return;
    };
    let old = session.code.take();
    let mut added = None;
    let new = match shown {
        CodeShown::File { buffer, start, end } => {
            let editor = match editor_of(&pane, &buffer, cx) {
                Some(editor) => editor,
                None => {
                    let editor =
                        cx.new(|cx| Editor::for_buffer(buffer.clone(), Some(project), window, cx));
                    pane.update(cx, |pane, cx| {
                        pane.add_item(Box::new(editor.clone()), false, false, None, window, cx)
                    });
                    added = Some(editor.entity_id());
                    editor
                }
            };
            activate(&pane, &editor, window, cx);
            show_rows(&editor, start, end, window, cx);
            CodeItem::Editor(editor)
        }
        CodeShown::Banner { reason, text } => {
            let banner = cx.new(|cx| FocusBanner {
                reason,
                text,
                focus_handle: cx.focus_handle(),
            });
            pane.update(cx, |pane, cx| {
                pane.add_item(Box::new(banner.clone()), false, false, None, window, cx)
            });
            added = Some(banner.entity_id());
            CodeItem::Banner(banner)
        }
    };
    mark_added(workspace_id, added, cx);
    match (old, &new) {
        (Some(CodeItem::Editor(old)), CodeItem::Editor(new)) if old == *new => {}
        (Some(CodeItem::Editor(old)), _) => {
            drop_unless_dirty(workspace_id, &pane, &old, window, cx)
        }
        (Some(CodeItem::Banner(old)), _) => {
            drop_unless_dirty(workspace_id, &pane, &old, window, cx)
        }
        (None, _) => {}
    }
    if let Some(session) = session_mut(cx, workspace_id) {
        session.code = Some(new);
    }
    cx.notify();
}

/// Makes `item` the shown tab of `pane` without taking focus.
fn activate(pane: &Entity<Pane>, item: &Entity<impl Item>, window: &mut Window, cx: &mut App) {
    let item: Box<dyn ItemHandle> = Box::new(item.clone());
    pane.update(cx, |pane, cx| {
        if let Some(index) = pane.index_for_item(item.as_ref()) {
            pane.activate_item(index, false, false, window, cx);
        }
    });
}

/// Highlights rows `start` to `end` (1-based, inclusive) of `editor` and puts the cursor on the
/// first, in view.
pub(crate) fn show_rows(
    editor: &Entity<Editor>,
    start: u32,
    end: u32,
    window: &mut Window,
    cx: &mut App,
) {
    editor.update(cx, |editor, cx| {
        let snapshot = editor.buffer().read(cx).snapshot(cx);
        let max = snapshot.max_point();
        let first = TextPoint::new(start - 1, 0).min(max);
        let after = TextPoint::new(end, 0).min(max);
        let range = snapshot.anchor_before(first)..snapshot.anchor_after(after);
        editor.clear_row_highlights::<FocusRows>();
        editor.highlight_rows::<FocusRows>(
            range,
            |cx| cx.theme().colors().editor_highlighted_line_background,
            RowHighlightOptions::default(),
            cx,
        );
        editor.change_selections(
            SelectionEffects::scroll(Autoscroll::center()),
            window,
            cx,
            |selections| selections.select_ranges([first..first]),
        );
    });
}

fn show_note(
    workspace: &mut Workspace,
    shown: NoteShown,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let workspace_id = cx.entity_id();
    let project = workspace.project().clone();
    let Some(session) = session_mut(cx, workspace_id) else {
        return;
    };
    let Some(pane) = session.note_pane.upgrade() else {
        return;
    };
    let old = session.note.take();
    let mut added = None;
    let new = match shown {
        NoteShown::File { buffer, key } => {
            let editor = match editor_of(&pane, &buffer, cx) {
                Some(editor) => editor,
                None => {
                    let editor =
                        cx.new(|cx| Editor::for_buffer(buffer.clone(), Some(project), window, cx));
                    pane.update(cx, |pane, cx| {
                        pane.add_item(Box::new(editor.clone()), false, false, None, window, cx)
                    });
                    added = Some(editor.entity_id());
                    editor
                }
            };
            activate(&pane, &editor, window, cx);
            NoteItem::Editor { editor, key }
        }
        NoteShown::Placeholder => {
            let buffer = project.update(cx, |project, cx| {
                project.create_local_buffer("", None, false, cx)
            });
            let editor = cx.new(|cx| {
                let mut editor = Editor::for_buffer(buffer, Some(project), window, cx);
                editor.set_placeholder_text("No note yet. Type to start one.", window, cx);
                editor
            });
            pane.update(cx, |pane, cx| {
                pane.add_item(Box::new(editor.clone()), false, false, None, window, cx)
            });
            added = Some(editor.entity_id());
            let edits = cx.subscribe_in(
                &editor,
                window,
                |workspace, editor, event: &EditorEvent, window, cx| {
                    if matches!(event, EditorEvent::Edited { .. }) {
                        create_note(workspace, editor, window, cx);
                    }
                },
            );
            NoteItem::Placeholder {
                editor,
                creating: false,
                written: None,
                _edits: edits,
            }
        }
    };
    mark_added(workspace_id, added, cx);
    match old {
        Some(NoteItem::Editor { editor, .. }) => {
            if !matches!(&new, NoteItem::Editor { editor: new, .. } if *new == editor) {
                drop_unless_dirty(workspace_id, &pane, &editor, window, cx);
            }
        }
        Some(NoteItem::Placeholder { editor, .. }) => {
            drop_unless_dirty(workspace_id, &pane, &editor, window, cx)
        }
        None => {}
    }
    if let Some(session) = session_mut(cx, workspace_id) {
        session.note = Some(new);
    }
    cx.notify();
}

/// The first keystroke in the empty note editor: writes the box's note through `diagram: add
/// note`, then opens it in place of the empty editor with what was typed added at its end.
fn create_note(
    workspace: &mut Workspace,
    placeholder: &Entity<Editor>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let workspace_id = cx.entity_id();
    let project = workspace.project().clone();
    let Some(session) = session_mut(cx, workspace_id) else {
        return;
    };
    let Some(NoteItem::Placeholder {
        editor,
        creating,
        written,
        ..
    }) = &mut session.note
    else {
        return;
    };
    if editor != placeholder || *creating {
        return;
    }
    *creating = true;
    let written = written.clone();
    let (Some(view), Some(pane)) = (session.view.upgrade(), session.note_pane.upgrade()) else {
        return;
    };
    let (box_id, generation) = (session.box_id.clone(), session.generation);
    let placeholder = placeholder.clone();
    let write = match written {
        // The note is written already; only its open failed.
        Some(key) => Task::ready(Some(key)),
        None => view.update(cx, |view, cx| {
            if view.selected() != Some(box_id.as_str()) {
                view.select_box(Some(box_id.clone()), false, cx);
            }
            view.write_note(false, window, cx)
        }),
    };
    let task_dir = view.read(cx).task_dir().clone();
    cx.spawn_in(window, async move |this, cx| {
        let key = write.await;
        let buffer = match &key {
            Some(key) => {
                let open = notes::note_file(&task_dir, key).and_then(|file| {
                    this.update(cx, |_, cx| {
                        project.update(cx, |project, cx| project.open_local_buffer(file, cx))
                    })
                    .ok()
                });
                match open {
                    Some(open) => match open.await {
                        Ok(buffer) => Some(buffer),
                        Err(error) => {
                            log::warn!("could not open the note {key}: {error}");
                            None
                        }
                    },
                    None => None,
                }
            }
            None => None,
        };
        this.update_in(cx, |workspace, window, cx| {
            let Some(session) = session_mut(cx, workspace_id) else {
                return;
            };
            let still = session.generation == generation
                && matches!(&session.note, Some(NoteItem::Placeholder { editor, .. }) if *editor == placeholder);
            if !still {
                return;
            }
            let (Some(key), Some(buffer)) = (key.clone(), buffer) else {
                // A failed write shows on the canvas; the next keystroke tries again, opening
                // the note without writing it again when only the open failed.
                if let Some(NoteItem::Placeholder {
                    creating, written, ..
                }) = &mut session.note
                {
                    *creating = false;
                    *written = key;
                }
                return;
            };
            let typed = placeholder.read(cx).text(cx);
            let had_focus = placeholder.focus_handle(cx).contains_focused(window, cx);
            show_note(workspace, NoteShown::File { buffer, key }, window, cx);
            // The empty editor's text moved into the note, so it goes even though it was edited.
            let id = placeholder.entity_id();
            pane.update(cx, |pane, cx| pane.remove_item(id, false, false, window, cx));
            let Some(session) = session_of(cx, workspace_id) else {
                return;
            };
            let Some(NoteItem::Editor { editor, .. }) = &session.note else {
                return;
            };
            let editor = editor.clone();
            editor.update(cx, |editor, cx| {
                let end = editor.buffer().read(cx).snapshot(cx).max_point();
                editor.change_selections(SelectionEffects::scroll(Autoscroll::center()), window, cx, |selections| {
                    selections.select_ranges([end..end])
                });
                if !typed.is_empty() {
                    editor.insert(&typed, window, cx);
                }
            });
            if had_focus {
                window.focus(&editor.focus_handle(cx), cx);
            }
        })
        .ok();
    })
    .detach();
}

/// `n` in focus mode, once the note `key` (the file `file`) of the box `box_id` of the diagram tab
/// `view_id` is written: when that box is the one in focus, shows the note in the note pane with
/// the cursor at `at` (row and column) and gives it the keys, and is true. False when focus mode is
/// off or on another diagram or box, where the note opens as any file does.
pub(crate) fn show_written_note(
    workspace: &Entity<Workspace>,
    view_id: EntityId,
    box_id: &str,
    file: PathBuf,
    key: String,
    at: (u32, u32),
    window: &mut Window,
    cx: &mut App,
) -> bool {
    let workspace_id = workspace.entity_id();
    let Some(session) = session_of(cx, workspace_id) else {
        return false;
    };
    if session.view.entity_id() != view_id || session.box_id != box_id {
        return false;
    }
    let generation = session.generation;
    workspace.update(cx, |workspace, cx| {
        let project = workspace.project().clone();
        let open = project.update(cx, |project, cx| project.open_local_buffer(file, cx));
        cx.spawn_in(window, async move |this, cx| {
            let buffer = match open.await {
                Ok(buffer) => buffer,
                Err(error) => {
                    log::warn!("could not open the note {key}: {error}");
                    return;
                }
            };
            this.update_in(cx, |workspace, window, cx| {
                if session_of(cx, workspace_id)
                    .is_none_or(|session| session.generation != generation)
                {
                    return;
                }
                show_note(workspace, NoteShown::File { buffer, key }, window, cx);
                let Some(NoteItem::Editor { editor, .. }) =
                    session_of(cx, workspace_id).and_then(|session| session.note.as_ref())
                else {
                    return;
                };
                let editor = editor.clone();
                editor.update(cx, |editor, cx| {
                    let end = editor.buffer().read(cx).snapshot(cx).max_point();
                    let place = TextPoint::new(at.0, at.1).min(end);
                    editor.change_selections(
                        SelectionEffects::scroll(Autoscroll::center()),
                        window,
                        cx,
                        |selections| selections.select_ranges([place..place]),
                    );
                });
                window.focus(&editor.focus_handle(cx), cx);
            })
            .ok();
        })
        .detach();
    });
    true
}

/// `Esc`: leaves focus mode. See the module documentation.
pub fn exit(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    let workspace_id = cx.entity_id();
    let Some(session) = cx
        .default_global::<FocusSessions>()
        .sessions
        .remove(&workspace_id)
    else {
        show_toast(workspace, NOT_FOCUSED.to_string(), cx);
        return;
    };
    let canvas = session.canvas_pane.upgrade();
    let code = session.code_pane.upgrade();
    let note = session.note_pane.upgrade();
    let proportions = match (&canvas, &code, &note) {
        (Some(canvas), Some(code), Some(note)) => {
            current_proportions(workspace, canvas, code, note)
        }
        _ => None,
    };
    let (path, strip_shown) = (session.state_file.clone(), session.strip_shown);
    cx.background_spawn(async move {
        if let Err(error) = view_state::write_focus(&path, proportions, strip_shown) {
            log::warn!("could not write the view state {}: {error}", path.display());
        }
    })
    .detach();

    let made = [code, note];
    let centers = workspace.center_panes();
    let kept = |pane: &Option<Entity<Pane>>| {
        pane.clone()
            .filter(|pane| centers.contains(pane) && !made.contains(&Some(pane.clone())))
    };
    let keep = kept(&session.previous_pane.upgrade())
        .or_else(|| kept(&canvas))
        .or_else(|| {
            centers
                .iter()
                .find(|pane| !made.contains(&Some((*pane).clone())))
                .cloned()
        })
        // No other center pane is left: the code pane (else the note pane) stays.
        .or_else(|| {
            made.iter()
                .flatten()
                .find(|pane| centers.contains(pane))
                .cloned()
        });
    for pane in made.iter().flatten() {
        if !centers.contains(pane) {
            continue;
        }
        // Only the clean tabs focus mode put here go; every other tab moves to `keep`.
        let ours: Vec<EntityId> = pane
            .read(cx)
            .items()
            .filter(|item| session.added.contains(&item.item_id()) && !item.is_dirty(cx))
            .map(|item| item.item_id())
            .collect();
        pane.update(cx, |pane, cx| {
            for id in ours {
                pane.remove_item(id, false, false, window, cx);
            }
        });
        if let Some(keep) = keep.as_ref().filter(|keep| *keep != pane) {
            workspace
                .close_pane_keeping_tabs(pane, keep, window, cx)
                .ok();
        }
    }
    if let (Some(canvas), Some(saved)) = (&canvas, &session.saved_flexes) {
        bongos_window::set_split_flexes(workspace, canvas, saved, cx);
    }
    let box_id = session.box_id.clone();
    session
        .view
        .update(cx, |view, cx| {
            view.set_focus_strip(None, cx);
            view.select_box(Some(box_id), false, cx);
        })
        .ok();
    if let Some(canvas) = canvas.filter(|canvas| workspace.center_panes().contains(canvas)) {
        // The diagram tab itself takes the keys, as on entering, not its pane.
        match session.view.upgrade() {
            Some(view) => window.focus(&view.focus_handle(cx), cx),
            None => window.focus(&canvas.focus_handle(cx), cx),
        }
    }
    cx.notify();
}

/// Keeps the focus actions known by name; the workspace handles them (see
/// [`crate::actions::register`]).
pub fn register(_cx: &mut App) {}

/// The rows highlighted in `editor` by focus mode, 0-based, as `first..=last`.
pub fn highlighted_rows(editor: &Entity<Editor>, cx: &App) -> Vec<(u32, u32)> {
    use editor::ToPoint as _;
    let editor = editor.read(cx);
    let snapshot = editor.buffer().read(cx).snapshot(cx);
    editor
        .highlighted_rows::<FocusRows>(cx)
        .map(|(range, _)| {
            let end = range.end.to_point(&snapshot);
            let last = if end.column == 0 && end.row > 0 {
                end.row - 1
            } else {
                end.row
            };
            (range.start.to_point(&snapshot).row, last)
        })
        .collect()
}

#[cfg(test)]
#[path = "focus_tests.rs"]
mod tests;
