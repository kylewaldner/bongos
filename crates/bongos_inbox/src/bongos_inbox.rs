//! The inbox in the app: the `inbox` settings and the global [`Inbox`], an entity that scans the
//! inbox directory (`<bongos root>/inbox`) on the background executor, watches it for deliveries
//! and moves made by other processes, and marks items read or unread and archives them.
//!
//! While `inbox.enabled` is true the layout is created when missing, the root is watched and
//! `new/` and `cur/` are added to the watcher (the Linux watcher is not recursive). `tmp/` and
//! `archive/` are not watched, and the scan never reads `tmp/`, so a file still being written
//! never shows. An event under `new/` or `cur/` rescans; an event for the root, `new/` or `cur/`
//! itself (someone deleted and recreated the directory) adds them to the watcher again and
//! rescans. A periodic rescan, every [`RESCAN_INTERVAL`], is the safety net for events the
//! watcher missed. Rescans never overlap: triggers that arrive while one runs are merged into at
//! most one more.
//!
//! Operations go through the same queue as scans, so one background task runs at a time. An
//! operation names its item by unique and inode, finds it in the latest snapshot, checks the file
//! is still there, changes it and scans at once, so its row changes before the watcher event
//! arrives; the rescan that event causes finds the same names and changes nothing. An item moved
//! or removed by hand is reported and left alone.
//!
//! Every scan also resolves each item's `target` (see [`targets`]) to tell stale rows.

mod actions;
mod badge;
#[cfg(debug_assertions)]
mod dump;
mod item;
mod modal;
pub mod rows;
#[cfg(debug_assertions)]
mod sidebar;
mod view;

use command_palette_hooks::CommandPaletteFilter;
use fs::Fs;
use gpui::{App, actions};
use settings::{Settings as _, SettingsStore};
use std::any::TypeId;
use std::path::PathBuf;
use std::sync::Arc;
use workspace::Workspace;

#[cfg(test)]
use {
    bongos_inbox_model::format::Item,
    bongos_inbox_model::maildir::{self, ARCHIVE, CUR, NEW},
    futures::{FutureExt as _, StreamExt as _},
    gpui::{AppContext as _, Entity},
    std::os::unix::fs::MetadataExt as _,
    std::path::Path,
    std::rc::Rc,
};

pub use bongos_inbox_engine::{
    Inbox, InboxDirs, InboxEvent, InboxSettings, InboxState, MOVED_MESSAGE, OFF_MESSAGE, OpOutcome,
    Operation, RESCAN_INTERVAL, Reporter, RescanTimer, Snapshot, Stats, WATCH_LATENCY, exporter,
    init_engine, periodic_rescan, remote, set_work_tree, targets,
};

pub use actions::{ActionHandler, ActionOutcome, InboxActions, ItemRef};
pub use badge::{InboxBadge, badge_label};
pub use bongos_inbox_engine::targets::{Located, TargetResolvers, TargetState};
pub use item::{ActionCap, Block, ItemDetail, LineKind, Paragraph};
pub use modal::ItemModal;
pub use view::{
    Clock, InboxView, Layout, SourceNoteSource, now, set_clock, set_source_note_source,
};

#[cfg(debug_assertions)]
pub use dump::{DUMP_FILE, DumpDir};
#[cfg(debug_assertions)]
pub use sidebar::InboxSidebar;

actions!(
    inbox,
    [
        /// Opens the inbox, or focuses it when this window shows it already.
        Open,
        /// Moves the inbox cursor to the next row.
        Next,
        /// Moves the inbox cursor to the previous row.
        Previous,
        /// Scans the inbox directory again.
        Refresh,
        /// Marks the item under the inbox cursor read and shows it: in the item pane, which takes
        /// the focus, or in the modal.
        OpenItem,
        /// Same as `inbox: open item`.
        FocusItem,
        /// Moves the focus from the item pane back to the list.
        FocusList,
        /// Opens the file of the item under the inbox cursor in a read-only editor tab.
        OpenFile,
        /// Marks the item under the inbox cursor unread.
        MarkUnread,
        /// Archives the item under the inbox cursor, or every item of the group under it.
        Dismiss,
        /// Runs the first registered action of the item under the inbox cursor.
        Accept,
        /// Opens the target of the item under the inbox cursor.
        OpenTarget,
        /// Asks for a kind or a source and shows only the inbox items of it; `all` clears it.
        Filter,
    ]
);

#[cfg(debug_assertions)]
actions!(
    inbox,
    [
        /// Debug builds only: writes the unread count and the rows of the inbox (of this window's
        /// inbox view when it has one) to `inbox-view.txt` in the logs directory.
        DumpView,
        /// Debug builds only: shows the inbox list alone, in the sidebar layout, in a panel of the
        /// right dock; RET on a row opens the item in a modal.
        OpenAsSidebar
    ]
);

/// Registers the `inbox` settings and creates the global [`Inbox`] (see
/// [`bongos_inbox_engine::init`]), then the views' actions, the minibuffer reporter and the open
/// worktrees the targets resolve against.
pub fn init(dirs: InboxDirs, fs: Arc<dyn Fs>, cx: &mut App) {
    bongos_inbox_engine::init(dirs, fs, cx);
    if let Some(inbox) = Inbox::global(cx) {
        inbox.update(cx, |inbox, _| wire(inbox));
    }
    register_actions(cx);
}

/// Points the engine's reporter at the active window's minibuffer and its relative-path targets at
/// the open workspaces' worktrees.
fn wire(inbox: &mut InboxState) {
    inbox.set_reporter(report_in_minibuffer);
    inbox
        .resolvers_mut()
        .set_worktree_roots(open_worktree_roots);
}

/// Shows `text` as an error in the active window's minibuffer, or logs it without a window.
fn report_in_minibuffer(text: &str, cx: &mut App) {
    let shown = cx.active_window().is_some_and(|window| {
        window
            .update(cx, |_, window, cx| {
                bongos_minibuffer::error(window, cx, text.to_string());
            })
            .is_ok()
    });
    if !shown {
        log::error!("inbox: {text}");
    }
}

/// The roots of the visible worktrees of every open workspace.
fn open_worktree_roots(cx: &App) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    for window in cx.windows() {
        let Some(window) = window.downcast::<workspace::MultiWorkspace>() else {
            continue;
        };
        let Ok(multi) = window.read(cx) else {
            continue;
        };
        for workspace in multi.workspaces() {
            for worktree in workspace.read(cx).visible_worktrees(cx) {
                roots.push(worktree.read(cx).abs_path().to_path_buf());
            }
        }
    }
    roots
}

/// Registers the workspace-level handlers on every workspace: `inbox: open`, `inbox: refresh`
/// and, in debug builds, `inbox: dump view` and `inbox: open as sidebar`. The cursor and read actions are the view's.
fn register_actions(cx: &mut App) {
    cx.default_global::<InboxActions>();
    cx.observe_new(|workspace: &mut Workspace, _, _| register(workspace))
        .detach();
}

fn register(workspace: &mut Workspace) {
    workspace
        .register_action(|workspace, _: &Open, window, cx| view::open(workspace, window, cx))
        .register_action(|_, _: &Refresh, _, cx| {
            if let Some(inbox) = Inbox::global(cx) {
                inbox.update(cx, |inbox, _| inbox.refresh());
            }
        });
    #[cfg(debug_assertions)]
    workspace.register_action(|workspace, _: &DumpView, window, cx| {
        dump::dump_view(workspace, window, cx)
    });
    #[cfg(debug_assertions)]
    workspace.register_action(|workspace, _: &OpenAsSidebar, window, cx| {
        sidebar::open_as_sidebar(workspace, window, cx)
    });
}

/// The inbox's actions, which the command palette shows only while `inbox.enabled` is true.
pub fn action_types() -> Vec<TypeId> {
    #[allow(unused_mut)]
    let mut types = vec![
        TypeId::of::<Open>(),
        TypeId::of::<Next>(),
        TypeId::of::<Previous>(),
        TypeId::of::<Refresh>(),
        TypeId::of::<OpenItem>(),
        TypeId::of::<FocusItem>(),
        TypeId::of::<FocusList>(),
        TypeId::of::<OpenFile>(),
        TypeId::of::<MarkUnread>(),
        TypeId::of::<Dismiss>(),
        TypeId::of::<Accept>(),
        TypeId::of::<OpenTarget>(),
        TypeId::of::<Filter>(),
    ];
    #[cfg(debug_assertions)]
    {
        types.push(TypeId::of::<DumpView>());
        types.push(TypeId::of::<OpenAsSidebar>());
    }
    types
}

/// Hides the inbox's actions from the command palette while `inbox.enabled` is false and shows
/// them while it is true. Call after `command_palette_hooks::init`.
pub fn init_palette(cx: &mut App) {
    sync_palette(cx);
    cx.observe_global::<SettingsStore>(sync_palette).detach();
}

fn sync_palette(cx: &mut App) {
    let enabled = InboxSettings::get_global(cx).enabled;
    let types = action_types();
    CommandPaletteFilter::update_global(cx, |filter, _| {
        if enabled {
            filter.show_action_types(&types);
        } else {
            filter.hide_action_types(&types);
        }
    });
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod badge_tests;

#[cfg(test)]
mod view_tests;

#[cfg(test)]
mod dismiss_tests;

#[cfg(test)]
mod actions_tests;

#[cfg(test)]
mod filter_tests;
