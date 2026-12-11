//! The handlers of the `project` actions: `new`, `archive`, `unarchive` and `open folder`.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use bongos_project_repo::{
    CreateRequest, Location, ProjectRepo, ProjectRepositorySettings, RepositoryLocations,
};
use bongos_project_repo_model::layout as repo_layout;
use bongos_work_model::commands::{self as model, NewProject};
use bongos_work_model::layout;
use bongos_work_model::slug::slugify;
use gpui::{AppContext as _, AsyncApp, Context, Window};
use settings::Settings as _;
use workspace::Workspace;

use crate::actions::project;
use crate::commands::{ready, show_toast, submit, with_project};
use crate::modals;

pub fn register(workspace: &mut Workspace) {
    workspace
        .register_action(|w, _: &project::New, window, cx| new_project(w, window, cx))
        .register_action(|w, _: &project::Archive, window, cx| archive(w, true, window, cx))
        .register_action(|w, _: &project::Unarchive, window, cx| archive(w, false, window, cx))
        .register_action(|w, _: &project::OpenFolder, window, cx| open_folder(w, window, cx));
}

fn new_project(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    if ready(workspace, cx).is_none() {
        return;
    }
    modals::ask(
        workspace,
        "Name of the new project",
        "",
        false,
        Box::new(|title, workspace, window, cx| {
            if ProjectRepositorySettings::get_global(cx).enabled {
                new_repository_project(title, cx);
                return;
            }
            submit(workspace, window, cx, move |tree, ctx| {
                model::project_new(
                    tree,
                    ctx,
                    NewProject {
                        title: title.clone(),
                        ..NewProject::default()
                    },
                )
            })
        }),
        window,
        cx,
    );
}

/// `project: new` while `project_repository.enabled`: makes the project folder with its
/// repository instead of an old-format project.
fn new_repository_project(title: String, cx: &mut Context<Workspace>) {
    let settings = ProjectRepositorySettings::get_global(cx).clone();
    let request = create_request(&settings, &title, Vec::new());
    let locations_path = locations_path(cx);
    let created = cx.background_spawn(async move {
        let mut locations = RepositoryLocations::load(locations_path)?;
        let repo = ProjectRepo::create(request, &mut locations).await?;
        anyhow::Ok(repo.location().clone())
    });
    cx.spawn(async move |workspace, cx| {
        let message = match created.await {
            Ok(location) => match crate::oneoffs::open_location(location, cx).await {
                Ok(()) => format!("Created project {title}"),
                Err(error) => format!("Created project {title}, but opening it failed: {error:#}"),
            },
            Err(error) => error.to_string(),
        };
        workspace
            .update(cx, |workspace, cx| show_toast(workspace, message, cx))
            .ok();
    })
    .detach();
}

/// What `project: new` makes for the project titled `title` bound to the code repositories
/// named `repositories`, and what the one-offs project is made from.
pub fn create_request(
    settings: &ProjectRepositorySettings,
    title: &str,
    repositories: Vec<String>,
) -> CreateRequest {
    CreateRequest {
        folder: settings.project_folder(&slugify(title)),
        layout: settings.layout.clone(),
        title: title.to_string(),
        repositories,
        remote: None,
    }
}

/// The names of the code repositories some project already names, read straight from disk
/// (never from the store's snapshot, which may not be loaded yet): the `project.toml` of every
/// old-format project under the work root `root`, and the definitions of every project
/// repository in the locations record at `locations_path`. A project whose file cannot be read
/// is left out, with a warning in the log when the file exists; a locations record that cannot
/// be read is an error.
pub fn named_repositories(root: &Path, locations_path: &Path) -> anyhow::Result<BTreeSet<String>> {
    let mut names = BTreeSet::new();
    let mut add = |path: &Path| match bongos_work_model::read_project(path) {
        Ok(file) => names.extend(file.repositories),
        Err(error) => {
            if path.is_file() {
                log::warn!("left out {}, which cannot be read: {error}", path.display());
            }
        }
    };
    if let Ok(entries) = std::fs::read_dir(layout::projects_dir(root)) {
        for entry in entries.flatten() {
            add(&layout::project_file(&entry.path()));
        }
    }
    let locations = RepositoryLocations::load(locations_path)?;
    for location in locations.locations() {
        add(&location
            .repository
            .join(repo_layout::DEFINITIONS_DIR)
            .join(repo_layout::PROJECT_FILE));
    }
    Ok(names)
}

/// Makes an old-format project titled `title` bound to `repositories` under the work root
/// `root`, reading the tree straight from disk so its folder never replaces an existing one.
/// Returns the project's folder.
pub fn create_old_format_project(
    root: &Path,
    title: &str,
    repositories: Vec<String>,
) -> Result<PathBuf, OldFormatCreateError> {
    let tree = bongos_work_model::store::load(root);
    let ctx = model::Context::new("setup", bongos_work_model::now());
    let change = model::project_new(
        &tree,
        &ctx,
        NewProject {
            title: title.to_string(),
            repositories,
        },
    )
    .map_err(OldFormatCreateError::Other)?;
    // The slug is unique among the project folders; a file with that name is never replaced.
    if change.dir.symlink_metadata().is_ok() {
        return Err(OldFormatCreateError::Exists(change.dir));
    }
    model::apply(root, &change).map_err(|error| OldFormatCreateError::Other(error.to_string()))?;
    Ok(change.dir)
}

/// Why [`create_old_format_project`] made no project.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OldFormatCreateError {
    /// Something already exists where the project's folder would go; it was left alone.
    Exists(PathBuf),
    /// Any other error.
    Other(String),
}

impl std::fmt::Display for OldFormatCreateError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            OldFormatCreateError::Exists(folder) => write!(
                f,
                "{} already exists; nothing was overwritten",
                folder.display()
            ),
            OldFormatCreateError::Other(message) => f.write_str(message),
        }
    }
}

/// Opens a project repository made while the app runs and serves it in the Work view, as
/// `project: new` does.
pub async fn open_created_project(location: Location, cx: &mut AsyncApp) -> anyhow::Result<()> {
    crate::oneoffs::open_location(location, cx).await
}

/// The record of where this machine's project repositories are.
pub fn locations_path(cx: &gpui::App) -> std::path::PathBuf {
    crate::WorkStore::global(cx)
        .map(|store| store.read(cx).locations_path())
        .unwrap_or_else(RepositoryLocations::default_path)
}

fn archive(
    workspace: &mut Workspace,
    archive: bool,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let (placeholder, none) = if archive {
        ("Archive which project?", "There is no project to archive")
    } else {
        ("Unarchive which project?", "There is no archived project")
    };
    with_project(
        workspace,
        window,
        cx,
        placeholder,
        none,
        move |project| {
            project
                .file
                .as_ref()
                .is_some_and(|file| file.archived != archive)
        },
        Box::new(move |slug, workspace, window, cx| {
            submit(workspace, window, cx, move |tree, ctx| {
                if archive {
                    model::project_archive(tree, ctx, &slug)
                } else {
                    model::project_unarchive(tree, ctx, &slug)
                }
            })
        }),
    );
}

fn open_folder(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    with_project(
        workspace,
        window,
        cx,
        "Open the folder of which project?",
        "There is no project",
        |_| true,
        Box::new(|slug, workspace, _, cx| {
            let Some(dir) = ready(workspace, cx).and_then(|tree| {
                tree.projects
                    .iter()
                    .find(|project| project.slug == slug)
                    .map(|project| project.task.dir.clone())
            }) else {
                return;
            };
            let added = workspace.project().update(cx, |project, cx| {
                project.find_or_create_worktree(dir, true, cx)
            });
            cx.spawn(async move |workspace, cx| {
                if let Err(error) = added.await {
                    workspace
                        .update(cx, |workspace, cx| {
                            show_toast(workspace, format!("Could not open the folder: {error}"), cx)
                        })
                        .ok();
                }
            })
            .detach();
        }),
    );
}
