//! What a click on a box of a diagram opens while a Review tab is open for the diagram's task:
//! the diff of the box's hunks (with a chip in the Review tab that limits `n` and `p` to them),
//! the box's code, or a question which. The mode is kept per task in the view state file, with
//! `diagram.review_click_mode` as the default. `review: set node click` cycles it, `o` and `O`
//! (`diagram: open code` and `diagram: open diff`) open the other one for once, and `review: show
//! in diagram` selects the box that shows the hunk at the cursor of the Review tab (`C-c r m` and
//! `C-c r y`).

use std::any::Any;
use std::ops::Range;

use bongos_diagram_model::{Diagram, Node};
use bongos_review_model::Side;
use bongos_review_ui::{NodeChip, RevealTarget, ReviewSurface, ReviewView};
use gpui::{App, AppContext as _, Context, Entity, Task, Window};
use settings::{DiagramReviewClickMode as ClickMode, Settings as _};
use workspace::Workspace;

use crate::DiagramSettings;
use crate::actions::{review, show_toast};
use crate::select::{self, EdgeChoice};
use crate::view::DiagramView;
use crate::view_state;

/// What a box with only code says when a click wanted the diff.
pub const ONLY_CODE: &str = "only code bound";
/// What a box with only hunks says when a click wanted the code.
pub const ONLY_HUNKS: &str = "only hunks bound";
/// What a box bound to neither code nor hunks says.
pub const NOTHING_BOUND: &str = "This box is bound to neither code nor hunks";
/// What opening a diff says when the task has no Review tab.
pub const NO_REVIEW: &str = "No review is open for this task";
/// What `review: show in diagram` says when the review has no diagram open.
pub const NO_DIAGRAM_FOR_REVIEW: &str = "No diagram of this review is open";
/// What `review: show in diagram` says when the cursor is not in a file of the diff.
pub const NO_PLACE: &str = "The cursor is not in a diff";
/// What `review: show in diagram` says when no box shows the place.
pub const NO_BOX_FOR_PLACE: &str = "No box shows this place";
/// What opening a box says when none is selected.
pub const SELECT_FIRST: &str = "Select a box first";

/// Whether a Review tab is open for the task `task_id`: review mode.
pub fn in_review(task_id: &str, cx: &App) -> bool {
    ReviewSurface::for_task(task_id, cx).is_some()
}

/// The mode after `mode` in the cycle `diff`, `code`, `ask`.
pub fn next_mode(mode: ClickMode) -> ClickMode {
    match mode {
        ClickMode::Diff => ClickMode::Code,
        ClickMode::Code => ClickMode::Ask,
        ClickMode::Ask => ClickMode::Diff,
    }
}

/// The word for `mode` in messages.
pub fn mode_name(mode: ClickMode) -> &'static str {
    match mode {
        ClickMode::Diff => "diff",
        ClickMode::Code => "code",
        ClickMode::Ask => "ask",
    }
}

/// The mode a click acts by: the one saved for the task, else the setting in review mode and
/// `code` outside it.
pub fn effective_mode(saved: Option<ClickMode>, setting: ClickMode, in_review: bool) -> ClickMode {
    saved.unwrap_or(if in_review { setting } else { ClickMode::Code })
}

/// What a box is bound to.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Bound {
    /// The head file and its lines (1-based, inclusive).
    pub code: Option<(String, u32, u32)>,
    /// The places of its hunks, in the order the file gives them.
    pub hunks: Vec<RevealTarget>,
}

impl Bound {
    pub fn of(node: &Node) -> Self {
        let meta = node.bongos.as_ref();
        let code = meta.and_then(|meta| meta.code.as_ref()).map(|code| {
            (
                code.path.clone(),
                code.start_line.max(1),
                code.end_line.max(code.start_line).max(1),
            )
        });
        let hunks = meta
            .and_then(|meta| meta.hunks.as_ref())
            .map(|binding| {
                binding
                    .hunks()
                    .iter()
                    .map(|hunk| RevealTarget {
                        file: hunk.path.clone(),
                        line: Some(hunk.new_start.max(1)),
                        side: hunk.side().unwrap_or(Side::Right),
                        hunk: None,
                    })
                    .collect()
            })
            .unwrap_or_default();
        Self { code, hunks }
    }
}

/// What a click opens.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Open {
    Diff,
    Code,
    /// Ask which of the two, for a box bound to both.
    Ask,
    Nothing,
}

/// What a click does and what it says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Decision {
    pub open: Open,
    pub notice: Option<&'static str>,
}

/// What a click in `mode` opens for a box bound to `bound`. A box bound to only one of the two
/// opens that one and says so when it was not what the mode asked for. Mode `ask` asks between the
/// diff and the code when the box has both.
pub fn decide(mode: ClickMode, bound: &Bound) -> Decision {
    let (has_code, has_hunks) = (bound.code.is_some(), !bound.hunks.is_empty());
    let (wanted, ask) = match mode {
        ClickMode::Code => (Open::Code, false),
        ClickMode::Diff => (Open::Diff, false),
        ClickMode::Ask => (Open::Diff, true),
    };
    let decision = |open, notice| Decision { open, notice };
    match (wanted, has_code, has_hunks) {
        (_, false, false) => decision(Open::Nothing, Some(NOTHING_BOUND)),
        (Open::Diff, true, false) => decision(Open::Code, Some(ONLY_CODE)),
        (Open::Code, false, true) => decision(Open::Diff, Some(ONLY_HUNKS)),
        (Open::Diff, true, true) if ask => decision(Open::Ask, None),
        (Open::Diff, _, true) => decision(Open::Diff, None),
        (open, _, _) => decision(open, None),
    }
}

/// The boxes of `diagram` bound to a hunk of `file` on `side` that overlaps the lines `lines`, in
/// the order of the file.
pub fn boxes_for_place(
    diagram: &Diagram,
    file: &str,
    side: Side,
    lines: Range<u32>,
) -> Vec<String> {
    diagram
        .nodes
        .iter()
        .filter(|node| {
            node.bongos
                .as_ref()
                .and_then(|meta| meta.hunks.as_ref())
                .is_some_and(|binding| {
                    binding.hunks().iter().any(|hunk| {
                        let end = hunk.new_start + hunk.new_len.max(1);
                        hunk.path == file
                            && hunk.side().unwrap_or(Side::Right) == side
                            && hunk.new_start < lines.end
                            && lines.start < end
                    })
                })
        })
        .map(|node| node.id.to_string())
        .collect()
}

impl DiagramView {
    /// What a click on a box opens now.
    pub fn review_click_mode(&self, cx: &App) -> ClickMode {
        effective_mode(
            self.click_mode,
            DiagramSettings::get_global(cx).review_click_mode,
            in_review(&self.row().task_id, cx),
        )
    }

    /// Sets what a click on a box opens for this task, and keeps it in the view state file.
    pub fn set_review_click_mode(&mut self, mode: ClickMode, cx: &mut Context<Self>) {
        self.click_mode = Some(mode);
        self.click_mode_set = true;
        self.notice = Some(format!("Node click: {}", mode_name(mode)));
        let path = self.state_file(cx);
        let before = std::mem::replace(&mut self.click_save, Task::ready(()));
        self.click_save = cx.background_spawn(async move {
            before.await;
            if let Err(error) = view_state::write_click_mode(&path, mode) {
                log::warn!("could not write the view state {}: {error}", path.display());
            }
        });
        cx.notify();
    }

    /// `review: set node click`: the next mode.
    pub fn cycle_review_click_mode(&mut self, cx: &mut Context<Self>) {
        let next = next_mode(self.review_click_mode(cx));
        self.set_review_click_mode(next, cx);
    }

    /// What the last click or show in diagram said.
    pub fn notice(&self) -> Option<&str> {
        self.notice.as_deref()
    }

    /// Acts on a click made on a box of a review once the window is at hand.
    pub(crate) fn flush_click(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(id) = self.pending_click.take() {
            self.activate(&id, None, window, cx);
        }
    }

    /// RET, `o` and `O` on the selected box: opens it by the mode, or by `one_off`.
    pub fn open_selected(
        &mut self,
        one_off: Option<ClickMode>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match self.selected().map(str::to_string) {
            Some(id) => self.activate(&id, one_off, window, cx),
            None => {
                self.notice = Some(SELECT_FIRST.to_string());
                cx.notify();
            }
        }
    }

    /// Opens the box `id` the way `one_off` says, else the way the mode of the task says.
    pub fn activate(
        &mut self,
        id: &str,
        one_off: Option<ClickMode>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((node, title)) = self.shown().and_then(|shown| {
            let node = shown.nodes.iter().find(|node| node.id == id)?;
            Some((node.clone(), select::title_of(shown, id)))
        }) else {
            return;
        };
        let bound = Bound::of(&node);
        let mode = one_off.unwrap_or_else(|| self.review_click_mode(cx));
        let decision = decide(mode, &bound);
        self.notice = decision.notice.map(str::to_string);
        cx.notify();
        let task_id = self.row().task_id;
        match decision.open {
            Open::Nothing => {}
            Open::Diff => self.open_diff(&task_id, title, bound.hunks, window, cx),
            Open::Code => {
                if let Some((path, start, end)) = bound.code {
                    open_code(path, start, end, window, cx);
                }
            }
            Open::Ask => {
                let choices = [("diff", "Diff"), ("code", "Code")]
                    .into_iter()
                    .map(|(target, label)| EdgeChoice {
                        edge: String::new(),
                        target: target.to_string(),
                        label: label.to_string(),
                    })
                    .collect();
                let id = id.to_string();
                self.pick_with(
                    choices,
                    "Open: ",
                    move |this, target, window, cx| {
                        let choice = if target == "code" {
                            ClickMode::Code
                        } else {
                            ClickMode::Diff
                        };
                        this.activate(&id, Some(choice), window, cx);
                    },
                    window,
                    cx,
                );
            }
        }
    }

    fn open_diff(
        &mut self,
        task_id: &str,
        title: String,
        hunks: Vec<RevealTarget>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(review) = ReviewSurface::for_task(task_id, cx) else {
            self.notice = Some(NO_REVIEW.to_string());
            cx.notify();
            return;
        };
        let this = cx.entity().downgrade();
        window.defer(cx, move |window, cx| {
            if let Some(workspace) = Workspace::for_window(window, cx) {
                workspace.update(cx, |workspace, cx| {
                    workspace.activate_item(&review, true, true, window, cx)
                });
            }
            let first = hunks.first().cloned();
            let failed = review.update(cx, |view, cx| {
                view.set_node_chip(Some(NodeChip { title, hunks }), cx);
                first.and_then(|first| view.reveal(first, window, cx).err())
            });
            if let Some(error) = failed {
                this.update(cx, |this, cx| {
                    this.notice = Some(error.to_string());
                    cx.notify();
                })
                .ok();
            }
        });
    }

    /// `review: show in diagram`: selects the box whose hunks hold `place` (lines `lines` of its
    /// file); a pick list when several do.
    pub fn show_place(
        &mut self,
        place: &RevealTarget,
        lines: Range<u32>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(shown) = self.shown().cloned() else {
            return;
        };
        let ids = boxes_for_place(&shown, &place.file, place.side, lines);
        match ids.len() {
            0 => {
                self.notice = Some(NO_BOX_FOR_PLACE.to_string());
                cx.notify();
            }
            1 => {
                self.notice = None;
                self.select_box(ids.into_iter().next(), true, cx);
            }
            _ => {
                self.notice = None;
                let choices = ids
                    .into_iter()
                    .map(|id| EdgeChoice {
                        edge: String::new(),
                        label: select::title_of(&shown, &id),
                        target: id,
                    })
                    .collect();
                self.pick_among(choices, "Show box: ", window, cx);
            }
        }
    }
}

/// Opens the head file `path` in the workspace with lines `start` to `end` shown.
fn open_code(
    path: String,
    start: u32,
    end: u32,
    window: &mut Window,
    cx: &mut Context<DiagramView>,
) {
    window.defer(cx, move |window, cx| {
        let Some(workspace) = Workspace::for_window(window, cx) else {
            return;
        };
        workspace.update(cx, |workspace, cx| {
            let Some(project_path) = crate::focus::project_path_of(workspace.project(), &path, cx)
            else {
                show_toast(
                    workspace,
                    format!("Could not open {path}: it is not in the project"),
                    cx,
                );
                return;
            };
            let open = workspace.open_path(project_path, None, true, window, cx);
            cx.spawn_in(window, async move |workspace, cx| match open.await {
                Ok(item) => {
                    if let Some(editor) = item.downcast::<editor::Editor>() {
                        workspace
                            .update_in(cx, |_, window, cx| {
                                crate::focus::show_rows(&editor, start, end, window, cx)
                            })
                            .ok();
                    }
                }
                Err(error) => {
                    workspace
                        .update(cx, |workspace, cx| {
                            show_toast(workspace, format!("Could not open {path}: {error}"), cx)
                        })
                        .ok();
                }
            })
            .detach();
        });
    });
}

/// The diagram tab of the task `task_id` in `workspace`: the active item when it is one, else the
/// first.
fn diagram_of(
    workspace: &Workspace,
    task_id: Option<&str>,
    cx: &App,
) -> Option<Entity<DiagramView>> {
    let matches =
        |view: &Entity<DiagramView>| task_id.is_none_or(|task| view.read(cx).row().task_id == task);
    workspace
        .active_item_as::<DiagramView>(cx)
        .filter(matches)
        .or_else(|| {
            workspace
                .items_of_type::<DiagramView>(cx)
                .find(|view| matches(view))
        })
}

/// Runs the action `action` of this part on `workspace`; false when it is not one.
pub(crate) fn handle(
    workspace: &mut Workspace,
    action: &dyn Any,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> bool {
    if action.is::<review::SetNodeClick>() {
        match diagram_of(workspace, None, cx) {
            Some(view) => view.update(cx, |view, cx| view.cycle_review_click_mode(cx)),
            None => show_toast(
                workspace,
                crate::actions::NO_DIAGRAM_MESSAGE.to_string(),
                cx,
            ),
        }
    } else if action.is::<review::ShowInDiagram>() {
        show_in_diagram(workspace, window, cx);
    } else {
        return false;
    }
    true
}

/// `review: show in diagram` on the active Review tab.
fn show_in_diagram(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    let Some(review) = workspace.active_item_as::<ReviewView>(cx) else {
        show_toast(workspace, NO_PLACE.to_string(), cx);
        return;
    };
    let (task_id, place) = {
        let review = review.read(cx);
        (review.task_id().to_string(), review.place_at_cursor(cx))
    };
    let Some(place) = place else {
        show_toast(workspace, NO_PLACE.to_string(), cx);
        return;
    };
    let Some(view) = diagram_of(workspace, Some(&task_id), cx) else {
        show_toast(workspace, NO_DIAGRAM_FOR_REVIEW.to_string(), cx);
        return;
    };
    let lines = {
        let line = place.line.unwrap_or(1);
        place
            .hunk
            .and_then(|index| {
                review
                    .read(cx)
                    .hunks(&place.file, cx)
                    .into_iter()
                    .find(|hunk| hunk.index == index)
            })
            .map_or(line..line + 1, |hunk| {
                hunk.new_range.start..hunk.new_range.end.max(hunk.new_range.start + 1)
            })
    };
    workspace.activate_item(&view, true, true, window, cx);
    view.update(cx, |view, cx| view.show_place(&place, lines, window, cx));
}
