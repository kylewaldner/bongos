//! The format of `profile.toml`: one table for every kind of per-machine value, parsed with the
//! line of every key so a problem names file and line. An unknown key is an error.

use std::collections::BTreeMap;
use std::fmt;

use serde::de::{MapAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};

/// The schema number this crate reads.
pub const SCHEMA: u32 = 1;

/// A problem in a profile file. `line` is 1-based.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileProblem {
    pub file: String,
    pub line: usize,
    pub reason: String,
    /// A warning does not stop a landing; an error does.
    pub warning: bool,
}

impl ProfileProblem {
    pub fn error(file: &str, line: usize, reason: impl Into<String>) -> Self {
        Self {
            file: file.to_string(),
            line,
            reason: reason.into(),
            warning: false,
        }
    }

    pub fn warning(file: &str, line: usize, reason: impl Into<String>) -> Self {
        Self {
            warning: true,
            ..Self::error(file, line, reason)
        }
    }

    /// The form the definition folders use: the line goes in the reason.
    pub fn to_repo_problem(&self) -> bongos_project_repo_model::Problem {
        bongos_project_repo_model::Problem {
            path: self.file.clone(),
            reason: format!("line {}: {}", self.line, self.reason),
        }
    }
}

impl fmt::Display for ProfileProblem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} line {}: {}", self.file, self.line, self.reason)
    }
}

/// The line of every key of a file, by dotted path (`install.2.run_command`, `drives.fast`; a
/// list element is its index). Two profiles are equal whatever their lines.
#[derive(Debug, Clone, Default)]
pub struct Lines(BTreeMap<String, usize>);

impl PartialEq for Lines {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl Lines {
    /// The line of `path`, or of its nearest recorded ancestor, or 1.
    pub fn of(&self, path: &str) -> usize {
        let mut path = path;
        loop {
            if let Some(line) = self.0.get(path) {
                return *line;
            }
            match path.rfind('.') {
                Some(dot) => path = &path[..dot],
                None => return 1,
            }
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Profile {
    pub schema: u32,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Expects::is_empty")]
    pub expects: Expects,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub drives: BTreeMap<String, Drive>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub links: BTreeMap<String, Link>,
    #[serde(default, skip_serializing_if = "Locations::is_empty")]
    pub locations: Locations,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub lanes: BTreeMap<String, LaneSection>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub pools: BTreeMap<String, Pool>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub timers: BTreeMap<String, Timer>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub variable: Vec<Variable>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub secrets: BTreeMap<String, Secret>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub tools: BTreeMap<String, Tool>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub values: BTreeMap<String, toml::Value>,
    #[serde(default, skip_serializing_if = "Hooks::is_empty")]
    pub hooks: Hooks,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub settings: BTreeMap<String, toml::Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub requirement: Vec<Requirement>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub install: Vec<Install>,
    #[serde(default, skip_serializing_if = "Runner::is_empty")]
    pub runner: Runner,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cache: Vec<Cache>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warm: Option<Warm>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub secret_paths: Vec<String>,
    #[serde(skip)]
    pub lines: Lines,
}

/// The optional `[runner]` table: the labels of the participants that run the verify step after
/// the install steps. No table, no labels.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Runner {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub labels: Vec<String>,
    /// `[runner.settings]`: sections of the user settings. Under a runner label this table is
    /// the user settings layer, and no settings file of the machine is read.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub settings: BTreeMap<String, toml::Value>,
}

impl Runner {
    pub fn is_empty(&self) -> bool {
        self.labels.is_empty() && self.settings.is_empty()
    }
}

/// The top-level sections of the user settings a profile's `[runner.settings]` may hold.
pub const RUNNER_SETTABLE: [&str; 10] = [
    "lanes",
    "workflows",
    "confinement",
    "unattended",
    "project_authority",
    "supervision",
    "pools",
    "chats",
    "inbox",
    "github_lanes",
];

/// `[[cache]]`: a folder set a runner restores before a run and saves after it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Cache {
    pub name: String,
    /// The folders cached, with the location tokens of the other tables.
    #[serde(default)]
    pub paths: Vec<String>,
    /// Files (relative to the project) whose bytes are hashed into the key.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub key_files: Vec<String>,
    /// Names of environment variables whose values enter the key.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub key_env: Vec<String>,
    #[serde(default)]
    pub save: CacheSave,
    /// Paths relative to the root of the warm repository that enter the key: an entry naming a
    /// file (such as `Cargo.lock`) is that file, and an entry naming a folder is every file under it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub key_files_in: Vec<String>,
    /// Key prefixes tried, in order, when the exact key is missing.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub restore_prefixes: Vec<String>,
    /// The lane kind or job that writes this cache.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub writer: Option<String>,
    /// How many saved versions to keep.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keep: Option<u32>,
    /// Which of the run's cache budget this cache takes; absent means `first`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget: Option<CacheBudget>,
    /// The most bytes this cache may take, at least 1; absent means half the quota.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_bytes: Option<u64>,
    /// Commands whose output enters the key, such as `rustc --version`; each is non-empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub key_toolchain: Vec<String>,
}

impl Cache {
    /// The budget in force: the explicit one, or `first`.
    pub fn effective_budget(&self) -> CacheBudget {
        self.budget.unwrap_or_default()
    }
}

/// `budget` of a cache: `"first"` or `"last"`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CacheBudget {
    #[default]
    First,
    Last,
}

impl CacheBudget {
    pub fn effective(budget: Option<Self>) -> Self {
        budget.unwrap_or_default()
    }
}

/// `[warm]`: a scheduled run that keeps the caches warm.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Warm {
    pub run: String,
    /// The code repository the warm run builds and whose files key the caches. Empty (absent)
    /// means the project's only code repository; it must be named when the project declares
    /// several.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub repository: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub every_hours: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub minutes: Option<u32>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    /// The `[[install]]` ids the warm run performs, in this order. Absent means every
    /// `run_command`, `make_directory` and `write_file` step, in profile order.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub install: Option<Vec<String>>,
}

/// When a lane saves a cache: `"never"` or the lane kinds that do.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum CacheSave {
    #[default]
    Never,
    Kinds(Vec<String>),
}

impl Serialize for CacheSave {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Never => serializer.serialize_str("never"),
            Self::Kinds(kinds) => kinds.serialize(serializer),
        }
    }
}

impl<'de> Deserialize<'de> for CacheSave {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Raw {
            Word(String),
            Kinds(Vec<String>),
        }
        match Raw::deserialize(deserializer)? {
            Raw::Word(word) if word == "never" => Ok(Self::Never),
            Raw::Word(word) => Err(serde::de::Error::custom(format!(
                "save `{word}` is not \"never\" or a list of lane kinds"
            ))),
            Raw::Kinds(kinds) => Ok(Self::Kinds(kinds)),
        }
    }
}

/// A runner label is 1 to 64 ASCII letters, digits, `-`, `_` or `.`. The check lives in the lane
/// model, which a hosted lane kind also uses.
pub use bongos_lanes_model::is_runner_label;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Expects {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub os: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub drive_labels: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scheduler: Option<String>,
}

impl Expects {
    fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Drive {
    pub mount: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub floor_gb: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Link {
    pub path: String,
    pub target: String,
}

/// A place: a path with tokens, optionally on a named drive, optionally capped.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Location {
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub drive: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_bytes: Option<u64>,
}

/// `[locations]`: names to places, plus `separate`, lists of names that must not be equal or
/// nested.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Locations {
    pub named: BTreeMap<String, Location>,
    pub separate: Vec<Vec<String>>,
}

impl Locations {
    fn is_empty(&self) -> bool {
        self.named.is_empty() && self.separate.is_empty()
    }
}

impl Serialize for Locations {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let mut map = serializer.serialize_map(None)?;
        if !self.separate.is_empty() {
            map.serialize_entry("separate", &self.separate)?;
        }
        for (name, location) in &self.named {
            map.serialize_entry(name, location)?;
        }
        map.end()
    }
}

impl<'de> Deserialize<'de> for Locations {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Reader;
        impl<'de> Visitor<'de> for Reader {
            type Value = Locations;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a table of locations")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Locations, A::Error> {
                let mut locations = Locations::default();
                while let Some(key) = map.next_key::<String>()? {
                    if key == "separate" {
                        locations.separate = map.next_value()?;
                    } else {
                        locations.named.insert(key, map.next_value()?);
                    }
                }
                Ok(locations)
            }
        }
        deserializer.deserialize_map(Reader)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LaneSection {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub count: Option<u32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lane: Vec<LaneBinding>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LaneBinding {
    /// An instance name or a pattern with `{lane_index}`.
    #[serde(rename = "match")]
    pub pattern: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub drive: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub dirs: BTreeMap<String, Location>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub trees: BTreeMap<String, Location>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub floors_gb: BTreeMap<String, u64>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Pool {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u32>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub guard: BTreeMap<String, u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Timer {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub at: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub days: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub every: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub catch_up: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub logged_out: Option<bool>,
}

/// An environment variable in a scope: exactly one of `value`, `path_add`, `unset`, `secret`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Variable {
    pub scope: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path_add: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unset: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secret: Option<String>,
}

/// A secret by name; where to read it from, never a value.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Secret {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub from: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub required: Option<bool>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Tool {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub version: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pattern: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
}

/// `[hooks]`: hook point to script for every kind that declares it, plus `[hooks.kinds.<kind>]`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Hooks {
    pub all: BTreeMap<String, String>,
    pub kinds: BTreeMap<String, BTreeMap<String, String>>,
}

impl Hooks {
    fn is_empty(&self) -> bool {
        self.all.is_empty() && self.kinds.is_empty()
    }
}

impl Serialize for Hooks {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let mut map = serializer.serialize_map(None)?;
        for (point, script) in &self.all {
            map.serialize_entry(point, script)?;
        }
        if !self.kinds.is_empty() {
            map.serialize_entry("kinds", &self.kinds)?;
        }
        map.end()
    }
}

impl<'de> Deserialize<'de> for Hooks {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Reader;
        impl<'de> Visitor<'de> for Reader {
            type Value = Hooks;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a table of hook scripts")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Hooks, A::Error> {
                let mut hooks = Hooks::default();
                while let Some(key) = map.next_key::<String>()? {
                    if key == "kinds" {
                        hooks.kinds = map.next_value()?;
                    } else {
                        hooks.all.insert(key, map.next_value()?);
                    }
                }
                Ok(hooks)
            }
        }
        deserializer.deserialize_map(Reader)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Requirement {
    pub probe: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub advisory: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub deep: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_seconds: Option<u32>,
}

/// An install action: `id` plus exactly one of the six action keys. A seventh key does not parse.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Install {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub make_directory: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub make_link: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub set_variable: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub install_timer: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_command: Option<RunCommand>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub write_file: Option<WriteFile>,
}

impl Install {
    /// How many of the six action keys are set.
    pub fn action_count(&self) -> usize {
        usize::from(self.make_directory.is_some())
            + usize::from(self.make_link.is_some())
            + usize::from(self.set_variable.is_some())
            + usize::from(self.install_timer.is_some())
            + usize::from(self.run_command.is_some())
            + usize::from(self.write_file.is_some())
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunCommand {
    pub script: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skip_if: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub undo: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub continue_on_failure: bool,
    /// Minutes the command (and its `skip_if`) may run before it is stopped; 1 to
    /// [`MAX_INSTALL_STEP_TIMEOUT_MINUTES`], default [`DEFAULT_INSTALL_STEP_TIMEOUT_MINUTES`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_minutes: Option<u32>,
}

/// How long an install step's command may run when it sets no `timeout_minutes`.
pub const DEFAULT_INSTALL_STEP_TIMEOUT_MINUTES: u32 = 10;
/// The most `timeout_minutes` an install step may ask for.
pub const MAX_INSTALL_STEP_TIMEOUT_MINUTES: u32 = 120;

impl RunCommand {
    /// How long the command may run: its `timeout_minutes`, else the default; a value outside
    /// 1 to the maximum (validation refuses it) is clamped into range.
    pub fn timeout(&self) -> std::time::Duration {
        let minutes = self
            .timeout_minutes
            .unwrap_or(DEFAULT_INSTALL_STEP_TIMEOUT_MINUTES)
            .clamp(1, MAX_INSTALL_STEP_TIMEOUT_MINUTES);
        std::time::Duration::from_secs(u64::from(minutes) * 60)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WriteFile {
    pub template: String,
    pub path: String,
}

impl Profile {
    /// The text of the profile, as TOML.
    pub fn to_toml(&self) -> Result<String, String> {
        toml::to_string(self).map_err(|error| error.to_string())
    }
}

struct LineIndex {
    newlines: Vec<usize>,
}

impl LineIndex {
    fn new(text: &str) -> Self {
        Self {
            newlines: text
                .bytes()
                .enumerate()
                .filter_map(|(offset, byte)| (byte == b'\n').then_some(offset))
                .collect(),
        }
    }

    fn line(&self, offset: usize) -> usize {
        self.newlines.partition_point(|&newline| newline < offset) + 1
    }
}

#[derive(Deserialize)]
struct SchemaProbe {
    schema: toml::Spanned<u32>,
}

/// Parses `profile.toml` text. `file` is the name problems carry. The first problem is returned;
/// an unknown key, a wrong type and an unsupported schema each name their line.
pub fn parse_profile(file: &str, text: &str) -> Result<Profile, ProfileProblem> {
    let index = LineIndex::new(text);
    let at = |span: Option<std::ops::Range<usize>>| span.map_or(1, |span| index.line(span.start));

    let document = toml_edit::ImDocument::parse(text)
        .map_err(|error| ProfileProblem::error(file, at(error.span()), error.message()))?;

    match toml::from_str::<SchemaProbe>(text) {
        Ok(probe) if *probe.schema.get_ref() == SCHEMA => {}
        Ok(probe) => {
            return Err(ProfileProblem::error(
                file,
                index.line(probe.schema.span().start),
                format!(
                    "schema {} is not supported; this version reads schema {SCHEMA}",
                    probe.schema.get_ref()
                ),
            ));
        }
        Err(error) => {
            return Err(ProfileProblem::error(
                file,
                at(error.span()),
                error.message().to_string(),
            ));
        }
    }

    let mut profile: Profile = toml::from_str(text)
        .map_err(|error| ProfileProblem::error(file, at(error.span()), error.message()))?;

    let mut lines = BTreeMap::new();
    record_lines(document.as_table(), "", &index, 1, &mut lines);
    profile.lines = Lines(lines);
    Ok(profile)
}

fn record_lines(
    table: &toml_edit::Table,
    prefix: &str,
    index: &LineIndex,
    parent_line: usize,
    out: &mut BTreeMap<String, usize>,
) {
    for (key, item) in table.iter() {
        let path = join(prefix, key);
        let line = table
            .get_key_value(key)
            .and_then(|(key, _)| key.span())
            .map_or(parent_line, |span| index.line(span.start));
        out.insert(path.clone(), line);
        record_item(item, &path, index, line, out);
    }
}

fn record_item(
    item: &toml_edit::Item,
    path: &str,
    index: &LineIndex,
    line: usize,
    out: &mut BTreeMap<String, usize>,
) {
    match item {
        toml_edit::Item::Table(table) => record_lines(table, path, index, line, out),
        toml_edit::Item::ArrayOfTables(tables) => {
            for (position, table) in tables.iter().enumerate() {
                let path = format!("{path}.{position}");
                let line = table.span().map_or(line, |span| index.line(span.start));
                out.insert(path.clone(), line);
                record_lines(table, &path, index, line, out);
            }
        }
        toml_edit::Item::Value(toml_edit::Value::InlineTable(table)) => {
            for (key, value) in table.iter() {
                let path = join(path, key);
                let line = table
                    .get_key_value(key)
                    .and_then(|(key, _)| key.span())
                    .map_or(line, |span| index.line(span.start));
                out.insert(path.clone(), line);
                if let toml_edit::Value::InlineTable(_) = value {
                    record_item(
                        &toml_edit::Item::Value(value.clone()),
                        &path,
                        index,
                        line,
                        out,
                    );
                }
            }
        }
        toml_edit::Item::Value(toml_edit::Value::Array(array)) => {
            for (position, value) in array.iter().enumerate() {
                let line = value.span().map_or(line, |span| index.line(span.start));
                out.insert(format!("{path}.{position}"), line);
            }
        }
        _ => {}
    }
}

fn join(prefix: &str, key: &str) -> String {
    if prefix.is_empty() {
        key.to_string()
    } else {
        format!("{prefix}.{key}")
    }
}
