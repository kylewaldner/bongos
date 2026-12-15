//! The buffer switcher: every item of every pane, most recently used first, with the current one
//! last so that RET alone goes back to the previous one.
//!
//! Highlighting a row previews the item in its own pane (see [`crate::preview`]) without
//! activating anything. Confirming opens the pane's dock when the item sits in a closed one, then
//! activates the item in the pane that holds it. After the open items come the recently closed
//! files, dimmed, which open through the default target. C-k kills the highlighted buffer (see
//! [`crate::switcher_kill`]) and M-o opens the row in a chosen pane.

use bongos_buffers_core::live::{self, BufferRow, LiveBuffers};
use bongos_buffers_model::BufferId;
use bongos_minibuffer::{
    Candidate, Outcome, Preview as SessionPreview, Session, SessionHandle, Source, Value,
};
use bongos_navigation_model::{
    mru,
    rows::{PanePosition, pane_name},
};
use editor::Editor;
use gpui::{App, AppContext as _, Axis, Context, Entity, EntityId, SharedString, Window};
use language::Buffer;
use project::ProjectPath;
use settings::Settings as _;
use std::collections::HashSet;
use workspace::{ItemHandle, MultiWorkspace, Pane, Workspace, pane_group::Member};

use crate::NavigationSettings;
use crate::goto_file_open::{self, FileTarget};
use crate::preview::{Preview, PreviewSession, PreviewTarget};
use crate::switcher_kill::{self, Kept};
use crate::target::{PaneChoice, add_pane_choices, realize, resolve};

/// How many recently closed files the switcher lists.
const RECENT_CLOSED_LIMIT: usize = 50;

/// The name the switcher's session is routed by.
pub const HOST: &str = "switch_buffer";

/// The key context of the switcher's session.
pub const KEY_CONTEXT: &str = "NavSwitcher";

pub mod extensions;

/// What a hidden row of an extension stands for. The row's action is found again by label and
/// kind when it is confirmed, since the action itself is not `Send`.
pub(crate) struct HiddenTarget {
    label: SharedString,
    kind: SharedString,
}

/// What a session row stands for when this window shows no item of the buffer: opening it opens
/// the buffer in the active pane of the workspace of its project.
pub(crate) struct BufferTarget {
    buffer: Entity<Buffer>,
}

/// What a registry row stands for while `buffers.enabled` is on: showing the buffer by its show
/// rule.
pub(crate) struct LiveTarget {
    pub(crate) id: BufferId,
}

/// What a row stands for: an item and the pane that holds it.
pub(crate) struct SwitchTarget {
    pub(crate) pane: Entity<Pane>,
    pub(crate) item: EntityId,
}

impl SwitchTarget {
    pub(crate) fn from_value(value: &Value) -> Option<&Self> {
        value.downcast_ref::<Self>()
    }

    pub(crate) fn item_handle(&self, cx: &App) -> Option<Box<dyn ItemHandle>> {
        self.pane
            .read(cx)
            .items()
            .find(|item| item.item_id() == self.item)
            .map(|item| item.boxed_clone())
    }
}

/// Opens the buffer switcher.
pub fn open(_: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    let workspace = cx.entity();
    // The preview session reads the workspace when it is made, which it cannot do while the
    // workspace is being updated.
    window.defer(cx, move |window, cx| {
        start(&workspace, window, cx);
    });
}

pub(crate) fn start(
    workspace: &Entity<Workspace>,
    window: &mut Window,
    cx: &mut App,
) -> Option<SessionHandle> {
    start_with(workspace, None, window, cx)
}

/// Opens the switcher, with the input and selection a kill left behind when `kept` holds them.
pub(crate) fn start_with(
    workspace: &Entity<Workspace>,
    kept: Option<Kept>,
    window: &mut Window,
    cx: &mut App,
) -> Option<SessionHandle> {
    let preview = cx.new(|cx| PreviewSession::new(workspace, cx));
    let candidates = candidates(workspace.read(cx), cx);
    let weak_workspace = workspace.downgrade();
    let preview_workspace = weak_workspace.clone();
    let choice_workspace = weak_workspace.clone();
    let session_preview = preview.clone();
    let mut session = Session::completing_read(HOST, "Switch to buffer: ")
        .key_context(KEY_CONTEXT)
        .source(Source::Fixed(candidates))
        .on_preview(move |event, window, cx| {
            let event = match event {
                SessionPreview::Highlight(value) => preview_target(&value, &preview_workspace, cx)
                    .map_or(Preview::NoCandidate, Preview::Highlight),
                SessionPreview::NoCandidate => Preview::NoCandidate,
                SessionPreview::Confirmed => Preview::Confirmed,
                SessionPreview::Cancelled => Preview::Cancelled,
            };
            session_preview.update(cx, |preview, cx| preview.update(event, window, cx));
        })
        .free_input(true)
        .accept(|input| !input.trim().is_empty(), "Empty name")
        .on_confirm(move |outcome, window, cx| {
            match outcome {
                Outcome::Candidate(value) => {
                    weak_workspace
                        .update(cx, |workspace, cx| {
                            open_row(workspace, &value, &PaneChoice::Default, window, cx)
                        })
                        .ok();
                }
                Outcome::Input(name) => {
                    weak_workspace
                        .update(cx, |workspace, cx| {
                            create_buffer(workspace, &name, window, cx)
                        })
                        .ok();
                }
            };
        });
    if let Some(kept) = kept {
        session = session
            .initial_input(kept.input)
            .initial_selection(kept.selection);
    }
    let session = add_pane_choices(
        session,
        choice_workspace.clone(),
        move |value, pane, window, cx| {
            choice_workspace
                .update(cx, |workspace, cx| {
                    open_row(workspace, &value, &PaneChoice::Letter(pane), window, cx)
                })
                .ok();
        },
    );
    let handle = workspace.update(cx, |workspace, cx| {
        bongos_minibuffer::open(workspace, session, window, cx)
    });
    switcher_kill::register(cx, workspace, handle.clone(), preview);
    Some(handle)
}

/// Makes a buffer of the typed name, which matched no row, in the pane the default target
/// realizes; the extensions decide what kind of buffer.
fn create_buffer(
    workspace: &mut Workspace,
    name: &str,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let name = name.trim();
    if name.is_empty() {
        return;
    }
    let resolved = resolve(workspace, &PaneChoice::Default, cx);
    let pane = realize(workspace, resolved, window, cx);
    extensions::create_buffer(name, &pane, workspace, window, cx);
}

/// What a highlighted row previews: an open item in its own pane, a recently closed file in the
/// pane the default target resolves to.
fn preview_target(
    value: &Value,
    workspace: &gpui::WeakEntity<Workspace>,
    cx: &App,
) -> Option<PreviewTarget> {
    if let Some(target) = SwitchTarget::from_value(value) {
        return Some(PreviewTarget::Item {
            pane: target.pane.clone(),
            item: target.item_handle(cx)?,
        });
    }
    let FileTarget::Project(path) = value.downcast_ref::<FileTarget>()? else {
        return None;
    };
    let workspace = workspace.upgrade()?;
    let pane = resolve(workspace.read(cx), &PaneChoice::Default, cx).preview_pane;
    Some(PreviewTarget::Path {
        path: path.clone(),
        row: None,
        ranges: Vec::new(),
        pane,
    })
}

/// Opens a row. An open item is activated where it is when `choice` is the default, and moved to
/// the pane `choice` names otherwise, without closing any tab of the pane it leaves. A recently
/// closed file opens in the pane `choice` realizes.
fn open_row(
    workspace: &mut Workspace,
    value: &Value,
    choice: &PaneChoice,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    if let Some(target) = SwitchTarget::from_value(value) {
        match choice {
            PaneChoice::Letter(pane) if *pane != target.pane => {
                workspace.move_item_keeping_pane(&target.pane, pane, target.item, true, window, cx);
            }
            PaneChoice::Letter(pane) => activate(workspace, pane, target.item, window, cx),
            _ => activate(workspace, &target.pane, target.item, window, cx),
        }
    } else if let Some(target) = value.downcast_ref::<LiveTarget>() {
        show_live(workspace, target.id, choice, window, cx);
    } else if let Some(target) = value.downcast_ref::<BufferTarget>() {
        open_buffer(workspace, &target.buffer, choice, window, cx);
    } else if let Some(target) = value.downcast_ref::<HiddenTarget>() {
        let open = extensions::hidden_rows(workspace, cx)
            .into_iter()
            .find(|row| row.label == target.label && row.kind == target.kind)
            .map(|row| row.open);
        if let Some(open) = open {
            open(workspace, window, cx);
        }
    } else if let Some(target) = value.downcast_ref::<FileTarget>() {
        goto_file_open::open(workspace, target, choice, window, cx);
    }
}

/// Shows registry buffer `id` in the active pane (or the pane `choice` names) of this window, by
/// the buffer's show rule: a buffer that moves leaves the pane or window that shows it, any other
/// gets another view.
fn show_live(
    workspace: &mut Workspace,
    id: BufferId,
    choice: &PaneChoice,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let current = cx.entity();
    let pane = match choice {
        PaneChoice::Letter(pane) => pane.clone(),
        _ => workspace.active_pane().clone(),
    };
    // The registry updates panes and workspaces, which cannot happen while this one updates.
    window.defer(cx, move |window, cx| {
        live::show(id, &current, &pane, window, cx);
    });
}

/// Opens `buffer` in the active pane (or the pane `choice` names) of the workspace of its project,
/// switching the window to that workspace first.
fn open_buffer(
    workspace: &mut Workspace,
    buffer: &Entity<Buffer>,
    choice: &PaneChoice,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let current = cx.entity();
    let buffer = buffer.clone();
    let chosen_pane = match choice {
        PaneChoice::Letter(pane) => Some(pane.clone()),
        _ => None,
    };
    let _ = workspace;
    // Switching the window updates the workspaces, which cannot happen while this one updates.
    window.defer(cx, move |window, cx| {
        let target = project_workspace(&current, &buffer, window, cx);
        let same = target == current;
        if !same && let Some(multi_workspace) = window.root::<MultiWorkspace>().flatten() {
            multi_workspace.update(cx, |multi_workspace, cx| {
                multi_workspace.activate(target.clone(), None, window, cx)
            });
        }
        target.update(cx, |workspace, cx| {
            let project = workspace.project().clone();
            let editor = cx.new(|cx| Editor::for_buffer(buffer, Some(project), window, cx));
            let pane = chosen_pane
                .filter(|_| same)
                .unwrap_or_else(|| workspace.active_pane().clone());
            workspace.add_item(pane, Box::new(editor), None, true, true, window, cx);
        });
    });
}

/// The workspace of the window whose project holds `buffer`: `current` when it does or when none
/// does.
fn project_workspace(
    current: &Entity<Workspace>,
    buffer: &Entity<Buffer>,
    window: &Window,
    cx: &App,
) -> Entity<Workspace> {
    let id = buffer.read(cx).remote_id();
    let holds = |workspace: &Entity<Workspace>| {
        workspace
            .read(cx)
            .project()
            .read(cx)
            .buffer_store()
            .read(cx)
            .get(id)
            .is_some()
    };
    if holds(current) {
        return current.clone();
    }
    window
        .root::<MultiWorkspace>()
        .flatten()
        .and_then(|multi_workspace| {
            multi_workspace
                .read(cx)
                .workspaces()
                .find(|workspace| holds(workspace))
                .cloned()
        })
        .unwrap_or_else(|| current.clone())
}

/// The buffer an editor item shows, when it is an editor of one buffer.
fn editor_buffer(item: &dyn ItemHandle, cx: &App) -> Option<Entity<Buffer>> {
    item.act_as::<Editor>(cx)?
        .read(cx)
        .buffer()
        .read(cx)
        .as_singleton()
}

/// Opens the dock of `pane` when it sits in a closed one, then activates the item in it.
fn activate(
    workspace: &mut Workspace,
    pane: &Entity<Pane>,
    item: EntityId,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some(ix) = pane
        .read(cx)
        .items()
        .position(|candidate| candidate.item_id() == item)
    else {
        return;
    };
    workspace.reveal_pane(pane, window, cx);
    pane.update(cx, |pane, cx| {
        pane.activate_item(ix, true, true, window, cx)
    });
}

/// One row per item of every pane, previous item first and the current one last, then the
/// recently closed files when the setting asks for them.
pub(crate) fn candidates(workspace: &Workspace, cx: &App) -> Vec<Candidate> {
    if LiveBuffers::global(cx).is_some() && live::enabled(cx) {
        return live_candidates(workspace, cx);
    }
    let current = workspace
        .active_pane()
        .read(cx)
        .active_item()
        .map(|item| item.item_id());
    let mut stamps = Vec::new();
    let mut rows = Vec::new();
    for pane in workspace.item_panes(cx) {
        let name = pane_label(workspace, &pane);
        let in_dock = !contains(&workspace.center_group().root, &pane);
        let pane_ref = pane.read(cx);
        let active = pane_ref.active_item().map(|item| item.item_id());
        let focused_at = pane_ref.focus_timestamp();
        for item in pane_ref.items() {
            let id = item.item_id();
            let mut stamp = pane_ref
                .activation_history()
                .iter()
                .filter(|entry| entry.entity_id == id)
                .map(|entry| entry.timestamp)
                .max();
            if active == Some(id) {
                stamp = stamp.max(focused_at);
            }
            stamps.push((id, stamp.unwrap_or(0) as u64));
            rows.push((id, row(item.as_ref(), &pane, name, in_dock, cx)));
        }
    }
    let session = workspace::session_buffers(cx).map(|_| workspace::session_buffers_by_recency(cx));
    let mut buffer_rows = Vec::new();
    if let Some(buffers) = session {
        // One row per session buffer, in the session's recency: the item this window shows in the
        // pane it used last, or a row that opens the buffer. Items of those buffers get no row of
        // their own; the window's other items follow.
        let mut shown: Vec<(Entity<Buffer>, EntityId, u64)> = Vec::new();
        for pane in workspace.item_panes(cx) {
            for item in pane.read(cx).items() {
                if let Some(buffer) = editor_buffer(item.as_ref(), cx) {
                    let id = item.item_id();
                    let stamp = stamps
                        .iter()
                        .find(|(stamped, _)| *stamped == id)
                        .map_or(0, |(_, stamp)| *stamp);
                    shown.push((buffer, id, stamp));
                }
            }
        }
        for buffer in &buffers {
            let best = shown
                .iter()
                .filter(|(shown_buffer, _, _)| shown_buffer == buffer)
                .max_by_key(|(_, _, stamp)| *stamp)
                .map(|(_, id, _)| *id);
            match best.and_then(|id| rows.iter().position(|(row_id, _)| *row_id == id)) {
                Some(position) => buffer_rows.push(rows.remove(position).1),
                None => buffer_rows.push(buffer_row(buffer, cx)),
            }
        }
        let hidden: HashSet<EntityId> = shown.iter().map(|(_, id, _)| *id).collect();
        rows.retain(|(id, _)| !hidden.contains(id));
        stamps.retain(|(id, _)| !hidden.contains(id));
    }
    let mut rows: Vec<Candidate> = buffer_rows
        .into_iter()
        .chain(mru::order(stamps, current).into_iter().filter_map(|id| {
            let position = rows.iter().position(|(row_id, _)| *row_id == id)?;
            Some(rows.swap_remove(position).1)
        }))
        .collect();
    rows.extend(
        extensions::hidden_rows(workspace, cx)
            .into_iter()
            .map(|hidden| {
                Candidate::new(
                    hidden.label.clone(),
                    HiddenTarget {
                        label: hidden.label,
                        kind: hidden.kind.clone(),
                    },
                )
                .kind(hidden.kind)
            }),
    );
    if NavigationSettings::get_global(cx).include_recent_closed {
        rows.extend(recently_closed(workspace, cx, &HashSet::default()));
    }
    rows
}

/// While `buffers.enabled` is on: one row per buffer of the registry, shown and hidden, most
/// recent first, then the recently closed files. The session's buffers are the registry's, so
/// they get no rows of their own.
fn live_candidates(workspace: &Workspace, cx: &App) -> Vec<Candidate> {
    let mut rows: Vec<Candidate> = live::list(cx).iter().map(live_row).collect();
    if NavigationSettings::get_global(cx).include_recent_closed {
        let held = live::file_paths(cx);
        rows.extend(recently_closed(workspace, cx, &held));
    }
    rows
}

fn live_row(row: &BufferRow) -> Candidate {
    let dirty = if row.dirty { "● " } else { "" };
    let live = if row.live { "◆ " } else { "" };
    Candidate::new(row.name.clone(), LiveTarget { id: row.id })
        .kind(format!("{dirty}{live}{}", row.mode))
}

/// The row of a session buffer this window shows no item of.
fn buffer_row(buffer: &Entity<Buffer>, cx: &App) -> Candidate {
    let buffer_ref = buffer.read(cx);
    let dirty = if buffer_ref.is_dirty() { "● " } else { "" };
    let file = buffer_ref.file();
    let name = file
        .map(|file| file.file_name(cx).to_string())
        .unwrap_or_else(|| "untitled".to_string());
    let directory = file
        .and_then(|file| file.path().parent())
        .map(|parent| parent.as_unix_str().to_string())
        .filter(|directory| !directory.is_empty());
    Candidate::new(
        name,
        BufferTarget {
            buffer: buffer.clone(),
        },
    )
    .secondary(directory.unwrap_or_default())
    .kind(format!("{dirty}session"))
}

/// The files of the recent navigation history that no pane holds open and that `held` (the files
/// of registry buffers, which have rows of their own) lacks, newest first and dimmed.
fn recently_closed(workspace: &Workspace, cx: &App, held: &HashSet<ProjectPath>) -> Vec<Candidate> {
    let open: HashSet<ProjectPath> = workspace
        .item_panes(cx)
        .iter()
        .flat_map(|pane| {
            pane.read(cx)
                .items()
                .flat_map(|item| item.project_paths(cx))
                .collect::<Vec<_>>()
        })
        .collect();
    workspace
        .recent_navigation_history(None, cx)
        .into_iter()
        .filter(|(path, _)| !open.contains(path) && !held.contains(path))
        .take(RECENT_CLOSED_LIMIT)
        .map(|(path, _)| {
            let name = path
                .path
                .file_name()
                .unwrap_or_else(|| path.path.as_unix_str())
                .to_string();
            let directory = path
                .path
                .parent()
                .map(|parent| parent.as_unix_str().to_string())
                .filter(|directory| !directory.is_empty());
            let mut row = Candidate::new(name, FileTarget::Project(path)).kind("closed");
            if let Some(directory) = directory {
                row = row.secondary(directory);
            }
            row.dimmed()
        })
        .collect()
}

fn row(
    item: &dyn ItemHandle,
    pane: &Entity<Pane>,
    pane_name: &str,
    in_dock: bool,
    cx: &App,
) -> Candidate {
    let dirty = if item.is_dirty(cx) { "● " } else { "" };
    let annotation = extensions::all(cx)
        .iter()
        .find_map(|extension| extension.annotate(item, cx));
    let directory = item
        .project_path(cx)
        .and_then(|path| {
            path.path
                .parent()
                .map(|parent| parent.as_unix_str().to_string())
        })
        .filter(|directory| !directory.is_empty());
    let secondary = directory
        .or_else(|| item.telemetry_event_text(cx).map(str::to_string))
        .or_else(|| in_dock.then(|| "terminal".to_string()))
        .unwrap_or_default();
    Candidate::new(
        item.tab_content_text(0, cx),
        SwitchTarget {
            pane: pane.clone(),
            item: item.item_id(),
        },
    )
    .secondary(secondary)
    .kind(match annotation {
        Some(annotation) => format!("{dirty}{annotation} {pane_name}"),
        None => format!("{dirty}{pane_name}"),
    })
}

/// The name of `pane`: by its place in the center tree, or `dock: terminal` for a dock pane.
fn pane_label(workspace: &Workspace, pane: &Entity<Pane>) -> &'static str {
    let root = &workspace.center_group().root;
    if !contains(root, pane) {
        return pane_name(PanePosition::Terminal);
    }
    let (horizontal_index, horizontal_count) = place(root, pane, Axis::Horizontal);
    let (vertical_index, vertical_count) = place(root, pane, Axis::Vertical);
    pane_name(PanePosition::Center {
        horizontal_index,
        horizontal_count,
        vertical_index,
        vertical_count,
    })
}

fn contains(member: &Member, pane: &Entity<Pane>) -> bool {
    match member {
        Member::Pane(candidate) => candidate == pane,
        Member::Axis(axis) => axis.members.iter().any(|member| contains(member, pane)),
    }
}

/// The index of the member holding `pane`, and the member count, of the outermost split along
/// `axis` that holds it; `(0, 1)` when no split along that axis does.
fn place(member: &Member, pane: &Entity<Pane>, axis: Axis) -> (usize, usize) {
    let Member::Axis(split) = member else {
        return (0, 1);
    };
    let holder = split
        .members
        .iter()
        .position(|member| contains(member, pane));
    match holder {
        Some(index) if split.axis == axis => (index, split.members.len()),
        Some(index) => place(&split.members[index], pane, axis),
        None => (0, 1),
    }
}

#[cfg(test)]
#[path = "switcher_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "switcher_extensions_tests.rs"]
mod extension_tests;

#[cfg(test)]
#[path = "switcher_session_tests.rs"]
mod session_tests;
