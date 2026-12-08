//! The `review` actions of Review mode, hidden from the command palette while `review.enabled` is
//! false, and their handlers. While it is false each handler only says that Review mode is off.
//! While it is true `review: toggle layout`, `review: dump state`, `review: toggle file tree`,
//! `review: toggle description`, `review: show threads`, `review: open in browser` and
//! `review: run workflow`, `review: add note`, `review: add pr note` and `review: edit note` act on
//! the active Review tab, as do `review: toggle all files` and `review: expand context`, and
//! `review: next thread` and `review: previous thread` walk the threads of the diff, and
//! `review: reply` opens a reply editor under a thread, `review: new thread` one at the cursor line
//! or the selection, `review: resolve thread` and `review: unresolve thread` set the state of a
//! thread, and `review: post note` posts the note nearest to the cursor, each after a question;
//! `review: delete note` discards that note (a second one removes it, after a question),
//! `review: prune notes` removes every discarded note, `review: open notes file` opens `notes.md`,
//! and `review: next note` and `review: previous note` walk the note blocks, across files;
//! `review: edit note` on a stale note asks whether to re-anchor it at the cursor, make it a pull
//! request note or discard it; `review: next hunk`, `review: previous hunk`,
//! `review: next file` and `review: previous file` move through the diff, `review: toggle viewed`
//! marks the file at the cursor and `review: open in editor` opens it at the cursor line;
//! `review: show artifacts`, `review: toggle artifacts strip` and `review: regenerate artifact` act
//! on the artifacts strip; `review: submit` opens the submit dialog and `review: save draft body`
//! saves its summary; the others do nothing yet. `review: save input` and `review: cancel input` are the keys of the
//! editor blocks the diff is typed in (context `ReviewInput`); the editor handles them itself.

use std::any::TypeId;

use command_palette_hooks::CommandPaletteFilter;
#[cfg(test)]
use gpui::Global;
use gpui::{App, Context, Entity, Window};
use settings::{Settings as _, SettingsStore};
use workspace::Toast;
use workspace::Workspace;
use workspace::notifications::NotificationId;

use crate::ReviewSettings;
use crate::diff::DiffSurface;
use crate::view::ReviewView;

/// New actions in the `task` namespace, shared with other features; no name collides.
pub mod task {
    use gpui::actions;

    actions!(
        task,
        [
            /// Starts a review of a pull request.
            NewReview,
        ]
    );
}

/// The actions of Review mode.
pub mod review {
    use gpui::actions;

    actions!(
        review,
        [
            /// Review: start.
            Start,
            /// Review: open.
            Open,
            /// Review: exit.
            Exit,
            /// Review: run workflow.
            RunWorkflow,
            /// Review: regenerate artifact.
            RegenerateArtifact,
            /// Review: show artifacts.
            ShowArtifacts,
            /// Review: toggle artifacts strip.
            ToggleArtifactsStrip,
            /// Review: ask agent.
            AskAgent,
            /// Review: switch pr.
            SwitchPr,
            /// Review: diff against trunk.
            DiffAgainstTrunk,
            /// Review: toggle layout.
            ToggleLayout,
            /// Review: toggle viewed.
            ToggleViewed,
            /// Review: open in editor.
            OpenInEditor,
            /// Review: toggle description.
            ToggleDescription,
            /// Review: open in browser.
            OpenInBrowser,
            /// Review: show threads.
            ShowThreads,
            /// Review: reply.
            Reply,
            /// Review: resolve thread.
            ResolveThread,
            /// Review: unresolve thread.
            UnresolveThread,
            /// Review: new thread.
            NewThread,
            /// Review: add note.
            AddNote,
            /// Review: add pr note.
            AddPrNote,
            /// Review: edit note.
            EditNote,
            /// Review: delete note.
            DeleteNote,
            /// Review: open notes file.
            OpenNotesFile,
            /// Review: post note.
            PostNote,
            /// Review: prune notes.
            PruneNotes,
            /// Review: submit.
            Submit,
            /// Review: save draft body.
            SaveDraftBody,
            /// Review: cycle verdict.
            CycleVerdict,
            /// Review: refresh.
            Refresh,
            /// Review: toggle file tree.
            ToggleFileTree,
            /// Review: toggle all files.
            ToggleAllFiles,
            /// Review: load file, the file of a collapsed placeholder line.
            LoadFile,
            /// Review: dump state.
            DumpState,
            /// Review: save input.
            SaveInput,
            /// Review: cancel input.
            CancelInput,
        ]
    );

    /// Review: expand context, or by `count` of them.
    #[derive(PartialEq, Clone, Default, serde::Deserialize, schemars::JsonSchema, gpui::Action)]
    #[action(namespace = review)]
    #[serde(deny_unknown_fields)]
    pub struct ExpandContext {
        /// How many to move; 1 when absent. The prefix argument fills it.
        #[serde(default)]
        pub count: Option<u32>,
    }

    /// Review: next hunk, or by `count` of them.
    #[derive(PartialEq, Clone, Default, serde::Deserialize, schemars::JsonSchema, gpui::Action)]
    #[action(namespace = review)]
    #[serde(deny_unknown_fields)]
    pub struct NextHunk {
        /// How many to move; 1 when absent. The prefix argument fills it.
        #[serde(default)]
        pub count: Option<u32>,
    }

    /// Review: previous hunk, or by `count` of them.
    #[derive(PartialEq, Clone, Default, serde::Deserialize, schemars::JsonSchema, gpui::Action)]
    #[action(namespace = review)]
    #[serde(deny_unknown_fields)]
    pub struct PreviousHunk {
        /// How many to move; 1 when absent. The prefix argument fills it.
        #[serde(default)]
        pub count: Option<u32>,
    }

    /// Review: next file, or by `count` of them.
    #[derive(PartialEq, Clone, Default, serde::Deserialize, schemars::JsonSchema, gpui::Action)]
    #[action(namespace = review)]
    #[serde(deny_unknown_fields)]
    pub struct NextFile {
        /// How many to move; 1 when absent. The prefix argument fills it.
        #[serde(default)]
        pub count: Option<u32>,
    }

    /// Review: previous file, or by `count` of them.
    #[derive(PartialEq, Clone, Default, serde::Deserialize, schemars::JsonSchema, gpui::Action)]
    #[action(namespace = review)]
    #[serde(deny_unknown_fields)]
    pub struct PreviousFile {
        /// How many to move; 1 when absent. The prefix argument fills it.
        #[serde(default)]
        pub count: Option<u32>,
    }

    /// Review: next thread, or by `count` of them.
    #[derive(PartialEq, Clone, Default, serde::Deserialize, schemars::JsonSchema, gpui::Action)]
    #[action(namespace = review)]
    #[serde(deny_unknown_fields)]
    pub struct NextThread {
        /// How many to move; 1 when absent. The prefix argument fills it.
        #[serde(default)]
        pub count: Option<u32>,
    }

    /// Review: previous thread, or by `count` of them.
    #[derive(PartialEq, Clone, Default, serde::Deserialize, schemars::JsonSchema, gpui::Action)]
    #[action(namespace = review)]
    #[serde(deny_unknown_fields)]
    pub struct PreviousThread {
        /// How many to move; 1 when absent. The prefix argument fills it.
        #[serde(default)]
        pub count: Option<u32>,
    }

    /// Review: next note, or by `count` of them.
    #[derive(PartialEq, Clone, Default, serde::Deserialize, schemars::JsonSchema, gpui::Action)]
    #[action(namespace = review)]
    #[serde(deny_unknown_fields)]
    pub struct NextNote {
        /// How many to move; 1 when absent. The prefix argument fills it.
        #[serde(default)]
        pub count: Option<u32>,
    }

    /// Review: previous note, or by `count` of them.
    #[derive(PartialEq, Clone, Default, serde::Deserialize, schemars::JsonSchema, gpui::Action)]
    #[action(namespace = review)]
    #[serde(deny_unknown_fields)]
    pub struct PreviousNote {
        /// How many to move; 1 when absent. The prefix argument fills it.
        #[serde(default)]
        pub count: Option<u32>,
    }
}

/// Every action of Review mode, for hiding them from the command palette.
pub fn action_types() -> Vec<TypeId> {
    vec![
        TypeId::of::<task::NewReview>(),
        TypeId::of::<review::Start>(),
        TypeId::of::<review::Open>(),
        TypeId::of::<review::Exit>(),
        TypeId::of::<review::RunWorkflow>(),
        TypeId::of::<review::RegenerateArtifact>(),
        TypeId::of::<review::ShowArtifacts>(),
        TypeId::of::<review::ToggleArtifactsStrip>(),
        TypeId::of::<review::AskAgent>(),
        TypeId::of::<review::SwitchPr>(),
        TypeId::of::<review::DiffAgainstTrunk>(),
        TypeId::of::<review::ToggleLayout>(),
        TypeId::of::<review::ToggleViewed>(),
        TypeId::of::<review::OpenInEditor>(),
        TypeId::of::<review::ToggleDescription>(),
        TypeId::of::<review::OpenInBrowser>(),
        TypeId::of::<review::ShowThreads>(),
        TypeId::of::<review::Reply>(),
        TypeId::of::<review::ResolveThread>(),
        TypeId::of::<review::UnresolveThread>(),
        TypeId::of::<review::NewThread>(),
        TypeId::of::<review::AddNote>(),
        TypeId::of::<review::AddPrNote>(),
        TypeId::of::<review::EditNote>(),
        TypeId::of::<review::DeleteNote>(),
        TypeId::of::<review::OpenNotesFile>(),
        TypeId::of::<review::PostNote>(),
        TypeId::of::<review::PruneNotes>(),
        TypeId::of::<review::Submit>(),
        TypeId::of::<review::SaveDraftBody>(),
        TypeId::of::<review::CycleVerdict>(),
        TypeId::of::<review::Refresh>(),
        TypeId::of::<review::ToggleFileTree>(),
        TypeId::of::<review::ToggleAllFiles>(),
        TypeId::of::<review::LoadFile>(),
        TypeId::of::<review::DumpState>(),
        TypeId::of::<review::SaveInput>(),
        TypeId::of::<review::CancelInput>(),
        TypeId::of::<review::ExpandContext>(),
        TypeId::of::<review::NextHunk>(),
        TypeId::of::<review::PreviousHunk>(),
        TypeId::of::<review::NextFile>(),
        TypeId::of::<review::PreviousFile>(),
        TypeId::of::<review::NextThread>(),
        TypeId::of::<review::PreviousThread>(),
        TypeId::of::<review::NextNote>(),
        TypeId::of::<review::PreviousNote>(),
    ]
}

/// Hides the actions of Review mode from the command palette while `review.enabled` is false and
/// shows them while it is true. Call after `command_palette_hooks::init`.
pub fn init_palette(cx: &mut App) {
    sync_palette(cx);
    cx.observe_global::<SettingsStore>(sync_palette).detach();
}

fn sync_palette(cx: &mut App) {
    let enabled = ReviewSettings::get_global(cx).enabled;
    let types = action_types();
    CommandPaletteFilter::update_global(cx, |filter, _| {
        if enabled {
            filter.show_action_types(&types);
        } else {
            filter.hide_action_types(&types);
        }
    });
}

/// A toast of the review commands.
pub struct ReviewToast;

/// The message of the last toast of the review commands, for tests.
#[cfg(test)]
pub(crate) struct LastToast(pub String);

#[cfg(test)]
impl Global for LastToast {}

/// The toast a command shows while `review.enabled` is false.
pub(crate) const OFF_MESSAGE: &str = "Review mode is off (review.enabled)";

pub(crate) fn show_toast(workspace: &mut Workspace, message: String, cx: &mut Context<Workspace>) {
    #[cfg(test)]
    cx.set_global(LastToast(message.clone()));
    workspace.show_toast(
        Toast::new(NotificationId::unique::<ReviewToast>(), message),
        cx,
    );
}

/// Registers the handler of `A`: the off toast while `review.enabled` is false, else nothing yet.
fn register_action<A: gpui::Action>(workspace: &mut Workspace) {
    workspace.register_action(
        |workspace, _: &A, _: &mut Window, cx: &mut Context<Workspace>| {
            if !ReviewSettings::get_global(cx).enabled {
                show_toast(workspace, OFF_MESSAGE.to_string(), cx);
            }
        },
    );
}

/// Registers `review: refresh`: the off toast while `review.enabled` is false, else it refreshes
/// the pull request of the active Review tab (joining a refresh that runs) and says why when the
/// refresh gave no new copy.
fn register_refresh(workspace: &mut Workspace) {
    workspace.register_action(
        |workspace, _: &review::Refresh, _: &mut Window, cx: &mut Context<Workspace>| {
            if !ReviewSettings::get_global(cx).enabled {
                show_toast(workspace, OFF_MESSAGE.to_string(), cx);
            } else if let Some(view) = workspace.active_item_as::<ReviewView>(cx) {
                let refreshed = view.update(cx, |view, cx| view.refresh(cx));
                cx.spawn(async move |workspace, cx| {
                    if let Some(message) = refreshed.await.message() {
                        workspace
                            .update(cx, |workspace, cx| show_toast(workspace, message, cx))
                            .ok();
                    }
                })
                .detach();
            }
        },
    );
}

/// Registers `review: toggle layout`: the off toast while `review.enabled` is false, else it flips
/// the layout of the active Review tab, if the active item is one.
fn register_toggle_layout(workspace: &mut Workspace) {
    workspace.register_action(
        |workspace, _: &review::ToggleLayout, _: &mut Window, cx: &mut Context<Workspace>| {
            if !ReviewSettings::get_global(cx).enabled {
                show_toast(workspace, OFF_MESSAGE.to_string(), cx);
            } else if let Some(view) = workspace.active_item_as::<ReviewView>(cx) {
                view.update(cx, |view, cx| view.toggle_layout(cx));
            }
        },
    );
}

/// Registers the three actions of the right column on the active Review tab: the off toast while
/// `review.enabled` is false.
fn register_details_actions(workspace: &mut Workspace) {
    workspace.register_action(
        |workspace, _: &review::ToggleDescription, _: &mut Window, cx: &mut Context<Workspace>| {
            if !ReviewSettings::get_global(cx).enabled {
                show_toast(workspace, OFF_MESSAGE.to_string(), cx);
            } else if let Some(view) = workspace.active_item_as::<ReviewView>(cx) {
                view.update(cx, |view, cx| view.toggle_description(cx));
            }
        },
    );
    workspace.register_action(
        |workspace, _: &review::ShowThreads, window: &mut Window, cx: &mut Context<Workspace>| {
            if !ReviewSettings::get_global(cx).enabled {
                show_toast(workspace, OFF_MESSAGE.to_string(), cx);
            } else if let Some(view) = workspace.active_item_as::<ReviewView>(cx) {
                view.update(cx, |view, cx| view.show_threads(window, cx));
            }
        },
    );
    workspace.register_action(
        |workspace, _: &review::OpenInBrowser, _: &mut Window, cx: &mut Context<Workspace>| {
            if !ReviewSettings::get_global(cx).enabled {
                show_toast(workspace, OFF_MESSAGE.to_string(), cx);
            } else if let Some(view) = workspace.active_item_as::<ReviewView>(cx) {
                view.update(cx, |view, cx| view.open_in_browser(cx));
            }
        },
    );
}

/// Registers `review: toggle file tree`: the off toast while `review.enabled` is false, else it
/// switches the files column of the active Review tab between the list and the tree.
fn register_toggle_file_tree(workspace: &mut Workspace) {
    workspace.register_action(
        |workspace, _: &review::ToggleFileTree, _: &mut Window, cx: &mut Context<Workspace>| {
            if !ReviewSettings::get_global(cx).enabled {
                show_toast(workspace, OFF_MESSAGE.to_string(), cx);
            } else if let Some(view) = workspace.active_item_as::<ReviewView>(cx) {
                view.update(cx, |view, cx| view.toggle_file_tree(cx));
            }
        },
    );
}

/// Registers the actions of the diff on the active Review tab: `review: toggle all files`,
/// `review: expand context` and `review: load file`. While `review.enabled` is false each one only
/// shows the off toast.
fn register_diff_actions(workspace: &mut Workspace) {
    workspace.register_action(
        |workspace,
         _: &review::ToggleAllFiles,
         window: &mut Window,
         cx: &mut Context<Workspace>| {
            if !ReviewSettings::get_global(cx).enabled {
                show_toast(workspace, OFF_MESSAGE.to_string(), cx);
            } else if let Some(view) = workspace.active_item_as::<ReviewView>(cx) {
                view.update(cx, |view, cx| view.toggle_all_files(window, cx));
            }
        },
    );
    workspace.register_action(
        |workspace,
         action: &review::ExpandContext,
         window: &mut Window,
         cx: &mut Context<Workspace>| {
            if !ReviewSettings::get_global(cx).enabled {
                show_toast(workspace, OFF_MESSAGE.to_string(), cx);
            } else if let Some(view) = workspace.active_item_as::<ReviewView>(cx) {
                let count = action.count.unwrap_or(1);
                view.update(cx, |view, cx| view.expand_context(count, window, cx));
            }
        },
    );
    register_action::<review::LoadFile>(workspace);
}

/// Registers `review: next thread` and `review: previous thread`: the off toast while
/// `review.enabled` is false, else they move to the next or previous thread of the active Review
/// tab, across files, and reveal it in the diff.
fn register_thread_navigation(workspace: &mut Workspace) {
    workspace.register_action(
        |workspace,
         action: &review::NextThread,
         window: &mut Window,
         cx: &mut Context<Workspace>| {
            if !ReviewSettings::get_global(cx).enabled {
                show_toast(workspace, OFF_MESSAGE.to_string(), cx);
            } else if let Some(view) = workspace.active_item_as::<ReviewView>(cx) {
                let count = action.count.unwrap_or(1).max(1) as isize;
                view.update(cx, |view, cx| view.step_thread(count, window, cx));
            }
        },
    );
    workspace.register_action(
        |workspace,
         action: &review::PreviousThread,
         window: &mut Window,
         cx: &mut Context<Workspace>| {
            if !ReviewSettings::get_global(cx).enabled {
                show_toast(workspace, OFF_MESSAGE.to_string(), cx);
            } else if let Some(view) = workspace.active_item_as::<ReviewView>(cx) {
                let count = action.count.unwrap_or(1).max(1) as isize;
                view.update(cx, |view, cx| view.step_thread(-count, window, cx));
            }
        },
    );
}

/// Registers `review: next hunk`, `review: previous hunk`, `review: next file` and `review:
/// previous file`: the off toast while `review.enabled` is false, else they move the cursor of the
/// active Review tab's diff by `count` hunks or files, loading the file they move into.
fn register_diff_navigation(workspace: &mut Workspace) {
    workspace.register_action(
        |workspace, action: &review::NextHunk, window: &mut Window, cx: &mut Context<Workspace>| {
            if !ReviewSettings::get_global(cx).enabled {
                show_toast(workspace, OFF_MESSAGE.to_string(), cx);
            } else if let Some(view) = workspace.active_item_as::<ReviewView>(cx) {
                let count = action.count.unwrap_or(1).max(1) as isize;
                view.update(cx, |view, cx| view.step_hunk(count, window, cx));
            }
        },
    );
    workspace.register_action(
        |workspace,
         action: &review::PreviousHunk,
         window: &mut Window,
         cx: &mut Context<Workspace>| {
            if !ReviewSettings::get_global(cx).enabled {
                show_toast(workspace, OFF_MESSAGE.to_string(), cx);
            } else if let Some(view) = workspace.active_item_as::<ReviewView>(cx) {
                let count = action.count.unwrap_or(1).max(1) as isize;
                view.update(cx, |view, cx| view.step_hunk(-count, window, cx));
            }
        },
    );
    workspace.register_action(
        |workspace, action: &review::NextFile, window: &mut Window, cx: &mut Context<Workspace>| {
            if !ReviewSettings::get_global(cx).enabled {
                show_toast(workspace, OFF_MESSAGE.to_string(), cx);
            } else if let Some(view) = workspace.active_item_as::<ReviewView>(cx) {
                let count = action.count.unwrap_or(1).max(1) as isize;
                view.update(cx, |view, cx| view.step_file(count, window, cx));
            }
        },
    );
    workspace.register_action(
        |workspace,
         action: &review::PreviousFile,
         window: &mut Window,
         cx: &mut Context<Workspace>| {
            if !ReviewSettings::get_global(cx).enabled {
                show_toast(workspace, OFF_MESSAGE.to_string(), cx);
            } else if let Some(view) = workspace.active_item_as::<ReviewView>(cx) {
                let count = action.count.unwrap_or(1).max(1) as isize;
                view.update(cx, |view, cx| view.step_file(-count, window, cx));
            }
        },
    );
}

/// Registers `review: toggle viewed` and `review: open in editor`: the off toast while
/// `review.enabled` is false, else they act on the file and line at the cursor of the active
/// Review tab.
fn register_viewed_and_editor(workspace: &mut Workspace) {
    workspace.register_action(
        |workspace, _: &review::ToggleViewed, _: &mut Window, cx: &mut Context<Workspace>| {
            if !ReviewSettings::get_global(cx).enabled {
                show_toast(workspace, OFF_MESSAGE.to_string(), cx);
            } else if let Some(view) = workspace.active_item_as::<ReviewView>(cx) {
                view.update(cx, |view, cx| view.toggle_viewed_at_point(cx));
            }
        },
    );
    workspace.register_action(
        |workspace, _: &review::OpenInEditor, window: &mut Window, cx: &mut Context<Workspace>| {
            if !ReviewSettings::get_global(cx).enabled {
                show_toast(workspace, OFF_MESSAGE.to_string(), cx);
            } else if let Some(view) = workspace.active_item_as::<ReviewView>(cx) {
                view.update(cx, |view, cx| view.open_in_editor(window, cx));
            }
        },
    );
}

/// Registers `review: run workflow`: the off toast while `review.enabled` is false, else it opens
/// the start dialog of the active Review tab, if the active item is one.
fn register_run_workflow(workspace: &mut Workspace) {
    workspace.register_action(
        |workspace, _: &review::RunWorkflow, window: &mut Window, cx: &mut Context<Workspace>| {
            if !ReviewSettings::get_global(cx).enabled {
                show_toast(workspace, OFF_MESSAGE.to_string(), cx);
            } else if let Some(view) = workspace.active_item_as::<ReviewView>(cx) {
                crate::start_dialog::open(workspace, &view, window, cx);
            }
        },
    );
}

/// Registers `review: add note`, `review: add pr note` and `review: edit note`: the off toast while
/// `review.enabled` is false, else each opens an editor block in the diff of the active Review tab.
fn register_note_actions(workspace: &mut Workspace) {
    workspace.register_action(
        |workspace, _: &review::AddNote, window: &mut Window, cx: &mut Context<Workspace>| {
            if !ReviewSettings::get_global(cx).enabled {
                show_toast(workspace, OFF_MESSAGE.to_string(), cx);
            } else if let Some(view) = workspace.active_item_as::<ReviewView>(cx) {
                view.update(cx, |view, cx| view.add_note(window, cx));
            }
        },
    );
    workspace.register_action(
        |workspace, _: &review::AddPrNote, window: &mut Window, cx: &mut Context<Workspace>| {
            if !ReviewSettings::get_global(cx).enabled {
                show_toast(workspace, OFF_MESSAGE.to_string(), cx);
            } else if let Some(view) = workspace.active_item_as::<ReviewView>(cx) {
                view.update(cx, |view, cx| view.add_pr_note(window, cx));
            }
        },
    );
    workspace.register_action(
        |workspace, _: &review::EditNote, window: &mut Window, cx: &mut Context<Workspace>| {
            if !ReviewSettings::get_global(cx).enabled {
                show_toast(workspace, OFF_MESSAGE.to_string(), cx);
            } else if let Some(diff) = active_diff(workspace, cx) {
                crate::diff_notes::edit_note(workspace, &diff, window, cx);
            }
        },
    );
    workspace.register_action(
        |workspace, _: &review::DeleteNote, window: &mut Window, cx: &mut Context<Workspace>| {
            if !ReviewSettings::get_global(cx).enabled {
                show_toast(workspace, OFF_MESSAGE.to_string(), cx);
            } else if let Some(diff) = active_diff(workspace, cx) {
                crate::diff_notes::delete_note(workspace, &diff, window, cx);
            }
        },
    );
    workspace.register_action(
        |workspace, _: &review::PruneNotes, _: &mut Window, cx: &mut Context<Workspace>| {
            if !ReviewSettings::get_global(cx).enabled {
                show_toast(workspace, OFF_MESSAGE.to_string(), cx);
            } else if let Some(diff) = active_diff(workspace, cx) {
                crate::diff_notes::prune_notes(workspace, &diff, cx);
            }
        },
    );
    workspace.register_action(
        |workspace, _: &review::OpenNotesFile, window: &mut Window, cx: &mut Context<Workspace>| {
            if !ReviewSettings::get_global(cx).enabled {
                show_toast(workspace, OFF_MESSAGE.to_string(), cx);
            } else if let Some(diff) = active_diff(workspace, cx) {
                crate::diff_notes::open_notes_file(workspace, &diff, window, cx);
            }
        },
    );
    workspace.register_action(
        |workspace, action: &review::NextNote, window: &mut Window, cx: &mut Context<Workspace>| {
            if !ReviewSettings::get_global(cx).enabled {
                show_toast(workspace, OFF_MESSAGE.to_string(), cx);
            } else if let Some(view) = workspace.active_item_as::<ReviewView>(cx) {
                let count = action.count.unwrap_or(1).max(1) as isize;
                view.update(cx, |view, cx| view.step_note(count, window, cx));
            }
        },
    );
    workspace.register_action(
        |workspace,
         action: &review::PreviousNote,
         window: &mut Window,
         cx: &mut Context<Workspace>| {
            if !ReviewSettings::get_global(cx).enabled {
                show_toast(workspace, OFF_MESSAGE.to_string(), cx);
            } else if let Some(view) = workspace.active_item_as::<ReviewView>(cx) {
                let count = action.count.unwrap_or(1).max(1) as isize;
                view.update(cx, |view, cx| view.step_note(-count, window, cx));
            }
        },
    );
}

/// The diff of the active Review tab, if the active item is one that has its diff.
fn active_diff(workspace: &Workspace, cx: &App) -> Option<Entity<DiffSurface>> {
    workspace
        .active_item_as::<ReviewView>(cx)
        .and_then(|view| view.read(cx).diff().cloned())
}

/// Registers the thread writes: `review: reply`, `review: resolve thread`,
/// `review: unresolve thread` and `review: new thread`. Each shows the off toast while
/// `review.enabled` is false, else acts on the active Review tab: a reply or a new thread opens an
/// editor, a resolve or an unresolve asks at once. Every write is made, after a question, through
/// [`crate::writes::post_with_confirm`].
fn register_thread_writes(workspace: &mut Workspace) {
    fn register_write<A: gpui::Action>(
        workspace: &mut Workspace,
        run: fn(&mut ReviewView, &mut Window, &mut Context<ReviewView>),
    ) {
        workspace.register_action(
            move |workspace, _: &A, window: &mut Window, cx: &mut Context<Workspace>| {
                if !ReviewSettings::get_global(cx).enabled {
                    show_toast(workspace, OFF_MESSAGE.to_string(), cx);
                } else if let Some(view) = workspace.active_item_as::<ReviewView>(cx) {
                    view.update(cx, |view, cx| run(view, window, cx));
                }
            },
        );
    }
    register_write::<review::Reply>(workspace, ReviewView::reply);
    register_write::<review::ResolveThread>(workspace, |view, window, cx| {
        view.set_thread_resolved(true, window, cx)
    });
    register_write::<review::UnresolveThread>(workspace, |view, window, cx| {
        view.set_thread_resolved(false, window, cx)
    });
    register_write::<review::NewThread>(workspace, ReviewView::new_thread);
}

/// Registers `review: post note`: the off toast while `review.enabled` is false, else it posts the
/// note nearest to the cursor in the active Review tab, after a question, through
/// [`crate::writes::post_with_confirm`].
fn register_post_note(workspace: &mut Workspace) {
    workspace.register_action(
        |workspace, _: &review::PostNote, window: &mut Window, cx: &mut Context<Workspace>| {
            if !ReviewSettings::get_global(cx).enabled {
                show_toast(workspace, OFF_MESSAGE.to_string(), cx);
            } else if let Some(view) = workspace.active_item_as::<ReviewView>(cx) {
                let (diff, clock) = {
                    let view = view.read(cx);
                    (view.diff().cloned(), view.clock())
                };
                if let Some(diff) = diff {
                    crate::diff_notes::post_note(workspace, &diff, clock, window, cx);
                }
            }
        },
    );
}

/// Registers `review: submit`, `review: save draft body` and `review: cycle verdict`: the off toast while `review.enabled`
/// is false, else `review: submit` opens the submit dialog of the active Review tab and
/// `review: save draft body` saves the summary of the open submit dialog and `review: cycle verdict`
/// picks its next verdict.
fn register_submit(workspace: &mut Workspace) {
    workspace.register_action(
        |workspace, _: &review::Submit, window: &mut Window, cx: &mut Context<Workspace>| {
            if !ReviewSettings::get_global(cx).enabled {
                show_toast(workspace, OFF_MESSAGE.to_string(), cx);
            } else if let Some(view) = workspace.active_item_as::<ReviewView>(cx) {
                crate::submit::open(workspace, &view, window, cx);
            }
        },
    );
    workspace.register_action(
        |workspace, _: &review::SaveDraftBody, _: &mut Window, cx: &mut Context<Workspace>| {
            if !ReviewSettings::get_global(cx).enabled {
                show_toast(workspace, OFF_MESSAGE.to_string(), cx);
            } else {
                crate::submit::save_draft_body(workspace, cx);
            }
        },
    );
    workspace.register_action(
        |workspace, _: &review::CycleVerdict, _: &mut Window, cx: &mut Context<Workspace>| {
            if !ReviewSettings::get_global(cx).enabled {
                show_toast(workspace, OFF_MESSAGE.to_string(), cx);
            } else {
                crate::submit::cycle_verdict(workspace, cx);
            }
        },
    );
}

/// Registers `review: dump state`: the off toast while `review.enabled` is false, else (in a debug
/// build) it writes the state of the active Review tab to `<logs>/review-state.txt`.
fn register_dump_state(workspace: &mut Workspace) {
    workspace.register_action(
        |workspace, _: &review::DumpState, _: &mut Window, cx: &mut Context<Workspace>| {
            if !ReviewSettings::get_global(cx).enabled {
                show_toast(workspace, OFF_MESSAGE.to_string(), cx);
            } else if let Some(view) = workspace.active_item_as::<ReviewView>(cx)
                && let Err(error) = view.read(cx).write_dump(cx)
            {
                log::warn!("could not write the review state: {error}");
            }
        },
    );
}

/// Registers `review: show artifacts`, `review: toggle artifacts strip` and `review: regenerate
/// artifact`: the off toast while `review.enabled` is false, else each acts on the active Review
/// tab.
fn register_artifact_actions(workspace: &mut Workspace) {
    workspace.register_action(
        |workspace, _: &review::ShowArtifacts, _: &mut Window, cx: &mut Context<Workspace>| {
            if !ReviewSettings::get_global(cx).enabled {
                show_toast(workspace, OFF_MESSAGE.to_string(), cx);
            } else if let Some(view) = workspace.active_item_as::<ReviewView>(cx) {
                view.update(cx, |view, cx| view.show_artifacts(cx));
            }
        },
    );
    workspace.register_action(
        |workspace,
         _: &review::ToggleArtifactsStrip,
         _: &mut Window,
         cx: &mut Context<Workspace>| {
            if !ReviewSettings::get_global(cx).enabled {
                show_toast(workspace, OFF_MESSAGE.to_string(), cx);
            } else if let Some(view) = workspace.active_item_as::<ReviewView>(cx) {
                view.update(cx, |view, cx| view.toggle_artifacts_strip(cx));
            }
        },
    );
    workspace.register_action(
        |workspace,
         _: &review::RegenerateArtifact,
         window: &mut Window,
         cx: &mut Context<Workspace>| {
            if !ReviewSettings::get_global(cx).enabled {
                show_toast(workspace, OFF_MESSAGE.to_string(), cx);
            } else if let Some(view) = workspace.active_item_as::<ReviewView>(cx) {
                let started = crate::strip::regenerate(
                    &view,
                    cx.try_global::<bongos_workflow::WorkflowEngine>().cloned(),
                    std::sync::Arc::new(bongos_workflow::task_link::StoreWrites),
                    window,
                    cx,
                );
                cx.spawn(async move |workspace, cx| {
                    if let Err(message) = started.await {
                        workspace
                            .update(cx, |workspace, cx| show_toast(workspace, message, cx))
                            .ok();
                    }
                })
                .detach();
            }
        },
    );
}

/// Registers the entry commands: `task: new review`, `review: start`, `review: open`,
/// `review: exit`, `review: switch pr`, `review: diff against trunk` and `review: ask agent`. Each
/// shows the off toast while `review.enabled` is false.
fn register_entry_actions(workspace: &mut Workspace) {
    fn register_entry<A: gpui::Action>(
        workspace: &mut Workspace,
        run: fn(&mut Workspace, &mut Window, &mut Context<Workspace>),
    ) {
        workspace.register_action(
            move |workspace, _: &A, window: &mut Window, cx: &mut Context<Workspace>| {
                if !ReviewSettings::get_global(cx).enabled {
                    show_toast(workspace, OFF_MESSAGE.to_string(), cx);
                } else {
                    run(workspace, window, cx);
                }
            },
        );
    }
    register_entry::<task::NewReview>(workspace, crate::entry::ask_and_run);
    register_entry::<review::Start>(workspace, crate::entry::start);
    register_entry::<review::Open>(workspace, crate::entry::open);
    register_entry::<review::Exit>(workspace, |workspace, window, cx| {
        crate::entry::exit(workspace, window, cx);
    });
    register_entry::<review::SwitchPr>(workspace, crate::entry::switch_pr);
    register_entry::<review::DiffAgainstTrunk>(workspace, |workspace, _, cx| {
        crate::entry::diff_against_trunk(workspace, cx);
    });
    register_entry::<review::AskAgent>(workspace, |workspace, window, cx| {
        crate::entry::ask_agent(workspace, window, cx);
    });
}

/// Registers the handlers of the actions of Review mode on `workspace`.
pub fn register(workspace: &mut Workspace) {
    register_entry_actions(workspace);
    register_run_workflow(workspace);
    register_artifact_actions(workspace);
    register_toggle_layout(workspace);
    register_viewed_and_editor(workspace);
    register_details_actions(workspace);
    register_thread_writes(workspace);
    register_note_actions(workspace);
    register_action::<review::SaveInput>(workspace);
    register_action::<review::CancelInput>(workspace);
    register_post_note(workspace);
    register_submit(workspace);
    register_refresh(workspace);
    register_toggle_file_tree(workspace);
    register_diff_actions(workspace);
    register_dump_state(workspace);
    register_diff_navigation(workspace);
    register_thread_navigation(workspace);
}
