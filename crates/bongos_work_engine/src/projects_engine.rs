//! The window-free half of the `project` actions (see `projects`): what a new project repository
//! is made from, the record of where they are, and old-format creation for setup. `projects`
//! re-exports everything here.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use bongos_project_repo::{
    CreateRequest, Location, ProjectRepositorySettings, RepositoryLocations,
};
use bongos_project_repo_model::layout as repo_layout;
use bongos_work_model::commands::{self as model, NewProject};
use bongos_work_model::layout;
use bongos_work_model::slug::slugify;
use gpui::AsyncApp;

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
    crate::oneoffs_engine::open_location(location, cx).await
}

/// The record of where this machine's project repositories are.
pub fn locations_path(cx: &gpui::App) -> std::path::PathBuf {
    crate::WorkStore::global(cx)
        .map(|store| store.read(cx).locations_path())
        .unwrap_or_else(RepositoryLocations::default_path)
}
