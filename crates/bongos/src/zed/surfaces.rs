//! Zed's project tree, outline and debugger as surface buffers. While `buffers.enabled` is on,
//! each workspace gets a hidden `project-tree-mode` buffer over a `ProjectPanel`, an `outline-mode`
//! buffer over an `OutlinePanel` and a `debugger-mode` buffer over a `DebugPanel` instead of the
//! docked panels, and the show commands put them in a side window on their panel's dock side at
//! its default width. The settings are a `settings-mode` buffer over the settings view: while
//! buffers are enabled the open-settings command shows it in the active window, and makes it only
//! then, so no workspace holds one until the command is run.

use std::{rc::Rc, sync::Arc};

use bongos_buffers_core::{
    live,
    surface::{self, Side, SurfaceSize, SurfaceSpec},
};
use collections::HashMap;
use dap::debugger_settings::DebuggerSettings;
use debugger_ui::debugger_panel::DebugPanel;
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
        Show
    ]
);

actions!(
    outline,
    [
        /// Shows the outline in its side window, or selects that window when it is shown.
        ShowOutline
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
/// being updated, and the project tree's expanded directories, kept across a kill.
struct WorkspaceParts {
    project: WeakEntity<Project>,
    fs: Arc<dyn Fs>,
    expanded_dirs: Option<HashMap<WorktreeId, Vec<ProjectEntryId>>>,
}

#[derive(Default)]
struct Surfaces {
    workspaces: HashMap<EntityId, WorkspaceParts>,
    /// The side and size each surface was last registered with.
    placements: Option<[(Side, SurfaceSize); 3]>,
}

impl Global for Surfaces {}

/// Registers the project tree and outline surfaces, keeps their side and size in step with the
/// panels' `dock` and `default_width` settings, and adds the show commands to every workspace.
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
                expanded_dirs: None,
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

/// Registers both surfaces again when their side or size changed.
fn register_surfaces(cx: &mut App) {
    let tree = ProjectPanelSettings::get_global(cx);
    let outline = OutlinePanelSettings::get_global(cx);
    let debugger = DebuggerSettings::get_global(cx);
    let placements = [
        (side(tree.dock), size(tree.default_width)),
        (side(outline.dock), size(outline.default_width)),
        (side_of(debugger.dock), SurfaceSize::Pixels(DEBUGGER_SIZE)),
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
    let expanded = cx
        .default_global::<Surfaces>()
        .workspaces
        .get_mut(&workspace_id)
        .and_then(|parts| parts.expanded_dirs.take());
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

/// A panel asks its dock to show it (revealing an entry, say) with `PanelEvent::Activate`; a
/// surface panel is shown in its side window instead.
fn show_on_activate<V: gpui::EventEmitter<PanelEvent> + 'static>(
    panel: &Entity<V>,
    workspace: WeakEntity<Workspace>,
    window: &mut Window,
    cx: &mut App,
) {
    window
        .subscribe(panel, cx, move |_, event: &PanelEvent, window, cx| {
            if matches!(event, PanelEvent::Activate) {
                workspace
                    .update(cx, |workspace, cx| {
                        workspace::buffers::show_surface::<V>(workspace, true, window, cx);
                    })
                    .ok();
            }
        })
        .detach();
}
