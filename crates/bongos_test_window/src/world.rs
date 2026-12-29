use std::path::Path;
use std::sync::Arc;

use editor::Editor;
use fs::{FakeFs, Fs as _};
use gpui::{App, BorrowAppContext as _, Entity, Pixels, Size, TestAppContext, VisualTestContext};
use project::{Project, ProjectPath};
use settings::SettingsStore;
use theme::LoadThemes;
use util::rel_path::rel_path;
use workspace::{AppState, MultiWorkspace, Workspace};

/// What [`app_with_window`] builds.
pub struct Options<'a> {
    /// The window size; `None` keeps the test platform's default.
    pub size: Option<Size<Pixels>>,
    /// Files to create, as `(path relative to root, content)`.
    pub files: &'a [(&'a str, &'a str)],
    /// The project's root directory in the fake file system.
    pub root: &'a str,
    /// Written to `minibuffer.enabled_for`; the setting is left alone when empty.
    pub minibuffer_hosts: &'a [&'a str],
    /// Wrap the workspace in a `MultiWorkspace`, as the app does.
    pub multi_workspace: bool,
    /// Redraw the window and run pending tasks before returning; `false` leaves the window as
    /// created, for tests of what happens before the first frame.
    pub paint: bool,
    /// Runs after the editor is initialized and before the window exists.
    pub before: Option<Box<dyn FnOnce(&mut App)>>,
}

impl Default for Options<'_> {
    fn default() -> Self {
        Self {
            size: None,
            files: &[],
            root: "/root",
            minibuffer_hosts: &[],
            multi_workspace: true,
            paint: true,
            before: None,
        }
    }
}

impl<'a> Options<'a> {
    pub fn size(mut self, size: Size<Pixels>) -> Self {
        self.size = Some(size);
        self
    }

    pub fn files(mut self, files: &'a [(&'a str, &'a str)]) -> Self {
        self.files = files;
        self
    }

    pub fn root(mut self, root: &'a str) -> Self {
        self.root = root;
        self
    }

    pub fn minibuffer_hosts(mut self, hosts: &'a [&'a str]) -> Self {
        self.minibuffer_hosts = hosts;
        self
    }

    pub fn multi_workspace(mut self, multi_workspace: bool) -> Self {
        self.multi_workspace = multi_workspace;
        self
    }

    pub fn paint(mut self, paint: bool) -> Self {
        self.paint = paint;
        self
    }

    pub fn before(mut self, before: impl FnOnce(&mut App) + 'static) -> Self {
        self.before = Some(Box::new(before));
        self
    }
}

/// The app, its window and the pieces tests reach for.
pub struct World {
    pub workspace: Entity<Workspace>,
    pub cx: VisualTestContext,
    pub fs: Arc<FakeFs>,
    pub app_state: Arc<AppState>,
    /// The project path of each file in `Options::files`, in order.
    pub paths: Vec<ProjectPath>,
}

/// Builds a painted workspace window over a project holding `options.files`.
pub async fn app_with_window(cx: &mut TestAppContext, options: Options<'_>) -> World {
    let Options {
        size,
        files,
        root,
        minibuffer_hosts,
        multi_workspace,
        paint: paint_window,
        before,
    } = options;

    let app_state = cx.update(|cx| {
        let app_state = AppState::test(cx);
        theme_settings::init(LoadThemes::JustBase, cx);
        editor::init(cx);
        if let Some(before) = before {
            before(cx);
        }
        app_state
    });
    // In its own update, so the setting's observers have run before the window exists.
    if !minibuffer_hosts.is_empty() {
        let hosts: Vec<String> = minibuffer_hosts
            .iter()
            .map(|host| host.to_string())
            .collect();
        cx.update(|cx| {
            cx.update_global::<SettingsStore, _>(|store, cx| {
                store.update_user_settings(cx, |content| {
                    content.minibuffer.get_or_insert_default().enabled_for = Some(hosts);
                });
            });
        });
    }

    let fs = app_state.fs.as_fake();
    fs.create_dir(Path::new(root))
        .await
        .expect("the root directory is created");
    for (path, content) in files {
        let full = Path::new(root).join(path);
        if let Some(parent) = full.parent().filter(|parent| *parent != Path::new(root)) {
            fs.create_dir(parent)
                .await
                .expect("the parent directory is created");
        }
        fs.insert_file(full, content.as_bytes().to_vec()).await;
    }
    let project = Project::test(fs.clone(), [Path::new(root)], cx).await;

    let (workspace, mut visual) = if multi_workspace {
        let window =
            cx.add_window(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
        let workspace = window
            .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
            .expect("the window holds a multi workspace");
        (workspace, VisualTestContext::from_window(window.into(), cx))
    } else {
        let window = cx.add_window(|window, cx| Workspace::test_new(project.clone(), window, cx));
        let workspace = window.root(cx).expect("the window holds a workspace");
        (workspace, VisualTestContext::from_window(window.into(), cx))
    };
    if let Some(size) = size {
        visual.simulate_resize(size);
    }
    if paint_window {
        paint(&mut visual);
    }

    let paths = project.read_with(&visual, |project, cx| {
        let worktree_id = project
            .worktrees(cx)
            .next()
            .expect("the project has a worktree")
            .read(cx)
            .id();
        files
            .iter()
            .map(|(path, _)| ProjectPath {
                worktree_id,
                path: rel_path(path).into(),
            })
            .collect()
    });

    World {
        workspace,
        cx: visual,
        fs,
        app_state,
        paths,
    }
}

/// Redraws the window and runs every pending task.
pub fn paint(cx: &mut VisualTestContext) {
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
}

/// Opens `path` in the workspace's active pane as an editor.
pub fn open(world: &mut World, path: &ProjectPath) -> Entity<Editor> {
    let open = world
        .workspace
        .update_in(&mut world.cx, |workspace, window, cx| {
            workspace.open_path(path.clone(), None, true, window, cx)
        });
    let item = world.cx.foreground_executor().block_test(open);
    paint(&mut world.cx);
    item.expect("the file opens")
        .downcast::<Editor>()
        .expect("the file opens as an editor")
}
