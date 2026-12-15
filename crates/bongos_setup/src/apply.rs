//! Applying the setup answers: the marker says `applying`, one settings write sets the keymap,
//! the prompt style and the new repository entries, a project is made for each answered
//! repository no project names yet, and the marker says `done`.
//!
//! Every step is idempotent, so resuming after a crash between two writes runs them all again
//! and adds nothing that is already there. Nothing existing is overwritten or removed: settings
//! keys are set only when they differ, repository entries are only appended into the file's
//! text (an existing list is never rewritten, and one with an entry that is not a name and a
//! path is not touched at all), and a project folder that exists is left alone. A failure that
//! a later start cannot get past (an unusable pick, an existing folder) is reported as skipped,
//! so the marker can say `done`. One apply runs at a time per app; a second one waits for the
//! first to finish and then runs.

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use anyhow::Context as _;
use bongos_minibuffer::MinibufferSettings;
use bongos_project_repo::{
    CreateError, Git, GitError, ProjectRepo, ProjectRepositorySettings, RepositoryLocations,
};
use bongos_setup_model::{
    AddRefusal, ExistingEntry, KeymapChoice, Marker, MarkerRead, PathProblem, PromptStyleChoice,
    SetupAnswers, normalize, plan_add, read_marker, write_marker,
};
use bongos_work::{OldFormatCreateError, WorkStore};
use fs::Fs;
use gpui::{App, AppContext as _, AsyncApp, Global, Task};
use serde_json::Value;
use settings::{BaseKeymap, Settings as _, SettingsStore, update_settings_text_with_completion};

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
    /// The picked `path` cannot be added (blank, relative, not UTF-8, not found, or through a
    /// file or a symlink loop), for
    /// `reason`; it is not tried again.
    UnusablePick { path: PathBuf, reason: String },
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
            Skipped::UnusablePick { reason, .. } => f.write_str(reason),
        }
    }
}

/// The step that failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FailedStep {
    /// Writing the setup marker.
    Marker,
    /// The settings write, or a refusal to touch the settings file's repository list; nothing
    /// after it ran.
    Settings,
    /// A picked folder that could not be read this time.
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

/// Applies `answers` with the app's directories. Used by Finish; Resume applies the answers the
/// marker holds, and the settings page's Add uses [`add_repository_with`].
pub fn apply(answers: SetupAnswers, cx: &mut App) -> Task<ApplyReport> {
    let env = ApplyEnv::from_app(cx);
    apply_with(env, answers, cx)
}

/// [`apply`] with the directories of `env`.
pub fn apply_with(env: ApplyEnv, answers: SetupAnswers, cx: &mut App) -> Task<ApplyReport> {
    let lock = apply_lock(cx);
    cx.spawn(async move |cx| {
        let _guard = lock.lock().await;
        run(&env, answers, Scope::Setup, cx).await
    })
}

/// Adds the one repository `path` with the project setup makes for it, through the same planning,
/// settings write and project creation as [`apply_with`], but touching neither the keymap nor the
/// prompt style and never writing the setup marker, so it neither marks first-run setup done nor
/// leaves an `applying` marker to replay.
pub fn add_repository_with(env: ApplyEnv, path: PathBuf, cx: &mut App) -> Task<ApplyReport> {
    let lock = apply_lock(cx);
    cx.spawn(async move |cx| {
        let _guard = lock.lock().await;
        let answers = SetupAnswers {
            keymap: KeymapChoice::Emacs,
            prompt_style: PromptStyleChoice::Modal,
            repositories: vec![bongos_setup_model::PickedRepository { path }],
        };
        run(&env, answers, Scope::RepositoriesOnly, cx).await
    })
}

/// What an apply covers.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Scope {
    /// The whole setup: keymap, style, repositories and the marker.
    Setup,
    /// The repositories of the answers only: no keymap, no style, no marker.
    RepositoriesOnly,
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
        Some(run(&env, answers, Scope::Setup, cx).await)
    })
}

/// What the settings write decided, filled in inside its update.
#[derive(Default)]
struct SettingsOutcome {
    keymap: Option<KeymapChoice>,
    style: Option<PromptStyleChoice>,
    /// Each usable pick with the name its entry has in the settings, and whether it was added.
    entries: Vec<(PathBuf, String, bool)>,
    /// Why the repository list was left alone and nothing was written.
    refusal: Option<String>,
}

/// What a pick is, checked before the settings write.
enum PickCheck {
    /// The canonical path to write.
    Usable(PathBuf),
    /// Never usable; skipped with this reason.
    Unusable(String),
    /// Could not be read this time; a later start tries again.
    Unreadable(String),
}

async fn run(
    env: &ApplyEnv,
    answers: SetupAnswers,
    scope: Scope,
    cx: &mut AsyncApp,
) -> ApplyReport {
    let mut report = ApplyReport::default();

    // 1. The marker says `applying`, with the answers, so a crash from here on resumes.
    if scope == Scope::Setup
        && let Err(error) =
            write_marker_in_background(env, Marker::applying(answers.clone()), cx).await
    {
        report.fail(
            FailedStep::Marker,
            format!("Could not record that setup is being applied: {error}"),
        );
    }
    let marker_failed_first = !report.failed.is_empty();

    let mut picks = Vec::new();
    for pick in &answers.repositories {
        let home = env.home.clone();
        let path = pick.path.clone();
        let checked = cx
            .background_spawn(async move { check_pick(&path, &home) })
            .await;
        match checked {
            PickCheck::Usable(path) => picks.push(path),
            PickCheck::Unusable(reason) => report.skipped.push(Skipped::UnusablePick {
                path: pick.path.clone(),
                reason,
            }),
            PickCheck::Unreadable(message) => {
                report.fail(FailedStep::Repository(pick.path.clone()), message)
            }
        }
    }

    // 2. One settings write.
    let mut entries = Vec::new();
    let changes_settings = !picks.is_empty()
        || (scope == Scope::Setup
            && cx.update(|cx| {
                current_keymap(cx) != answers.keymap || current_style(cx) != answers.prompt_style
            }));
    if changes_settings {
        let outcome = Arc::new(Mutex::new(None));
        let written = cx.update(|cx| {
            let outcome = outcome.clone();
            let home = env.home.clone();
            let choices = (scope == Scope::Setup).then_some((answers.keymap, answers.prompt_style));
            let picks = picks.clone();
            update_settings_text_with_completion(env.fs.clone(), cx, move |text, store, cx| {
                let mut decided = SettingsOutcome::default();
                let text = update_text(text, store, choices, &picks, &home, cx, &mut decided);
                *outcome.lock().unwrap_or_else(|poison| poison.into_inner()) = Some(decided);
                text
            })
        });
        let written = written.await;
        let decided = outcome
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .take()
            .unwrap_or_default();
        let error = match (written, decided.refusal.clone()) {
            (_, Some(refusal)) => Some(refusal),
            (Ok(Ok(())), None) => None,
            (Ok(Err(error)), None) => Some(format!("Could not write the settings: {error:#}")),
            (Err(_), None) => Some("Could not write the settings: the write was cancelled".into()),
        };
        if let Some(error) = error {
            report.fail(FailedStep::Settings, error);
            return report;
        }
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
        if scope == Scope::RepositoriesOnly {
            // Adding one folder never makes a project for a repository that was already listed.
            entries.retain(|(_, _, added)| *added);
        }
    }

    // 3. A project for each answered repository no project names yet.
    if !entries.is_empty() {
        make_projects(env, &entries, &mut report, cx).await;
    }

    // 4. The marker says `done`, unless something failed: then the next start resumes.
    let failed_after_marker = report.failed.len() > usize::from(marker_failed_first);
    if scope == Scope::Setup
        && !failed_after_marker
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

/// A picked path as written to the settings: never blank, absolute, in UTF-8 and canonical, so a
/// pick through a symlink or a `..` matches the entry of the folder it stands for.
fn check_pick(path: &Path, home: &Path) -> PickCheck {
    let Some(text) = path.to_str() else {
        return PickCheck::Unusable(format!(
            "{} is not a UTF-8 path; it was not added",
            path.display()
        ));
    };
    // Blank text is never normalized: it would stand for the current folder.
    if text.trim().is_empty() {
        return PickCheck::Unusable("An empty folder path was not added".to_string());
    }
    if !path.is_absolute() {
        return PickCheck::Unusable(format!("{text} is not an absolute path; it was not added"));
    }
    let canonical = match normalize(text, home, home) {
        Ok(canonical) => canonical,
        Err(PathProblem::NotFound) => {
            return PickCheck::Unusable(format!("{text} was not found; it was not added"));
        }
        Err(PathProblem::Unresolvable(why)) => {
            return PickCheck::Unusable(format!(
                "{text} could not be resolved ({why}); it was not added"
            ));
        }
        Err(problem) => {
            return PickCheck::Unreadable(format!("{text} could not be read: {problem}"));
        }
    };
    if canonical.to_str().is_none() {
        return PickCheck::Unusable(format!(
            "{} is not a UTF-8 path; it was not added",
            canonical.display()
        ));
    }
    PickCheck::Usable(canonical)
}

pub(crate) fn current_keymap(cx: &App) -> KeymapChoice {
    keymap_from_content((*BaseKeymap::get_global(cx)).into())
}

pub(crate) fn current_style(cx: &App) -> PromptStyleChoice {
    match MinibufferSettings::get_global(cx).style {
        workspace::MinibufferStyle::Modal => PromptStyleChoice::Modal,
        workspace::MinibufferStyle::Minibuffer => PromptStyleChoice::Minibuffer,
    }
}

/// The settings file's new text: the keymap and the style (when `choices` has them) only when they
/// differ from the current values, and an entry appended for each pick not listed yet, planned against the entries the
/// file holds now so an entry added meanwhile is never duplicated. What it decided goes in
/// `outcome`.
#[allow(clippy::too_many_arguments)]
fn update_text(
    text: String,
    store: &SettingsStore,
    choices: Option<(KeymapChoice, PromptStyleChoice)>,
    picks: &[PathBuf],
    home: &Path,
    cx: &App,
    outcome: &mut SettingsOutcome,
) -> anyhow::Result<String> {
    let (keymap, style) = choices.unwrap_or((KeymapChoice::Emacs, PromptStyleChoice::Modal));
    let change_keymap = choices.is_some() && current_keymap(cx) != keymap;
    let change_style = choices.is_some() && current_style(cx) != style;
    let mut text = if change_keymap || change_style {
        store.new_text_for_update(text, |content| {
            if change_keymap {
                content.base_keymap = Some(keymap_to_content(keymap));
            }
            if change_style {
                content.minibuffer.get_or_insert_default().style = Some(style_to_content(style));
            }
        })?
    } else {
        text
    };
    outcome.keymap = change_keymap.then_some(keymap);
    outcome.style = change_style.then_some(style);
    if !picks.is_empty() {
        append_repositories(&mut text, picks, home, outcome)?;
    }
    Ok(text)
}

const REPOSITORIES_KEY_PATH: [&str; 2] = ["work", "repositories"];

/// Refuses to touch the repository list, for `why`: nothing is written.
fn refuse(outcome: &mut SettingsOutcome, why: &str) -> anyhow::Error {
    let message = format!(
        "{why}, so nothing was written; fix it in the settings file and setup adds the folders \
         on the next start"
    );
    outcome.refusal = Some(message.clone());
    anyhow::anyhow!(message)
}

/// Appends an entry to `work.repositories` in `text` for each pick not listed yet. The list is
/// edited as text, so its comments, its other entries and their other fields stay byte for byte;
/// it is made only when the key is absent. A list that is not one, that has an entry without a
/// text `name` and `path`, or whose place in the text is ambiguous (a duplicated `work` or
/// `work.repositories` key) or cannot be found, is refused rather than guessed at; so is an edit
/// that would read back as anything but the old settings plus the new entries.
fn append_repositories(
    text: &mut String,
    picks: &[PathBuf],
    home: &Path,
    outcome: &mut SettingsOutcome,
) -> anyhow::Result<()> {
    let document: Value = if text.trim().is_empty() {
        Value::Object(Default::default())
    } else {
        settings::parse_json_with_comments(text)
            .context("Settings file could not be parsed. Fix syntax errors before updating.")?
    };
    let listed = match document.get("work") {
        None | Some(Value::Null) => None,
        Some(Value::Object(work)) => match work.get("repositories") {
            None | Some(Value::Null) => None,
            Some(Value::Array(entries)) => Some(entries),
            Some(_) => {
                return Err(refuse(
                    outcome,
                    "work.repositories in the settings file is not a list",
                ));
            }
        },
        Some(_) => {
            return Err(refuse(
                outcome,
                "work in the settings file is not an object",
            ));
        }
    };
    // serde keeps the last of two duplicate keys while a text edit finds the first, so the text
    // must agree with what was parsed before anything is edited.
    let location = settings::locate_value_in_json_text(text, &REPOSITORIES_KEY_PATH);
    match (&location, listed.is_some()) {
        (settings::ValueLocation::Duplicated, _) => {
            return Err(refuse(
                outcome,
                "work or work.repositories appears more than once in the settings file",
            ));
        }
        (settings::ValueLocation::Found(_), true)
        | (settings::ValueLocation::Found(_) | settings::ValueLocation::Absent, false) => {}
        _ => {
            return Err(refuse(
                outcome,
                "work.repositories could not be located in the settings file's text",
            ));
        }
    }
    let mut expected = document.clone();
    let mut existing = Vec::new();
    for entry in listed.into_iter().flatten() {
        let name = entry.get("name").and_then(Value::as_str);
        let path = entry.get("path").and_then(Value::as_str);
        let (Some(name), Some(path)) = (name, path) else {
            return Err(refuse(
                outcome,
                "work.repositories in the settings file has an entry without a text name and path",
            ));
        };
        existing.push(ExistingEntry {
            name: name.to_string(),
            path: saved_path(path, home),
        });
    }

    let mut added = Vec::new();
    for pick in picks {
        match plan_add(&existing, pick) {
            Ok(entry) => {
                added.push(serde_json::json!({
                    "name": entry.name,
                    "path": entry.path.to_string_lossy(),
                }));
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
    if added.is_empty() {
        return Ok(());
    }

    let mut all_entries = listed.cloned().unwrap_or_default();
    all_entries.extend(added.iter().cloned());
    if let Some(root) = expected.as_object_mut() {
        let work = root
            .entry("work")
            .or_insert_with(|| Value::Object(Default::default()));
        if work.is_null() {
            *work = Value::Object(Default::default());
        }
        if let Some(work) = work.as_object_mut() {
            work.insert("repositories".into(), Value::Array(all_entries));
        }
    }

    let tab_size = settings::infer_json_indent_size(text);
    let mut new_text = text.clone();
    if listed.is_none() {
        let (range, replacement) = settings::replace_value_in_json_text(
            &new_text,
            &REPOSITORIES_KEY_PATH,
            tab_size,
            Some(&Value::Array(added)),
            None,
        );
        new_text.replace_range(range, &replacement);
    } else {
        for entry in &added {
            let Some(list) = settings::value_range_in_json_text(&new_text, &REPOSITORIES_KEY_PATH)
            else {
                return Err(refuse(
                    outcome,
                    "work.repositories could not be located in the settings file's text",
                ));
            };
            let (mut range, mut replacement) = settings::append_top_level_array_value_in_json_text(
                &new_text[list.clone()],
                entry,
                tab_size,
            );
            // The append replaces the blank before `]`; keep it and insert before it instead.
            if new_text[list.start + range.start..list.start + range.end]
                .trim()
                .is_empty()
            {
                range.end = range.start;
                replacement.truncate(replacement.trim_end().len());
            }
            new_text.replace_range(
                list.start + range.start..list.start + range.end,
                &replacement,
            );
        }
    }
    // The edited text must read as the old settings plus the new entries and nothing else.
    let reread: Option<Value> = settings::parse_json_with_comments(&new_text).ok();
    if reread.as_ref() != Some(&expected) {
        return Err(refuse(
            outcome,
            "work.repositories could not be located in the settings file's text",
        ));
    }
    *text = new_text;
    Ok(())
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
                Err(OldFormatCreateError::Exists(folder)) => {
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
        }
    }
}
