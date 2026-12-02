//! The plan of an uninstall: what reversing an install does on this machine, made from the
//! install manifest alone and a snapshot of the machine, so it works with the repository gone.
//!
//! - Timers stop first: every timer's `deactivate` comes before any other line. The rest runs in
//!   reverse action order.
//! - Only what the manifest records as made is removed: a file only while its hash matches, a
//!   link only while it points at the recorded target, a created directory only when it is left
//!   empty (deepest first). A file or link that bongos replaced gets its original back, at the
//!   same path only. Anything else is kept with the reason.
//! - An adopted entry (it existed before any install recorded it) is kept, never removed.
//! - A command is reversed by the copy of its undo script kept beside the manifest, or is "not
//!   reversed" when it declared none.
//! - Logged-out running is turned off only when this install turned it on and no other installed
//!   profile on the machine (any project) has a timer that runs while logged out.
//!
//! Pure: the caller looks at the machine and runs the lines.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use crate::manifest::{ActionKind, Entry, EntryState, Manifest, PathState};

/// What the plan reads of the machine.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UninstallMachine {
    /// The state of each path of [`paths_needed`]; a path not here is missing.
    pub paths: BTreeMap<String, PathState>,
    /// The entries of each directory of [`directories_needed`] that exists, as full paths.
    pub children: BTreeMap<String, Vec<String>>,
    /// The bytes held under each directory of [`directories_needed`] that exists.
    pub sizes: BTreeMap<String, u64>,
    /// Another installed profile on this machine (any project) has a timer that runs while the
    /// user is logged out.
    pub other_logged_out: bool,
}

impl UninstallMachine {
    fn state(&self, path: &str) -> PathState {
        self.paths.get(path).cloned().unwrap_or(PathState::Missing)
    }
}

/// What becomes of a line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Disposition {
    Remove,
    Keep { why: String },
    NotReversed,
}

/// What a line does when it runs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    /// Stops a timer in the scheduler.
    Deactivate { commands: Vec<Vec<String>> },
    /// Removes a file whose hash is still `sha256`, then puts `original` back at its path.
    RemoveFile {
        path: String,
        sha256: String,
        original: Option<String>,
    },
    /// Removes a link that still points at `target`, then puts `original` back at its path.
    RemoveLink {
        path: String,
        target: String,
        original: Option<String>,
    },
    /// Puts `original` back at `path`, where nothing is now.
    Restore { path: String, original: String },
    /// Removes a directory that is empty.
    RemoveDirectory { path: String },
    /// Removes an environment file of the store.
    RemoveEnvFile { path: String },
    /// Runs the kept copy of a command's undo script.
    RunUndo { script: String },
    /// Tells the scheduler a timer's files are gone.
    AfterRemove { commands: Vec<Vec<String>> },
    /// Turns logged-out running off.
    DisableLoggedOut { command: Vec<String> },
    /// Nothing runs: a line that is kept or not reversed.
    Nothing,
}

/// One line of the plan.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UninstallLine {
    pub action_id: String,
    pub kind: ActionKind,
    /// The exact text shown to the person.
    pub text: String,
    pub disposition: Disposition,
    pub step: Step,
}

impl UninstallLine {
    /// Whether the line counts in the report: stopping a timer and telling the scheduler its
    /// files are gone are steps of removing the timer, which its files count.
    pub fn counted(&self) -> bool {
        !matches!(
            self.step,
            Step::Deactivate { .. } | Step::AfterRemove { .. }
        )
    }
}

/// Why an adopted entry is kept.
pub const ADOPTED: &str = "it existed before the install; bongos did not create it";
/// Why logged-out running stays on.
pub const LOGGED_OUT_NEEDED: &str =
    "another installed project profile has a timer that runs while you are logged out";

/// The paths whose state [`plan`] reads.
pub fn paths_needed(manifest: &Manifest) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for entry in &manifest.entries {
        out.extend(entry.created.iter().cloned());
        if let Some(link) = &entry.link {
            out.insert(link.path.clone());
        }
        if let Some(file) = &entry.file {
            out.insert(file.path.clone());
        }
        if let Some(env) = &entry.env {
            out.insert(env.path.clone());
        }
        if let Some(timer) = &entry.timer {
            out.extend(timer.files.iter().map(|file| file.path.clone()));
        }
    }
    out
}

/// The directories whose entries and size [`plan`] reads.
pub fn directories_needed(manifest: &Manifest) -> BTreeSet<String> {
    manifest
        .entries
        .iter()
        .filter(|entry| entry.state != EntryState::Adopted)
        .flat_map(|entry| entry.created.iter().cloned())
        .collect()
}

/// The plan of reversing `manifest` on `machine`. Entries left `started` are expected settled.
pub fn plan(manifest: &Manifest, machine: &UninstallMachine) -> Vec<UninstallLine> {
    let mut planner = Planner {
        machine,
        lines: Vec::new(),
        gone: BTreeSet::new(),
    };
    // Timers stop first, so none fires while what it uses is taken away.
    for entry in manifest.entries.iter().rev() {
        if entry.state == EntryState::Adopted {
            continue;
        }
        if let Some(timer) = &entry.timer
            && !timer.deactivate.is_empty()
            // A timer whose unit files are all gone is already stopped: the scheduler cannot
            // stop a unit it no longer knows, so a retry would fail here forever.
            && (timer.files.is_empty()
                || timer
                    .files
                    .iter()
                    .any(|file| machine.state(&file.path) != PathState::Missing))
        {
            planner.push(
                entry,
                format!(
                    "stop timer '{}': {}",
                    timer.timer,
                    commands_text(&timer.deactivate)
                ),
                Disposition::Remove,
                Step::Deactivate {
                    commands: timer.deactivate.clone(),
                },
            );
        }
    }
    for entry in manifest.entries.iter().rev() {
        planner.entry(entry);
    }
    let enabled_here = manifest.entries.iter().find_map(|entry| {
        entry
            .timer
            .as_ref()
            .filter(|timer| timer.logged_out_enabled_by_us && entry.state != EntryState::Adopted)
            .map(|timer| (entry, timer))
    });
    if let Some((entry, timer)) = enabled_here {
        let command = timer.logged_out_disable.clone();
        if machine.other_logged_out {
            planner.keep(
                entry,
                "keep running while logged out turned on".to_string(),
                LOGGED_OUT_NEEDED.to_string(),
            );
        } else if command.is_empty() {
            planner.push(
                entry,
                "running while logged out stays on: the scheduler has no command to turn it off"
                    .to_string(),
                Disposition::NotReversed,
                Step::Nothing,
            );
        } else {
            planner.push(
                entry,
                format!("turn off running while logged out: {}", command.join(" ")),
                Disposition::Remove,
                Step::DisableLoggedOut { command },
            );
        }
    }
    planner.lines
}

/// "Removed 4, kept 1, not reversed 1": the counted lines of `lines` by disposition.
pub fn report(lines: &[UninstallLine]) -> String {
    let mut counts = (0, 0, 0);
    for line in lines.iter().filter(|line| line.counted()) {
        match line.disposition {
            Disposition::Remove => counts.0 += 1,
            Disposition::Keep { .. } => counts.1 += 1,
            Disposition::NotReversed => counts.2 += 1,
        }
    }
    report_counts(counts.0, counts.1, counts.2)
}

/// "Removed 4, kept 1, not reversed 1".
pub fn report_counts(removed: usize, kept: usize, not_reversed: usize) -> String {
    format!("Removed {removed}, kept {kept}, not reversed {not_reversed}")
}

/// A byte count as a person reads it: "512 bytes", "3.5 KB", "12 GB".
pub fn size_text(bytes: u64) -> String {
    const UNITS: [(&str, u64); 4] = [
        ("TB", 1 << 40),
        ("GB", 1 << 30),
        ("MB", 1 << 20),
        ("KB", 1 << 10),
    ];
    for (name, unit) in UNITS {
        if bytes >= unit {
            let value = bytes as f64 / unit as f64;
            return if value < 10.0 {
                format!("{value:.1} {name}")
            } else {
                format!("{value:.0} {name}")
            };
        }
    }
    if bytes == 1 {
        "1 byte".to_string()
    } else {
        format!("{bytes} bytes")
    }
}

fn commands_text(commands: &[Vec<String>]) -> String {
    commands
        .iter()
        .map(|argv| argv.join(" "))
        .collect::<Vec<_>>()
        .join("; ")
}

struct Planner<'a> {
    machine: &'a UninstallMachine,
    lines: Vec<UninstallLine>,
    /// The paths the lines so far take away.
    gone: BTreeSet<String>,
}

impl Planner<'_> {
    fn push(&mut self, entry: &Entry, text: String, disposition: Disposition, step: Step) {
        self.lines.push(UninstallLine {
            action_id: entry.id.clone(),
            kind: entry.kind,
            text,
            disposition,
            step,
        });
    }

    fn keep(&mut self, entry: &Entry, text: String, why: String) {
        self.push(entry, text, Disposition::Keep { why }, Step::Nothing);
    }

    fn entry(&mut self, entry: &Entry) {
        if entry.state == EntryState::Adopted {
            self.keep(
                entry,
                format!("keep what {} '{}' found", entry.kind.label(), entry.id),
                ADOPTED.to_string(),
            );
            return;
        }
        if let Some(command) = &entry.command {
            match &command.undo {
                Some(undo) => self.push(
                    entry,
                    format!("run undo script {undo} (reverses: {})", command.text),
                    Disposition::Remove,
                    Step::RunUndo {
                        script: undo.clone(),
                    },
                ),
                None => self.push(
                    entry,
                    format!("{} declared no undo", command.text),
                    Disposition::NotReversed,
                    Step::Nothing,
                ),
            }
        }
        if let Some(timer) = &entry.timer {
            for file in timer.files.iter().rev() {
                self.file(
                    entry,
                    "timer file",
                    &file.path,
                    &file.sha256,
                    file.original.as_ref(),
                );
            }
            if !timer.after_remove.is_empty() {
                self.push(
                    entry,
                    format!(
                        "tell the scheduler timer '{}' is gone: {}",
                        timer.timer,
                        commands_text(&timer.after_remove)
                    ),
                    Disposition::Remove,
                    Step::AfterRemove {
                        commands: timer.after_remove.clone(),
                    },
                );
            }
        }
        if let Some(env) = &entry.env {
            match self.machine.state(&env.path) {
                PathState::Missing => {}
                PathState::File { .. } => {
                    self.gone.insert(env.path.clone());
                    self.push(
                        entry,
                        format!("remove environment file {} (scope {})", env.path, env.scope),
                        Disposition::Remove,
                        Step::RemoveEnvFile {
                            path: env.path.clone(),
                        },
                    );
                }
                _ => self.keep(
                    entry,
                    format!("keep {}", env.path),
                    "it is no longer the environment file bongos wrote".to_string(),
                ),
            }
        }
        if let Some(file) = &entry.file {
            self.file(
                entry,
                "file",
                &file.path,
                &file.sha256,
                file.original.as_ref(),
            );
        }
        if let Some(link) = &entry.link {
            self.link(entry, &link.path, &link.target, link.original.as_ref());
        }
        self.directories(entry);
    }

    fn file(
        &mut self,
        entry: &Entry,
        what: &str,
        path: &str,
        sha256: &str,
        original: Option<&String>,
    ) {
        match self.machine.state(path) {
            PathState::File { sha256: found } if found == sha256 => {
                let text = match original {
                    Some(original) => {
                        format!("remove {what} {path} and put back the original kept at {original}")
                    }
                    None => format!("remove {what} {path}"),
                };
                if original.is_none() {
                    self.gone.insert(path.to_string());
                }
                self.push(
                    entry,
                    text,
                    Disposition::Remove,
                    Step::RemoveFile {
                        path: path.to_string(),
                        sha256: sha256.to_string(),
                        original: original.cloned(),
                    },
                );
            }
            PathState::Missing => self.restore(entry, path, original),
            PathState::File { .. } => self.keep(
                entry,
                format!("keep {what} {path}"),
                kept_original("it changed since the install", original),
            ),
            _ => self.keep(
                entry,
                format!("keep {path}"),
                kept_original(
                    &format!("it is no longer the {what} bongos wrote"),
                    original,
                ),
            ),
        }
    }

    fn link(&mut self, entry: &Entry, path: &str, target: &str, original: Option<&String>) {
        match self.machine.state(path) {
            PathState::Link { target: found, .. } if found == target => {
                let text = match original {
                    Some(original) => format!(
                        "remove link {path} -> {target} and put back the original kept at \
                         {original}"
                    ),
                    None => format!("remove link {path} -> {target}"),
                };
                if original.is_none() {
                    self.gone.insert(path.to_string());
                }
                self.push(
                    entry,
                    text,
                    Disposition::Remove,
                    Step::RemoveLink {
                        path: path.to_string(),
                        target: target.to_string(),
                        original: original.cloned(),
                    },
                );
            }
            PathState::Missing => self.restore(entry, path, original),
            PathState::Link { target: found, .. } => self.keep(
                entry,
                format!("keep link {path}"),
                kept_original(
                    &format!("it points at {found} now, not at {target}"),
                    original,
                ),
            ),
            _ => self.keep(
                entry,
                format!("keep {path}"),
                kept_original("it is no longer the link bongos made", original),
            ),
        }
    }

    /// A path bongos made is gone: its original, if one was kept, goes back.
    fn restore(&mut self, entry: &Entry, path: &str, original: Option<&String>) {
        if let Some(original) = original {
            self.push(
                entry,
                format!("put back the original of {path} kept at {original}"),
                Disposition::Remove,
                Step::Restore {
                    path: path.to_string(),
                    original: original.clone(),
                },
            );
        }
    }

    /// The directories the entry created, deepest first, each removed only when nothing is
    /// left in it.
    fn directories(&mut self, entry: &Entry) {
        let mut created: Vec<&String> = entry
            .created
            .iter()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        created
            .sort_by_key(|path| std::cmp::Reverse(Path::new(path.as_str()).components().count()));
        for path in created {
            match self.machine.state(path) {
                PathState::Missing => {}
                PathState::Directory { .. } => {
                    let left = self
                        .machine
                        .children
                        .get(path.as_str())
                        .into_iter()
                        .flatten()
                        .any(|child| !self.gone.contains(child.as_str()));
                    if left {
                        let size = self.machine.sizes.get(path.as_str()).copied().unwrap_or(0);
                        self.keep(
                            entry,
                            format!("keep directory {path}"),
                            format!(
                                "it holds {} the project profile did not create",
                                size_text(size)
                            ),
                        );
                    } else {
                        self.gone.insert(path.clone());
                        self.push(
                            entry,
                            format!("remove directory {path}"),
                            Disposition::Remove,
                            Step::RemoveDirectory { path: path.clone() },
                        );
                    }
                }
                _ => self.keep(
                    entry,
                    format!("keep {path}"),
                    "it is no longer the directory bongos created".to_string(),
                ),
            }
        }
    }
}

fn kept_original(why: &str, original: Option<&String>) -> String {
    match original {
        Some(original) => format!("{why}; the original it replaced stays at {original}"),
        None => why.to_string(),
    }
}
