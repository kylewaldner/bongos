//! The install engine: runs an install plan (see `bongos_project_profile_model::plan`) on this
//! machine, one action after another, each a desired end state.
//!
//! - The project's `install.lock` is held for the whole run, so two installs (or an install and
//!   an uninstall) of one project never run at once; the second is refused "another install of
//!   this project is running (pid N)".
//! - Each manifest entry is written as its action starts and again as it ends, every write with
//!   `write_atomic`; a directory is listed in `pending` just before it is created and moved to
//!   `created` right after. An entry a closed app left `started` is settled at the next install
//!   or verify by checking the machine ([`settle_started`]).
//! - The first failing action stops the install unless it has `continue_on_failure`; nothing is
//!   rolled back, and the outcome reads "3 of 5 done; step 4 failed: <message>". Installing again
//!   replans: what is done is already satisfied and runs nothing, and an install that changes
//!   nothing leaves `manifest.toml` byte for byte as it was.
//! - What existed before any install recorded it is adopted (`created` stays empty), never
//!   claimed, unless the person marked the line "bongos created this". A different link or file
//!   is replaced only on the person's "replace" choice, and its original is copied to
//!   `originals/<action id>/` first. A directory is never replaced.
//! - Scripts and templates come only from the confirmed copy, through
//!   [`ConfirmedCopy::trusted`], and every command runs through [`run_confirmed_with`]: standard
//!   input `/dev/null`, killed with its process group at `project_profile.command_timeout_seconds`.
//!   Nothing runs with elevated privileges and no shell startup file is edited.
//! - No secret value is ever written: environment files name a secret in a comment only.
//! - A successful install sets the pointer to the installed slug; a failed one leaves it.
//!
//! The run blocks on the file system and on commands; callers run it off the main thread.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Result, bail};
use bongos_project_profile_model::Profile;
use bongos_project_profile_model::confirmation::{Files, normalize, sha256_hex};
use bongos_project_profile_model::manifest::{
    CommandRecord, Entry, EntryState, EnvRecord, FileRecord, LinkRecord, MANIFEST_SCHEMA, Manifest,
    PathState, TimerFileRecord, TimerRecord, env_file_names, settle,
};
use bongos_project_profile_model::plan::{
    DriveRef, InstallPlan, LineState, PlanLine, PlanMachine, Planned, PlannedDir, build,
    paths_needed, render,
};
use bongos_project_profile_model::scheduler::{
    Adapter, Context, RenderError, Rendered, trigger_exec,
};
use bongos_project_profile_model::validate::is_action_id;
use bongos_project_repo::StateWriter;
use bongos_work_model::files::write_atomic;
use chrono::{DateTime, SecondsFormat, Utc};
use gpui::App;

use crate::confirmation::{ConfirmedCopy, Ran, RunOptions, run_confirmed_with, untrusted_text};
use crate::exporter::{ACTIONS_KEY, ACTIVE_KEY, INSTALLED_KEY, KV_NAMESPACE};
use crate::machine_facts::MachineFacts;
use crate::store::{
    ENV_DIR, InstallLock, ORIGINALS_DIR, OUTPUT_DIR, Store, UNDO_DIR, create_private_dir,
};
use crate::timers::{self, TimerSetup};

pub fn init(_cx: &mut App) {}

/// The person's choices on the lines of a plan, by action id.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Choices {
    /// Lines whose different existing link or file is replaced.
    pub replace: BTreeSet<String>,
    /// Lines whose existing items are recorded as made by bongos ("bongos created this").
    pub created: BTreeSet<String>,
    /// Timer lines whose "let timers run while you are logged out" right is left out.
    pub skip_logged_out: BTreeSet<String>,
}

/// What an install runs with.
pub struct InstallContext {
    pub store: Store,
    pub project: String,
    pub project_name: String,
    pub slug: String,
    /// The commit of the profile that was confirmed.
    pub commit: String,
    /// Where the project's repository is.
    pub repository: Option<String>,
    /// The confirmed copy every script and template comes from.
    pub copy: Arc<ConfirmedCopy>,
    pub facts: Arc<dyn MachineFacts>,
    pub command_timeout: Duration,
    pub output_tail_bytes: usize,
    /// The person chose to install although the machine check failed.
    pub machine_check_overridden: bool,
    /// The project's state writer, for the `project-profile` keys the snapshot exporter reads.
    pub writer: Option<Arc<StateWriter>>,
    pub now: Arc<dyn Fn() -> DateTime<Utc> + Send + Sync>,
    /// What a timer line needs of the scheduler and the bongos command.
    pub timers: TimerSetup,
}

impl InstallContext {
    fn stamp(&self) -> String {
        stamp((self.now)())
    }

    fn profile_dir(&self) -> std::result::Result<PathBuf, String> {
        self.store
            .profile_dir(&self.project, &self.slug)
            .map_err(|error| format!("{error:#}"))
    }
}

pub(crate) fn stamp(at: DateTime<Utc>) -> String {
    at.to_rfc3339_opts(SecondsFormat::Secs, true)
}

/// A failed step of an install.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FailedStep {
    /// 1-based, in the plan's order.
    pub step: usize,
    pub action_id: String,
    pub message: String,
}

/// How an install ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Outcome {
    pub total: usize,
    pub done: usize,
    pub failed: Vec<FailedStep>,
}

impl Outcome {
    pub fn succeeded(&self) -> bool {
        self.failed.is_empty()
    }

    /// "5 of 5 done", or "3 of 5 done; step 4 failed: <message>" naming the first failure.
    pub fn report(&self) -> String {
        let done = format!("{} of {} done", self.done, self.total);
        match self.failed.first() {
            Some(failed) => format!("{done}; step {} failed: {}", failed.step, failed.message),
            None => done,
        }
    }
}

/// Looks at `paths` on this machine, a link not followed.
pub fn look_at(paths: &BTreeSet<String>) -> BTreeMap<String, PathState> {
    paths
        .iter()
        .map(|path| (path.clone(), path_state(Path::new(path))))
        .collect()
}

/// What is at `path`, a link not followed.
pub fn path_state(path: &Path) -> PathState {
    let metadata = match std::fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        // A file on the way leaves nothing at the path: making it fails, and says why.
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) =>
        {
            return PathState::Missing;
        }
        Err(_) => return PathState::Other,
    };
    let kind = metadata.file_type();
    if kind.is_symlink() {
        return match std::fs::read_link(path) {
            Ok(target) => PathState::Link {
                target: target.to_string_lossy().into_owned(),
                to_directory: path.is_dir(),
            },
            Err(_) => PathState::Other,
        };
    }
    if kind.is_dir() {
        return PathState::Directory {
            empty: std::fs::read_dir(path).is_ok_and(|mut entries| entries.next().is_none()),
        };
    }
    if kind.is_file() {
        return match std::fs::read(path) {
            Ok(bytes) => PathState::File {
                sha256: sha256_hex(&bytes),
            },
            Err(_) => PathState::Other,
        };
    }
    PathState::Other
}

/// The plan of installing `profile` here: the paths it names are looked at, then the plan is
/// built. `files` is the confirmed copy's.
pub fn plan_here(
    profile: &Profile,
    files: &Files,
    manifest: Option<&Manifest>,
    mut machine: PlanMachine,
) -> InstallPlan {
    machine.paths = look_at(&paths_needed(profile, files, &machine));
    build(profile, files, manifest, &machine)
}

/// The lines of `plan` (made against the install's manifest) whose end state the manifest does
/// not record: the actions a landed change made differ from what is installed. A timer line is
/// not compared here, since the plan cannot know what a scheduler holds; verify checks timers.
/// Nothing here touches the machine.
pub fn drift(plan: &InstallPlan) -> Vec<PlanLine> {
    plan.lines
        .iter()
        .filter(|line| {
            !matches!(line.state, LineState::AlreadySatisfied)
                && !matches!(line.action, Planned::InstallTimer { .. })
        })
        .cloned()
        .collect()
}

/// "changed since install: 3 actions differ", "changed since install: 1 action differs".
pub fn drift_text(differing: usize) -> String {
    if differing == 1 {
        "changed since install: 1 action differs".to_string()
    } else {
        format!("changed since install: {differing} actions differ")
    }
}

/// The folder of the environment files of profile `slug` of `project`.
pub fn env_dir(store: &Store, project: &str, slug: &str) -> Result<PathBuf> {
    Ok(store.profile_dir(project, slug)?.join(ENV_DIR))
}

/// Settles every entry of the manifest of `slug` left `started` by an install that stopped,
/// by checking the machine, and writes the manifest when that changed it. Does nothing while
/// an install holds the project's lock (its entries are started for a reason). Answers whether
/// the manifest changed.
pub fn settle_started(
    store: &Store,
    project: &str,
    slug: &str,
    now: DateTime<Utc>,
) -> Result<bool> {
    let Some(manifest) = store.read_manifest(project, slug)? else {
        return Ok(false);
    };
    if !manifest
        .entries
        .iter()
        .any(|entry| entry.state == EntryState::Started)
    {
        return Ok(false);
    }
    let Ok(_lock) = store.lock_install(project) else {
        return Ok(false);
    };
    // Read again under the lock: an install may have ended in between.
    let Some(mut manifest) = store.read_manifest(project, slug)? else {
        return Ok(false);
    };
    if settle_in(&mut manifest, &stamp(now)) {
        store.write_manifest(project, slug, &manifest)?;
        return Ok(true);
    }
    Ok(false)
}

pub(crate) fn settle_in(manifest: &mut Manifest, now: &str) -> bool {
    let look = |path: &str| path_state(Path::new(path));
    let names = |path: &str| {
        std::fs::read_to_string(path)
            .ok()
            .map(|text| env_file_names(&text))
    };
    settle(manifest, &look, &names, now)
}

/// The manifest as an install writes it: the header is brought up to date with the first
/// entry written, so an install that changes nothing leaves the file as it was.
struct Recorder<'a> {
    cx: &'a InstallContext,
    manifest: Manifest,
    touched: bool,
}

impl Recorder<'_> {
    fn save(&mut self, entry: &Entry) -> Result<()> {
        if !self.touched {
            self.touched = true;
            let cx = self.cx;
            let manifest = &mut self.manifest;
            manifest.schema = MANIFEST_SCHEMA;
            manifest.project_id = cx.project.clone();
            manifest.project_name = cx.project_name.clone();
            manifest.profile = cx.slug.clone();
            manifest.commit = cx.commit.clone();
            manifest.installed_at = cx.stamp();
            manifest.repository = cx.repository.clone();
            manifest.machine_check_overridden = cx.machine_check_overridden;
        }
        self.manifest.put(entry.clone());
        self.write()
    }

    fn write(&self) -> Result<()> {
        self.cx
            .store
            .write_manifest(&self.cx.project, &self.cx.slug, &self.manifest)
    }
}

/// How an action that did not fail ended.
enum Finished {
    /// The entry holds what happened and is written by the caller.
    Recorded(Entry),
    /// The machine already held the end state and the entry already says so: nothing is
    /// written.
    Unchanged,
}

/// Runs `plan` with the person's `choices`. Refused (an error) when another install or an
/// uninstall of the project runs, or when the plan's machine check failed and the person did
/// not choose to install anyway; otherwise every line is run or skipped and the outcome says
/// what happened. A store write that fails stops the install with an error.
pub async fn run(plan: &InstallPlan, choices: &Choices, cx: &InstallContext) -> Result<Outcome> {
    check_runnable(plan, cx)?;
    let lock = cx.store.lock_install(&cx.project)?;
    run_held(plan, choices, cx, &lock).await
}

/// Refuses a plan whose machine check failed without the person's choice, or with an id that
/// cannot name a file.
fn check_runnable(plan: &InstallPlan, cx: &InstallContext) -> Result<()> {
    if !plan.machine_check.is_empty() && !cx.machine_check_overridden {
        bail!(
            "the machine check failed ({}); install anyway needs its own choice",
            plan.machine_check.join("; ")
        );
    }
    // Ids name files beside the manifest (`originals/<id>`, `undo/<id>`, `output/<id>.log`).
    if let Some(line) = plan
        .lines
        .iter()
        .find(|line| !is_action_id(&line.action_id))
    {
        bail!("install id `{}` is not [a-z0-9-]+", line.action_id);
    }
    Ok(())
}

/// [`run`] for a caller that already holds the project's install lock (`_lock`), taken before
/// it wrote what the run depends on (the install view writes the confirmation under it).
pub(crate) async fn run_held(
    plan: &InstallPlan,
    choices: &Choices,
    cx: &InstallContext,
    _lock: &InstallLock,
) -> Result<Outcome> {
    check_runnable(plan, cx)?;
    // A timer line that cannot be installed here refuses the install before anything runs.
    if let Some(failed) = refuse_timers(plan, cx) {
        return Ok(Outcome {
            total: plan.lines.len(),
            done: 0,
            failed: vec![failed],
        });
    }
    let manifest = cx
        .store
        .read_manifest(&cx.project, &cx.slug)?
        .unwrap_or_default();
    let mut recorder = Recorder {
        cx,
        manifest,
        touched: false,
    };
    if settle_in(&mut recorder.manifest, &cx.stamp()) {
        recorder.write()?;
    }

    let total = plan.lines.len();
    let mut done = 0;
    let mut failed = Vec::new();
    for (index, line) in plan.lines.iter().enumerate() {
        let previous = recorder.manifest.entry(&line.action_id).cloned();
        match run_line(plan, line, choices, previous.as_ref(), &mut recorder).await {
            Ok(Finished::Unchanged) => done += 1,
            Ok(Finished::Recorded(entry)) => {
                recorder.save(&entry)?;
                done += 1;
            }
            Err((entry, message)) => {
                let mut entry = *entry;
                entry.state = EntryState::Failed;
                entry.message = Some(message.clone());
                entry.ended = Some(cx.stamp());
                entry.pending.clear();
                recorder.save(&entry)?;
                failed.push(FailedStep {
                    step: index + 1,
                    action_id: line.action_id.clone(),
                    message,
                });
                if !line.continue_on_failure() {
                    break;
                }
            }
        }
    }
    let outcome = Outcome {
        total,
        done,
        failed,
    };
    if outcome.succeeded() {
        let active = cx
            .store
            .read_pointer(&cx.project)
            .ok()
            .flatten()
            .map(|pointer| pointer.active);
        if active.as_deref() != Some(cx.slug.as_str()) {
            cx.store.write_pointer(&cx.project, &cx.slug, (cx.now)())?;
        }
    }
    export_state(cx, &recorder.manifest, outcome.succeeded());
    Ok(outcome)
}

/// Writes the `project-profile` keys the snapshot exporter reads: the installed slug and the
/// action ids of its manifest, and the active slug once an install succeeded. Names and ids
/// only.
fn export_state(cx: &InstallContext, manifest: &Manifest, succeeded: bool) {
    let Some(writer) = &cx.writer else {
        return;
    };
    if manifest.entries.is_empty() && !succeeded {
        return;
    }
    let actions = toml::Value::Array(
        manifest
            .action_ids()
            .into_iter()
            .map(toml::Value::String)
            .collect(),
    );
    let written = writer.transact(|tx| {
        let mut kv = tx.kv(KV_NAMESPACE);
        kv.put(INSTALLED_KEY, toml::Value::String(cx.slug.clone()))?;
        kv.put(ACTIONS_KEY, actions)?;
        if succeeded {
            kv.put(ACTIVE_KEY, toml::Value::String(cx.slug.clone()))?;
        }
        Ok(())
    });
    if let Err(error) = written {
        log::warn!(
            "project profile: the installed state of {} could not be recorded: {error:#}",
            cx.project
        );
    }
}

type Failure = (Box<Entry>, String);
type LineResult = std::result::Result<Finished, Failure>;

fn fail(entry: Entry, message: String) -> LineResult {
    Err((Box::new(entry), message))
}

/// A fresh entry for `line`, keeping what an earlier entry of the same action recorded as
/// created or kept, so a rerun never forgets it.
fn entry_for(line: &PlanLine, previous: Option<&Entry>, state: EntryState, now: &str) -> Entry {
    let mut entry = Entry::new(&line.action_id, line.kind, state, now);
    if let Some(previous) = previous {
        entry.created = previous.created.clone();
        entry.link = previous.link.clone().filter(|link| link.original.is_some());
        entry.file = previous.file.clone().filter(|file| file.original.is_some());
    }
    entry
}

async fn run_line(
    plan: &InstallPlan,
    line: &PlanLine,
    choices: &Choices,
    previous: Option<&Entry>,
    recorder: &mut Recorder<'_>,
) -> LineResult {
    let cx = recorder.cx;
    let now = cx.stamp();
    let mut entry = entry_for(line, previous, EntryState::Started, &now);
    if line.state == LineState::AlreadySatisfied {
        if previous.is_some_and(|previous| previous.state.is_done()) {
            return Ok(Finished::Unchanged);
        }
        entry.state = EntryState::AlreadySatisfied;
        entry.ended = Some(now);
        return Ok(Finished::Recorded(entry));
    }
    if let Some(problem) = &line.problem {
        return fail(entry, problem.clone());
    }
    if let LineState::Exists { .. } = line.state {
        let created = choices.created.contains(&line.action_id);
        return Ok(Finished::Recorded(adopt(line, entry, created, &now)));
    }
    let replace = matches!(line.state, LineState::Replaces { .. })
        && choices.replace.contains(&line.action_id);
    let ended = match &line.action {
        Planned::MakeDirectory { dirs } => make_directory(dirs, &mut entry, recorder),
        Planned::MakeLink { path, target } => {
            make_link(line, path, target, replace, &mut entry, recorder)
        }
        Planned::WriteFile {
            path,
            template,
            sha256,
        } => write_file(
            plan,
            line,
            WriteTarget {
                path,
                template,
                sha256,
            },
            replace,
            &mut entry,
            recorder,
        ),
        Planned::SetVariable {
            scope,
            path,
            text,
            names,
        } => set_variable(scope, path, text, names, &mut entry, recorder),
        Planned::RunCommand { .. } => {
            return run_command(plan, line, previous, entry, recorder).await;
        }
        Planned::InstallTimer { timer } => {
            let replace = choices.replace.contains(&line.action_id);
            install_timer(
                line, timer, choices, replace, previous, &mut entry, recorder,
            )
        }
    };
    match ended {
        Ok(()) => {
            entry.state = EntryState::Done;
            entry.message = None;
            entry.ended = Some(cx.stamp());
            Ok(Finished::Recorded(entry))
        }
        Err(message) => fail(entry, message),
    }
}

/// The entry of a line whose items existed before any install: adopted with nothing created,
/// or, when the person marked it, done with the items recorded as made.
fn adopt(line: &PlanLine, mut entry: Entry, created: bool, now: &str) -> Entry {
    entry.ended = Some(now.to_string());
    if !created {
        entry.state = EntryState::Adopted;
        return entry;
    }
    entry.state = EntryState::Done;
    match &line.action {
        Planned::MakeDirectory { dirs } => {
            for dir in dirs {
                if !entry.created.contains(&dir.path) {
                    entry.created.push(dir.path.clone());
                }
            }
        }
        Planned::MakeLink { path, target } => {
            entry.link = Some(LinkRecord {
                path: path.clone(),
                target: target.clone(),
                original: None,
            });
        }
        Planned::WriteFile { path, sha256, .. } => {
            entry.file = Some(FileRecord {
                path: path.clone(),
                sha256: sha256.clone(),
                original: None,
            });
        }
        Planned::SetVariable { .. } | Planned::RunCommand { .. } | Planned::InstallTimer { .. } => {
        }
    }
    entry
}

fn save(recorder: &mut Recorder<'_>, entry: &Entry) -> std::result::Result<(), String> {
    recorder
        .save(entry)
        .map_err(|error| format!("the manifest could not be written: {error:#}"))
}

/// Whether the drive of a directory is mounted and the directory's nearest existing folder is
/// on it.
fn check_drive(
    facts: &dyn MachineFacts,
    drive: &DriveRef,
    path: &str,
) -> std::result::Result<(), String> {
    let mount = Path::new(&drive.mount);
    if !crate::verify::is_mounted(facts, mount) {
        let role = drive
            .role
            .as_ref()
            .map(|role| format!(" (role: {role})"))
            .unwrap_or_default();
        let hint = drive
            .hint
            .as_ref()
            .map(|hint| format!("; {hint}"))
            .unwrap_or_default();
        return Err(format!(
            "drive '{}'{role} is not mounted at {}{hint}",
            drive.name, drive.mount
        ));
    }
    let on_drive = match facts.device(mount) {
        Ok(device) => Path::new(path)
            .ancestors()
            .find_map(|ancestor| facts.device(ancestor).ok())
            .is_some_and(|here| here == device),
        Err(_) => false,
    };
    if on_drive {
        Ok(())
    } else {
        Err(format!("{path} is not on drive '{}'", drive.name))
    }
}

/// The folders on the way to `path` that do not exist, outermost first (with `path` itself).
fn missing_components(path: &Path) -> Vec<PathBuf> {
    let mut missing = Vec::new();
    for ancestor in path.ancestors() {
        match std::fs::symlink_metadata(ancestor) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                missing.push(ancestor.to_path_buf())
            }
            _ => break,
        }
    }
    missing.reverse();
    missing
}

/// Creates the missing folders of `path` one by one, each listed in `pending` before it is
/// created and moved to `created` after.
fn create_missing(
    path: &Path,
    entry: &mut Entry,
    recorder: &mut Recorder<'_>,
) -> std::result::Result<(), String> {
    for folder in missing_components(path) {
        let text = folder.to_string_lossy().into_owned();
        entry.pending.push(text.clone());
        save(recorder, entry)?;
        let made = std::fs::create_dir(&folder);
        entry.pending.retain(|pending| *pending != text);
        match made {
            Ok(()) => {
                entry.created.push(text);
                save(recorder, entry)?;
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists && folder.is_dir() => {}
            Err(error) => return Err(format!("could not create {text}: {error}")),
        }
    }
    Ok(())
}

fn make_directory(
    dirs: &[PlannedDir],
    entry: &mut Entry,
    recorder: &mut Recorder<'_>,
) -> std::result::Result<(), String> {
    let facts = recorder.cx.facts.clone();
    // Every drive check passes before anything is created.
    for dir in dirs {
        if let Some(drive) = &dir.drive {
            check_drive(&*facts, drive, &dir.path)?;
        }
    }
    save(recorder, entry)?;
    for dir in dirs {
        let path = Path::new(&dir.path);
        match std::fs::metadata(path) {
            Ok(metadata) if metadata.is_dir() => continue,
            Ok(_) => return Err(format!("{} exists and is not a directory", dir.path)),
            Err(_) => {
                create_missing(path, entry, recorder)?;
                // A folder on the way that is a file stops the walk without an error.
                if let Err(error) = std::fs::metadata(path) {
                    return Err(format!("could not create {}: {error}", dir.path));
                }
            }
        }
    }
    Ok(())
}

/// Copies what is at `path` to `originals/<action id>/` before it is replaced, under a name no
/// earlier original uses; a link is copied as a link. Answers the copy's path.
fn keep_original(
    cx: &InstallContext,
    action_id: &str,
    path: &Path,
) -> std::result::Result<PathBuf, String> {
    let metadata = std::fs::symlink_metadata(path)
        .map_err(|error| format!("could not read {}: {error}", path.display()))?;
    let kind = metadata.file_type();
    // Copying a FIFO or a device would block or read without end; only a regular file or a
    // link is ever replaced.
    if !kind.is_symlink() && !kind.is_file() {
        return Err(format!(
            "{} is not a regular file or a link; it is never replaced",
            path.display()
        ));
    }
    let folder = cx.profile_dir()?.join(ORIGINALS_DIR).join(action_id);
    create_private_dir(&folder).map_err(|error| format!("{error:#}"))?;
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "original".to_string());
    let mut copy = folder.join(&name);
    let mut number = 1;
    while std::fs::symlink_metadata(&copy).is_ok() {
        copy = folder.join(format!("{name}.{number}"));
        number += 1;
    }
    let kept = if kind.is_symlink() {
        std::fs::read_link(path).and_then(|target| symlink(&target, &copy))
    } else {
        std::fs::copy(path, &copy).map(|_| ())
    };
    kept.map_err(|error| {
        format!(
            "could not keep the original of {} in {}: {error}",
            path.display(),
            copy.display()
        )
    })?;
    Ok(copy)
}

#[cfg(unix)]
pub(crate) fn symlink(target: &Path, path: &Path) -> std::io::Result<()> {
    std::os::unix::fs::symlink(target, path)
}

#[cfg(not(unix))]
pub(crate) fn symlink(_target: &Path, _path: &Path) -> std::io::Result<()> {
    Err(std::io::Error::other("links are not available here"))
}

/// What is at a path that is about to be replaced: refused for a directory, or without the
/// person's choice; otherwise its original is kept first. Answers the original's copy.
fn prepare_replace(
    cx: &InstallContext,
    line: &PlanLine,
    path: &str,
    replace: bool,
) -> std::result::Result<String, String> {
    let metadata = std::fs::symlink_metadata(path)
        .map_err(|error| format!("could not read {path}: {error}"))?;
    if metadata.is_dir() {
        return Err(format!("{path} is a directory; it is never replaced"));
    }
    if !replace {
        return Err(format!(
            "{path} exists and differs from what the project profile makes; it is replaced \
             only when you choose replace on this line"
        ));
    }
    Ok(keep_original(cx, &line.action_id, Path::new(path))?
        .to_string_lossy()
        .into_owned())
}

fn make_link(
    line: &PlanLine,
    path: &str,
    target: &str,
    replace: bool,
    entry: &mut Entry,
    recorder: &mut Recorder<'_>,
) -> std::result::Result<(), String> {
    let cx = recorder.cx;
    // The original an earlier install kept (`entry_for` carries it over) is the one from before
    // bongos, so it is never dropped or replaced by a later copy, and it stays on the entry when
    // this action fails before linking.
    // Only for the same path: after the action moved, the old copy stays on disk, unrecorded.
    let mut original = entry
        .link
        .as_ref()
        .filter(|link| link.path == path)
        .and_then(|link| link.original.clone());
    let replacing = match path_state(Path::new(path)) {
        PathState::Missing => false,
        PathState::Link { target: found, .. } if found == target => {
            entry.link = Some(LinkRecord {
                path: path.to_string(),
                target: target.to_string(),
                original,
            });
            return Ok(());
        }
        _ => true,
    };
    if replacing {
        let copy = prepare_replace(cx, line, path, replace)?;
        original.get_or_insert(copy);
    }
    entry.link = Some(LinkRecord {
        path: path.to_string(),
        target: target.to_string(),
        original,
    });
    save(recorder, entry)?;
    if let Some(parent) = Path::new(path).parent() {
        create_missing(parent, entry, recorder)?;
    }
    if replacing {
        std::fs::remove_file(path).map_err(|error| format!("could not replace {path}: {error}"))?;
    }
    symlink(Path::new(target), Path::new(path))
        .map_err(|error| format!("could not make the link {path}: {error}"))
}

struct WriteTarget<'a> {
    path: &'a str,
    template: &'a str,
    sha256: &'a str,
}

fn write_file(
    plan: &InstallPlan,
    line: &PlanLine,
    target: WriteTarget<'_>,
    replace: bool,
    entry: &mut Entry,
    recorder: &mut Recorder<'_>,
) -> std::result::Result<(), String> {
    let WriteTarget {
        path,
        template,
        sha256,
    } = target;
    let cx = recorder.cx;
    cx.copy
        .trusted(template)
        .map_err(|why| format!("template {template} {}", untrusted_text(&why)))?;
    let bytes = render(&cx.copy.confirmed().files, template, &plan.scope)?;
    if sha256_hex(&bytes) != sha256 {
        return Err(format!(
            "template {template} differs from the one the plan was made from; install again to \
             review it"
        ));
    }
    // As for a link: the first original recorded is kept, and stays on the entry when this
    // action fails before writing.
    let mut original = entry
        .file
        .as_ref()
        .filter(|file| file.path == path)
        .and_then(|file| file.original.clone());
    match path_state(Path::new(path)) {
        PathState::Missing => {}
        PathState::File { sha256: found } if found == sha256 => {
            entry.file = Some(FileRecord {
                path: path.to_string(),
                sha256: sha256.to_string(),
                original,
            });
            return Ok(());
        }
        _ => {
            let copy = prepare_replace(cx, line, path, replace)?;
            original.get_or_insert(copy);
        }
    }
    entry.file = Some(FileRecord {
        path: path.to_string(),
        sha256: sha256.to_string(),
        original,
    });
    save(recorder, entry)?;
    if let Some(parent) = Path::new(path).parent() {
        create_missing(parent, entry, recorder)?;
    }
    write_atomic(Path::new(path), &bytes)
        .map_err(|error| format!("could not write {path}: {error}"))
}

fn set_variable(
    scope: &str,
    path: &str,
    text: &str,
    names: &[String],
    entry: &mut Entry,
    recorder: &mut Recorder<'_>,
) -> std::result::Result<(), String> {
    // The plan names the file from the folder it was given; only a file directly in this
    // profile's `env/` folder of the store is ever written.
    let cx = recorder.cx;
    let folder = env_dir(&cx.store, &cx.project, &cx.slug).map_err(|error| format!("{error:#}"))?;
    let file = Path::new(path);
    let inside = file.parent() == Some(folder.as_path())
        && file
            .file_name()
            .is_some_and(|name| name != "." && name != "..");
    if !inside {
        return Err(format!(
            "{path} is not in {}, the folder of this profile's environment files",
            folder.display()
        ));
    }
    entry.env = Some(EnvRecord {
        scope: scope.to_string(),
        path: path.to_string(),
        names: names.to_vec(),
    });
    save(recorder, entry)?;
    create_private_dir(&folder).map_err(|error| format!("{error:#}"))?;
    write_atomic(file, text.as_bytes())
        .map_err(|error| format!("could not write {}: {error}", file.display()))
}

/// The environment a command of the profile gets beside the user's.
fn command_env(plan: &InstallPlan, cx: &InstallContext) -> Vec<(String, String)> {
    let mut env = vec![
        ("BONGOS_PROJECT_ID".to_string(), cx.project.clone()),
        ("BONGOS_PROFILE".to_string(), cx.slug.clone()),
        (
            "BONGOS_PROFILE_DIR".to_string(),
            cx.copy.dir().to_string_lossy().into_owned(),
        ),
    ];
    for (name, value) in &plan.scope.values {
        let name: String = name
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() {
                    c.to_ascii_uppercase()
                } else {
                    '_'
                }
            })
            .collect();
        env.push((format!("BONGOS_VALUE_{name}"), value.clone()));
    }
    env
}

fn seconds(duration: Duration) -> String {
    if duration.subsec_millis() == 0 {
        format!("{} s", duration.as_secs())
    } else {
        format!("{} ms", duration.as_millis())
    }
}

async fn run_command(
    plan: &InstallPlan,
    line: &PlanLine,
    previous: Option<&Entry>,
    mut entry: Entry,
    recorder: &mut Recorder<'_>,
) -> LineResult {
    let cx = recorder.cx;
    let Planned::RunCommand {
        script,
        args,
        cwd,
        skip_if,
        undo,
        text,
        ..
    } = &line.action
    else {
        return fail(entry, "not a command".to_string());
    };
    let trusted = |script: &str| {
        cx.copy
            .trusted(script)
            .map_err(|why| format!("script {script} {}", untrusted_text(&why)))
    };
    let program = match trusted(script) {
        Ok(program) => program,
        Err(message) => return fail(entry, message),
    };
    let cwd = match cwd {
        Some(cwd) if !Path::new(cwd).is_dir() => {
            return fail(entry, format!("{cwd} is not a directory"));
        }
        Some(cwd) => PathBuf::from(cwd),
        None => cx.copy.dir().to_path_buf(),
    };
    let env = command_env(plan, cx);
    if let Some(skip_if) = skip_if {
        let check = match trusted(skip_if) {
            Ok(check) => check,
            Err(message) => return fail(entry, message),
        };
        let options = RunOptions {
            env: env.clone(),
            output_tail: 0,
        };
        let ran =
            run_confirmed_with(check, Vec::new(), cwd.clone(), cx.command_timeout, options).await;
        match ran {
            Ran::Exited { success: true, .. } => {
                if previous.is_some_and(|previous| previous.state.is_done()) {
                    return Ok(Finished::Unchanged);
                }
                entry.state = EntryState::AlreadySatisfied;
                entry.ended = Some(cx.stamp());
                return Ok(Finished::Recorded(entry));
            }
            Ran::Exited { .. } => {}
            Ran::TimedOut { .. } => {
                let message = format!(
                    "{skip_if} did not finish within {} and was stopped",
                    seconds(cx.command_timeout)
                );
                return fail(entry, message);
            }
            Ran::CouldNotStart(error) => {
                return fail(entry, format!("{skip_if} could not start: {error}"));
            }
        }
    }
    let folder = match cx.profile_dir() {
        Ok(folder) => folder,
        Err(message) => return fail(entry, message),
    };
    let undo_copy = match undo {
        Some(undo) => match keep_undo(cx, &folder, &line.action_id, undo) {
            Ok(copy) => Some(copy.to_string_lossy().into_owned()),
            Err(message) => return fail(entry, message),
        },
        None => None,
    };
    let log = folder
        .join(OUTPUT_DIR)
        .join(format!("{}.log", line.action_id));
    let script_sha = normalize(script)
        .and_then(|path| cx.copy.confirmed().files.get(&path))
        .map(|bytes| sha256_hex(bytes))
        .unwrap_or_default();
    entry.command = Some(CommandRecord {
        text: text.clone(),
        sha256: script_sha,
        exit: None,
        log: Some(log.to_string_lossy().into_owned()),
        undo: undo_copy,
    });
    if let Err(message) = save(recorder, &entry) {
        return fail(entry, message);
    }
    let options = RunOptions {
        env,
        output_tail: cx.output_tail_bytes,
    };
    let ran = run_confirmed_with(program, args.clone(), cwd, cx.command_timeout, options).await;
    let tail = match &ran {
        Ran::Exited { tail, .. } | Ran::TimedOut { tail } => tail.clone(),
        Ran::CouldNotStart(_) => Vec::new(),
    };
    if let Err(message) = write_log(&log, &tail) {
        log::warn!("project profile: {message}");
    }
    let shown = log.display();
    let ended = match ran {
        Ran::Exited {
            success: true,
            code,
            ..
        } => {
            set_exit(&mut entry, code);
            Ok(())
        }
        Ran::Exited { code, .. } => {
            set_exit(&mut entry, code);
            Err(match code {
                Some(code) => {
                    format!("{script} failed (exit code {code}); its output is in {shown}")
                }
                None => format!("{script} was stopped by a signal; its output is in {shown}"),
            })
        }
        Ran::TimedOut { .. } => Err(format!(
            "{script} did not finish within {} and was stopped",
            seconds(cx.command_timeout)
        )),
        Ran::CouldNotStart(error) => Err(format!("{script} could not start: {error}")),
    };
    match ended {
        Ok(()) => {
            entry.state = EntryState::Done;
            entry.ended = Some(cx.stamp());
            Ok(Finished::Recorded(entry))
        }
        Err(message) => fail(entry, message),
    }
}

fn write_log(log: &Path, tail: &[u8]) -> std::result::Result<(), String> {
    if let Some(parent) = log.parent() {
        create_private_dir(parent).map_err(|error| format!("{error:#}"))?;
    }
    write_atomic(log, tail).map_err(|error| format!("could not write {}: {error}", log.display()))
}

fn set_exit(entry: &mut Entry, code: Option<i32>) {
    if let Some(command) = &mut entry.command {
        command.exit = code;
    }
}

/// Copies the confirmed bytes of the undo script to `undo/<action id>/` beside the manifest,
/// so an uninstall can run it when the repository is gone.
fn keep_undo(
    cx: &InstallContext,
    folder: &Path,
    action_id: &str,
    undo: &str,
) -> std::result::Result<PathBuf, String> {
    cx.copy
        .trusted(undo)
        .map_err(|why| format!("undo script {undo} {}", untrusted_text(&why)))?;
    let relative = normalize(undo).unwrap_or_default();
    let bytes = cx
        .copy
        .confirmed()
        .files
        .get(&relative)
        .ok_or_else(|| format!("undo script {undo} is not in the confirmed copy"))?;
    let dir = folder.join(UNDO_DIR).join(action_id);
    create_private_dir(&dir).map_err(|error| format!("{error:#}"))?;
    let name = Path::new(&relative)
        .file_name()
        .map(|name| name.to_os_string())
        .unwrap_or_else(|| "undo".into());
    let copy = dir.join(name);
    write_atomic(&copy, bytes)
        .map_err(|error| format!("could not write {}: {error}", copy.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&copy, std::fs::Permissions::from_mode(0o700))
            .map_err(|error| format!("could not set the mode of {}: {error}", copy.display()))?;
    }
    Ok(copy)
}

/// The folder of the copies of the adapter and the files of an installed timer.
const SCHEDULER_DIR: &str = "scheduler";

/// What a timer line installs: the adapter chosen, its rendering and the bongos command.
struct TimerPlan {
    adapter: Adapter,
    rendered: Rendered,
    cli: PathBuf,
}

/// Chooses the adapter, finds the bongos command and renders the files, without touching
/// anything. A timer that cannot be installed here says why.
fn prepare_timer(cx: &InstallContext, timer: &str) -> std::result::Result<TimerPlan, String> {
    let profile = cx
        .copy
        .profile()
        .ok_or_else(|| "the confirmed profile cannot be read".to_string())?;
    let os = cx.facts.os();
    prepare_timer_with(
        &TimerInputs {
            profile,
            own: &|name| crate::scheduler::own_adapter(&cx.copy, name),
            os: &os,
            setup: &cx.timers,
            project: &cx.project,
            project_name: &cx.project_name,
            slug: &cx.slug,
        },
        timer,
    )
}

/// What choosing the adapter of a timer and rendering its files read.
pub(crate) struct TimerInputs<'a> {
    pub profile: &'a Profile,
    /// Finds the project's own adapter by name.
    pub own: &'a dyn Fn(&str) -> std::result::Result<Option<Adapter>, String>,
    pub os: &'a str,
    pub setup: &'a TimerSetup,
    pub project: &'a str,
    pub project_name: &'a str,
    pub slug: &'a str,
}

/// The project's own adapter `name` from `files`, a profile folder held in memory.
pub(crate) fn own_adapter_in(
    files: &Files,
    name: &str,
) -> std::result::Result<Option<Adapter>, String> {
    if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
        return Err(format!("`{name}` is not a valid scheduler adapter name"));
    }
    let relative = format!("{}/{name}.toml", crate::scheduler::SCHEDULERS_FOLDER);
    let Some(bytes) = files.get(&relative) else {
        return Ok(None);
    };
    let text = std::str::from_utf8(bytes).map_err(|error| format!("{relative}: {error}"))?;
    bongos_project_profile_model::scheduler::parse_adapter(&relative, text)
        .map(Some)
        .map_err(|problem| problem.to_string())
}

/// Every timer line of `plan` that cannot be installed here, with why, found without touching
/// anything: what [`run`] refuses before any line runs. Detecting a scheduler runs its detect
/// commands: call it off the main thread.
pub(crate) fn timer_refusals(plan: &InstallPlan, inputs: &TimerInputs<'_>) -> Vec<FailedStep> {
    plan.lines
        .iter()
        .enumerate()
        .filter_map(|(index, line)| {
            let Planned::InstallTimer { timer } = &line.action else {
                return None;
            };
            if line.problem.is_some() || line.state == LineState::AlreadySatisfied {
                return None;
            }
            prepare_timer_with(inputs, timer)
                .err()
                .map(|message| FailedStep {
                    step: index + 1,
                    action_id: line.action_id.clone(),
                    message,
                })
        })
        .collect()
}

fn prepare_timer_with(
    inputs: &TimerInputs<'_>,
    timer: &str,
) -> std::result::Result<TimerPlan, String> {
    let profile = inputs.profile;
    let spec = profile
        .timers
        .get(timer)
        .ok_or_else(|| format!("timer '{timer}' is not in [timers]"))?;
    let setup = inputs.setup;
    let run = |argv: &[String]| setup.runner.run(argv).success;
    let adapter = crate::scheduler::select(
        profile.expects.scheduler.as_deref(),
        inputs.os,
        &setup.shipped,
        inputs.own,
        &run,
    )?;
    let cli = (setup.cli)()?;
    let context = Context {
        project: inputs.project.chars().take(12).collect(),
        project_name: inputs.project_name.to_string(),
        profile: inputs.slug.to_string(),
        trigger: timer.to_string(),
        exec: trigger_exec(&cli.to_string_lossy(), timer, inputs.project),
        slots: timers::slots(spec).map_err(|error| format!("timer '{timer}': {error}"))?,
        catch_up: spec.catch_up.unwrap_or(false),
        home: setup.home.clone(),
        xdg_config_home: setup.xdg_config_home.clone(),
        user: setup.user.clone(),
        uid: setup.uid,
    };
    let rendered = adapter.render(&context).map_err(|error| match error {
        RenderError::SlotNotSupported(kind) => format!(
            "cannot install: scheduler adapter `{}` cannot run a timer that fires every \
             interval ({kind}); use `at` times instead",
            adapter.name
        ),
        other => format!("cannot install: {other}"),
    })?;
    Ok(TimerPlan {
        adapter,
        rendered,
        cli,
    })
}

/// The first timer line that cannot be installed here, found before any line runs.
fn refuse_timers(plan: &InstallPlan, cx: &InstallContext) -> Option<FailedStep> {
    plan.lines.iter().enumerate().find_map(|(index, line)| {
        let Planned::InstallTimer { timer } = &line.action else {
            return None;
        };
        if line.problem.is_some() || line.state == LineState::AlreadySatisfied {
            return None;
        }
        prepare_timer(cx, timer).err().map(|message| FailedStep {
            step: index + 1,
            action_id: line.action_id.clone(),
            message,
        })
    })
}

fn run_timer_command(argv: &[String], setup: &TimerSetup) -> std::result::Result<String, String> {
    let ran = setup.runner.run(argv);
    if ran.success {
        Ok(ran.output)
    } else {
        Err(format!(
            "{} failed: {}",
            argv.join(" "),
            timers::first_line(&ran.output)
        ))
    }
}

fn install_timer(
    line: &PlanLine,
    timer: &str,
    choices: &Choices,
    replace: bool,
    previous: Option<&Entry>,
    entry: &mut Entry,
    recorder: &mut Recorder<'_>,
) -> std::result::Result<(), String> {
    let cx = recorder.cx;
    let plan = prepare_timer(cx, timer)?;
    let before = previous.and_then(|previous| previous.timer.as_ref());
    let spec = cx
        .copy
        .profile()
        .and_then(|profile| profile.timers.get(timer))
        .ok_or_else(|| format!("timer '{timer}' is not in [timers]"))?;
    // Every file is checked before any is written: a different file already there is never
    // overwritten without the person's replace choice.
    let mut files = Vec::new();
    let mut to_write = Vec::new();
    for file in &plan.rendered.files {
        let sha256 = sha256_hex(file.contents.as_bytes());
        let kept = before
            .and_then(|record| record.files.iter().find(|old| old.path == file.path))
            .and_then(|old| old.original.clone());
        let mut original = kept;
        match path_state(Path::new(&file.path)) {
            PathState::Missing => to_write.push(file),
            PathState::File { sha256: found } if found == sha256 => {}
            _ => {
                let copy = prepare_replace(cx, line, &file.path, replace)?;
                original.get_or_insert(copy);
                to_write.push(file);
            }
        }
        files.push(TimerFileRecord {
            path: file.path.clone(),
            sha256,
            copy: None,
            original,
        });
    }
    let folder = cx.profile_dir()?.join(SCHEDULER_DIR);
    let adapter_copy = folder.join(format!("adapter-{}.toml", plan.adapter.name));
    let mut record = TimerRecord {
        timer: timer.to_string(),
        adapter: plan.adapter.name.clone(),
        adapter_copy: Some(adapter_copy.to_string_lossy().into_owned()),
        unit: plan.rendered.unit.clone(),
        schedule: plan.rendered.slots.clone(),
        logged_out: spec.logged_out == Some(true),
        logged_out_enabled_by_us: before.is_some_and(|record| record.logged_out_enabled_by_us),
        bongos_cli: plan.cli.to_string_lossy().into_owned(),
        files,
        status: plan.rendered.status.clone(),
        enabled_pattern: plan.adapter.commands.enabled_pattern.clone(),
        next_pattern: plan.adapter.commands.next_pattern.clone(),
        deactivate: plan.rendered.deactivate.clone(),
        after_remove: plan.rendered.after_remove.clone(),
        logged_out_disable: plan
            .rendered
            .logged_out
            .as_ref()
            .map(|logged_out| logged_out.disable.clone())
            .unwrap_or_default(),
    };
    for file in &mut record.files {
        let name = Path::new(&file.path)
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        file.copy = Some(folder.join(name).to_string_lossy().into_owned());
    }
    recorder.manifest.bongos_cli = Some(record.bongos_cli.clone());
    entry.timer = Some(record.clone());
    save(recorder, entry)?;

    create_private_dir(&folder).map_err(|error| format!("{error:#}"))?;
    let text = toml::to_string(&plan.adapter)
        .map_err(|error| format!("could not write the adapter copy: {error}"))?;
    write_atomic(&adapter_copy, text.as_bytes())
        .map_err(|error| format!("could not write {}: {error}", adapter_copy.display()))?;
    for file in to_write {
        if let Some(parent) = Path::new(&file.path).parent() {
            create_missing(parent, entry, recorder)?;
        }
        write_atomic(Path::new(&file.path), file.contents.as_bytes())
            .map_err(|error| format!("could not write {}: {error}", file.path))?;
    }
    for recorded in &record.files {
        if let (Some(copy), Some(file)) = (
            &recorded.copy,
            plan.rendered
                .files
                .iter()
                .find(|file| file.path == recorded.path),
        ) {
            write_atomic(Path::new(copy), file.contents.as_bytes())
                .map_err(|error| format!("could not write {copy}: {error}"))?;
        }
    }
    for argv in &plan.rendered.activate {
        run_timer_command(argv, &cx.timers)?;
    }
    if record.logged_out
        && !choices.skip_logged_out.contains(&line.action_id)
        && let (Some(rendered), Some(spec)) = (&plan.rendered.logged_out, &plan.adapter.logged_out)
    {
        let on = cx.timers.runner.run(&rendered.query);
        if !(on.success && timers::matches(&spec.on_pattern, &on.output)) {
            run_timer_command(&rendered.enable, &cx.timers)?;
            record.logged_out_enabled_by_us = true;
        }
    }
    entry.timer = Some(record);
    Ok(())
}
