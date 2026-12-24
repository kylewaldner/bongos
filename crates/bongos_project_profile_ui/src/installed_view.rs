//! `project profile: uninstall`, `project profile: show installed` and the notices of timers that
//! fired for a project this machine no longer knows (D13, D10).
//!
//! - `project profile: uninstall` opens the confirmation view in uninstall mode for the installed
//!   profile of the project open in the window (the active one when several are installed). It
//!   always asks. With no install record it says so, lists what exists at the profile's install
//!   paths (expanded from master when the repository is there) and removes nothing.
//! - `project profile: show installed` lists every `manifest.toml` of the store with its project,
//!   profile and time, marked "orphaned: repository missing" when this machine has no location
//!   for the project or its folders are gone; `u` on a row opens the uninstall of that row, from
//!   the manifest alone.
//! - At window start the new lines of the scheduled-misses file give one notice per project.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use bongos_project_repo::{Location, RepositoryLocations};
use editor::Editor;
use gpui::{
    App, AppContext as _, Context, Entity, EventEmitter, FocusHandle, Focusable,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString, Styled as _,
    WeakEntity, Window, div,
};
use language::{Buffer, Capability, Point};
use workspace::item::{Item, ItemEvent};
use workspace::notifications::NotificationId;
use workspace::{Toast, Workspace};

use crate::install_view::{InstallViewEvent, ProfileInstallView, project_profile_install};
use bongos_project_profile::install_review::{KEY_CONTEXT, Target, UninstallTarget, install_paths};
use bongos_project_profile::lane_source::ProfileLaneSource;
use bongos_project_profile::store::Store;
use bongos_project_profile::timers::TimerSetup;
use bongos_project_profile::uninstall::{
    InstalledRow, installed_rows, installed_text, no_manifest_text, read_misses,
};
use bongos_project_profile::uninstall_review::{
    choose, location_of, prepare_uninstall, uninstall_context,
};

/// Opens the uninstall view of `target` in `workspace`.
fn open_uninstall(
    workspace: &mut Workspace,
    target: UninstallTarget,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let weak = cx.entity().downgrade();
    let view = cx.new(|cx| ProfileInstallView::new_uninstall(target, weak, window, cx));
    workspace.add_item_to_active_pane(Box::new(view), None, true, window, cx);
}

/// `project profile: uninstall` for `project`, or for `slug` of it when given (a row of show
/// installed): reads the store off the main thread, then opens the uninstall view.
pub(crate) fn uninstall_command(
    source: ProfileLaneSource,
    project: String,
    slug: Option<String>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let store = source.profiles().store().clone();
    let location = location_of(&project, cx);
    cx.spawn_in(window, async move |workspace, cx| {
        let chosen = {
            let store = store.clone();
            let project = project.clone();
            cx.background_spawn(async move { choose(&store, &project, slug) })
                .await
        };
        let master_paths = match (&chosen.manifest_name, &chosen.slug) {
            (None, Some(slug)) => master_paths(&source, &project, slug, cx).await,
            _ => BTreeSet::new(),
        };
        let Some(slug) = chosen.slug else {
            let text = no_manifest_text(&project, None, &BTreeSet::new());
            let Ok(context) = cx.update(|_, cx| {
                uninstall_context(&source, &project, &project, "", location.clone(), cx)
            }) else {
                return;
            };
            let target = UninstallTarget {
                context: Arc::new(context),
                lines: None,
                text,
                profiles: source.profiles().clone(),
            };
            workspace
                .update_in(cx, |workspace, window, cx| {
                    open_uninstall(workspace, target, window, cx)
                })
                .ok();
            return;
        };
        let project_name = chosen.manifest_name.unwrap_or_else(|| project.clone());
        let Ok(context) = cx.update(|_, cx| {
            uninstall_context(&source, &project, &project_name, &slug, location, cx)
        }) else {
            return;
        };
        let profiles = source.profiles().clone();
        let target = cx
            .background_spawn(async move { prepare_uninstall(context, master_paths, profiles) })
            .await;
        workspace
            .update_in(cx, |workspace, window, cx| {
                open_uninstall(workspace, target, window, cx)
            })
            .ok();
    })
    .detach();
}
/// The install paths of profile `slug` at master, as they expand here; empty when the project is
/// not open, has no verified commit or master lacks the profile.
async fn master_paths(
    source: &ProfileLaneSource,
    project: &str,
    slug: &str,
    cx: &mut gpui::AsyncWindowContext,
) -> BTreeSet<String> {
    let Some(commit) = source.repos().verified_commit(project) else {
        return BTreeSet::new();
    };
    let Ok(loading) = cx.update(|_, cx| source.load_commit(project, &commit, cx)) else {
        return BTreeSet::new();
    };
    let Some(at) = loading.await else {
        return BTreeSet::new();
    };
    let target = Target {
        source: source.clone(),
        project: project.to_string(),
        project_name: project.to_string(),
        repository: None,
        slug: slug.to_string(),
        commit,
        at,
        timers: TimerSetup::here(),
        show_only: true,
    };
    cx.update(|_, _| install_paths(&target)).unwrap_or_default()
}

/// The list of `project profile: show installed`.
pub struct ProfileInstalledView {
    source: ProfileLaneSource,
    rows: Vec<InstalledRow>,
    /// The row of the list each line of the text is.
    at: BTreeMap<u32, usize>,
    workspace: WeakEntity<Workspace>,
    buffer: Entity<Buffer>,
    editor: Entity<Editor>,
}

impl EventEmitter<InstallViewEvent> for ProfileInstalledView {}

impl ProfileInstalledView {
    pub(crate) fn new(
        source: ProfileLaneSource,
        rows: Vec<InstalledRow>,
        workspace: WeakEntity<Workspace>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let (text, at) = installed_text(&rows);
        let buffer = cx.new(|cx| {
            let mut buffer = Buffer::local(text, cx);
            buffer.set_capability(Capability::ReadOnly, cx);
            buffer
        });
        let editor = cx.new(|cx| {
            let mut editor = Editor::for_buffer(buffer.clone(), None, window, cx);
            editor.set_read_only(true);
            editor
        });
        Self {
            source,
            rows,
            at,
            workspace,
            buffer,
            editor,
        }
    }

    /// The text of the view now.
    pub fn text(&self, cx: &App) -> String {
        self.buffer.read(cx).text()
    }

    pub fn rows(&self) -> &[InstalledRow] {
        &self.rows
    }

    /// The installed row on line `row` of the text.
    pub fn row_at(&self, row: u32) -> Option<&InstalledRow> {
        self.at.get(&row).and_then(|index| self.rows.get(*index))
    }

    /// `u`: opens the uninstall of the row on the cursor's line.
    fn uninstall_row(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let row = self.editor.update(cx, |editor, cx| {
            let snapshot = editor.display_snapshot(cx);
            editor.selections.newest::<Point>(&snapshot).head().row
        });
        let Some(row) = self.row_at(row).cloned() else {
            return;
        };
        let source = self.source.clone();
        let workspace = self.workspace.clone();
        window.defer(cx, move |window, cx| {
            workspace
                .update(cx, |_, cx| {
                    uninstall_command(source, row.project, Some(row.slug), window, cx)
                })
                .ok();
        });
    }
}

impl Render for ProfileInstalledView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .key_context(KEY_CONTEXT)
            .on_action(cx.listener(
                |this, _: &project_profile_install::UninstallRow, window, cx| {
                    this.uninstall_row(window, cx)
                },
            ))
            .on_action(
                cx.listener(|_, _: &project_profile_install::Cancel, _, cx| {
                    cx.emit(InstallViewEvent::Close)
                }),
            )
            .size_full()
            .child(self.editor.clone())
    }
}

impl Focusable for ProfileInstalledView {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.editor.focus_handle(cx)
    }
}

impl Item for ProfileInstalledView {
    type Event = InstallViewEvent;

    fn major_mode(&self, _: &gpui::App) -> Option<bongos_buffers_model::ModeName> {
        Some(bongos_buffers_model::ModeName::new(
            "profile-installed-mode",
        ))
    }

    fn tab_content_text(&self, _detail: usize, _cx: &App) -> SharedString {
        "Installed project profiles".into()
    }

    fn to_item_events(event: &InstallViewEvent, f: &mut dyn FnMut(ItemEvent)) {
        match event {
            InstallViewEvent::Close => f(ItemEvent::CloseItem),
        }
    }
}

/// The rows of every installed manifest of the store, read off the main thread.
pub(crate) fn read_rows(store: Store, locations: BTreeMap<String, Location>) -> Vec<InstalledRow> {
    installed_rows(&store.installed(), &|project| {
        locations.get(project).cloned()
    })
}

/// `project profile: show installed`.
pub(crate) fn show_installed(
    source: ProfileLaneSource,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let store = source.profiles().store().clone();
    let locations: BTreeMap<String, Location> = cx
        .try_global::<RepositoryLocations>()
        .map(|locations| {
            locations
                .locations()
                .iter()
                .map(|location| (location.id.clone(), location.clone()))
                .collect()
        })
        .unwrap_or_default();
    cx.spawn_in(window, async move |workspace, cx| {
        let rows = cx
            .background_spawn(async move { read_rows(store, locations) })
            .await;
        workspace
            .update_in(cx, |workspace, window, cx| {
                let weak = cx.entity().downgrade();
                let view = cx.new(|cx| ProfileInstalledView::new(source, rows, weak, window, cx));
                workspace.add_item_to_active_pane(Box::new(view), None, true, window, cx);
            })
            .ok();
    })
    .detach();
}

/// Whether this process showed the scheduled-miss notices already.
static MISSES_READ: AtomicBool = AtomicBool::new(false);

/// At the first window: reads the new lines of the scheduled-misses file and shows one notice
/// per project.
pub(crate) fn show_misses(store: Store, cx: &mut Context<Workspace>) {
    if MISSES_READ.swap(true, Ordering::SeqCst) {
        return;
    }
    let state_dir = paths::state_dir().clone();
    cx.spawn(async move |workspace, cx| {
        let notices = cx
            .background_spawn(async move { read_misses(&state_dir, &store) })
            .await;
        for (index, notice) in notices.into_iter().enumerate() {
            workspace
                .update(cx, |workspace, cx| {
                    workspace.show_toast(
                        Toast::new(NotificationId::composite::<ScheduledMiss>(index), notice),
                        cx,
                    )
                })
                .ok();
        }
    })
    .detach();
}

/// The notices of timers that found no repository.
struct ScheduledMiss;
