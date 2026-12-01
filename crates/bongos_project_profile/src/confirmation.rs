//! Confirmation records and script trust.
//!
//! A confirmation is written only when a person confirms an install in a window: the bytes of
//! every file of the profile folder at the master commit shown are copied to
//! `<project id>/<slug>/confirmed/` and `<project id>/<slug>/confirmed.toml` records the
//! commit, the time, the person and the sha256 of every file. Every file is written with
//! `write_atomic`, and the record last, so a crash in between leaves a copy that does not match
//! its record, which [`compare`] reports and the next install reviews again.
//!
//! Every process started on behalf of a profile (probes, tool version commands, and later the
//! install, skip-if, undo and adapter commands) is taken from the confirmed copy, never from
//! master, and only from a file whose bytes match the record. Lane hook scripts reach the pools
//! the same way through [`ProfileLaneSource::confirmed_hook`]. A landed script change therefore
//! runs nowhere until a person reviews it, and the confirmed copy keeps running.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, bail};
use bongos_lanes_model::LaneId;
use bongos_project_profile_model::Profile;
use bongos_project_profile_model::confirmation::{
    Comparison, Confirmed, Files, PROFILE_FILE, Record, compare, hook_for, is_script, normalize,
    scripts,
};
use bongos_work_model::files::write_atomic;
use chrono::{DateTime, SecondsFormat, Utc};
use futures::FutureExt as _;
use futures::future::BoxFuture;
use gpui::App;

use crate::lane_source::{ProfileLaneSource, global_source};
use crate::profiles::ProjectProfiles;
use crate::store::{Store, create_private_dir, is_slug};

pub fn init(_cx: &mut App) {}

/// The record of a profile's confirmation, beside its copy.
pub const CONFIRMED_FILE: &str = "confirmed.toml";
/// The folder of the confirmed copy.
pub const CONFIRMED_DIR: &str = "confirmed";

/// How often a running process is looked at while it runs.
const POLL: Duration = Duration::from_millis(10);
/// How much of a process's output is read for its first line.
const FIRST_LINE_BYTES: usize = 4096;

impl Store {
    /// The folder of profile `slug` of `project`, not created.
    pub fn profile_dir(&self, project: &str, slug: &str) -> Result<PathBuf> {
        if !is_slug(slug) {
            bail!("`{slug}` is not a profile name");
        }
        Ok(self.project_dir(project)?.join(slug))
    }

    /// The confirmed copy of profile `slug` of `project`, not created.
    pub fn confirmed_dir(&self, project: &str, slug: &str) -> Result<PathBuf> {
        Ok(self.profile_dir(project, slug)?.join(CONFIRMED_DIR))
    }

    /// Writes the confirmation of profile `slug` of `project`: `files` (the whole profile folder
    /// at `commit`, as shown to the person) become the confirmed copy, and the record names
    /// `commit`, `at`, `by` and the sha256 of every file.
    ///
    /// Only a person's confirmation of an install in a window calls this, under the project's
    /// install lock. Files of an earlier copy that `files` lacks are removed first; every file
    /// is written with `write_atomic`, the record last.
    pub fn write_confirmation(
        &self,
        project: &str,
        slug: &str,
        commit: &str,
        at: DateTime<Utc>,
        by: &str,
        files: &Files,
    ) -> Result<Record> {
        for path in files.keys() {
            if normalize(path).as_deref() != Some(path.as_str()) {
                bail!("`{path}` is not a path inside the profile folder");
            }
        }
        let Some(profile) = files.get(PROFILE_FILE) else {
            bail!("the profile folder has no {PROFILE_FILE}");
        };
        let named = std::str::from_utf8(profile)
            .ok()
            .and_then(|text| bongos_project_profile_model::parse_profile(PROFILE_FILE, text).ok())
            .map(|profile| scripts(&profile))
            .unwrap_or_default();
        let folder = self.profile_dir(project, slug)?;
        let copy = folder.join(CONFIRMED_DIR);
        create_private_dir(&copy)?;
        prune(&copy, "", files)?;
        for (path, bytes) in files {
            let target = copy.join(path);
            if let Some(parent) = target.parent()
                && parent != copy
            {
                create_private_dir(parent)?;
            }
            write_atomic(&target, bytes)
                .with_context(|| format!("writing the confirmed copy of {path}"))?;
            let mode = if is_script(path, &named) {
                0o700
            } else {
                0o600
            };
            set_mode(&target, mode)?;
        }
        let record = Record::new(
            commit,
            &at.to_rfc3339_opts(SecondsFormat::Secs, true),
            by,
            files,
        );
        let text = record.to_toml().map_err(anyhow::Error::msg)?;
        write_atomic(&folder.join(CONFIRMED_FILE), text.as_bytes())
            .with_context(|| format!("writing the confirmation record of {slug}"))?;
        Ok(record)
    }

    /// The confirmation of profile `slug` of `project` as it is on disk: the record and the
    /// bytes found for each file it names; `None` when nothing was ever confirmed. A file that
    /// is missing, a symbolic link, or outside the copy is left out, so it does not match.
    pub fn read_confirmation(&self, project: &str, slug: &str) -> Result<Option<Confirmed>> {
        let folder = self.profile_dir(project, slug)?;
        let file = folder.join(CONFIRMED_FILE);
        let text = match std::fs::read_to_string(&file) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error).with_context(|| format!("reading {}", file.display())),
        };
        let record = Record::parse(&text)
            .map_err(anyhow::Error::msg)
            .with_context(|| format!("reading {}", file.display()))?;
        let copy = folder.join(CONFIRMED_DIR);
        let real_copy = copy.canonicalize().ok();
        let mut files = Files::new();
        for path in record.files.keys() {
            if normalize(path).as_deref() != Some(path.as_str()) {
                continue;
            }
            let target = copy.join(path);
            let is_file = std::fs::symlink_metadata(&target).is_ok_and(|m| m.file_type().is_file());
            let inside = match (&real_copy, target.canonicalize()) {
                (Some(real_copy), Ok(real)) => real.starts_with(real_copy),
                _ => false,
            };
            if is_file
                && inside
                && let Ok(bytes) = std::fs::read(&target)
            {
                files.insert(path.clone(), bytes);
            }
        }
        Ok(Some(Confirmed { record, files }))
    }
}

/// Removes every entry under `dir` (at `prefix` inside the copy) that is not a file of `keep`
/// or a folder on the way to one.
fn prune(dir: &Path, prefix: &str, keep: &Files) -> Result<()> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error).with_context(|| format!("reading {}", dir.display())),
    };
    for entry in entries {
        let entry = entry.with_context(|| format!("reading {}", dir.display()))?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let relative = if prefix.is_empty() {
            name
        } else {
            format!("{prefix}/{name}")
        };
        let path = entry.path();
        let kind = entry
            .file_type()
            .with_context(|| format!("reading {}", path.display()))?;
        if kind.is_dir() {
            let wanted = format!("{relative}/");
            if keep.keys().any(|kept| kept.starts_with(&wanted)) {
                prune(&path, &relative, keep)?;
            } else {
                std::fs::remove_dir_all(&path)
                    .with_context(|| format!("removing {}", path.display()))?;
            }
        } else if !keep.contains_key(&relative) || !kind.is_file() {
            std::fs::remove_file(&path).with_context(|| format!("removing {}", path.display()))?;
        }
    }
    Ok(())
}

#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) -> Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
        .with_context(|| format!("setting the mode of {}", path.display()))
}

#[cfg(not(unix))]
fn set_mode(_path: &Path, _mode: u32) -> Result<()> {
    Ok(())
}

/// A confirmed copy read from this machine, with its profile when `profile.toml` matches the
/// record.
#[derive(Debug)]
pub struct ConfirmedCopy {
    dir: PathBuf,
    confirmed: Confirmed,
    profile: Option<Profile>,
}

/// Why a script of the confirmed copy is not run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Untrusted {
    /// The path leaves the profile folder.
    Outside,
    /// The confirmed copy has no such file.
    Missing,
    /// The file in the copy does not match the record.
    Mismatch,
}

impl ConfirmedCopy {
    /// The confirmed copy of profile `slug` of `project`; `None` when nothing was confirmed.
    pub fn read(store: &Store, project: &str, slug: &str) -> Result<Option<Self>> {
        let Some(confirmed) = store.read_confirmation(project, slug)? else {
            return Ok(None);
        };
        let profile = confirmed.profile();
        Ok(Some(Self {
            dir: store.confirmed_dir(project, slug)?,
            confirmed,
            profile,
        }))
    }

    /// The folder of the copy: the working directory of every process it starts.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn confirmed(&self) -> &Confirmed {
        &self.confirmed
    }

    /// The confirmed profile; `None` when its `profile.toml` does not match the record (then
    /// nothing of the copy runs).
    pub fn profile(&self) -> Option<&Profile> {
        self.profile.as_ref()
    }

    /// The absolute path of `script` in the copy, when the copy holds it with the bytes the
    /// record names.
    pub fn trusted(&self, script: &str) -> Result<PathBuf, Untrusted> {
        let path = normalize(script).ok_or(Untrusted::Outside)?;
        if !self.confirmed.record.files.contains_key(&path) {
            return Err(Untrusted::Missing);
        }
        if !self.confirmed.intact(&path) {
            return Err(Untrusted::Mismatch);
        }
        Ok(self.dir.join(path))
    }
}

/// What a verify may run of a profile's scripts.
pub(crate) enum Scripts {
    /// Nothing was confirmed on this machine: nothing runs.
    NotReviewed,
    /// The copy cannot be read, or its `profile.toml` does not match the record: nothing runs,
    /// and the message says why.
    Untrusted(String),
    /// The confirmed copy, whose profile is trusted.
    Confirmed(Arc<ConfirmedCopy>),
}

impl Scripts {
    pub(crate) fn read(store: &Store, project: &str, slug: &str) -> Self {
        match ConfirmedCopy::read(store, project, slug) {
            Ok(None) => Self::NotReviewed,
            Ok(Some(copy)) if copy.profile().is_some() => Self::Confirmed(Arc::new(copy)),
            Ok(Some(_)) => Self::Untrusted(
                "the confirmed copy of profile.toml does not match its record: run project \
                 profile: install to review the scripts again"
                    .to_string(),
            ),
            Err(error) => Self::Untrusted(format!(
                "the confirmed copy cannot be read ({error:#}): run project profile: install to \
                 review the scripts again"
            )),
        }
    }
}

impl ProfileLaneSource {
    /// How master's active profile of `project` compares with its confirmed copy; `None` with
    /// no active profile or before master is read.
    pub fn comparison(&self, project: &str) -> Option<Comparison> {
        let (active, at) = self.master_values(project)?;
        let folder = at.folders.get(&active.slug)?;
        let confirmed = match self
            .profiles()
            .store()
            .read_confirmation(project, &active.slug)
        {
            Ok(confirmed) => confirmed,
            Err(error) => {
                log::warn!(
                    "project profile: the confirmation of {} in {project} cannot be read \
                     ({error:#}); it compares as changed",
                    active.slug
                );
                return Some(Comparison::Differs {
                    changed: vec![PROFILE_FILE.to_string()],
                    scripts_changed: vec![PROFILE_FILE.to_string()],
                });
            }
        };
        Some(compare(folder, confirmed.as_ref()))
    }

    /// "2 scripts changed since you confirmed them" and the like, for the settings view.
    pub fn script_status(&self, project: &str) -> Option<String> {
        self.comparison(project)?.status()
    }

    /// The script of hook point `point` for `lane`: the absolute path inside the confirmed copy
    /// of the active profile, or `None` when nothing was confirmed, the confirmed copy has no
    /// hook for that point, or the copy does not match its record. Master's copy is never
    /// answered.
    pub fn confirmed_hook(&self, project: &str, lane: &LaneId, point: &str) -> Option<PathBuf> {
        let active = self.profiles().active(project)?;
        let copy = match ConfirmedCopy::read(self.profiles().store(), project, &active.slug) {
            Ok(copy) => copy?,
            Err(error) => {
                log::warn!(
                    "project profile: the confirmed copy of {} in {project} cannot be read \
                     ({error:#}); no profile hook runs",
                    active.slug
                );
                return None;
            }
        };
        let script = hook_for(copy.profile()?, &lane.kind, point)?;
        match copy.trusted(script) {
            Ok(path) => Some(path),
            Err(why) => {
                log::warn!(
                    "project profile: hook {point} of {lane} in {project} is not run: \
                     {script} {}",
                    untrusted_text(&why)
                );
                None
            }
        }
    }
}

impl ProjectProfiles {
    /// How the active profile of `project` compares with its confirmed copy.
    pub fn comparison(&self, project: &str, cx: &App) -> Option<Comparison> {
        global_source(cx)?.comparison(project)
    }
}

/// Why a script is not run, as the end of a sentence naming it.
pub fn untrusted_text(why: &Untrusted) -> &'static str {
    match why {
        Untrusted::Outside => "is outside the profile folder",
        Untrusted::Missing => "is not in the confirmed copy",
        Untrusted::Mismatch => {
            "does not match the confirmed copy's record: run project profile: install to \
             review it again"
        }
    }
}

/// How a process of the confirmed copy ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Ran {
    Exited {
        success: bool,
        code: Option<i32>,
        /// The first non-empty line of its output (standard output, else standard error).
        first_line: Option<String>,
    },
    CouldNotStart(String),
    /// It passed its timeout and was killed.
    TimedOut,
}

/// Runs `program` with `args` in `cwd` (a confirmed copy's folder), standard input `/dev/null`,
/// on a thread of its own, killed once `timeout` passes. The answer always comes: at the latest
/// soon after the timeout.
pub fn run_confirmed(
    program: impl Into<PathBuf>,
    args: Vec<String>,
    cwd: PathBuf,
    timeout: Duration,
) -> BoxFuture<'static, Ran> {
    let program = program.into();
    let (sender, receiver) = futures::channel::oneshot::channel();
    let spawned = std::thread::Builder::new()
        .name("project-profile-process".to_string())
        .spawn(move || {
            sender
                .send(run_blocking(&program, &args, &cwd, timeout))
                .ok();
        });
    match spawned {
        Ok(_) => receiver
            .map(|ran| ran.unwrap_or_else(|_| Ran::CouldNotStart("it stopped".to_string())))
            .boxed(),
        Err(error) => futures::future::ready(Ran::CouldNotStart(error.to_string())).boxed(),
    }
}

// This runs on a thread of its own (see `run_confirmed`), so blocking on the process is
// intended; its deadline is real time, kept here rather than by an executor timer.
#[allow(clippy::disallowed_methods)]
fn run_blocking(program: &Path, args: &[String], cwd: &Path, timeout: Duration) -> Ran {
    let started = Instant::now();
    let child = std::process::Command::new(program)
        .args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn();
    let mut child = match child {
        Ok(child) => child,
        Err(error) => return Ran::CouldNotStart(error.to_string()),
    };
    let stdout = first_line(child.stdout.take());
    let stderr = first_line(child.stderr.take());
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {}
            Err(error) => {
                child.kill().ok();
                child.wait().ok();
                return Ran::CouldNotStart(error.to_string());
            }
        }
        if started.elapsed() >= timeout {
            child.kill().ok();
            child.wait().ok();
            return Ran::TimedOut;
        }
        std::thread::sleep(POLL);
    };
    // The output is complete once the pipes close; a child the process left behind may hold
    // them, so the wait is bounded.
    let rest = timeout
        .saturating_sub(started.elapsed())
        .max(Duration::from_millis(100));
    let first_line = stdout
        .recv_timeout(rest)
        .ok()
        .flatten()
        .or_else(|| stderr.recv_timeout(rest).ok().flatten());
    Ran::Exited {
        success: status.success(),
        code: status.code(),
        first_line,
    }
}

/// Reads `pipe` on a thread of its own and answers its first non-empty line (or what came
/// before the end), then drains the rest so the process never blocks on a full pipe.
fn first_line(
    pipe: Option<impl std::io::Read + Send + 'static>,
) -> std::sync::mpsc::Receiver<Option<String>> {
    let (sender, receiver) = std::sync::mpsc::channel();
    let Some(mut pipe) = pipe else {
        sender.send(None).ok();
        return receiver;
    };
    // A thread that cannot start drops the sender, which answers as no line.
    std::thread::Builder::new()
        .name("project-profile-output".to_string())
        .spawn(move || {
            let mut seen = Vec::new();
            let mut chunk = [0u8; 1024];
            let mut answered = false;
            loop {
                let read = match pipe.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(read) => read,
                };
                if answered {
                    continue;
                }
                seen.extend_from_slice(&chunk[..read]);
                let complete = seen.ends_with(b"\n") || seen.len() >= FIRST_LINE_BYTES;
                let line = first_non_empty(&seen, complete);
                if line.is_some() || seen.len() >= FIRST_LINE_BYTES {
                    sender.send(line).ok();
                    answered = true;
                }
            }
            if !answered {
                sender.send(first_non_empty(&seen, true)).ok();
            }
        })
        .ok();
    receiver
}

/// The first non-empty line of `seen`, trimmed; the last line only when `complete`.
fn first_non_empty(seen: &[u8], complete: bool) -> Option<String> {
    let text = String::from_utf8_lossy(seen);
    let mut lines: Vec<&str> = text.split('\n').collect();
    if !complete {
        lines.pop();
    }
    lines
        .into_iter()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(|line| line.chars().take(FIRST_LINE_BYTES).collect())
}
