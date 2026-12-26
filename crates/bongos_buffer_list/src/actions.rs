//! The keys of the buffer list: visit a buffer, move the cursor, fold a group, sort and filter,
//! mark buffers and run the marks.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Arc;

use bongos_buffer_list_model::Mark;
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
        /// Marks the buffer on the cursor's line to kill, or every buffer of a group line, and
        /// moves to the next line.
        MarkKill,
        /// Marks the buffer on the cursor's line to save, or every buffer of a group line, and
        /// moves to the next line.
        MarkSave,
        /// Clears the mark of the buffer on the cursor's line, or of every buffer of a group line,
        /// and moves to the next line.
        Unmark,
        /// Narrows the list by name as you type: RET keeps the filter and C-g puts back the one
        /// the prompt opened with.
        Narrow,
        /// Runs the marks: saves first, then kills, asking as each buffer needs.
        Execute,
        /// Closes the buffer switcher and opens the buffer list, narrowed by the text typed into
        /// the switcher.
        OpenFromSwitcher,
    ]
);

pub(crate) fn active_view(workspace: &Workspace, cx: &gpui::App) -> Option<Entity<BufferListView>> {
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
    workspace
        .register_action(|workspace, _: &MarkKill, _, cx| mark(workspace, Some(Mark::Kill), cx));
    workspace
        .register_action(|workspace, _: &MarkSave, _, cx| mark(workspace, Some(Mark::Save), cx));
    workspace.register_action(|workspace, _: &Unmark, _, cx| mark(workspace, None, cx));
    workspace.register_action(|workspace, _: &Execute, window, cx| {
        let Some(view) = active_view(workspace, cx) else {
            return;
        };
        let model = view.read(cx).model().clone();
        let focus = gpui::Focusable::focus_handle(view.read(cx), cx);
        let current = view.read(cx).current_project(cx);
        let workspace = cx.entity();
        // The run echoes and asks in this window, so it waits for this update to end.
        window.defer(cx, move |window, cx| {
            if let Some(run) =
                crate::marks::execute(&model, &workspace, current, focus, window, cx)
            {
                run.detach();
            }
        });
    });
    workspace.register_action(|_, _: &OpenFromSwitcher, window, cx| {
        let workspace = cx.entity();
        // Closing the switcher and showing the list update the workspace, so they wait for this
        // update to end.
        window.defer(cx, move |window, cx| {
            let filter = bongos_navigation::switcher::close_taking_input(&workspace, window, cx)
                .filter(|text| !text.is_empty());
            crate::open(&workspace, filter, window, cx);
        });
    });
    workspace.register_action(|workspace, _: &Narrow, window, cx| {
        crate::narrow::narrow(workspace, window, cx)
    });
    workspace.register_action(|workspace, _: &FilterMode, window, cx| {
        filter_mode(workspace, window, cx)
    });
    workspace.register_action(|workspace, _: &FilterProject, window, cx| {
        filter_project(workspace, window, cx)
    });
}

fn mark(workspace: &Workspace, mark: Option<Mark>, cx: &mut Context<Workspace>) {
    if let Some(view) = active_view(workspace, cx) {
        view.update(cx, |view, cx| view.mark_cursor(mark, cx));
    }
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
