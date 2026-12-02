//! The install manifest, `manifest.toml`: what an install of one profile did on this machine,
//! one entry per install action, keyed by the action's `id`. Each entry is written as its action
//! starts and again as it ends, so a closed app leaves an entry `started` that the next install,
//! verify or uninstall settles by checking the machine.
//!
//! The manifest records what an action created, never what existed before it, and never a
//! secret value: only names.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

/// The schema number this crate reads and writes.
pub const MANIFEST_SCHEMA: u32 = 1;

/// The message of an entry that was still `started` when the install stopped.
pub const INTERRUPTED: &str =
    "the install stopped before this action ended; what it made was checked on the machine";

/// The kinds of install action.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActionKind {
    MakeDirectory,
    MakeLink,
    WriteFile,
    SetVariable,
    InstallTimer,
    RunCommand,
}

impl ActionKind {
    /// The name the profile uses for the action.
    pub fn label(self) -> &'static str {
        match self {
            Self::MakeDirectory => "make_directory",
            Self::MakeLink => "make_link",
            Self::WriteFile => "write_file",
            Self::SetVariable => "set_variable",
            Self::InstallTimer => "install_timer",
            Self::RunCommand => "run_command",
        }
    }
}

/// Where an entry stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EntryState {
    /// Written as the action starts; an entry still `started` after the install ended was
    /// interrupted.
    Started,
    Done,
    /// The entry's `message` says why.
    Failed,
    /// The machine already held what the action makes (a `skip_if` succeeded, or the action
    /// was done before).
    AlreadySatisfied,
    /// What the action makes existed before any install recorded it: it is kept, never
    /// removed by an uninstall.
    Adopted,
}

impl EntryState {
    /// Whether the action's end state was reached.
    pub fn is_done(self) -> bool {
        matches!(self, Self::Done | Self::AlreadySatisfied | Self::Adopted)
    }
}

/// A link an action made.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinkRecord {
    pub path: String,
    pub target: String,
    /// The copy of what was at `path` before, in the profile's `originals/<id>/`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original: Option<String>,
}

/// A file an action wrote.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileRecord {
    pub path: String,
    pub sha256: String,
    /// The copy of the file it replaced, in the profile's `originals/<id>/`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original: Option<String>,
}

/// An environment file an action wrote: its scope, its path and the names it holds.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnvRecord {
    pub scope: String,
    pub path: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub names: Vec<String>,
}

/// A command an action ran.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandRecord {
    /// The command line, as the plan showed it.
    pub text: String,
    /// The sha256 of the script that ran.
    pub sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit: Option<i32>,
    /// The file holding the end of its output.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log: Option<String>,
    /// The copy of its undo script.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub undo: Option<String>,
}

/// A file of an installed timer: where it was written, its hash, and the copy kept in the
/// profile's `scheduler/` folder.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimerFileRecord {
    pub path: String,
    pub sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub copy: Option<String>,
    /// The copy of the file it replaced, in the profile's `originals/<id>/`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original: Option<String>,
}

/// A timer an action installed in the machine's scheduler. Everything verify and uninstall need
/// is here, so they work with the repository gone.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimerRecord {
    /// The profile's name of the timer (`[timers.<name>]`).
    pub timer: String,
    pub adapter: String,
    /// The copy of the adapter file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adapter_copy: Option<String>,
    pub unit: String,
    /// The slots as rendered, for display.
    pub schedule: String,
    /// The timer asked to run while the user is logged out.
    #[serde(default)]
    pub logged_out: bool,
    /// Bongos turned logged-out running on; an uninstall may turn it off again.
    #[serde(default)]
    pub logged_out_enabled_by_us: bool,
    /// The bongos command the entry runs.
    pub bongos_cli: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<TimerFileRecord>,
    /// The adapter's status command as rendered, and how to read its output.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub status: Vec<String>,
    #[serde(default)]
    pub enabled_pattern: String,
    #[serde(default)]
    pub next_pattern: String,
    /// The adapter's commands as rendered for this timer, kept so an uninstall stops and removes
    /// it from the manifest alone: `deactivate`, then `after_remove` once its files are gone, and
    /// the command that turns logged-out running off again.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub deactivate: Vec<Vec<String>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub after_remove: Vec<Vec<String>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub logged_out_disable: Vec<String>,
}

/// One install action's record.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub id: String,
    pub kind: ActionKind,
    pub state: EntryState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    pub started: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended: Option<String>,
    /// The directories the action created, parents first.
    #[serde(default)]
    pub created: Vec<String>,
    /// The directories it was about to create: listed just before each is made, moved to
    /// `created` right after.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pending: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link: Option<LinkRecord>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<FileRecord>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub env: Option<EnvRecord>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<CommandRecord>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timer: Option<TimerRecord>,
}

impl Entry {
    pub fn new(id: &str, kind: ActionKind, state: EntryState, started: &str) -> Self {
        Self {
            id: id.to_string(),
            kind,
            state,
            message: None,
            started: started.to_string(),
            ended: None,
            created: Vec::new(),
            pending: Vec::new(),
            link: None,
            file: None,
            env: None,
            command: None,
            timer: None,
        }
    }
}

/// `manifest.toml`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    pub schema: u32,
    pub project_id: String,
    pub project_name: String,
    /// The profile's slug.
    pub profile: String,
    /// The commit of the profile that was installed.
    pub commit: String,
    pub installed_at: String,
    /// The path of the command line used in timer entries.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bongos_cli: Option<String>,
    /// Where the project's repository was at install time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository: Option<String>,
    #[serde(default)]
    pub machine_check_overridden: bool,
    #[serde(default, rename = "entry", skip_serializing_if = "Vec::is_empty")]
    pub entries: Vec<Entry>,
}

impl Manifest {
    pub fn parse(text: &str) -> Result<Self, String> {
        let manifest: Self = toml::from_str(text).map_err(|error| error.to_string())?;
        if manifest.schema != MANIFEST_SCHEMA {
            return Err(format!(
                "schema {} is not supported; this version reads schema {MANIFEST_SCHEMA}",
                manifest.schema
            ));
        }
        Ok(manifest)
    }

    pub fn to_toml(&self) -> Result<String, String> {
        toml::to_string(self).map_err(|error| error.to_string())
    }

    pub fn entry(&self, id: &str) -> Option<&Entry> {
        self.entries.iter().find(|entry| entry.id == id)
    }

    /// Puts `entry` in place of the one with its id, or at the end.
    pub fn put(&mut self, entry: Entry) {
        match self.entries.iter_mut().find(|e| e.id == entry.id) {
            Some(slot) => *slot = entry,
            None => self.entries.push(entry),
        }
    }

    /// The action ids, in the manifest's order.
    pub fn action_ids(&self) -> Vec<String> {
        self.entries.iter().map(|entry| entry.id.clone()).collect()
    }
}

/// What is at a path, as the plan and the settling of entries see it. A link is not followed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PathState {
    Missing,
    Directory {
        empty: bool,
    },
    File {
        sha256: String,
    },
    Link {
        target: String,
        /// Whether it leads to a directory.
        to_directory: bool,
    },
    /// Something else, or a path that cannot be read.
    Other,
}

impl PathState {
    /// Whether a directory is there, directly or through a link.
    pub fn is_directory(&self) -> bool {
        matches!(
            self,
            Self::Directory { .. }
                | Self::Link {
                    to_directory: true,
                    ..
                }
        )
    }
}

/// Settles every entry left `started` by checking the machine through `look` (the state of a
/// path) and `env_names` (the names an environment file holds, `None` when it cannot be read).
/// A `pending` directory that exists and is empty counts as created; a link, file or
/// environment file that holds what the action would have made settles the entry `done`;
/// anything else settles it `failed` with [`INTERRUPTED`]. Answers whether anything changed.
pub fn settle(
    manifest: &mut Manifest,
    look: &dyn Fn(&str) -> PathState,
    env_names: &dyn Fn(&str) -> Option<BTreeSet<String>>,
    now: &str,
) -> bool {
    let mut changed = false;
    for entry in &mut manifest.entries {
        if entry.state != EntryState::Started {
            continue;
        }
        changed = true;
        for path in std::mem::take(&mut entry.pending) {
            if look(&path) == (PathState::Directory { empty: true })
                && !entry.created.contains(&path)
            {
                entry.created.push(path);
            }
        }
        let made = match entry.kind {
            ActionKind::MakeLink => entry.link.as_ref().is_some_and(|link| {
                matches!(look(&link.path), PathState::Link { target, .. } if target == link.target)
            }),
            ActionKind::WriteFile => entry.file.as_ref().is_some_and(|file| {
                matches!(look(&file.path), PathState::File { sha256 } if sha256 == file.sha256)
            }),
            ActionKind::SetVariable => entry.env.as_ref().is_some_and(|env| {
                env_names(&env.path).is_some_and(|found| env.names.iter().all(|n| found.contains(n)))
            }),
            ActionKind::MakeDirectory | ActionKind::InstallTimer | ActionKind::RunCommand => false,
        };
        if made {
            entry.state = EntryState::Done;
            entry.message = None;
        } else {
            entry.state = EntryState::Failed;
            entry.message = Some(INTERRUPTED.to_string());
            // A record that holds an original stays, so an uninstall can still restore it.
            if entry.kind == ActionKind::MakeLink
                && let Some(link) = &entry.link
                && link.original.is_none()
            {
                entry.link = None;
            }
            if entry.kind == ActionKind::WriteFile
                && let Some(file) = &entry.file
                && file.original.is_none()
            {
                entry.file = None;
            }
        }
        entry.ended = Some(now.to_string());
    }
    changed
}

/// The names an environment file written by `set_variable` holds: `NAME='value'` lines and the
/// comment lines `# NAME from secret S`, `# NAME += dirs` and `# unset NAME`.
pub fn env_file_names(text: &str) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    for line in text.lines() {
        let line = line.trim();
        let name = if let Some(comment) = line.strip_prefix('#') {
            let comment = comment.trim();
            if let Some(name) = comment.strip_prefix("unset ") {
                Some(name.trim())
            } else {
                let mut words = comment.split_whitespace();
                match (words.next(), words.next()) {
                    (Some(name), Some("from" | "+=")) => Some(name),
                    _ => None,
                }
            }
        } else {
            line.split_once('=').map(|(name, _)| name.trim())
        };
        if let Some(name) = name
            && is_variable_name(name)
        {
            names.insert(name.to_string());
        }
    }
    names
}

/// `[A-Za-z_][A-Za-z0-9_]*`.
pub fn is_variable_name(text: &str) -> bool {
    let mut chars = text.chars();
    chars
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}
