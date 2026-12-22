//! Zed's project tree, outline, debugger and git panel as surface buffers. While
//! `buffers.enabled` is on, each workspace gets a hidden `project-tree-mode` buffer over a
//! `ProjectPanel`, an `outline-mode` buffer over an `OutlinePanel`, a `debugger-mode` buffer over a
//! `DebugPanel` and a `git-mode` buffer over a `GitPanel` instead of the docked panels, and the
//! show commands put them in a side window on their panel's dock side at its default width. The
//! settings are a `settings-mode` buffer over the settings view: while buffers are enabled the
//! open-settings command shows it in the active window, and makes it only then, so no workspace
//! holds one until the command is run.

use std::{rc::Rc, sync::Arc};

use bongos_buffers_core::{
    live,
    surface::{self, Side, SurfaceSize, SurfaceSpec},
};
use collections::HashMap;
use dap::debugger_settings::DebuggerSettings;
use debugger_ui::debugger_panel::DebugPanel;
use git_ui::{git_panel::GitPanel, git_panel_settings::GitPanelSettings};
use gpui::{
    Action, App, AppContext as _, Context, Entity, EntityId, Global, Pixels, WeakEntity, Window,
    actions,
};
use outline_panel::{OutlinePanel, outline_panel_settings::OutlinePanelSettings};
use project::{Fs, Project, ProjectEntryId, WorktreeId};
use project_panel::{ProjectPanel, project_panel_settings::ProjectPanelSettings};
use settings::{DockPosition, DockSide, Settings as _, SettingsStore};
use settings_ui::SettingsWindow;
use workspace::{ModeName, Panel as _, ShowRule, Workspace, dock::PanelEvent};

actions!(
    project_tree,
    [
        /// Shows the project tree in its side window, or selects that window when it is shown.
        /// While buffers are off it toggles focus on the docked project panel instead, so a
        /// second `Show` moves focus out of the panel.
        Show
    ]
);

actions!(
    outline,
    [
        /// Shows the outline in its side window, or selects that window when it is shown.
        /// While buffers are off it toggles focus on the docked outline panel instead, so a
        /// second `ShowOutline` moves focus out of the panel.
        ShowOutline
    ]
);

actions!(
    git,
    [
        /// Shows the git panel in its side window, or selects that window when it is shown.
        /// While buffers are off it toggles focus on the docked git panel instead, so a second
        /// `ShowPanel` moves focus out of the panel.
        ShowPanel
    ]
);

/// The debugger's own namespace, apart from the project tree's `Show`.
mod debugger {
    use gpui::actions;

    actions!(
        debugger,
        [
            /// Shows the debugger in its side window, or selects that window when it is shown.
            Show
        ]
    );
}

pub use debugger::Show as ShowDebugger;

/// The share of the window the settings take on their side.
const SETTINGS_SHARE: f32 = 0.6;

/// Set while the open-settings command shows the settings, so the surface's constructor makes the
/// view then and not when a workspace is set up.
struct SettingsRequested;

impl Global for SettingsRequested {}

/// The width and height the debugger takes on its side: the panel's default size.
const DEBUGGER_SIZE: f32 = 300.;

/// What a surface needs of its workspace, kept so a surface can be made while the workspace is
/// being updated, the project tree's expanded directories, kept across a kill, and the git panel
/// the workspace's setup loaded.
struct WorkspaceParts {
    project: WeakEntity<Project>,
    fs: Arc<dyn Fs>,
    /// The project tree made last: only its expanded directories are kept, so a tree released
    /// late cannot hand its state to a later one.
    tree: Option<EntityId>,
    expanded_dirs: Option<HashMap<WorktreeId, Vec<ProjectEntryId>>>,
    /// Set while the setup loads the git panel with its saved state; the git surface waits for
    /// that panel instead of making a new one.
    git_loading: bool,
    loaded_git: Option<Entity<GitPanel>>,
}

#[derive(Default)]
struct Surfaces {
    workspaces: HashMap<EntityId, WorkspaceParts>,
    /// The side and size each surface was last registered with.
    placements: Option<[(Side, SurfaceSize); 4]>,
}

impl Global for Surfaces {}

/// Registers the project tree, outline, debugger and git surfaces, keeps their side and size in step with
/// the panels' `dock` and `default_width` settings, and adds the show commands to every
/// workspace.
pub fn init(cx: &mut App) {
    cx.default_global::<Surfaces>();
    register_surfaces(cx);
    register_settings(cx);
    settings_ui::set_embed_hook(Rc::new(show_settings), cx);
    cx.observe_global::<SettingsStore>(register_surfaces)
        .detach();
    cx.observe_new(
        |workspace: &mut Workspace, _: Option<&mut Window>, cx: &mut Context<Workspace>| {
            let parts = WorkspaceParts {
                project: workspace.project().downgrade(),
                fs: workspace.app_state().fs.clone(),
                tree: None,
                expanded_dirs: None,
                git_loading: false,
                loaded_git: None,
            };
            let workspace_id = cx.entity_id();
            cx.default_global::<Surfaces>()
                .workspaces
                .insert(workspace_id, parts);
            cx.on_release(move |_, cx| {
                if cx.has_global::<Surfaces>() {
                    cx.global_mut::<Surfaces>().workspaces.remove(&workspace_id);
                }
            })
            .detach();

            workspace.register_action(|workspace, _: &Show, window, cx| {
                show::<ProjectPanel>(
                    workspace,
                    &zed_actions::project_panel::ToggleFocus,
                    window,
                    cx,
                )
            });
            workspace.register_action(|workspace, _: &ShowOutline, window, cx| {
                show::<OutlinePanel>(workspace, &outline_panel::ToggleFocus, window, cx)
            });
            workspace.register_action(|workspace, _: &ShowDebugger, window, cx| {
                show::<DebugPanel>(
                    workspace,
                    &zed_actions::debug_panel::ToggleFocus,
                    window,
                    cx,
                )
            });
            workspace.register_action(|workspace, _: &ShowPanel, window, cx| {
                show::<GitPanel>(workspace, &git_ui::git_panel::ToggleFocus, window, cx)
            });
        },
    )
    .detach();
}

/// While buffers are enabled, shows the settings in the workspace's window and returns true; while
/// they are off, returns false and the settings open in a window of their own.
fn show_settings(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> bool {
    if !live::enabled(cx) {
        return false;
    }
    cx.set_global(SettingsRequested);
    workspace::buffers::show_surface::<SettingsWindow>(workspace, true, window, cx);
    cx.remove_global::<SettingsRequested>();
    true
}

fn register_settings(cx: &mut App) {
    surface::register_surface(
        SurfaceSpec::<SettingsWindow> {
            title: "Settings".into(),
            mode: ModeName::new("settings-mode"),
            side: Side::Right,
            size: SurfaceSize::Fraction(SETTINGS_SHARE),
            constructor: Rc::new(|_, window, cx| {
                if !cx.has_global::<SettingsRequested>() {
                    return None;
                }
                let original_window = window
                    .window_handle()
                    .downcast::<workspace::MultiWorkspace>();
                Some(cx.new(|cx| SettingsWindow::new_embedded(original_window, window, cx)))
            }),
            on_active: None,
            show_rule: ShowRule::Moves,
        },
        cx,
    );
}

/// While buffers are enabled, shows the surface of type `V` and focuses it; while they are off,
/// dispatches the panel's `toggle`, as before.
fn show<V: 'static>(
    workspace: &mut Workspace,
    toggle: &dyn Action,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    if live::enabled(cx) {
        workspace::buffers::show_surface::<V>(workspace, true, window, cx);
    } else {
        window.dispatch_action(toggle.boxed_clone(), cx);
    }
}

fn side(dock: DockSide) -> Side {
    match dock {
        DockSide::Left => Side::Left,
        DockSide::Right => Side::Right,
    }
}

fn side_of(position: DockPosition) -> Side {
    match position {
        DockPosition::Left => Side::Left,
        DockPosition::Right => Side::Right,
        DockPosition::Bottom => Side::Bottom,
    }
}

fn size(width: Pixels) -> SurfaceSize {
    SurfaceSize::Pixels(f32::from(width))
}

/// Registers the surfaces again when their side or size changed.
fn register_surfaces(cx: &mut App) {
    let tree = ProjectPanelSettings::get_global(cx);
    let outline = OutlinePanelSettings::get_global(cx);
    let debugger = DebuggerSettings::get_global(cx);
    let git = GitPanelSettings::get_global(cx);
    let placements = [
        (side(tree.dock), size(tree.default_width)),
        (side(outline.dock), size(outline.default_width)),
        (side_of(debugger.dock), SurfaceSize::Pixels(DEBUGGER_SIZE)),
        (side_of(git.dock.into()), size(git.default_width)),
    ];
    let surfaces = cx.default_global::<Surfaces>();
    if surfaces.placements == Some(placements) {
        return;
    }
    surfaces.placements = Some(placements);
    let [
        (tree_side, tree_size),
        (outline_side, outline_size),
        (debugger_side, debugger_size),
        (git_side, git_size),
    ] = placements;

    surface::register_surface(
        SurfaceSpec::<ProjectPanel> {
            title: "Project".into(),
            mode: ModeName::new("project-tree-mode"),
            side: tree_side,
            size: tree_size,
            constructor: Rc::new(make_project_tree),
            on_active: None,
            show_rule: ShowRule::Moves,
        },
        cx,
    );
    surface::register_surface(
        SurfaceSpec::<OutlinePanel> {
            title: "Outline".into(),
            mode: ModeName::new("outline-mode"),
            side: outline_side,
            size: outline_size,
            constructor: Rc::new(make_outline),
            on_active: Some(Rc::new(|panel, active, window, cx| {
                panel.set_active(active, window, cx)
            })),
            show_rule: ShowRule::Moves,
        },
        cx,
    );
    surface::register_surface(
        SurfaceSpec::<DebugPanel> {
            title: "Debugger".into(),
            mode: ModeName::new("debugger-mode"),
            side: debugger_side,
            size: debugger_size,
            constructor: Rc::new(make_debugger),
            on_active: None,
            show_rule: ShowRule::Moves,
        },
        cx,
    );
    surface::register_surface(
        SurfaceSpec::<GitPanel> {
            title: "Git".into(),
            mode: ModeName::new("git-mode"),
            side: git_side,
            size: git_size,
            constructor: Rc::new(make_git),
            on_active: None,
            show_rule: ShowRule::Moves,
        },
        cx,
    );
}

/// The project and file system of a workspace, as recorded when it was made.
fn parts(workspace: &WeakEntity<Workspace>, cx: &App) -> Option<(Entity<Project>, Arc<dyn Fs>)> {
    let parts = cx
        .try_global::<Surfaces>()?
        .workspaces
        .get(&workspace.entity_id())?;
    Some((parts.project.upgrade()?, parts.fs.clone()))
}

/// Makes a project tree with the directories the workspace's last one had expanded, and records
/// them again when it goes, so `C-x k` and a show bring the tree back as it was.
fn make_project_tree(
    workspace: WeakEntity<Workspace>,
    window: &mut Window,
    cx: &mut App,
) -> Option<Entity<ProjectPanel>> {
    let (project, fs) = parts(&workspace, cx)?;
    let panel = ProjectPanel::new_detached(workspace.clone(), project, fs, window, cx);
    let workspace_id = workspace.entity_id();
    let panel_id = panel.entity_id();
    let expanded = cx
        .default_global::<Surfaces>()
        .workspaces
        .get_mut(&workspace_id)
        .and_then(|parts| {
            parts.tree = Some(panel_id);
            parts.expanded_dirs.take()
        });
    if let Some(expanded) = expanded {
        panel.update(cx, |panel, cx| {
            panel.restore_expanded_dir_ids(expanded, window, cx)
        });
    }
    cx.observe_release(&panel, move |panel, cx| {
        let expanded = panel.expanded_dir_ids();
        if !cx.has_global::<Surfaces>() {
            return;
        }
        if let Some(parts) = cx
            .global_mut::<Surfaces>()
            .workspaces
            .get_mut(&workspace_id)
            && parts.tree == Some(panel_id)
        {
            parts.expanded_dirs = Some(expanded);
        }
    })
    .detach();
    show_on_activate(&panel, workspace, window, cx);
    Some(panel)
}

fn make_outline(
    workspace: WeakEntity<Workspace>,
    window: &mut Window,
    cx: &mut App,
) -> Option<Entity<OutlinePanel>> {
    let (project, fs) = parts(&workspace, cx)?;
    let panel = OutlinePanel::new_detached(workspace.clone(), project, fs, window, cx)?;
    show_on_activate(&panel, workspace, window, cx);
    Some(panel)
}

/// Takes the git panel the workspace's setup loaded, with its saved state and subscriptions.
/// While that load runs no panel is made; once it is done, or for a surface made again after a
/// kill, a new panel is made.
fn make_git(
    workspace: WeakEntity<Workspace>,
    window: &mut Window,
    cx: &mut App,
) -> Option<Entity<GitPanel>> {
    let (project, fs) = parts(&workspace, cx)?;
    let parts = cx
        .default_global::<Surfaces>()
        .workspaces
        .get_mut(&workspace.entity_id())?;
    let (loaded, loading) = (parts.loaded_git.take(), parts.git_loading);
    let panel = match loaded {
        Some(panel) => panel,
        None if loading => return None,
        None => GitPanel::new_detached(workspace.clone(), project, fs, window, cx),
    };
    show_on_activate(&panel, workspace, window, cx);
    Some(panel)
}

/// Marks the git panel of `workspace` as being loaded by its setup, so the git surface is made
/// from the loaded panel rather than a new one.
pub(crate) fn begin_git_load(workspace: EntityId, cx: &mut App) {
    if let Some(parts) = cx
        .default_global::<Surfaces>()
        .workspaces
        .get_mut(&workspace)
    {
        parts.git_loading = true;
    }
}

/// Ends the setup's git panel load: makes the workspace's hidden git surface from `loaded`, or
/// from a new panel when the load failed. A surface made meanwhile keeps its panel.
pub(crate) fn finish_git_load(
    workspace: &Entity<Workspace>,
    loaded: Option<Entity<GitPanel>>,
    window: &mut Window,
    cx: &mut App,
) {
    let workspace_id = workspace.entity_id();
    let Some(parts) = cx
        .default_global::<Surfaces>()
        .workspaces
        .get_mut(&workspace_id)
    else {
        return;
    };
    parts.git_loading = false;
    parts.loaded_git = loaded;
    surface::create_hidden(workspace, window, cx);
    if let Some(parts) = cx
        .default_global::<Surfaces>()
        .workspaces
        .get_mut(&workspace_id)
    {
        parts.loaded_git = None;
    }
}

/// Makes the debugger panel. Its sessions and its debug adapter store subscriptions live as long
/// as the panel does, so it is made hidden with the workspace and a session started before the
/// first show lands in it.
fn make_debugger(
    workspace: WeakEntity<Workspace>,
    window: &mut Window,
    cx: &mut App,
) -> Option<Entity<DebugPanel>> {
    let (project, fs) = parts(&workspace, cx)?;
    Some(DebugPanel::new_detached(workspace, project, fs, window, cx))
}

/// A panel asks its dock to show it (revealing an entry, say) with `PanelEvent::Activate` and to
/// close with `PanelEvent::Close`; a surface panel is shown in, or hidden from, its side window
/// instead.
fn show_on_activate<V: gpui::EventEmitter<PanelEvent> + 'static>(
    panel: &Entity<V>,
    workspace: WeakEntity<Workspace>,
    window: &mut Window,
    cx: &mut App,
) {
    window
        .subscribe(
            panel,
            cx,
            move |_, event: &PanelEvent, window, cx| match event {
                PanelEvent::Activate => {
                    workspace
                        .update(cx, |workspace, cx| {
                            workspace::buffers::show_surface::<V>(workspace, true, window, cx);
                        })
                        .ok();
                }
                PanelEvent::Close => {
                    workspace
                        .update(cx, |workspace, cx| {
                            workspace::buffers::close_surface::<V>(workspace, window, cx);
                        })
                        .ok();
                }
                _ => {}
            },
        )
        .detach();
}
