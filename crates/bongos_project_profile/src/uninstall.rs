//! Uninstall: reversing an install from its manifest (see
//! `bongos_project_profile_model::uninstall` for the plan), the list of installed manifests,
//! and the notices of timers that fired for a project this machine no longer knows.
//!
//! - An uninstall takes the project's `install.lock`, so it never runs beside an install or
//!   another uninstall of the project ("another install of this project is running (pid N)").
//! - It is refused while the project's dispatcher has a live host or any lane is `Running` or
//!   `Waiting` ("2 lanes and the dispatcher of P are running; stop them first"), read from the
//!   writer when this process holds it, else from a reader of the project's state store.
//! - Entries an install left `started` are settled first, by checking the machine. The plan is
//!   then made again under the lock and must equal the plan shown.
//! - Timers stop first; then everything runs from the manifest and the copies kept beside it,
//!   so a missing repository is no failure. A file, link or directory that is not as recorded
//!   is kept with the reason; a command with no undo is "not reversed".
//! - The manifest is deleted only after every line ran without failing, so a crash or a failure
//!   part way leaves it and a second uninstall plans again against the machine. The
//!   confirmation record, the pointer and the profile's files in the repository stay.
//!
//! The run blocks on the file system and on commands; callers run it off the main thread.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, Result};
use bongos_lanes::{DISPATCHER_KEY, DispatcherRecord, LANES_NAMESPACE, read_state};
use bongos_lanes_model::{LaneState, LanesState};
use bongos_project_profile_model::manifest::{Manifest, PathState};
use bongos_project_profile_model::uninstall::{
    Disposition, Step, UninstallLine, UninstallMachine, directories_needed, paths_needed, plan,
    report_counts,
};
use bongos_project_repo::{Location, StateRead, StateStore, StateWriter};
use bongos_project_repo_model::layout::STATE_DB_FILE;
use chrono::{DateTime, Utc};
use gpui::App;

use crate::confirmation::{Ran, RunOptions, run_confirmed_with};
use crate::exporter::{ACTIONS_KEY, INSTALLED_KEY, KV_NAMESPACE};
use crate::install::{look_at, path_state, settle_in, stamp, symlink};
use crate::store::{
    ENV_DIR, InstallLock, Installed, ORIGINALS_DIR, OUTPUT_DIR, Store, UNDO_DIR, create_private_dir,
};
use crate::timers::SchedulerRunner;

pub fn init(_cx: &mut App) {}

/// What an uninstall with no manifest says (PRD 23).
pub const NO_MANIFEST: &str =
    "No install record for this project profile on this machine; nothing was removed";

/// Why `y` is refused when the machine no longer matches the uninstall shown.
pub const MACHINE_CHANGED: &str =
    "the machine changed since this view opened; review again (nothing was removed)";

/// The folder of the copies of the adapter and the files of an installed timer.
const SCHEDULER_DIR: &str = "scheduler";

/// How an uninstall reads whether the project's lanes or dispatcher run.
#[derive(Clone)]
pub struct LaneCheck {
    /// The project's state writer while this process holds it.
    pub writer: Option<Arc<StateWriter>>,
    /// Where the project is on this machine, for a reader of its state store otherwise.
    pub location: Option<Location>,
    /// Whether the process a dispatcher record names as its host is alive.
    pub host_live: Arc<dyn Fn(&str) -> bool + Send + Sync>,
}

impl LaneCheck {
    /// Why an uninstall is refused now, naming `project_name`; `None` when no lane is `Running`
    /// or `Waiting` and the dispatcher has no live host. A project whose state store is gone
    /// runs nothing.
    pub fn refusal(&self, project_name: &str) -> Result<Option<String>> {
        let Some((busy, dispatcher)) = self.read()? else {
            return Ok(None);
        };
        let live = dispatcher
            .is_some_and(|record| record.ended.is_none() && (self.host_live)(&record.host));
        Ok(running_text(busy, live, project_name))
    }

    /// How many lanes of the project are `Running` or `Waiting`; 0 when the project's state
    /// store is gone.
    pub fn busy_lanes(&self) -> Result<usize> {
        Ok(self.read()?.map_or(0, |(busy, _)| busy))
    }

    /// The count of busy lanes and the dispatcher record; `None` when nothing can be read.
    fn read(&self) -> Result<Option<(usize, Option<DispatcherRecord>)>> {
        let (lanes, dispatcher) = if let Some(writer) = &self.writer {
            writer.read(read_lanes)?
        } else if let Some(location) = &self.location {
            if !location.state.join(STATE_DB_FILE).is_file() {
                return Ok(None);
            }
            StateStore::open_reader(location)?.read(read_lanes)?
        } else {
            return Ok(None);
        };
        let busy = lanes
            .lanes
            .values()
            .filter(|record| matches!(record.state, LaneState::Running | LaneState::Waiting))
            .count();
        Ok(Some((busy, dispatcher)))
    }
}

fn read_lanes(read: &StateRead) -> Result<(LanesState, Option<DispatcherRecord>)> {
    let lanes = read_state(read).context("reading the lanes' state")?;
    let dispatcher = read
        .kv(LANES_NAMESPACE)
        .get(DISPATCHER_KEY)?
        .map(|value| value.try_into::<DispatcherRecord>())
        .transpose()
        .context("reading the dispatcher record")?;
    Ok((lanes, dispatcher))
}

/// "2 lanes and the dispatcher of P are running; stop them first"; `None` when nothing runs.
pub fn running_text(lanes: usize, dispatcher: bool, project_name: &str) -> Option<String> {
    let mut parts = Vec::new();
    if lanes > 0 {
        parts.push(if lanes == 1 {
            "1 lane".to_string()
        } else {
            format!("{lanes} lanes")
        });
    }
    if dispatcher {
        parts.push("the dispatcher".to_string());
    }
    if parts.is_empty() {
        return None;
    }
    let one = lanes + usize::from(dispatcher) == 1;
    let (verb, them) = if one { ("is", "it") } else { ("are", "them") };
    Some(format!(
        "{} of {project_name} {verb} running; stop {them} first",
        parts.join(" and ")
    ))
}

/// What an uninstall runs with.
#[derive(Clone)]
pub struct UninstallContext {
    pub store: Store,
    pub project: String,
    pub project_name: String,
    pub slug: String,
    /// Runs the scheduler's commands of a timer.
    pub runner: Arc<dyn SchedulerRunner>,
    pub command_timeout: Duration,
    pub lanes: LaneCheck,
    /// The project's state writer, for the `project-profile` keys the snapshot exporter reads.
    pub writer: Option<Arc<StateWriter>>,
    pub now: Arc<dyn Fn() -> DateTime<Utc> + Send + Sync>,
}

/// How a line ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LineEnd {
    Removed,
    /// Kept, as planned or because the machine said so when the line ran.
    Kept(String),
    NotReversed,
    Failed(String),
}

/// How an uninstall ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UninstallOutcome {
    pub lines: Vec<(UninstallLine, LineEnd)>,
    /// Every line ran without failing, and the manifest was deleted.
    pub manifest_removed: bool,
}

impl UninstallOutcome {
    /// The removed, kept, not reversed and failed lines, counted as the report counts them.
    pub fn counts(&self) -> (usize, usize, usize, usize) {
        let mut counts = (0, 0, 0, 0);
        for (line, end) in &self.lines {
            if let LineEnd::Failed(_) = end {
                counts.3 += 1;
                continue;
            }
            if !line.counted() {
                continue;
            }
            match end {
                LineEnd::Removed => counts.0 += 1,
                LineEnd::Kept(_) => counts.1 += 1,
                LineEnd::NotReversed => counts.2 += 1,
                LineEnd::Failed(_) => {}
            }
        }
        counts
    }

    /// "Removed 4, kept 1, not reversed 1", and the first failure when a line failed.
    pub fn report(&self) -> String {
        let (removed, kept, not_reversed, failed) = self.counts();
        let mut text = report_counts(removed, kept, not_reversed);
        let first = self.lines.iter().find_map(|(_, end)| match end {
            LineEnd::Failed(message) => Some(message),
            _ => None,
        });
        if let Some(message) = first {
            text.push_str(&format!(
                "; {failed} failed: {message}. The install record is kept: run project profile: \
                 uninstall again"
            ));
        }
        text
    }

    /// The report and, under it, every line that was kept, not reversed or failed.
    pub fn report_lines(&self) -> Vec<String> {
        let mut lines = vec![self.report()];
        for (line, end) in &self.lines {
            match end {
                LineEnd::Removed => {}
                LineEnd::Kept(why) => lines.push(format!("  kept: {} ({why})", line.text)),
                LineEnd::NotReversed => lines.push(format!("  not reversed: {}", line.text)),
                LineEnd::Failed(message) => {
                    lines.push(format!("  failed: {}: {message}", line.text))
                }
            }
        }
        lines
    }
}

/// Looks at what `manifest` records on this machine: each recorded path, the entries and size of
/// each created directory, and whether another installed profile than `slug` of `project` has a
/// timer that runs while logged out.
pub fn look_here(
    store: &Store,
    project: &str,
    slug: &str,
    manifest: &Manifest,
) -> UninstallMachine {
    let mut children = BTreeMap::new();
    let mut sizes = BTreeMap::new();
    for dir in directories_needed(manifest) {
        let path = Path::new(&dir);
        let is_dir = std::fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_dir());
        if !is_dir {
            continue;
        }
        let entries: Vec<String> = std::fs::read_dir(path)
            .map(|entries| {
                entries
                    .flatten()
                    .map(|entry| entry.path().to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default();
        let size = size_under(path);
        children.insert(dir.clone(), entries);
        sizes.insert(dir, size);
    }
    UninstallMachine {
        paths: look_at(&paths_needed(manifest)),
        children,
        sizes,
        other_logged_out: other_logged_out(&store.installed(), project, slug),
    }
}

/// Whether a manifest other than `slug` of `project` has a timer that runs while logged out; a
/// manifest that cannot be read counts as one, so logged-out running stays on.
pub fn other_logged_out(installed: &[Installed], project: &str, slug: &str) -> bool {
    installed
        .iter()
        .filter(|installed| !(installed.project == project && installed.slug == slug))
        .any(|installed| match &installed.manifest {
            Ok(manifest) => manifest
                .entries
                .iter()
                .any(|entry| entry.timer.as_ref().is_some_and(|timer| timer.logged_out)),
            Err(_) => true,
        })
}

/// The bytes of the files under `dir`, links not followed.
fn size_under(dir: &Path) -> u64 {
    let mut total = 0u64;
    let mut stack = vec![dir.to_path_buf()];
    while let Some(folder) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&folder) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(metadata) = std::fs::symlink_metadata(entry.path()) else {
                continue;
            };
            if metadata.is_dir() {
                stack.push(entry.path());
            } else {
                total = total.saturating_add(metadata.len());
            }
        }
    }
    total
}

/// The plan of uninstalling `slug` of `project` as the machine is now, without the lock and
/// without writing anything: what the view shows. `None` with no manifest.
pub fn plan_here(
    store: &Store,
    project: &str,
    slug: &str,
    now: &str,
) -> Result<Option<Vec<UninstallLine>>> {
    let Some(mut manifest) = store.read_manifest(project, slug)? else {
        return Ok(None);
    };
    settle_in(&mut manifest, now);
    let machine = look_here(store, project, slug, &manifest);
    Ok(Some(plan(&manifest, &machine)))
}

/// Uninstalls `slug` of `project`. Refused (an error) while another install or uninstall of the
/// project runs, while its lanes or dispatcher run, with no manifest, and when `shown` (the
/// lines the person confirmed) differs from the plan made under the lock. Otherwise every line
/// runs, and the outcome says what happened to each.
pub async fn run(
    cx: &UninstallContext,
    shown: Option<&[UninstallLine]>,
) -> std::result::Result<UninstallOutcome, String> {
    let lock = cx
        .store
        .lock_install(&cx.project)
        .map_err(|error| format!("{error:#}"))?;
    run_held(cx, shown, &lock).await
}

/// [`run`] for a caller that already holds the project's install lock (`_lock`): the replace
/// flow runs the uninstall of the profile it replaces and the install after it under one lock.
pub(crate) async fn run_held(
    cx: &UninstallContext,
    shown: Option<&[UninstallLine]>,
    _lock: &InstallLock,
) -> std::result::Result<UninstallOutcome, String> {
    let error = |error: anyhow::Error| format!("{error:#}");
    if let Some(refusal) = cx.lanes.refusal(&cx.project_name).map_err(error)? {
        return Err(refusal);
    }
    let Some(mut manifest) = cx
        .store
        .read_manifest(&cx.project, &cx.slug)
        .map_err(error)?
    else {
        return Err(NO_MANIFEST.to_string());
    };
    if settle_in(&mut manifest, &stamp((cx.now)())) {
        cx.store
            .write_manifest(&cx.project, &cx.slug, &manifest)
            .map_err(error)?;
    }
    let machine = look_here(&cx.store, &cx.project, &cx.slug, &manifest);
    let lines = plan(&manifest, &machine);
    if let Some(shown) = shown
        && !same_plan(shown, &lines)
    {
        return Err(MACHINE_CHANGED.to_string());
    }
    let mut ended = Vec::new();
    // The timers that could not be stopped: their files stay and the scheduler is not told.
    let mut running: BTreeSet<String> = BTreeSet::new();
    let mut running_paths: BTreeSet<String> = BTreeSet::new();
    for line in lines {
        let holds_timer_file = match &line.step {
            Step::RemoveFile { path, .. }
            | Step::RemoveLink { path, .. }
            | Step::Restore { path, .. } => running_paths.contains(path),
            Step::AfterRemove { .. } => running.contains(&line.action_id),
            _ => false,
        };
        let end = if holds_timer_file {
            LineEnd::Kept("timer could not be stopped".to_string())
        } else {
            run_line(&line, cx).await
        };
        if matches!(line.step, Step::Deactivate { .. }) && matches!(end, LineEnd::Failed(_)) {
            running.insert(line.action_id.clone());
            for entry in manifest.entries.iter().filter(|e| e.id == line.action_id) {
                if let Some(timer) = &entry.timer {
                    running_paths.extend(timer.files.iter().map(|file| file.path.clone()));
                }
            }
        }
        ended.push((line, end));
    }
    let failed = ended
        .iter()
        .any(|(_, end)| matches!(end, LineEnd::Failed(_)));
    let mut outcome = UninstallOutcome {
        lines: ended,
        manifest_removed: false,
    };
    if failed {
        return Ok(outcome);
    }
    cx.store
        .remove_manifest(&cx.project, &cx.slug)
        .map_err(error)?;
    outcome.manifest_removed = true;
    clear_profile_folder(cx);
    export_removed(cx);
    Ok(outcome)
}

/// Whether two plans are the same, ignoring the size text of a kept directory: a directory that
/// is kept either way may grow between the view and the run.
pub(crate) fn same_plan(shown: &[UninstallLine], now: &[UninstallLine]) -> bool {
    let plain = |line: &UninstallLine| {
        let mut line = line.clone();
        if line.text.starts_with("keep directory ")
            && let Disposition::Keep { why } = &mut line.disposition
        {
            why.clear();
        }
        line
    };
    shown.len() == now.len() && shown.iter().zip(now).all(|(a, b)| plain(a) == plain(b))
}

/// Removes what only the manifest needed from the profile's folder: the undo copies, the command
/// logs, the scheduler copies, the environment folder and the originals that went back. The
/// confirmation record, the confirmed copy and an original that was kept stay.
fn clear_profile_folder(cx: &UninstallContext) {
    let Ok(folder) = cx.store.profile_dir(&cx.project, &cx.slug) else {
        return;
    };
    for name in [UNDO_DIR, OUTPUT_DIR, SCHEDULER_DIR] {
        let dir = folder.join(name);
        if let Err(error) = std::fs::remove_dir_all(&dir)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            log::warn!(
                "project profile: could not remove {}: {error}",
                dir.display()
            );
        }
    }
    let originals = folder.join(ORIGINALS_DIR);
    if let Ok(entries) = std::fs::read_dir(&originals) {
        for entry in entries.flatten() {
            std::fs::remove_dir(entry.path()).ok();
        }
    }
    std::fs::remove_dir(&originals).ok();
    std::fs::remove_dir(folder.join(ENV_DIR)).ok();
}

/// Drops the installed slug and its action ids from the keys the snapshot exporter reads, when
/// they name this profile. The active slug stays: the pointer is untouched.
fn export_removed(cx: &UninstallContext) {
    let Some(writer) = &cx.writer else {
        return;
    };
    let written = writer.transact(|tx| {
        let mut kv = tx.kv(KV_NAMESPACE);
        let installed = kv.get(INSTALLED_KEY)?;
        if installed.as_ref().and_then(toml::Value::as_str) == Some(cx.slug.as_str()) {
            kv.delete(INSTALLED_KEY)?;
            kv.delete(ACTIONS_KEY)?;
        }
        Ok(())
    });
    if let Err(error) = written {
        log::warn!(
            "project profile: the uninstalled state of {} could not be recorded: {error:#}",
            cx.project
        );
    }
}

async fn run_line(line: &UninstallLine, cx: &UninstallContext) -> LineEnd {
    match &line.step {
        Step::Nothing => match &line.disposition {
            Disposition::Keep { why } => LineEnd::Kept(why.clone()),
            Disposition::NotReversed => LineEnd::NotReversed,
            Disposition::Remove => LineEnd::Removed,
        },
        Step::Deactivate { commands } | Step::AfterRemove { commands } => {
            for argv in commands {
                if let Err(message) = scheduler_command(argv, &*cx.runner) {
                    return LineEnd::Failed(message);
                }
            }
            LineEnd::Removed
        }
        Step::DisableLoggedOut { command } => match scheduler_command(command, &*cx.runner) {
            Ok(()) => LineEnd::Removed,
            Err(message) => LineEnd::Failed(message),
        },
        Step::RemoveFile {
            path,
            sha256,
            original,
        } => {
            match path_state(Path::new(path)) {
                PathState::File { sha256: found } if &found == sha256 => {}
                PathState::Missing => {}
                _ => return LineEnd::Kept("it changed since this view opened".to_string()),
            }
            remove_then_put_back(path, original.as_deref())
        }
        Step::RemoveLink {
            path,
            target,
            original,
        } => {
            match path_state(Path::new(path)) {
                PathState::Link { target: found, .. } if &found == target => {}
                PathState::Missing => {}
                _ => return LineEnd::Kept("it changed since this view opened".to_string()),
            }
            remove_then_put_back(path, original.as_deref())
        }
        Step::Restore { path, original } => match put_back(path, original) {
            Ok(()) => LineEnd::Removed,
            Err(why) => LineEnd::Kept(why),
        },
        Step::RemoveDirectory { path } => match std::fs::remove_dir(path) {
            Ok(()) => LineEnd::Removed,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => LineEnd::Removed,
            Err(error) if error.kind() == std::io::ErrorKind::DirectoryNotEmpty => {
                LineEnd::Kept("it holds something the project profile did not create".to_string())
            }
            Err(error) => LineEnd::Failed(format!("could not remove {path}: {error}")),
        },
        Step::RemoveEnvFile { path } => {
            // Only an environment file of this profile's folder of the store is removed.
            let inside = cx
                .store
                .profile_dir(&cx.project, &cx.slug)
                .is_ok_and(|folder| {
                    Path::new(path).parent() == Some(folder.join(ENV_DIR).as_path())
                });
            if !inside {
                return LineEnd::Kept(
                    "it is not in this project profile's folder of environment files".to_string(),
                );
            }
            match std::fs::remove_file(path) {
                Ok(()) => LineEnd::Removed,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => LineEnd::Removed,
                Err(error) => LineEnd::Failed(format!("could not remove {path}: {error}")),
            }
        }
        Step::RunUndo { script } => run_undo(script, cx).await,
    }
}

fn scheduler_command(
    argv: &[String],
    runner: &dyn SchedulerRunner,
) -> std::result::Result<(), String> {
    let ran = runner.run(argv);
    if ran.success {
        Ok(())
    } else {
        Err(format!(
            "{} failed: {}",
            argv.join(" "),
            crate::timers::first_line(&ran.output)
        ))
    }
}

/// Removes what is at `path` (a file or a link), then puts `original` back there.
fn remove_then_put_back(path: &str, original: Option<&str>) -> LineEnd {
    match std::fs::remove_file(path) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return LineEnd::Failed(format!("could not remove {path}: {error}")),
    }
    match original {
        Some(original) => match put_back(path, original) {
            Ok(()) => LineEnd::Removed,
            Err(why) => LineEnd::Failed(why),
        },
        None => LineEnd::Removed,
    }
}

/// Moves the kept `original` back to `path`, a link as a link. Refused when something is at
/// `path` again.
fn put_back(path: &str, original: &str) -> std::result::Result<(), String> {
    let target = Path::new(path);
    if std::fs::symlink_metadata(target).is_ok() {
        return Err(format!(
            "something is at {path} again; the original stays at {original}"
        ));
    }
    let copy = Path::new(original);
    let metadata = std::fs::symlink_metadata(copy)
        .map_err(|error| format!("the original of {path} at {original} cannot be read: {error}"))?;
    if metadata.file_type().is_symlink() {
        let link = std::fs::read_link(copy)
            .map_err(|error| format!("the original of {path} cannot be read: {error}"))?;
        symlink(&link, target)
            .map_err(|error| format!("could not put back the original of {path}: {error}"))?;
        std::fs::remove_file(copy).ok();
        return Ok(());
    }
    if std::fs::rename(copy, target).is_ok() {
        return Ok(());
    }
    // Another file system: copy, then drop the kept copy.
    std::fs::copy(copy, target)
        .map_err(|error| format!("could not put back the original of {path}: {error}"))?;
    std::fs::remove_file(copy).ok();
    Ok(())
}

/// Runs the copy of an undo script kept beside the manifest, standard input `/dev/null`, in its
/// own folder, killed with its process group at the command timeout.
async fn run_undo(script: &str, cx: &UninstallContext) -> LineEnd {
    let program = PathBuf::from(script);
    if !program.is_file() {
        return LineEnd::Failed(format!("the undo script {script} is gone"));
    }
    let cwd = program
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("/"));
    let options = RunOptions {
        env: vec![
            ("BONGOS_PROJECT_ID".to_string(), cx.project.clone()),
            ("BONGOS_PROFILE".to_string(), cx.slug.clone()),
        ],
        output_tail: 0,
    };
    match run_confirmed_with(program, Vec::new(), cwd, cx.command_timeout, options).await {
        Ran::Exited { success: true, .. } => LineEnd::Removed,
        Ran::Exited {
            code, first_line, ..
        } => {
            let code = code.map_or("a signal".to_string(), |code| format!("exit code {code}"));
            let said = first_line
                .map(|line| format!(": {line}"))
                .unwrap_or_default();
            LineEnd::Failed(format!("the undo script {script} failed ({code}){said}"))
        }
        Ran::TimedOut { .. } => LineEnd::Failed(format!(
            "the undo script {script} did not finish within {} s and was stopped",
            cx.command_timeout.as_secs()
        )),
        Ran::CouldNotStart(error) => {
            LineEnd::Failed(format!("the undo script {script} could not start: {error}"))
        }
    }
}

/// Line `step` of an uninstall as the views show it, with its mark.
pub(crate) fn line_text(step: usize, line: &UninstallLine) -> String {
    let mark = match &line.disposition {
        Disposition::Remove => String::new(),
        Disposition::Keep { why } => format!(" [kept: {why}]"),
        Disposition::NotReversed => " [not reversed]".to_string(),
    };
    format!("  {step}. {}{mark}", line.text)
}

/// The text of the uninstall view: every line in order with its mark, and what stays.
pub fn review_text(project_name: &str, slug: &str, lines: &[UninstallLine]) -> String {
    let mut out = vec![
        format!("Uninstall project profile {slug} of project {project_name}"),
        String::new(),
        "Review what is removed before you continue. Only what the install record says bongos \
         made is removed."
            .to_string(),
        String::new(),
    ];
    if lines.is_empty() {
        out.push("Plan: nothing to reverse.".to_string());
    } else {
        out.push("Plan:".to_string());
    }
    for (index, line) in lines.iter().enumerate() {
        out.push(line_text(index + 1, line));
    }
    out.push(String::new());
    out.push(format!(
        "{}.",
        bongos_project_profile_model::uninstall::report(lines)
    ));
    out.push(
        "The confirmation record, the pointer and the project profile's files in the repository \
         stay."
            .to_string(),
    );
    out.push(String::new());
    out.push("Keys: y: uninstall, q: close".to_string());
    let mut text = out.join("\n");
    text.push('\n');
    text
}

/// The text of the uninstall view with no manifest: the refusal, and what exists at `paths`
/// (the profile's install paths, from master), which is never removed.
pub fn no_manifest_text(
    project_name: &str,
    slug: Option<&str>,
    paths: &BTreeSet<String>,
) -> String {
    let title = match slug {
        Some(slug) => format!("Uninstall project profile {slug} of project {project_name}"),
        None => format!("Uninstall the project profile of project {project_name}"),
    };
    let mut out = vec![title, String::new(), format!("{NO_MANIFEST}.")];
    let existing: Vec<(String, PathState)> = look_at(paths)
        .into_iter()
        .filter(|(_, state)| *state != PathState::Missing)
        .collect();
    if !existing.is_empty() {
        out.push(String::new());
        out.push("What exists at the project profile's install paths (not removed):".to_string());
        for (path, state) in existing {
            let what = match state {
                PathState::Directory { .. } => "directory".to_string(),
                PathState::File { .. } => "file".to_string(),
                PathState::Link { target, .. } => format!("link to {target}"),
                PathState::Missing | PathState::Other => "something else".to_string(),
            };
            out.push(format!("  - {path} ({what})"));
        }
    }
    out.push(String::new());
    out.push("Keys: q: close".to_string());
    let mut text = out.join("\n");
    text.push('\n');
    text
}

/// One row of `project profile: show installed`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstalledRow {
    pub project: String,
    pub project_name: String,
    pub slug: String,
    pub installed_at: String,
    /// No project location is recorded for it, or its folders are gone.
    pub orphaned: bool,
    /// Why the manifest cannot be read.
    pub unreadable: Option<String>,
}

/// The rows of every installed manifest; `location` answers where a project is on this machine.
pub fn installed_rows(
    installed: &[Installed],
    location: &dyn Fn(&str) -> Option<Location>,
) -> Vec<InstalledRow> {
    installed
        .iter()
        .map(|installed| {
            let orphaned = location(&installed.project)
                .is_none_or(|location| !location.folder.exists() || !location.repository.exists());
            match &installed.manifest {
                Ok(manifest) => InstalledRow {
                    project: installed.project.clone(),
                    project_name: manifest.project_name.clone(),
                    slug: installed.slug.clone(),
                    installed_at: manifest.installed_at.clone(),
                    orphaned,
                    unreadable: None,
                },
                Err(why) => InstalledRow {
                    project: installed.project.clone(),
                    project_name: installed.project.clone(),
                    slug: installed.slug.clone(),
                    installed_at: String::new(),
                    orphaned,
                    unreadable: Some(why.clone()),
                },
            }
        })
        .collect()
}

/// The text of `project profile: show installed`, with the row of the text each row is on.
pub fn installed_text(rows: &[InstalledRow]) -> (String, BTreeMap<u32, usize>) {
    let mut out = vec![
        "Project profiles installed on this machine".to_string(),
        String::new(),
    ];
    let mut at = BTreeMap::new();
    if rows.is_empty() {
        out.push("None.".to_string());
    }
    for (index, row) in rows.iter().enumerate() {
        let mut line = format!(
            "  {} ({}): profile {}",
            row.project_name, row.project, row.slug
        );
        if !row.installed_at.is_empty() {
            line.push_str(&format!(", installed {}", row.installed_at));
        }
        if row.orphaned {
            line.push_str(", orphaned: repository missing");
        }
        if let Some(why) = &row.unreadable {
            line.push_str(&format!(", the install record cannot be read: {why}"));
        }
        at.insert(out.len() as u32, index);
        out.push(line);
    }
    out.push(String::new());
    out.push("Keys: u: uninstall the project profile on this line, q: close".to_string());
    let mut text = out.join("\n");
    text.push('\n');
    (text, at)
}

/// The scheduled-misses file of the state folder: one JSON line for each scheduled firing whose
/// project the command line could not find.
pub const MISSES_FILE: &str = "scheduled-misses.jsonl";

/// One notice for each project with new lines in `<state_dir>/scheduled-misses.jsonl` since the
/// offset kept in the store, which then moves past them. A partly written last line is left for
/// the next read; a file shorter than the offset was replaced and is read from its start.
pub fn read_misses(state_dir: &Path, store: &Store) -> Vec<String> {
    let file = state_dir.join(MISSES_FILE);
    let Ok(bytes) = std::fs::read(&file) else {
        return Vec::new();
    };
    let offset_file = store.misses_offset_path();
    let mut offset = std::fs::read_to_string(&offset_file)
        .ok()
        .and_then(|text| text.trim().parse::<usize>().ok())
        .unwrap_or(0);
    if offset > bytes.len() {
        offset = 0;
    }
    let new = &bytes[offset..];
    let Some(end) = new.iter().rposition(|byte| *byte == b'\n') else {
        return Vec::new();
    };
    let names: BTreeMap<String, String> = store
        .installed()
        .into_iter()
        .filter_map(|installed| {
            let name = installed.manifest.ok()?.project_name;
            Some((installed.project, name))
        })
        .collect();
    let mut order: Vec<Option<String>> = Vec::new();
    let mut triggers: BTreeMap<Option<String>, Vec<String>> = BTreeMap::new();
    for line in String::from_utf8_lossy(&new[..end]).lines() {
        let Ok(value) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        let project = value
            .get("project")
            .and_then(serde_json::Value::as_str)
            .map(str::to_string);
        let trigger = value
            .get("trigger")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("?")
            .to_string();
        if !triggers.contains_key(&project) {
            order.push(project.clone());
        }
        let list = triggers.entry(project).or_default();
        if !list.contains(&trigger) {
            list.push(trigger);
        }
    }
    let next = offset + end + 1;
    let written = create_private_dir(store.root()).and_then(|()| {
        bongos_work_model::files::write_atomic(&offset_file, next.to_string().as_bytes())
            .with_context(|| format!("writing {}", offset_file.display()))
    });
    if let Err(error) = written {
        log::warn!("project profile: {error:#}");
    }
    order
        .into_iter()
        .map(|project| {
            let fired = triggers.get(&project).cloned().unwrap_or_default();
            let timers = fired
                .iter()
                .map(|trigger| format!("'{trigger}'"))
                .collect::<Vec<_>>()
                .join(", ");
            let noun = if fired.len() == 1 { "timer" } else { "timers" };
            let whose = match &project {
                Some(id) => format!(
                    "project {}",
                    names.get(id).cloned().unwrap_or_else(|| id.clone())
                ),
                None => "a project this machine does not know".to_string(),
            };
            format!("{noun} {timers} for {whose} fired and found no repository")
        })
        .collect()
}
