//! The keys of the buffer list: visit a buffer, move the cursor, fold a group, sort and filter.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Arc;

use bongos_buffers_core::live;
use bongos_buffers_model::ModeName;
use bongos_minibuffer::{Candidate, Outcome, Session, Source};
use bongos_navigation::target::{PaneChoice, realize, resolve};
use gpui::{Context, Entity, Window, actions};
use workspace::Workspace;

use crate::view::{BufferListView, buffer_list_view_of};

/// The host of the prompts that choose a mode or a project to filter by.
pub const CHOOSE_HOST: &str = "buffer_list_choose";

actions!(
    buffer_list,
    [
        /// Shows the buffer on the cursor's line in the active pane. Does nothing on a group line.
        Visit,
        /// Shows the buffer on the cursor's line in the other pane of this window.
        VisitOtherWindow,
        /// Moves the cursor to the next line.
        Next,
        /// Moves the cursor to the previous line.
        Previous,
        /// Folds or unfolds the group of the cursor's line.
        ToggleFold,
        /// Rebuilds the lines from the registry.
        Refresh,
        /// Switches to the next sort order.
        CycleSort,
        /// Keeps only the buffers of one mode.
        FilterMode,
        /// Keeps only the buffers of one project.
        FilterProject,
        /// Switches between all buffers, the shown ones and the hidden ones.
        CycleShown,
        /// Clears the mode, project, name and shown filters.
        ClearFilters,
    ]
);

fn active_view(workspace: &Workspace, cx: &gpui::App) -> Option<Entity<BufferListView>> {
    let item = workspace.active_pane().read(cx).active_item()?;
    buffer_list_view_of(item.as_ref(), cx)
}

pub(crate) fn register(workspace: &mut Workspace) {
    workspace.register_action(|workspace, _: &Visit, window, cx| {
        let Some(id) = active_view(workspace, cx).and_then(|view| view.read(cx).cursor_row())
        else {
            return;
        };
        let pane = workspace.active_pane().clone();
        let workspace = cx.entity();
        // Showing a buffer updates the workspace, so it waits for this update to end.
        window.defer(cx, move |window, cx| {
            live::show(id, &workspace, &pane, window, cx)
        });
    });
    workspace.register_action(|workspace, _: &VisitOtherWindow, window, cx| {
        let Some(id) = active_view(workspace, cx).and_then(|view| view.read(cx).cursor_row())
        else {
            return;
        };
        let resolved = resolve(workspace, &PaneChoice::OtherPane, cx);
        let pane = realize(workspace, resolved, window, cx);
        let workspace = cx.entity();
        window.defer(cx, move |window, cx| {
            live::show(id, &workspace, &pane, window, cx)
        });
    });
    workspace.register_action(|workspace, _: &Next, _, cx| {
        if let Some(view) = active_view(workspace, cx) {
            view.update(cx, |view, cx| view.move_by(1, cx));
        }
    });
    workspace.register_action(|workspace, _: &Previous, _, cx| {
        if let Some(view) = active_view(workspace, cx) {
            view.update(cx, |view, cx| view.move_by(-1, cx));
        }
    });
    workspace.register_action(|workspace, _: &ToggleFold, _, cx| {
        if let Some(view) = active_view(workspace, cx) {
            view.update(cx, |view, cx| view.toggle_fold(cx));
        }
    });
    workspace.register_action(|workspace, _: &Refresh, _, cx| {
        if let Some(view) = active_view(workspace, cx) {
            view.update(cx, |view, cx| view.refresh(cx));
        }
    });
    workspace.register_action(|workspace, _: &CycleSort, _, cx| {
        update_model(workspace, cx, |model, cx| model.cycle_sort(cx));
    });
    workspace.register_action(|workspace, _: &CycleShown, _, cx| {
        update_model(workspace, cx, |model, cx| model.cycle_shown(cx));
    });
    workspace.register_action(|workspace, _: &ClearFilters, _, cx| {
        update_model(workspace, cx, |model, cx| model.clear_filters(cx));
    });
    workspace.register_action(|workspace, _: &FilterMode, window, cx| {
        filter_mode(workspace, window, cx)
    });
    workspace.register_action(|workspace, _: &FilterProject, window, cx| {
        filter_project(workspace, window, cx)
    });
}

fn update_model(
    workspace: &Workspace,
    cx: &mut Context<Workspace>,
    update: impl FnOnce(&mut crate::BufferListModel, &mut Context<crate::BufferListModel>),
) {
    if let Some(view) = active_view(workspace, cx) {
        view.update(cx, |view, cx| view.update_model(update, cx));
    }
}

fn filter_mode(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    let Some(view) = active_view(workspace, cx) else {
        return;
    };
    let modes: BTreeSet<String> = live::list(cx)
        .iter()
        .map(|row| row.mode.as_str().to_string())
        .collect();
    let candidates = modes.into_iter().map(Candidate::text).collect();
    let session = Session::completing_read(CHOOSE_HOST, "Mode: ")
        .source(Source::Fixed(candidates))
        .no_history()
        .on_confirm(move |outcome, _, cx| {
            let Outcome::Candidate(value) = outcome else {
                return;
            };
            let Some(mode) = value.downcast_ref::<String>() else {
                return;
            };
            let mode = ModeName::new(mode.as_str());
            view.update(cx, |view, cx| {
                view.update_model(|model, cx| model.set_mode_filter(Some(mode), cx), cx)
            });
        });
    bongos_minibuffer::open(workspace, session, window, cx);
}

fn filter_project(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    let Some(view) = active_view(workspace, cx) else {
        return;
    };
    let mut seen = BTreeSet::new();
    let mut candidates = Vec::new();
    for row in live::list(cx) {
        let Some(project) = row.project else {
            continue;
        };
        if seen.insert(project.root.clone()) {
            candidates.push(
                Candidate::new(project.name.clone(), project.root.to_path_buf())
                    .secondary(project.root.display().to_string()),
            );
        }
    }
    let session = Session::completing_read(CHOOSE_HOST, "Project: ")
        .source(Source::Fixed(candidates))
        .no_history()
        .on_confirm(move |outcome, _, cx| {
            let Outcome::Candidate(value) = outcome else {
                return;
            };
            let Some(root) = value.downcast_ref::<PathBuf>() else {
                return;
            };
            let root: Arc<std::path::Path> = Arc::from(root.as_path());
            view.update(cx, |view, cx| {
                view.update_model(|model, cx| model.set_project_filter(Some(root), cx), cx)
            });
        });
    bongos_minibuffer::open(workspace, session, window, cx);
}
