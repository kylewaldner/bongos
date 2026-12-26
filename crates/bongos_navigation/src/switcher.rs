//! The buffer switcher: every buffer of the live buffer registry, shown and hidden, most recently
//! used first.
//!
//! Confirming shows the buffer by its show rule. After the buffers come the recently closed
//! files, dimmed, which open through the default target and preview in a pane while highlighted
//! (see [`crate::preview`]). C-k kills the highlighted buffer (see [`crate::switcher_kill`]) and
//! M-o opens the row in a chosen pane.

use bongos_buffers_core::live::{self, BufferRow};
use bongos_buffers_model::BufferId;
use bongos_minibuffer::{
    Candidate, Outcome, Preview as SessionPreview, Session, SessionHandle, Source, Value,
};
use gpui::{App, AppContext as _, Context, Entity, Window};
use project::ProjectPath;
use settings::Settings as _;
use std::collections::HashSet;
use workspace::Workspace;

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

/// What a registry row stands for: showing the buffer by its show rule.
pub(crate) struct LiveTarget {
    pub(crate) id: BufferId,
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

/// Closes the workspace's open buffer switcher and returns the text typed into it, or `None` when
/// no switcher is open. The session is cancelled, so the preview restores what the pane showed.
pub fn close_taking_input(
    workspace: &Entity<Workspace>,
    window: &mut Window,
    cx: &mut App,
) -> Option<String> {
    let active = switcher_kill::current(cx, workspace.entity_id())?;
    let input = active.handle.input(cx);
    active.handle.close(window, cx);
    input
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
/// realizes; the registry's create handler decides what kind of buffer.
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
    live::create(name, &pane, workspace, window, cx);
}

/// What a highlighted row previews: a recently closed file, in the pane the default target
/// resolves to.
fn preview_target(
    value: &Value,
    workspace: &gpui::WeakEntity<Workspace>,
    cx: &App,
) -> Option<PreviewTarget> {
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

/// Opens a row. A registry buffer is shown by its show rule, in the pane `choice` names or the
/// active one. A recently closed file opens in the pane `choice` realizes.
fn open_row(
    workspace: &mut Workspace,
    value: &Value,
    choice: &PaneChoice,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    if let Some(target) = value.downcast_ref::<LiveTarget>() {
        show_live(workspace, target.id, choice, window, cx);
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

/// One row per buffer of the registry, shown and hidden, most recent first, then the recently
/// closed files when the setting asks for them.
pub(crate) fn candidates(workspace: &Workspace, cx: &App) -> Vec<Candidate> {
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

#[cfg(test)]
#[path = "switcher_tests.rs"]
mod tests;
