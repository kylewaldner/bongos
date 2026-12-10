//! Applying the setup answers: the marker says `applying`, one settings write sets the keymap,
//! the prompt style and the new repository entries, a project is made for each answered
//! repository no project names yet, and the marker says `done`.
//!
//! Every step is idempotent, so resuming after a crash between two writes runs them all again
//! and adds nothing that is already there. Nothing existing is overwritten or removed: settings
//! keys are set only when they differ, repository entries are only appended, and a project
//! folder that exists is left alone. One apply runs at a time per app; a second one waits for
//! the first to finish and then runs.

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use bongos_minibuffer::MinibufferSettings;
use bongos_project_repo::{
    CreateError, Git, GitError, ProjectRepo, ProjectRepositorySettings, RepositoryLocations,
};
use bongos_setup_model::{
    AddRefusal, ExistingEntry, KeymapChoice, Marker, MarkerRead, PromptStyleChoice, SetupAnswers,
    normalize, plan_add, read_marker, write_marker,
};
use bongos_work::WorkStore;
use fs::Fs;
use gpui::{App, AppContext as _, AsyncApp, Global, Task};
use settings::{
    BaseKeymap, Settings as _, SettingsContent, WorkRepositoryContent,
    update_settings_file_with_completion,
};

use crate::controls::{keymap_from_content, keymap_to_content, style_to_content};

/// Where an apply reads and writes. [`ApplyEnv::from_app`] is the app's; tests pass temporary
/// directories.
#[derive(Clone)]
pub struct ApplyEnv {
    /// The file system the settings file is written through.
    pub fs: Arc<dyn Fs>,
    /// The directory of the setup marker.
    pub state_dir: PathBuf,
    /// The work root, where old-format projects live.
    pub work_root: PathBuf,
    /// The record of this machine's project repositories.
    pub locations_path: PathBuf,
    /// The home directory, which a `~` in a saved repository path stands for.
    pub home: PathBuf,
    /// Finds git for a new project repository.
    pub find_git: fn() -> Result<Git, GitError>,
}

impl ApplyEnv {
    /// The app's: the global file system, the state directory, the Work store's root (else
    /// `~/.bongos`) and its locations record.
    pub fn from_app(cx: &App) -> Self {
        let home = paths::home_dir().clone();
        let work_root = WorkStore::global(cx)
            .map(|store| store.read(cx).root().to_path_buf())
            .unwrap_or_else(|| home.join(".bongos"));
        Self {
            fs: <dyn Fs>::global(cx),
            state_dir: paths::state_dir().clone(),
            work_root,
            locations_path: bongos_work::locations_path(cx),
            home,
            find_git: Git::locate,
        }
    }
}

/// Something an apply wrote.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Written {
    Keymap(KeymapChoice),
    PromptStyle(PromptStyleChoice),
    /// An entry appended to `work.repositories`.
    Repository {
        name: String,
        path: PathBuf,
    },
    /// A project made for the repository `repository`, in `folder`.
    Project {
        repository: String,
        folder: PathBuf,
    },
}

/// Something an apply left as it was because it was already there.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Skipped {
    /// The picked folder is already in `work.repositories` as `name`.
    AlreadyListed { name: String, path: PathBuf },
    /// Some project already names the repository `name`.
    ProjectNamesRepository { name: String },
    /// The folder of the project for the repository `name` already exists.
    FolderExists { name: String, folder: PathBuf },
}

impl fmt::Display for Skipped {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Skipped::AlreadyListed { name, .. } => write!(f, "Already listed as {name}"),
            Skipped::ProjectNamesRepository { name } => {
                write!(f, "A project already names {name}")
            }
            Skipped::FolderExists { name, .. } => {
                write!(
                    f,
                    "A folder for {name} already exists; nothing was overwritten"
                )
            }
        }
    }
}

/// The step that failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FailedStep {
    /// Writing the setup marker.
    Marker,
    /// The settings write; nothing after it ran.
    Settings,
    /// A picked folder that cannot be used.
    Repository(PathBuf),
    /// Reading which repositories the projects name; no project was made.
    Projects,
    /// Making the project for the named repository.
    Project(String),
}

/// A step that failed, and why.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Failed {
    pub step: FailedStep,
    pub message: String,
}

/// What an apply wrote, skipped and could not do.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ApplyReport {
    pub written: Vec<Written>,
    pub skipped: Vec<Skipped>,
    pub failed: Vec<Failed>,
}

impl ApplyReport {
    fn fail(&mut self, step: FailedStep, message: impl Into<String>) {
        self.failed.push(Failed {
            step,
            message: message.into(),
        });
    }
}

/// Held while an apply runs, so a second one waits for the first. Kept per app, which is one per
/// process in the app and one per test in tests.
#[derive(Default)]
struct ApplyLock(Arc<futures::lock::Mutex<()>>);

impl Global for ApplyLock {}

fn apply_lock(cx: &mut App) -> Arc<futures::lock::Mutex<()>> {
    cx.default_global::<ApplyLock>().0.clone()
}

/// Applies `answers` with the app's directories. Used by Finish, by the settings page's Add and
/// by Resume.
pub fn apply(answers: SetupAnswers, cx: &mut App) -> Task<ApplyReport> {
    let env = ApplyEnv::from_app(cx);
    apply_with(env, answers, cx)
}

/// [`apply`] with the directories of `env`.
pub fn apply_with(env: ApplyEnv, answers: SetupAnswers, cx: &mut App) -> Task<ApplyReport> {
    let lock = apply_lock(cx);
    cx.spawn(async move |cx| {
        let _guard = lock.lock().await;
        run(&env, answers, cx).await
    })
}

/// Resumes an apply a crash interrupted: when the marker says `applying`, applies its answers
/// again. `None` when there was nothing to resume.
pub fn resume(cx: &mut App) -> Task<Option<ApplyReport>> {
    let env = ApplyEnv::from_app(cx);
    resume_with(env, cx)
}

/// [`resume`] with the directories of `env`.
pub fn resume_with(env: ApplyEnv, cx: &mut App) -> Task<Option<ApplyReport>> {
    let lock = apply_lock(cx);
    cx.spawn(async move |cx| {
        let _guard = lock.lock().await;
        let state_dir = env.state_dir.clone();
        let marker = cx
            .background_spawn(async move { read_marker(&state_dir) })
            .await;
        let MarkerRead::Valid(marker) = marker else {
            return None;
        };
        let answers = marker.answers()?.clone();
        Some(run(&env, answers, cx).await)
    })
}

/// What the settings write decided, filled in inside its update.
#[derive(Default)]
struct SettingsOutcome {
    keymap: Option<KeymapChoice>,
    style: Option<PromptStyleChoice>,
    /// Each usable pick with the name its entry has in the settings, and whether it was added.
    entries: Vec<(PathBuf, String, bool)>,
}

async fn run(env: &ApplyEnv, answers: SetupAnswers, cx: &mut AsyncApp) -> ApplyReport {
    let mut report = ApplyReport::default();

    // 1. The marker says `applying`, with the answers, so a crash from here on resumes.
    if let Err(error) = write_marker_in_background(env, Marker::applying(answers.clone()), cx).await
    {
        report.fail(
            FailedStep::Marker,
            format!("Could not record that setup is being applied: {error}"),
        );
    }
    let marker_failed_first = !report.failed.is_empty();

    let mut picks = Vec::new();
    for pick in &answers.repositories {
        match usable_path(&pick.path) {
            Ok(path) => picks.push(path),
            Err(message) => report.fail(FailedStep::Repository(pick.path.clone()), message),
        }
    }

    // 2. One settings write.
    let mut entries = Vec::new();
    let changes_settings = !picks.is_empty()
        || cx.update(|cx| {
            current_keymap(cx) != answers.keymap || current_style(cx) != answers.prompt_style
        });
    if changes_settings {
        let outcome = Arc::new(Mutex::new(None));
        let written = cx.update(|cx| {
            let outcome = outcome.clone();
            let home = env.home.clone();
            let keymap = answers.keymap;
            let style = answers.prompt_style;
            let picks = picks.clone();
            update_settings_file_with_completion(env.fs.clone(), cx, move |content, cx| {
                let decided = update_content(content, keymap, style, &picks, &home, cx);
                *outcome.lock().unwrap_or_else(|poison| poison.into_inner()) = Some(decided);
            })
        });
        let error = match written.await {
            Ok(Ok(())) => None,
            Ok(Err(error)) => Some(format!("{error:#}")),
            Err(_) => Some("the settings write was cancelled".to_string()),
        };
        if let Some(error) = error {
            report.fail(
                FailedStep::Settings,
                format!("Could not write the settings: {error}"),
            );
            return report;
        }
        let decided = outcome
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .take()
            .unwrap_or_default();
        if let Some(keymap) = decided.keymap {
            report.written.push(Written::Keymap(keymap));
        }
        if let Some(style) = decided.style {
            report.written.push(Written::PromptStyle(style));
        }
        for (path, name, added) in &decided.entries {
            if *added {
                report.written.push(Written::Repository {
                    name: name.clone(),
                    path: path.clone(),
                });
            } else {
                report.skipped.push(Skipped::AlreadyListed {
                    name: name.clone(),
                    path: path.clone(),
                });
            }
        }
        entries = decided.entries;
    }

    // 3. A project for each answered repository no project names yet.
    if !entries.is_empty() {
        make_projects(env, &entries, &mut report, cx).await;
    }

    // 4. The marker says `done`, unless something failed: then the next start resumes.
    let failed_after_marker = report.failed.len() > usize::from(marker_failed_first);
    if !failed_after_marker
        && let Err(error) = write_marker_in_background(env, Marker::done(), cx).await
    {
        report.fail(
            FailedStep::Marker,
            format!("Could not record that setup is done: {error}"),
        );
    }
    report
}

async fn write_marker_in_background(
    env: &ApplyEnv,
    marker: Marker,
    cx: &mut AsyncApp,
) -> std::io::Result<()> {
    let state_dir = env.state_dir.clone();
    cx.background_spawn(async move { write_marker(&state_dir, &marker) })
        .await
}

/// A picked path as written to the settings: never blank, absolute and in UTF-8.
fn usable_path(path: &Path) -> Result<PathBuf, String> {
    let Some(text) = path.to_str() else {
        return Err(format!(
            "{} is not a UTF-8 path; it was not added",
            path.display()
        ));
    };
    if text.trim().is_empty() {
        return Err("An empty folder path was not added".to_string());
    }
    if !path.is_absolute() {
        return Err(format!("{text} is not an absolute path; it was not added"));
    }
    Ok(path.to_path_buf())
}

fn current_keymap(cx: &App) -> KeymapChoice {
    keymap_from_content((*BaseKeymap::get_global(cx)).into())
}

fn current_style(cx: &App) -> PromptStyleChoice {
    match MinibufferSettings::get_global(cx).style {
        workspace::MinibufferStyle::Modal => PromptStyleChoice::Modal,
        workspace::MinibufferStyle::Minibuffer => PromptStyleChoice::Minibuffer,
    }
}

/// The change to the settings file's own content: the keymap and the style only when they differ
/// from the current values, and an entry appended for each pick not listed yet, planned against
/// the entries the file holds now so an entry added meanwhile is never duplicated.
fn update_content(
    content: &mut SettingsContent,
    keymap: KeymapChoice,
    style: PromptStyleChoice,
    picks: &[PathBuf],
    home: &Path,
    cx: &App,
) -> SettingsOutcome {
    let mut outcome = SettingsOutcome::default();
    if current_keymap(cx) != keymap {
        content.base_keymap = Some(keymap_to_content(keymap));
        outcome.keymap = Some(keymap);
    }
    if current_style(cx) != style {
        content.minibuffer.get_or_insert_default().style = Some(style_to_content(style));
        outcome.style = Some(style);
    }
    if picks.is_empty() {
        return outcome;
    }
    let mut existing: Vec<ExistingEntry> = content
        .work
        .as_ref()
        .and_then(|work| work.repositories.as_ref())
        .into_iter()
        .flatten()
        .map(|entry| ExistingEntry {
            name: entry.name.clone(),
            path: saved_path(&entry.path, home),
        })
        .collect();
    for pick in picks {
        match plan_add(&existing, pick) {
            Ok(entry) => {
                content
                    .work
                    .get_or_insert_default()
                    .repositories
                    .get_or_insert_default()
                    .push(WorkRepositoryContent {
                        name: entry.name.clone(),
                        path: entry.path.to_string_lossy().into_owned(),
                        setup_command: None,
                        merge_is_ship: None,
                        deployments: None,
                        branch_template: None,
                        worktree_root: None,
                    });
                outcome
                    .entries
                    .push((pick.clone(), entry.name.clone(), true));
                existing.push(ExistingEntry {
                    name: entry.name,
                    path: entry.path,
                });
            }
            Err(AddRefusal::Duplicate { name }) => {
                outcome.entries.push((pick.clone(), name, false));
            }
        }
    }
    outcome
}

/// A saved repository path as the canonical path it stands for, so a pick matches it however it
/// was written. Blank text is never normalized (it would stand for the current folder); a path
/// that cannot be resolved is compared as written.
fn saved_path(text: &str, home: &Path) -> PathBuf {
    if text.trim().is_empty() {
        return PathBuf::from(text);
    }
    normalize(text, home, home).unwrap_or_else(|_| PathBuf::from(text))
}

async fn make_projects(
    env: &ApplyEnv,
    entries: &[(PathBuf, String, bool)],
    report: &mut ApplyReport,
    cx: &mut AsyncApp,
) {
    // Read from disk, never from the Work store, which may not have loaded yet.
    let root = env.work_root.clone();
    let locations_path = env.locations_path.clone();
    let named = cx
        .background_spawn(async move { bongos_work::named_repositories(&root, &locations_path) })
        .await;
    let mut named = match named {
        Ok(named) => named,
        Err(error) => {
            report.fail(
                FailedStep::Projects,
                format!("Could not read which repositories the projects name: {error:#}"),
            );
            return;
        }
    };
    let settings = cx.update(|cx| ProjectRepositorySettings::get_global(cx).clone());
    for (path, name, _) in entries {
        if named.contains(name) {
            report
                .skipped
                .push(Skipped::ProjectNamesRepository { name: name.clone() });
            continue;
        }
        let title = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| name.clone());
        if settings.enabled {
            let request = bongos_work::create_request(&settings, &title, vec![name.clone()]);
            let locations_path = env.locations_path.clone();
            let find_git = env.find_git;
            let created = cx
                .background_spawn(async move {
                    let mut locations = RepositoryLocations::load(locations_path)?;
                    ProjectRepo::create_with(request, &mut locations, find_git).await
                })
                .await;
            match created {
                Ok(repo) => {
                    let location = repo.location().clone();
                    report.written.push(Written::Project {
                        repository: name.clone(),
                        folder: location.folder.clone(),
                    });
                    named.insert(name.clone());
                    if cx.update(|cx| WorkStore::global(cx).is_some())
                        && let Err(error) = bongos_work::open_created_project(location, cx).await
                    {
                        log::warn!("could not open the project made for {name}: {error:#}");
                    }
                }
                Err(CreateError::Exists(folder)) => {
                    report.skipped.push(Skipped::FolderExists {
                        name: name.clone(),
                        folder,
                    });
                }
                Err(error) => report.fail(
                    FailedStep::Project(name.clone()),
                    format!("Could not make a project for {name}: {error}"),
                ),
            }
        } else {
            let root = env.work_root.clone();
            let repositories = vec![name.clone()];
            let created = cx
                .background_spawn(async move {
                    bongos_work::create_old_format_project(&root, &title, repositories)
                })
                .await;
            match created {
                Ok(folder) => {
                    report.written.push(Written::Project {
                        repository: name.clone(),
                        folder,
                    });
                    named.insert(name.clone());
                }
                Err(error) => report.fail(
                    FailedStep::Project(name.clone()),
                    format!("Could not make a project for {name}: {error}"),
                ),
            }
        }
    }
}
