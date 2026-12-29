//! The settings of GitHub-hosted lanes: `definitions/github/github.toml` parsed with line numbers,
//! and their validation.
//!
//! [`HostedSettings::parse`] reads the text, refuses unknown keys, wrong types and negative or
//! oversized numbers, then runs [`HostedSettings::validate`], so a successful parse is a valid
//! value. `validate` can be called on its own for a value built or edited in code.
//!
//! Every provider limit is a value of the file (`provider_job_limit_minutes`, `account_jobs`);
//! this crate only holds their defaults. Nothing here defaults a name: the workflow host, the
//! release source and every token (secret) name stay `None` until the file sets them.

use std::collections::BTreeMap;
use std::ops::Range;

use toml_edit::{ImDocument, Item, TableLike};

pub mod acted;
pub mod actions;
pub mod alerts;
pub mod budget;
pub mod cache_budget;
pub mod cache_key;
pub mod cache_paths;
pub mod changed;
pub mod dispatch;
pub mod fan;
pub mod generate;
pub mod healing;
pub mod note;
pub mod plan;
pub mod prune;
pub mod requirements;
pub mod setup;
pub mod tokens;
pub mod warm;

#[cfg(test)]
mod acted_tests;
#[cfg(test)]
mod alerts_tests;
#[cfg(test)]
mod budget_tests;
#[cfg(test)]
mod cache_key_tests;
#[cfg(test)]
mod cache_paths_tests;
#[cfg(test)]
mod changed_tests;
#[cfg(test)]
mod fan_tests;
#[cfg(test)]
mod healing_tests;
#[cfg(test)]
mod prune_tests;
#[cfg(test)]
mod requirements_tests;
#[cfg(test)]
mod setup_tests;
#[cfg(test)]
mod tokens_tests;
#[cfg(test)]
mod warm_tests;

pub const SCHEMA_VERSION: u32 = 1;

/// The value of `tokens.actions` that means the job's own token.
pub const JOB_TOKEN: &str = "job";

const TOP_LEVEL_KEYS: &[&str] = &[
    "schema",
    "workflow_host",
    "release_source",
    "trigger_kind",
    "switches",
    "caps",
    "tokens",
    "timing",
    "fan",
    "self_healing",
    "approvals",
    "cache",
    "alerts",
];
const ALERTS_KEYS: &[&str] = &[
    "issue_repository",
    "assignees",
    "token",
    "update_every_hours",
];
const CACHE_KEYS: &[&str] = &["keyed", "quota_gb", "restore_minutes", "write_roots"];
const APPROVALS_KEYS: &[&str] = &["unattended"];
const SWITCH_KEYS: &[&str] = &[
    "dispatch",
    "health_actions",
    "two_lanes",
    "stacking",
    "cancel",
];
const CAPS_KEYS: &[&str] = &[
    "account_jobs",
    "reserve_jobs",
    "total",
    "fan_out",
    "kind",
    "hosted_jobs",
    "fan_room",
    "aging_minutes",
];
const FAN_KEYS: &[&str] = &[
    "max_branches",
    "wait_minutes",
    "retries",
    "job_minutes",
    "poll_seconds",
    "evidence_bytes",
    "cache",
    "wait_policy",
    "allow_local",
];

/// The upper bound, in bytes, of the fan evidence record; `fan.evidence_bytes` above it is refused.
pub const FAN_EVIDENCE_BYTES_MAX: u32 = 1_048_576;
const SELF_HEALING_KEYS: &[&str] = &[
    "enabled",
    "queue",
    "max_heals",
    "heal_wait_minutes",
    "repair_depth",
    "evidence_every_minutes",
    "evidence_max_kib",
    "stops_kept",
];
const TOKEN_KEYS: &[&str] = &["project", "project_repository", "actions", "wake", "agent"];
const TIMING_KEYS: &[&str] = &[
    "timer_minutes",
    "provider_job_limit_minutes",
    "job_minutes",
    "stop_new_work_minutes",
    "push_interval_minutes",
    "progress_seconds",
    "unknown_run_grace_minutes",
    "start_grace_minutes",
    "queued_grace_minutes",
    "idle_exit_seconds",
    "max_pause_minutes",
    "max_attempts",
    "max_limit_ends",
    "unit_minutes",
];

/// A problem with a line (1-based; 1 when the file gives none).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diagnostic {
    pub line: usize,
    pub message: String,
}

impl std::fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "line {}: {}", self.line, self.message)
    }
}

/// The five feature switches; all off when the file says nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Switches {
    pub dispatch: bool,
    pub health_actions: bool,
    pub two_lanes: bool,
    pub stacking: bool,
    pub cancel: bool,
}

/// How many jobs may run at once.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Caps {
    /// The concurrent jobs the account's plan allows.
    pub account_jobs: u32,
    /// Jobs of the account kept free for other work.
    pub reserve_jobs: u32,
    /// The most jobs of this project at once; with `reserve_jobs` it fits in `account_jobs`.
    pub total: u32,
    /// The most jobs one fan-out may run at once.
    pub fan_out: u32,
    /// The cap of each hosted kind, by kind name. A kind written `{ min = N }` holds N here (its
    /// guaranteed share); a kind written `"rest"` has no entry, so it reads as the default cap.
    /// `shares` keeps the form as written.
    pub kinds: BTreeMap<String, u32>,
    /// The form each written kind took, by kind name; unwritten kinds have no entry.
    pub shares: BTreeMap<String, KindShare>,
    /// The hosted jobs of the whole account at once; absent when the file does not write it.
    pub hosted_jobs: Option<u32>,
    /// The jobs kept free for fan-out branches; absent when the file does not write it.
    pub fan_room: Option<u32>,
    /// Minutes after which a waiting job ranks higher.
    pub aging_minutes: u32,
}

/// How a kind takes its share of the hosted jobs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KindShare {
    /// A fixed count of jobs.
    Fixed(u32),
    /// A minimum that may grow into the rest.
    Min(u32),
    /// Whatever the other kinds leave.
    Rest,
}

impl Caps {
    pub const DEFAULT_ACCOUNT_JOBS: u32 = 20;
    pub const DEFAULT_RESERVE_JOBS: u32 = 4;
    pub const DEFAULT_TOTAL: u32 = 16;
    pub const DEFAULT_FAN_OUT: u32 = 8;
    pub const DEFAULT_KIND_CAP: u32 = 1;
    pub const DEFAULT_AGING_MINUTES: u32 = 60;

    /// The cap of a hosted kind: its entry, else 1.
    pub fn kind_cap(&self, name: &str) -> u32 {
        self.kinds
            .get(name)
            .copied()
            .unwrap_or(Self::DEFAULT_KIND_CAP)
    }
}

impl Default for Caps {
    fn default() -> Self {
        Self {
            account_jobs: Self::DEFAULT_ACCOUNT_JOBS,
            reserve_jobs: Self::DEFAULT_RESERVE_JOBS,
            total: Self::DEFAULT_TOTAL,
            fan_out: Self::DEFAULT_FAN_OUT,
            kinds: BTreeMap::new(),
            shares: BTreeMap::new(),
            hosted_jobs: None,
            fan_room: None,
            aging_minutes: Self::DEFAULT_AGING_MINUTES,
        }
    }
}

/// The names of the secrets, never their values. No name has a default.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Tokens {
    pub project: Option<String>,
    pub project_repository: Option<String>,
    /// A secret name, or [`JOB_TOKEN`] for the job's own token.
    pub actions: Option<String>,
    pub wake: Option<String>,
    pub agent: Option<String>,
}

impl Tokens {
    pub fn actions_uses_job_token(&self) -> bool {
        self.actions.as_deref() == Some(JOB_TOKEN)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Timing {
    pub timer_minutes: u32,
    /// The longest a job may run on the provider (a value, not a code constant).
    pub provider_job_limit_minutes: u32,
    pub job_minutes: u32,
    pub stop_new_work_minutes: u32,
    pub push_interval_minutes: u32,
    pub progress_seconds: u32,
    pub unknown_run_grace_minutes: u32,
    pub start_grace_minutes: u32,
    pub queued_grace_minutes: u32,
    pub idle_exit_seconds: u32,
    pub max_pause_minutes: u32,
    pub max_attempts: u32,
    /// How many job-time-limit ends that made progress a task may have in a row before it is
    /// kept halted.
    pub max_limit_ends: u32,
    /// The expected minutes one unit of work takes; 0 turns the bound off. A lane starts no
    /// unit later than this many minutes before the job is cut.
    pub unit_minutes: u32,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            timer_minutes: 10,
            // GitHub-hosted jobs stop after 6 hours.
            provider_job_limit_minutes: 360,
            job_minutes: 330,
            stop_new_work_minutes: 210,
            push_interval_minutes: 15,
            progress_seconds: 300,
            unknown_run_grace_minutes: 60,
            start_grace_minutes: 10,
            queued_grace_minutes: 30,
            idle_exit_seconds: 120,
            max_pause_minutes: 360,
            max_attempts: 3,
            max_limit_ends: 6,
            unit_minutes: 0,
        }
    }
}

/// Whether a fan-out branch restores the cache of the run that spawned it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FanCache {
    #[default]
    Restore,
    None,
}

impl FanCache {
    pub fn as_str(self) -> &'static str {
        match self {
            FanCache::Restore => "restore",
            FanCache::None => "none",
        }
    }
}

/// What a fan-out does when no hosted job is free.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WaitPolicy {
    /// Wait for a free job.
    #[default]
    Wait,
    /// Give the jobs back and try later.
    GiveBack,
    /// Run the branches on the machine of the parent; needs `allow_local`.
    Local,
}

impl WaitPolicy {
    pub fn as_str(self) -> &'static str {
        match self {
            WaitPolicy::Wait => "wait",
            WaitPolicy::GiveBack => "give_back",
            WaitPolicy::Local => "local",
        }
    }
}

/// The `[fan]` table: how a job fans out over hosted jobs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FanSettings {
    /// The most branches one fan-out may start.
    pub max_branches: u32,
    /// How long the parent waits for its branches.
    pub wait_minutes: u32,
    /// How many times a failed branch is run again.
    pub retries: u32,
    /// The length of one branch job, within `timing.provider_job_limit_minutes`.
    pub job_minutes: u32,
    /// How often the parent looks at its branches.
    pub poll_seconds: u32,
    /// The most evidence bytes kept for one fan-out, at least 1 and at most
    /// `FAN_EVIDENCE_BYTES_MAX`.
    pub evidence_bytes: u32,
    pub cache: FanCache,
    /// What happens when no hosted job is free.
    pub wait_policy: WaitPolicy,
    /// Whether `wait_policy = "local"` is allowed.
    pub allow_local: bool,
}

impl Default for FanSettings {
    fn default() -> Self {
        Self {
            max_branches: 16,
            wait_minutes: 30,
            retries: 1,
            job_minutes: 60,
            poll_seconds: 60,
            evidence_bytes: 262_144,
            cache: FanCache::Restore,
            wait_policy: WaitPolicy::Wait,
            allow_local: false,
        }
    }
}

/// The `[self_healing]` table: whether a stopped hosted run is healed, and how far.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelfHealing {
    pub enabled: bool,
    /// The queue heals are filed in; required when `enabled`.
    pub queue: Option<String>,
    /// The most heals one stop may start.
    pub max_heals: u32,
    /// How long a heal is waited for.
    pub heal_wait_minutes: u32,
    /// How many repairs deep a heal may go; at least 1.
    pub repair_depth: u32,
    /// How often evidence is gathered while a run is stopped.
    pub evidence_every_minutes: u32,
    /// The most evidence kept for one stop, in KiB.
    pub evidence_max_kib: u32,
    /// How many stops are kept.
    pub stops_kept: u32,
}

impl Default for SelfHealing {
    fn default() -> Self {
        Self {
            enabled: false,
            queue: None,
            max_heals: 2,
            heal_wait_minutes: 45,
            repair_depth: 2,
            evidence_every_minutes: 10,
            evidence_max_kib: 256,
            stops_kept: 20,
        }
    }
}

impl SelfHealing {
    /// Self-healing on, filing in `queue`, every other setting at its default. For the tests
    /// of code that reads the table, since the file itself cannot turn it on yet.
    pub fn on_for_tests(queue: &str) -> SelfHealing {
        SelfHealing {
            enabled: true,
            queue: Some(queue.to_string()),
            ..SelfHealing::default()
        }
    }
}

/// The `[cache]` table: the keyed project caches of a hosted run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CacheSettings {
    /// Whether keyed caches are used; on unless the file sets `keyed = false`.
    pub keyed: bool,
    /// The most cache storage one project may hold, in GB.
    pub quota_gb: u32,
    /// The longest a cache restore may take.
    pub restore_minutes: u32,
    /// Absolute folders outside the checkout where a cache may be written, normalized (no `.`,
    /// `..`, repeated or trailing slash).
    pub write_roots: Vec<String>,
}

impl Default for CacheSettings {
    fn default() -> Self {
        Self {
            keyed: true,
            quota_gb: 10,
            restore_minutes: 5,
            write_roots: Vec::new(),
        }
    }
}

/// The system folders a cache write root may not be, or lie under.
pub const SYSTEM_FOLDERS: [&str; 13] = [
    "/bin", "/boot", "/dev", "/etc", "/lib", "/lib64", "/proc", "/root", "/run", "/sbin", "/sys",
    "/usr", "/var",
];

/// The normalized form of a write root (repeated and trailing slashes dropped), or why it is
/// refused.
fn normalize_write_root(entry: &str) -> Result<String, String> {
    if !entry.starts_with('/') {
        return Err("is not an absolute path".to_string());
    }
    let mut parts = Vec::new();
    for part in entry.split('/') {
        match part {
            "" => {}
            "." | ".." => return Err(format!("has a `{part}` segment")),
            part => parts.push(part),
        }
    }
    if parts.is_empty() {
        return Err("is the root folder".to_string());
    }
    let path = format!("/{}", parts.join("/"));
    if let Some(folder) = SYSTEM_FOLDERS
        .iter()
        .find(|folder| path == **folder || path.starts_with(&format!("{folder}/")))
    {
        return Err(format!("is the system folder {folder} or under it"));
    }
    Ok(path)
}

/// The `[approvals]` table: whether a hosted run answers its own questions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Approvals {
    /// Whether questions are approved without a person; needs self-healing on.
    pub unattended: bool,
}

/// The `[alerts]` table: where a person is asked for help when a hosted run needs one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Alerts {
    /// The `owner/name` repository whose issues carry the alerts; none means alerts are off.
    pub issue_repository: Option<String>,
    /// GitHub logins the issues are assigned to; empty leaves them unassigned.
    pub assignees: Vec<String>,
    /// The secret NAME of the issues-only token; required when `issue_repository` is set.
    pub token: Option<String>,
    /// The longest a still-open need goes without a comment, in hours.
    pub update_every_hours: u32,
}

impl Default for Alerts {
    fn default() -> Self {
        Self {
            issue_repository: None,
            assignees: Vec::new(),
            token: None,
            update_every_hours: 24,
        }
    }
}

impl Alerts {
    pub fn is_on(&self) -> bool {
        self.issue_repository.is_some()
    }

    /// Alerts on for `repo` with a token name and the defaults, for tests of code that reads them.
    pub fn on_for_tests(repo: &str) -> Self {
        Self {
            issue_repository: Some(repo.to_string()),
            token: Some("ALERTS_TOKEN".to_string()),
            ..Self::default()
        }
    }

    /// Whether the alert token is also the name of a token a code repository declares.
    pub fn token_is_any_of<'a>(&self, names: impl IntoIterator<Item = &'a str>) -> bool {
        self.token
            .as_deref()
            .is_some_and(|token| names.into_iter().any(|name| name == token))
    }
}

/// `owner/name`: two non-empty parts without whitespace, a slash or a leading dash.
fn is_repository_slug(slug: &str) -> bool {
    let Some((owner, name)) = slug.split_once('/') else {
        return false;
    };
    let part_ok = |part: &str| {
        !part.is_empty()
            && !part.starts_with('-')
            && !part.contains('/')
            && !part.chars().any(char::is_whitespace)
    };
    part_ok(owner) && part_ok(name)
}

/// A GitHub login: 1 to 39 characters of letters, digits and dashes, none leading.
fn is_github_login(login: &str) -> bool {
    (1..=39).contains(&login.len())
        && !login.starts_with('-')
        && login
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
}

/// Lines of the keys the file wrote, by path (`timing.job_minutes`). Never part of equality.
#[derive(Debug, Clone, Default)]
struct KeyLines(BTreeMap<String, usize>);

impl PartialEq for KeyLines {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}
impl Eq for KeyLines {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostedSettings {
    pub schema: u32,
    pub workflow_host: Option<String>,
    pub release_source: Option<String>,
    pub trigger_kind: Option<String>,
    pub switches: Switches,
    pub caps: Caps,
    pub tokens: Tokens,
    pub timing: Timing,
    pub fan: FanSettings,
    pub self_healing: SelfHealing,
    pub approvals: Approvals,
    pub cache: CacheSettings,
    pub alerts: Alerts,
    lines: KeyLines,
}

impl Default for HostedSettings {
    fn default() -> Self {
        Self {
            schema: SCHEMA_VERSION,
            workflow_host: None,
            release_source: None,
            trigger_kind: None,
            switches: Switches::default(),
            caps: Caps::default(),
            tokens: Tokens::default(),
            timing: Timing::default(),
            fan: FanSettings::default(),
            self_healing: SelfHealing::default(),
            approvals: Approvals::default(),
            cache: CacheSettings::default(),
            alerts: Alerts::default(),
            lines: KeyLines::default(),
        }
    }
}

struct LineIndex {
    newlines: Vec<usize>,
}

impl LineIndex {
    fn new(text: &str) -> Self {
        let newlines = text
            .bytes()
            .enumerate()
            .filter_map(|(offset, byte)| (byte == b'\n').then_some(offset))
            .collect();
        Self { newlines }
    }

    fn line(&self, offset: usize) -> usize {
        self.newlines.partition_point(|&newline| newline < offset) + 1
    }

    fn of(&self, span: Option<Range<usize>>) -> usize {
        span.map_or(1, |span| self.line(span.start))
    }
}

struct Reader<'a> {
    index: &'a LineIndex,
    diagnostics: Vec<Diagnostic>,
    positions: BTreeMap<String, usize>,
}

impl Reader<'_> {
    fn report(&mut self, line: usize, message: String) {
        self.diagnostics.push(Diagnostic { line, message });
    }

    fn check_keys(&mut self, table: &dyn TableLike, known: &[&str], place: &str) {
        for (key, item) in table.iter() {
            if known.contains(&key) {
                continue;
            }
            let span = table
                .get_key_value(key)
                .and_then(|(key, _)| key.span())
                .or_else(|| item.span());
            let line = self.index.of(span);
            self.report(line, format!("unknown key \"{key}\" in {place}"));
        }
    }

    /// The table `name` of `parent`, if written; wrong type is reported.
    fn section<'t>(&mut self, parent: &'t dyn TableLike, name: &str) -> Option<&'t dyn TableLike> {
        let item = parent.get(name)?;
        let table = item.as_table_like();
        if table.is_none() {
            let line = self.index.of(item.span());
            self.report(line, format!("wrong type: [{name}] must be a table"));
        }
        table
    }

    fn string(&mut self, path: &str, key: &str, item: &Item) -> Option<String> {
        let line = self.index.of(item.span());
        self.positions.insert(path.to_string(), line);
        match item.as_str() {
            Some("") => {
                self.report(line, format!("{key} must not be empty"));
                None
            }
            Some(text) => Some(text.to_string()),
            None => {
                self.report(line, format!("wrong type: {key} must be a string"));
                None
            }
        }
    }

    fn number(&mut self, path: &str, key: &str, item: &Item) -> Option<u32> {
        let line = self.index.of(item.span());
        self.positions.insert(path.to_string(), line);
        let Some(value) = item.as_integer() else {
            self.report(line, format!("wrong type: {key} must be a whole number"));
            return None;
        };
        match u32::try_from(value) {
            Ok(value) => Some(value),
            Err(_) => {
                self.report(
                    line,
                    format!("{key} is out of range: {value} (0 to {})", u32::MAX),
                );
                None
            }
        }
    }

    /// A kind's share: a number, `{ min = N }` (N at least 1) or the string "rest".
    fn kind_share(&mut self, path: &str, key: &str, item: &Item) -> Option<KindShare> {
        if let Some(text) = item.as_str() {
            let line = self.index.of(item.span());
            self.positions.insert(path.to_string(), line);
            if text == "rest" {
                return Some(KindShare::Rest);
            }
            self.report(
                line,
                format!("wrong type: {key} must be a whole number, {{ min = N }} or \"rest\", not \"{text}\""),
            );
            return None;
        }
        if let Some(table) = item.as_table_like() {
            let line = self.index.of(item.span());
            self.positions.insert(path.to_string(), line);
            self.check_keys(table, &["min"], &format!("the share of {key}"));
            let Some(min) = table.get("min") else {
                self.report(line, format!("the share of {key} needs a \"min\""));
                return None;
            };
            let value = self.number(path, "min", min)?;
            if value == 0 {
                let line = self.index.of(min.span());
                self.report(
                    line,
                    format!("min of {key} is out of range: it must be at least 1"),
                );
                return None;
            }
            return Some(KindShare::Min(value));
        }
        self.number(path, key, item).map(KindShare::Fixed)
    }

    fn boolean(&mut self, path: &str, key: &str, item: &Item) -> Option<bool> {
        let line = self.index.of(item.span());
        self.positions.insert(path.to_string(), line);
        let value = item.as_bool();
        if value.is_none() {
            self.report(line, format!("wrong type: {key} must be true or false"));
        }
        value
    }
}

impl HostedSettings {
    /// Parses and validates `github.toml`. Every problem found comes back, in line order.
    pub fn parse(text: &str) -> Result<HostedSettings, Vec<Diagnostic>> {
        let index = LineIndex::new(text);
        let document = match ImDocument::parse(text) {
            Ok(document) => document,
            Err(error) => {
                return Err(vec![Diagnostic {
                    line: index.of(error.span()),
                    message: error.message().to_string(),
                }]);
            }
        };
        let mut reader = Reader {
            index: &index,
            diagnostics: Vec::new(),
            positions: BTreeMap::new(),
        };
        let mut settings = HostedSettings::default();
        let root = document.as_table();
        reader.check_keys(root, TOP_LEVEL_KEYS, "the hosted settings");

        match root.get("schema") {
            None => reader.report(1, "missing key \"schema\"".to_string()),
            Some(item) => {
                if let Some(schema) = reader.number("schema", "schema", item) {
                    if schema != SCHEMA_VERSION {
                        let line = index.of(item.span());
                        reader.report(
                            line,
                            format!(
                                "unsupported schema {schema}; this version reads schema {SCHEMA_VERSION}"
                            ),
                        );
                    }
                    settings.schema = schema;
                }
            }
        }

        for (key, slot) in [
            ("workflow_host", &mut settings.workflow_host),
            ("release_source", &mut settings.release_source),
            ("trigger_kind", &mut settings.trigger_kind),
        ] {
            if let Some(item) = root.get(key) {
                *slot = reader.string(key, key, item);
            }
        }

        if let Some(table) = reader.section(root, "switches") {
            reader.check_keys(table, SWITCH_KEYS, "[switches]");
            let switches = &mut settings.switches;
            for (key, slot) in [
                ("dispatch", &mut switches.dispatch),
                ("health_actions", &mut switches.health_actions),
                ("two_lanes", &mut switches.two_lanes),
                ("stacking", &mut switches.stacking),
                ("cancel", &mut switches.cancel),
            ] {
                if let Some(item) = table.get(key) {
                    let path = format!("switches.{key}");
                    *slot = reader.boolean(&path, key, item).unwrap_or(false);
                }
            }
        }

        if let Some(table) = reader.section(root, "caps") {
            reader.check_keys(table, CAPS_KEYS, "[caps]");
            let caps = &mut settings.caps;
            for (key, slot) in [
                ("account_jobs", &mut caps.account_jobs),
                ("reserve_jobs", &mut caps.reserve_jobs),
                ("total", &mut caps.total),
                ("fan_out", &mut caps.fan_out),
            ] {
                if let Some(item) = table.get(key) {
                    let path = format!("caps.{key}");
                    if let Some(value) = reader.number(&path, key, item) {
                        *slot = value;
                    }
                }
            }
            for (key, slot) in [
                ("hosted_jobs", &mut caps.hosted_jobs),
                ("fan_room", &mut caps.fan_room),
            ] {
                if let Some(item) = table.get(key) {
                    let path = format!("caps.{key}");
                    if let Some(value) = reader.number(&path, key, item) {
                        *slot = Some(value);
                    }
                }
            }
            if let Some(item) = table.get("aging_minutes") {
                if let Some(value) = reader.number("caps.aging_minutes", "aging_minutes", item) {
                    caps.aging_minutes = value;
                }
            }
            if let Some(kinds) = reader.section(table, "kind") {
                for (name, item) in kinds.iter() {
                    let path = format!("caps.kind.{name}");
                    if let Some(share) = reader.kind_share(&path, name, item) {
                        match share {
                            KindShare::Fixed(count) | KindShare::Min(count) => {
                                caps.kinds.insert(name.to_string(), count);
                            }
                            KindShare::Rest => {}
                        }
                        caps.shares.insert(name.to_string(), share);
                    }
                }
            }
        }

        if let Some(table) = reader.section(root, "tokens") {
            reader.check_keys(table, TOKEN_KEYS, "[tokens]");
            let tokens = &mut settings.tokens;
            for (key, slot) in [
                ("project", &mut tokens.project),
                ("project_repository", &mut tokens.project_repository),
                ("actions", &mut tokens.actions),
                ("wake", &mut tokens.wake),
                ("agent", &mut tokens.agent),
            ] {
                if let Some(item) = table.get(key) {
                    *slot = reader.string(&format!("tokens.{key}"), key, item);
                }
            }
        }

        if let Some(table) = reader.section(root, "timing") {
            reader.check_keys(table, TIMING_KEYS, "[timing]");
            let timing = &mut settings.timing;
            for (key, slot) in [
                ("timer_minutes", &mut timing.timer_minutes),
                (
                    "provider_job_limit_minutes",
                    &mut timing.provider_job_limit_minutes,
                ),
                ("job_minutes", &mut timing.job_minutes),
                ("stop_new_work_minutes", &mut timing.stop_new_work_minutes),
                ("push_interval_minutes", &mut timing.push_interval_minutes),
                ("progress_seconds", &mut timing.progress_seconds),
                (
                    "unknown_run_grace_minutes",
                    &mut timing.unknown_run_grace_minutes,
                ),
                ("start_grace_minutes", &mut timing.start_grace_minutes),
                ("queued_grace_minutes", &mut timing.queued_grace_minutes),
                ("idle_exit_seconds", &mut timing.idle_exit_seconds),
                ("max_pause_minutes", &mut timing.max_pause_minutes),
                ("max_attempts", &mut timing.max_attempts),
                ("max_limit_ends", &mut timing.max_limit_ends),
                ("unit_minutes", &mut timing.unit_minutes),
            ] {
                if let Some(item) = table.get(key) {
                    let path = format!("timing.{key}");
                    if let Some(value) = reader.number(&path, key, item) {
                        *slot = value;
                    }
                }
            }
        }

        if let Some(table) = reader.section(root, "fan") {
            reader.check_keys(table, FAN_KEYS, "[fan]");
            let fan = &mut settings.fan;
            for (key, slot) in [
                ("max_branches", &mut fan.max_branches),
                ("wait_minutes", &mut fan.wait_minutes),
                ("retries", &mut fan.retries),
                ("job_minutes", &mut fan.job_minutes),
                ("poll_seconds", &mut fan.poll_seconds),
                ("evidence_bytes", &mut fan.evidence_bytes),
            ] {
                if let Some(item) = table.get(key) {
                    let path = format!("fan.{key}");
                    if let Some(value) = reader.number(&path, key, item) {
                        *slot = value;
                    }
                }
            }
            if let Some(item) = table.get("cache") {
                if let Some(text) = reader.string("fan.cache", "cache", item) {
                    match text.as_str() {
                        "restore" => fan.cache = FanCache::Restore,
                        "none" => fan.cache = FanCache::None,
                        other => {
                            let line = index.of(item.span());
                            reader.report(
                                line,
                                format!("cache must be \"restore\" or \"none\", not \"{other}\""),
                            );
                        }
                    }
                }
            }
            if let Some(item) = table.get("wait_policy") {
                if let Some(text) = reader.string("fan.wait_policy", "wait_policy", item) {
                    match text.as_str() {
                        "wait" => fan.wait_policy = WaitPolicy::Wait,
                        "give_back" => fan.wait_policy = WaitPolicy::GiveBack,
                        "local" => fan.wait_policy = WaitPolicy::Local,
                        other => {
                            let line = index.of(item.span());
                            reader.report(
                                line,
                                format!(
                                    "wait_policy must be \"wait\", \"give_back\" or \"local\", not \"{other}\""
                                ),
                            );
                        }
                    }
                }
            }
            if let Some(item) = table.get("allow_local") {
                if let Some(value) = reader.boolean("fan.allow_local", "allow_local", item) {
                    fan.allow_local = value;
                }
            }
        }

        if let Some(table) = reader.section(root, "cache") {
            reader.check_keys(table, CACHE_KEYS, "[cache]");
            let cache = &mut settings.cache;
            if let Some(item) = table.get("keyed") {
                if let Some(value) = reader.boolean("cache.keyed", "keyed", item) {
                    cache.keyed = value;
                }
            }
            for (key, slot) in [
                ("quota_gb", &mut cache.quota_gb),
                ("restore_minutes", &mut cache.restore_minutes),
            ] {
                if let Some(item) = table.get(key) {
                    let path = format!("cache.{key}");
                    if let Some(value) = reader.number(&path, key, item) {
                        *slot = value;
                    }
                }
            }
            if let Some(item) = table.get("write_roots") {
                let line = index.of(item.span());
                reader
                    .positions
                    .insert("cache.write_roots".to_string(), line);
                match item.as_array() {
                    Some(array) => {
                        for value in array.iter() {
                            match value.as_str() {
                                Some(entry) => match normalize_write_root(entry) {
                                    Ok(path) => cache.write_roots.push(path),
                                    Err(why) => {
                                        let line = index.of(value.span());
                                        reader.report(
                                            line,
                                            format!("write_roots entry \"{entry}\" {why}"),
                                        );
                                    }
                                },
                                None => {
                                    let line = index.of(value.span());
                                    reader.report(
                                        line,
                                        "wrong type: write_roots must hold strings".to_string(),
                                    );
                                }
                            }
                        }
                    }
                    None => reader.report(
                        line,
                        "wrong type: write_roots must be an array of strings".to_string(),
                    ),
                }
            }
        }

        if let Some(table) = reader.section(root, "self_healing") {
            reader.check_keys(table, SELF_HEALING_KEYS, "[self_healing]");
            let healing = &mut settings.self_healing;
            if let Some(item) = table.get("enabled") {
                if let Some(value) = reader.boolean("self_healing.enabled", "enabled", item) {
                    healing.enabled = value;
                }
            }
            if let Some(item) = table.get("queue") {
                healing.queue = reader.string("self_healing.queue", "queue", item);
            }
            for (key, slot) in [
                ("max_heals", &mut healing.max_heals),
                ("heal_wait_minutes", &mut healing.heal_wait_minutes),
                ("repair_depth", &mut healing.repair_depth),
                (
                    "evidence_every_minutes",
                    &mut healing.evidence_every_minutes,
                ),
                ("evidence_max_kib", &mut healing.evidence_max_kib),
                ("stops_kept", &mut healing.stops_kept),
            ] {
                if let Some(item) = table.get(key) {
                    let path = format!("self_healing.{key}");
                    if let Some(value) = reader.number(&path, key, item) {
                        *slot = value;
                    }
                }
            }
        }

        if let Some(table) = reader.section(root, "approvals") {
            reader.check_keys(table, APPROVALS_KEYS, "[approvals]");
            if let Some(item) = table.get("unattended") {
                if let Some(value) = reader.boolean("approvals.unattended", "unattended", item) {
                    settings.approvals.unattended = value;
                }
            }
        }

        if let Some(table) = reader.section(root, "alerts") {
            reader.check_keys(table, ALERTS_KEYS, "[alerts]");
            let alerts = &mut settings.alerts;
            for (key, slot) in [
                ("issue_repository", &mut alerts.issue_repository),
                ("token", &mut alerts.token),
            ] {
                if let Some(item) = table.get(key) {
                    *slot = reader.string(&format!("alerts.{key}"), key, item);
                }
            }
            if let Some(item) = table.get("update_every_hours") {
                if let Some(value) =
                    reader.number("alerts.update_every_hours", "update_every_hours", item)
                {
                    alerts.update_every_hours = value;
                }
            }
            if let Some(item) = table.get("assignees") {
                let line = index.of(item.span());
                reader
                    .positions
                    .insert("alerts.assignees".to_string(), line);
                match item.as_array() {
                    Some(array) => {
                        for value in array.iter() {
                            match value.as_str() {
                                Some(login) => alerts.assignees.push(login.to_string()),
                                None => {
                                    let line = index.of(value.span());
                                    reader.report(
                                        line,
                                        "wrong type: assignees must hold strings".to_string(),
                                    );
                                }
                            }
                        }
                    }
                    None => reader.report(
                        line,
                        "wrong type: assignees must be an array of strings".to_string(),
                    ),
                }
            }
        }

        settings.lines = KeyLines(std::mem::take(&mut reader.positions));
        let mut diagnostics = std::mem::take(&mut reader.diagnostics);
        // Problems of the values themselves come first; judging values that failed to read
        // against each other would only add noise.
        if diagnostics.is_empty() {
            diagnostics = settings.validate();
        }
        if diagnostics.is_empty() {
            Ok(settings)
        } else {
            diagnostics.sort_by_key(|diagnostic| diagnostic.line);
            Err(diagnostics)
        }
    }

    /// Whether the file wrote the key at `path` (`caps.hosted_jobs`, `fan.wait_policy`).
    pub fn written(&self, path: &str) -> bool {
        self.lines.0.contains_key(path)
    }

    /// Checks the values against each other and their ranges: positive durations and counts,
    /// `job_minutes` within `provider_job_limit_minutes`, `stop_new_work_minutes` before
    /// `job_minutes`, and `total + reserve_jobs` within `account_jobs`. Lines are those of the
    /// text this value was parsed from (1 for a value set in code).
    pub fn validate(&self) -> Vec<Diagnostic> {
        let mut out = Vec::new();
        let mut problem = |paths: &[&str], message: String| {
            let line = paths
                .iter()
                .find_map(|path| self.lines.0.get(*path).copied())
                .unwrap_or(1);
            out.push(Diagnostic { line, message });
        };

        if self.schema != SCHEMA_VERSION {
            problem(
                &["schema"],
                format!(
                    "unsupported schema {}; this version reads schema {SCHEMA_VERSION}",
                    self.schema
                ),
            );
        }

        let timing = &self.timing;
        for (key, value) in [
            ("timer_minutes", timing.timer_minutes),
            (
                "provider_job_limit_minutes",
                timing.provider_job_limit_minutes,
            ),
            ("job_minutes", timing.job_minutes),
            ("stop_new_work_minutes", timing.stop_new_work_minutes),
            ("push_interval_minutes", timing.push_interval_minutes),
            ("progress_seconds", timing.progress_seconds),
            (
                "unknown_run_grace_minutes",
                timing.unknown_run_grace_minutes,
            ),
            ("start_grace_minutes", timing.start_grace_minutes),
            ("queued_grace_minutes", timing.queued_grace_minutes),
            ("idle_exit_seconds", timing.idle_exit_seconds),
            ("max_pause_minutes", timing.max_pause_minutes),
            ("max_attempts", timing.max_attempts),
            ("max_limit_ends", timing.max_limit_ends),
        ] {
            if value == 0 {
                problem(
                    &[&format!("timing.{key}")],
                    format!("{key} is out of range: it must be at least 1"),
                );
            }
        }
        if timing.job_minutes > timing.provider_job_limit_minutes {
            problem(
                &["timing.job_minutes", "timing.provider_job_limit_minutes"],
                format!(
                    "job_minutes ({}) is above provider_job_limit_minutes ({})",
                    timing.job_minutes, timing.provider_job_limit_minutes
                ),
            );
        }
        if timing.stop_new_work_minutes >= timing.job_minutes {
            problem(
                &["timing.stop_new_work_minutes"],
                format!(
                    "stop_new_work_minutes ({}) must be below job_minutes ({})",
                    timing.stop_new_work_minutes, timing.job_minutes
                ),
            );
        }

        if timing.unit_minutes > 0 && timing.unit_minutes >= timing.job_minutes.saturating_sub(20) {
            problem(
                &["timing.unit_minutes"],
                format!(
                    "unit_minutes ({}) must be below job_minutes ({}) minus 20",
                    timing.unit_minutes, timing.job_minutes
                ),
            );
        }

        let caps = &self.caps;
        for (key, value) in [("account_jobs", caps.account_jobs), ("total", caps.total)] {
            if value == 0 {
                problem(
                    &[&format!("caps.{key}")],
                    format!("{key} is out of range: it must be at least 1"),
                );
            }
        }
        if u64::from(caps.total) + u64::from(caps.reserve_jobs) > u64::from(caps.account_jobs) {
            problem(
                &["caps.total", "caps.reserve_jobs", "caps.account_jobs"],
                format!(
                    "total ({}) plus reserve_jobs ({}) is above account_jobs ({})",
                    caps.total, caps.reserve_jobs, caps.account_jobs
                ),
            );
        }
        // The default `fan_out` is only a ceiling; it is refused against `total` when written.
        if self.lines.0.contains_key("caps.fan_out") && caps.fan_out > caps.total {
            problem(
                &["caps.fan_out", "caps.total"],
                format!("fan_out ({}) is above total ({})", caps.fan_out, caps.total),
            );
        }
        if caps.hosted_jobs == Some(0) {
            problem(
                &["caps.hosted_jobs"],
                "hosted_jobs is out of range: it must be at least 1".to_string(),
            );
        }
        if caps.aging_minutes == 0 {
            problem(
                &["caps.aging_minutes"],
                "aging_minutes is out of range: it must be at least 1".to_string(),
            );
        }
        if let Some(hosted) = caps.hosted_jobs
            && self.lines.0.contains_key("caps.account_jobs")
            && hosted > caps.account_jobs
        {
            problem(
                &["caps.hosted_jobs", "caps.account_jobs"],
                format!(
                    "hosted_jobs ({hosted}) is above account_jobs ({})",
                    caps.account_jobs
                ),
            );
        }
        let fan = &self.fan;
        if fan.wait_policy == WaitPolicy::Local && !fan.allow_local {
            problem(
                &["fan.wait_policy"],
                "wait_policy \"local\" needs allow_local = true".to_string(),
            );
        }
        if fan.max_branches == 0 {
            problem(
                &["fan.max_branches"],
                "max_branches is out of range: it must be at least 1".to_string(),
            );
        }
        if fan.evidence_bytes == 0 {
            problem(
                &["fan.evidence_bytes"],
                "evidence_bytes is out of range: it must be at least 1".to_string(),
            );
        }
        if fan.evidence_bytes > FAN_EVIDENCE_BYTES_MAX {
            problem(
                &["fan.evidence_bytes"],
                format!(
                    "evidence_bytes ({}) is above the fan evidence record budget ({FAN_EVIDENCE_BYTES_MAX})",
                    fan.evidence_bytes
                ),
            );
        }
        if fan.job_minutes > timing.provider_job_limit_minutes {
            problem(
                &["fan.job_minutes", "timing.provider_job_limit_minutes"],
                format!(
                    "fan job_minutes ({}) is above provider_job_limit_minutes ({})",
                    fan.job_minutes, timing.provider_job_limit_minutes
                ),
            );
        }
        let healing = &self.self_healing;
        if healing.enabled && healing.queue.is_none() {
            problem(
                &["self_healing.enabled"],
                "queue is required when self-healing is enabled".to_string(),
            );
        }
        if healing.repair_depth == 0 {
            problem(
                &["self_healing.repair_depth"],
                "repair_depth is out of range: it must be at least 1".to_string(),
            );
        }
        if self.approvals.unattended && !healing.enabled {
            problem(
                &["approvals.unattended"],
                "unattended approvals need self-healing on: its fix queue takes the questions with no default"
                    .to_string(),
            );
        }
        let alerts = &self.alerts;
        if let Some(slug) = &alerts.issue_repository {
            if !is_repository_slug(slug) {
                problem(
                    &["alerts.issue_repository"],
                    format!("issue_repository must be owner/name, not \"{slug}\""),
                );
            }
            match &alerts.token {
                None => problem(
                    &["alerts.issue_repository"],
                    "token is required when issue_repository is set".to_string(),
                ),
                Some(token) => {
                    let tokens = &self.tokens;
                    let others = [
                        &tokens.project,
                        &tokens.project_repository,
                        &tokens.actions,
                        &tokens.wake,
                        &tokens.agent,
                    ];
                    if others.iter().any(|other| other.as_deref() == Some(token)) {
                        problem(
                            &["alerts.token"],
                            format!(
                                "token \"{token}\" is already a name in [tokens]; the alert token must be its own"
                            ),
                        );
                    }
                }
            }
        }
        for login in &alerts.assignees {
            if !is_github_login(login) {
                problem(
                    &["alerts.assignees"],
                    format!(
                        "assignee \"{login}\" is not a GitHub login (1 to 39 letters, digits or dashes, none leading)"
                    ),
                );
            }
        }
        if alerts.update_every_hours == 0 {
            problem(
                &["alerts.update_every_hours"],
                "update_every_hours is out of range: it must be at least 1".to_string(),
            );
        }
        out
    }

    /// The most branches one fan-out may start: the smallest of `fan.max_branches`,
    /// `caps.fan_out` and `caps.total`, with the name of the setting that set it. On a tie the
    /// first of those names wins.
    pub fn spread_limit(&self) -> (u32, &'static str) {
        let mut best = (self.fan.max_branches, "fan.max_branches");
        for candidate in [
            (self.caps.fan_out, "caps.fan_out"),
            (self.caps.total, "caps.total"),
        ] {
            if candidate.0 < best.0 {
                best = candidate;
            }
        }
        best
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXAMPLE: &str = r#"schema = 1
workflow_host = "app"
release_source = "https://example.com/owner/repo/releases"
trigger_kind = "implement"

[switches]
dispatch = true
health_actions = true
two_lanes = false
stacking = true
cancel = true

[caps]
account_jobs = 20
reserve_jobs = 4
total = 16
kind = { implement = 8, finish = 2 }

[tokens]
project = "PROJECT_TOKEN"
project_repository = "PROJECT_REPOSITORY"
actions = "job"
wake = "WAKE_TOKEN"
agent = "AGENT_TOKEN"

[timing]
timer_minutes = 10
provider_job_limit_minutes = 360
job_minutes = 330
stop_new_work_minutes = 210
push_interval_minutes = 15
progress_seconds = 300
unknown_run_grace_minutes = 60
start_grace_minutes = 10
queued_grace_minutes = 30
idle_exit_seconds = 120
max_pause_minutes = 360
max_attempts = 3
max_limit_ends = 6
unit_minutes = 0
"#;

    fn errors(text: &str) -> Vec<Diagnostic> {
        HostedSettings::parse(text).expect_err("the text should be refused")
    }

    fn assert_error_at(text: &str, line: usize, needle: &str) {
        let found = errors(text);
        assert!(
            found
                .iter()
                .any(|d| d.line == line && d.message.contains(needle)),
            "no error at line {line} containing {needle:?} in {found:?}"
        );
    }

    #[test]
    fn hosted_the_example_parses_to_the_expected_value() {
        let parsed = HostedSettings::parse(EXAMPLE).unwrap();
        let expected = HostedSettings {
            schema: 1,
            workflow_host: Some("app".into()),
            release_source: Some("https://example.com/owner/repo/releases".into()),
            trigger_kind: Some("implement".into()),
            switches: Switches {
                dispatch: true,
                health_actions: true,
                two_lanes: false,
                stacking: true,
                cancel: true,
            },
            caps: Caps {
                account_jobs: 20,
                reserve_jobs: 4,
                total: 16,
                fan_out: 8,
                kinds: BTreeMap::from([("implement".to_string(), 8), ("finish".to_string(), 2)]),
                shares: BTreeMap::from([
                    ("implement".to_string(), KindShare::Fixed(8)),
                    ("finish".to_string(), KindShare::Fixed(2)),
                ]),
                ..Caps::default()
            },
            tokens: Tokens {
                project: Some("PROJECT_TOKEN".into()),
                project_repository: Some("PROJECT_REPOSITORY".into()),
                actions: Some("job".into()),
                wake: Some("WAKE_TOKEN".into()),
                agent: Some("AGENT_TOKEN".into()),
            },
            timing: Timing::default(),
            fan: FanSettings::default(),
            self_healing: SelfHealing::default(),
            approvals: Approvals::default(),
            cache: CacheSettings::default(),
            alerts: Alerts::default(),
            lines: KeyLines::default(),
        };
        assert_eq!(parsed, expected);
        assert!(parsed.tokens.actions_uses_job_token());
        assert_eq!(parsed.caps.kind_cap("implement"), 8);
        assert_eq!(parsed.caps.kind_cap("finish"), 2);
        assert_eq!(parsed.caps.kind_cap("anything"), 1);
        assert!(parsed.validate().is_empty());
    }

    #[test]
    fn hosted_budget_keys_absent_keep_today_s_values() {
        let parsed = HostedSettings::parse("schema = 1\n").unwrap();
        assert_eq!(parsed.caps.hosted_jobs, None);
        assert_eq!(parsed.caps.fan_room, None);
        assert_eq!(parsed.caps.aging_minutes, 60);
        assert!(parsed.caps.shares.is_empty());
        assert_eq!(parsed.fan.wait_policy, WaitPolicy::Wait);
        assert!(!parsed.fan.allow_local);
        assert!(!parsed.written("caps.hosted_jobs"));
    }

    #[test]
    fn hosted_each_form_of_kind_parses() {
        let text = "schema = 1\n[caps]\nhosted_jobs = 10\nfan_room = 2\naging_minutes = 5\n[caps.kind]\na = 3\nb = { min = 2 }\nc = \"rest\"\n";
        let parsed = HostedSettings::parse(text).unwrap();
        assert_eq!(parsed.caps.shares["a"], KindShare::Fixed(3));
        assert_eq!(parsed.caps.shares["b"], KindShare::Min(2));
        assert_eq!(parsed.caps.shares["c"], KindShare::Rest);
        assert_eq!(parsed.caps.kind_cap("a"), 3);
        assert_eq!(parsed.caps.kind_cap("b"), 2);
        assert_eq!(parsed.caps.kind_cap("c"), 1);
        assert_eq!(parsed.caps.hosted_jobs, Some(10));
        assert_eq!(parsed.caps.fan_room, Some(2));
        assert_eq!(parsed.caps.aging_minutes, 5);
        assert!(parsed.written("caps.hosted_jobs"));
        assert!(parsed.written("caps.kind.b"));
        assert!(!parsed.written("caps.fan_room_x"));
    }

    #[test]
    fn hosted_bad_budget_values_are_refused_at_their_line() {
        assert_error_at(
            "schema = 1\n[caps.kind]\nb = { min = 0 }\n",
            3,
            "at least 1",
        );
        assert_error_at("schema = 1\n[caps.kind]\nb = \"half\"\n", 3, "\"half\"");
        assert_error_at("schema = 1\n[caps]\nhosted_jobs = 0\n", 3, "hosted_jobs");
        assert_error_at(
            "schema = 1\n[fan]\nwait_policy = \"sometimes\"\n",
            3,
            "wait_policy",
        );
    }

    #[test]
    fn hosted_local_wait_policy_needs_allow_local() {
        assert_error_at(
            "schema = 1\n[fan]\nwait_policy = \"local\"\n",
            3,
            "allow_local",
        );
        let ok = "schema = 1\n[fan]\nwait_policy = \"local\"\nallow_local = true\n";
        assert_eq!(
            HostedSettings::parse(ok).unwrap().fan.wait_policy,
            WaitPolicy::Local
        );
    }

    #[test]
    fn hosted_jobs_above_a_written_account_jobs_is_refused() {
        let over = "schema = 1\n[caps]\naccount_jobs = 40\nreserve_jobs = 0\nhosted_jobs = 60\n";
        assert_error_at(over, 5, "hosted_jobs (60) is above account_jobs (40)");
        let unwritten = "schema = 1\n[caps]\nhosted_jobs = 60\n";
        assert!(HostedSettings::parse(unwritten).is_ok());
    }

    #[test]
    fn hosted_an_empty_file_with_the_schema_has_the_defaults_and_no_names() {
        let parsed = HostedSettings::parse("schema = 1\n").unwrap();
        assert_eq!(parsed, HostedSettings::default());
        assert_eq!(parsed.switches, Switches::default());
        assert_eq!(parsed.timing.job_minutes, 330);
        assert_eq!(parsed.caps.account_jobs, 20);
        assert_eq!(parsed.workflow_host, None);
        assert_eq!(parsed.release_source, None);
        assert_eq!(parsed.tokens, Tokens::default());
    }

    #[test]
    fn hosted_absent_switches_are_all_false() {
        let parsed = HostedSettings::parse("schema = 1\n[caps]\ntotal = 2\n").unwrap();
        assert_eq!(
            parsed.switches,
            Switches {
                dispatch: false,
                health_actions: false,
                two_lanes: false,
                stacking: false,
                cancel: false,
            }
        );
    }

    #[test]
    fn hosted_unknown_keys_name_their_line_at_every_level() {
        assert_error_at("schema = 1\nbogus = 1\n", 2, "unknown key \"bogus\"");
        assert_error_at(
            "schema = 1\n\n[switches]\ndispatch = true\nbogus = true\n",
            5,
            "[switches]",
        );
        assert_error_at("schema = 1\n[caps]\ntotal = 4\nbogus = 1\n", 4, "[caps]");
        assert_error_at("schema = 1\n[tokens]\n\nbogus = \"X\"\n", 4, "[tokens]");
        assert_error_at("schema = 1\n[timing]\nbogus = 1\n", 3, "[timing]");
    }

    #[test]
    fn hosted_wrong_types_name_their_line() {
        assert_error_at("schema = \"1\"\n", 1, "wrong type");
        assert_error_at("schema = 1\nworkflow_host = 4\n", 2, "must be a string");
        assert_error_at(
            "schema = 1\n[switches]\n\ncancel = \"yes\"\n",
            4,
            "true or false",
        );
        assert_error_at("schema = 1\n[caps]\ntotal = \"x\"\n", 3, "whole number");
        assert_error_at(
            "schema = 1\n[caps]\nkind = { implement = \"x\" }\n",
            3,
            "whole number",
        );
        assert_error_at("schema = 1\n[tokens]\nwake = true\n", 3, "string");
        assert_error_at(
            "schema = 1\n[timing]\n\ntimer_minutes = 1.5\n",
            4,
            "whole number",
        );
        assert_error_at("schema = 1\ntiming = 3\n", 2, "must be a table");
    }

    #[test]
    fn hosted_out_of_range_numbers_name_their_line() {
        assert_error_at("schema = 1\n[timing]\ntimer_minutes = 0\n", 3, "at least 1");
        assert_error_at("schema = 1\n[timing]\n\njob_minutes = 0\n", 4, "at least 1");
        assert_error_at("schema = 1\n[timing]\nmax_attempts = 0\n", 3, "at least 1");
        assert_error_at(
            "schema = 1\n[timing]\npush_interval_minutes = 0\n",
            3,
            "at least 1",
        );
        assert_error_at(
            "schema = 1\n[timing]\n\nprogress_seconds = 0\n",
            4,
            "at least 1",
        );
        assert_error_at(
            "schema = 1\n[timing]\nprogress_seconds = -5\n",
            3,
            "out of range",
        );
        assert_error_at(
            "schema = 1\n[timing]\nmax_attempts = 99999999999\n",
            3,
            "out of range",
        );
        assert_error_at("schema = 1\n[caps]\ntotal = 0\n", 3, "at least 1");
        assert_error_at(
            "schema = 1\n[caps]\nkind = { implement = -1 }\n",
            3,
            "out of range",
        );
    }

    #[test]
    fn hosted_an_empty_name_is_refused() {
        assert_error_at("schema = 1\n[tokens]\nagent = \"\"\n", 3, "empty");
    }

    #[test]
    fn hosted_a_job_longer_than_the_provider_limit_is_refused() {
        let text = "schema = 1\n[timing]\nprovider_job_limit_minutes = 120\njob_minutes = 121\nstop_new_work_minutes = 60\n";
        assert_error_at(text, 4, "above provider_job_limit_minutes");
        let ok = "schema = 1\n[timing]\nprovider_job_limit_minutes = 120\njob_minutes = 120\nstop_new_work_minutes = 60\n";
        assert!(HostedSettings::parse(ok).is_ok());
        // The default job length is above a smaller declared limit.
        assert_error_at(
            "schema = 1\n[timing]\nprovider_job_limit_minutes = 100\n",
            3,
            "provider_job_limit_minutes",
        );
    }

    #[test]
    fn hosted_a_total_above_the_account_less_the_reserve_is_refused() {
        let over = "schema = 1\n[caps]\naccount_jobs = 10\nreserve_jobs = 4\ntotal = 7\n";
        assert_error_at(over, 5, "above account_jobs");
        let exact = "schema = 1\n[caps]\naccount_jobs = 10\nreserve_jobs = 4\ntotal = 6\n";
        assert!(HostedSettings::parse(exact).is_ok());
    }

    #[test]
    fn hosted_stop_new_work_must_be_before_the_job_ends() {
        let equal = "schema = 1\n[timing]\njob_minutes = 100\nstop_new_work_minutes = 100\n";
        assert_error_at(equal, 4, "must be below job_minutes");
        let above = "schema = 1\n[timing]\njob_minutes = 100\nstop_new_work_minutes = 150\n";
        assert_error_at(above, 4, "must be below job_minutes");
        let below = "schema = 1\n[timing]\njob_minutes = 100\nstop_new_work_minutes = 99\n";
        assert!(HostedSettings::parse(below).is_ok());
    }

    #[test]
    fn hosted_the_schema_must_be_present_and_one() {
        assert_error_at("", 1, "missing key \"schema\"");
        assert_error_at("workflow_host = \"app\"\n", 1, "missing key \"schema\"");
        assert_error_at("\nschema = 2\n", 2, "unsupported schema 2");
    }

    #[test]
    fn hosted_a_syntax_error_names_its_line() {
        assert_error_at("schema = 1\n[timing\n", 2, "");
    }

    fn with_fan(extra: &str) -> String {
        format!("{EXAMPLE}{extra}")
    }

    #[test]
    fn hosted_fan_settings_parse_to_their_values() {
        let text = EXAMPLE.replace("total = 16\n", "total = 16\nfan_out = 6\n")
            + "\n[fan]\nmax_branches = 12\nwait_minutes = 20\nretries = 2\njob_minutes = 45\npoll_seconds = 30\nevidence_bytes = 1000\ncache = \"none\"\n";
        let parsed = HostedSettings::parse(&text).unwrap();
        assert_eq!(parsed.caps.fan_out, 6);
        assert_eq!(
            parsed.fan,
            FanSettings {
                max_branches: 12,
                wait_minutes: 20,
                retries: 2,
                job_minutes: 45,
                poll_seconds: 30,
                evidence_bytes: 1000,
                cache: FanCache::None,
                ..FanSettings::default()
            }
        );
        let restore = with_fan("\n[fan]\ncache = \"restore\"\n");
        assert_eq!(
            HostedSettings::parse(&restore).unwrap().fan.cache,
            FanCache::Restore
        );
    }

    #[test]
    fn hosted_cache_defaults_apply_when_absent() {
        let parsed = HostedSettings::parse(EXAMPLE).unwrap();
        assert_eq!(
            parsed.cache,
            CacheSettings {
                keyed: true,
                quota_gb: 10,
                restore_minutes: 5,
                write_roots: Vec::new(),
            }
        );
        let parsed = HostedSettings::parse(
            "schema = 1\n[cache]\nkeyed = true\nquota_gb = 20\nrestore_minutes = 7\n",
        )
        .unwrap();
        assert_eq!(
            parsed.cache,
            CacheSettings {
                keyed: true,
                quota_gb: 20,
                restore_minutes: 7,
                write_roots: Vec::new(),
            }
        );
    }

    #[test]
    fn cache_keyed_defaults_to_true() {
        assert!(HostedSettings::parse("schema = 1\n").unwrap().cache.keyed);
        assert!(
            HostedSettings::parse("schema = 1\n[cache]\n")
                .unwrap()
                .cache
                .keyed
        );
        assert!(
            !HostedSettings::parse("schema = 1\n[cache]\nkeyed = false\n")
                .unwrap()
                .cache
                .keyed
        );
    }

    #[test]
    fn hosted_cache_unknown_keys_are_errors() {
        assert_error_at(
            "schema = 1\n[cache]\nbogus = 1\n",
            3,
            "unknown key \"bogus\"",
        );
        assert_error_at("schema = 1\n[cache]\nkeyed = 3\n", 3, "wrong type");
    }

    #[test]
    fn hosted_fan_defaults_apply_when_absent() {
        let parsed = HostedSettings::parse(EXAMPLE).unwrap();
        assert_eq!(parsed.caps.fan_out, 8);
        assert_eq!(
            parsed.fan,
            FanSettings {
                max_branches: 16,
                wait_minutes: 30,
                retries: 1,
                job_minutes: 60,
                poll_seconds: 60,
                evidence_bytes: 262_144,
                cache: FanCache::Restore,
                wait_policy: WaitPolicy::Wait,
                allow_local: false,
            }
        );
    }

    #[test]
    fn hosted_fan_evidence_bytes_bounds() {
        let base = "schema = 1\n[fan]\n";
        assert_error_at(
            &format!("{base}evidence_bytes = 0\n"),
            3,
            "evidence_bytes is out of range",
        );
        assert_error_at(
            &format!("{base}evidence_bytes = {}\n", FAN_EVIDENCE_BYTES_MAX + 1),
            3,
            "above the fan evidence record budget",
        );
        let at_max = format!("{base}evidence_bytes = {FAN_EVIDENCE_BYTES_MAX}\n");
        assert_eq!(
            HostedSettings::parse(&at_max).unwrap().fan.evidence_bytes,
            FAN_EVIDENCE_BYTES_MAX
        );
    }

    #[test]
    fn hosted_fan_unknown_keys_and_bad_values_name_their_line() {
        let base = "schema = 1\n[fan]\n";
        assert_error_at(&format!("{base}bogus = 1\n"), 3, "unknown key \"bogus\"");
        assert_error_at(
            "schema = 1\n[caps]\nfan_outs = 3\n",
            3,
            "unknown key \"fan_outs\"",
        );
        for key in [
            "max_branches",
            "wait_minutes",
            "retries",
            "job_minutes",
            "poll_seconds",
            "evidence_bytes",
        ] {
            assert_error_at(&format!("{base}{key} = \"x\"\n"), 3, "wrong type");
            assert_error_at(&format!("{base}{key} = -1\n"), 3, "out of range");
        }
        assert_error_at("schema = 1\n[caps]\nfan_out = true\n", 3, "wrong type");
        assert_error_at(&format!("{base}cache = 3\n"), 3, "wrong type");
        assert_error_at(
            &format!("{base}cache = \"warm\"\n"),
            3,
            "\"restore\" or \"none\"",
        );
        assert_error_at("schema = 1\nfan = 3\n", 2, "[fan] must be a table");
    }

    #[test]
    fn hosted_fan_refusals() {
        assert_error_at(
            "schema = 1\n[caps]\ntotal = 4\nfan_out = 5\n",
            4,
            "fan_out (5) is above total (4)",
        );
        assert!(HostedSettings::parse("schema = 1\n[caps]\ntotal = 4\nfan_out = 4\n").is_ok());
        assert_error_at(
            "schema = 1\n[timing]\nprovider_job_limit_minutes = 100\njob_minutes = 90\nstop_new_work_minutes = 50\n[fan]\njob_minutes = 101\n",
            7,
            "above provider_job_limit_minutes",
        );
        assert_error_at("schema = 1\n[fan]\nmax_branches = 0\n", 3, "at least 1");
    }

    const HEALING_ALL: &str = "schema = 1\n[self_healing]\nqueue = \"heals\"\nmax_heals = 5\nheal_wait_minutes = 30\nrepair_depth = 3\nevidence_every_minutes = 15\nevidence_max_kib = 512\nstops_kept = 7\n";

    #[test]
    fn hosted_self_healing_is_off_with_defaults_when_absent() {
        let parsed = HostedSettings::parse(EXAMPLE).unwrap();
        assert_eq!(parsed.self_healing, SelfHealing::default());
        assert!(!parsed.self_healing.enabled);
        assert_eq!(parsed.self_healing.queue, None);
        assert_eq!(parsed.self_healing.max_heals, 2);
        assert_eq!(parsed.self_healing.heal_wait_minutes, 45);
        assert_eq!(parsed.self_healing.repair_depth, 2);
        assert_eq!(parsed.self_healing.evidence_every_minutes, 10);
        assert_eq!(parsed.self_healing.evidence_max_kib, 256);
        assert_eq!(parsed.self_healing.stops_kept, 20);
    }

    #[test]
    fn hosted_self_healing_keys_parse_to_their_values() {
        let parsed = HostedSettings::parse(HEALING_ALL).unwrap();
        assert_eq!(
            parsed.self_healing,
            SelfHealing {
                enabled: false,
                queue: Some("heals".into()),
                max_heals: 5,
                heal_wait_minutes: 30,
                repair_depth: 3,
                evidence_every_minutes: 15,
                evidence_max_kib: 512,
                stops_kept: 7,
            }
        );
    }

    #[test]
    fn hosted_self_healing_enabled_parses_with_a_queue_and_is_refused_without() {
        let text = "schema = 1\n[self_healing]\nqueue = \"heals\"\nenabled = true\n";
        let parsed = HostedSettings::parse(text).unwrap();
        assert!(parsed.self_healing.enabled);
        assert_eq!(parsed.self_healing.queue.as_deref(), Some("heals"));
        let found = errors("schema = 1\n[self_healing]\nenabled = true\n");
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(found[0].message.contains("queue is required"), "{found:?}");
        assert!(HostedSettings::parse("schema = 1\n[self_healing]\nenabled = false\n").is_ok());
    }

    #[test]
    fn hosted_self_healing_unknown_keys_and_wrong_types_name_their_line() {
        let base = "schema = 1\n[self_healing]\n";
        assert_error_at(&format!("{base}bogus = 1\n"), 3, "unknown key \"bogus\"");
        assert_error_at(&format!("{base}enabled = 1\n"), 3, "wrong type");
        assert_error_at(&format!("{base}queue = 3\n"), 3, "wrong type");
        for key in [
            "max_heals",
            "heal_wait_minutes",
            "repair_depth",
            "evidence_every_minutes",
            "evidence_max_kib",
            "stops_kept",
        ] {
            assert_error_at(&format!("{base}{key} = \"x\"\n"), 3, "wrong type");
            assert_error_at(&format!("{base}{key} = -1\n"), 3, "out of range");
        }
        assert_error_at(
            "schema = 1\nself_healing = 3\n",
            2,
            "[self_healing] must be a table",
        );
    }

    #[test]
    fn hosted_self_healing_validation_refuses_on_without_queue_and_zero_depth() {
        let mut settings = HostedSettings::default();
        settings.self_healing = SelfHealing::on_for_tests("heals");
        assert!(settings.validate().is_empty());
        settings.self_healing.queue = None;
        let found = settings.validate();
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(found[0].message.contains("queue is required"), "{found:?}");

        let mut settings = HostedSettings::default();
        settings.self_healing.repair_depth = 0;
        assert!(settings.validate()[0].message.contains("at least 1"));
        assert_error_at(
            "schema = 1\n[self_healing]\nrepair_depth = 0\n",
            3,
            "at least 1",
        );
    }

    #[test]
    fn hosted_approvals_are_off_when_absent() {
        let parsed = HostedSettings::parse(EXAMPLE).unwrap();
        assert_eq!(parsed.approvals, Approvals::default());
        assert!(!parsed.approvals.unattended);
        let parsed =
            HostedSettings::parse("schema = 1\n[approvals]\nunattended = false\n").unwrap();
        assert!(!parsed.approvals.unattended);
    }

    #[test]
    fn hosted_approvals_unknown_keys_and_wrong_types_name_their_line() {
        let base = "schema = 1\n[approvals]\n";
        assert_error_at(&format!("{base}bogus = 1\n"), 3, "unknown key \"bogus\"");
        assert_error_at(&format!("{base}unattended = 1\n"), 3, "wrong type");
        assert_error_at(
            "schema = 1\napprovals = 3\n",
            2,
            "[approvals] must be a table",
        );
    }

    #[test]
    fn hosted_unattended_approvals_need_self_healing_on() {
        let mut settings = HostedSettings::default();
        settings.approvals.unattended = true;
        let found = settings.validate();
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(
            found[0]
                .message
                .contains("unattended approvals need self-healing on"),
            "{found:?}"
        );
        settings.self_healing = SelfHealing::on_for_tests("heals");
        assert!(settings.validate().is_empty());
        assert_error_at(
            "schema = 1\n[self_healing]\nenabled = false\n[approvals]\nunattended = true\n",
            5,
            "need self-healing on",
        );
    }

    #[test]
    fn hosted_spread_limit_names_the_smallest() {
        let mut settings = HostedSettings::default();
        settings.fan.max_branches = 3;
        assert_eq!(settings.spread_limit(), (3, "fan.max_branches"));
        settings.fan.max_branches = 16;
        settings.caps.fan_out = 4;
        assert_eq!(settings.spread_limit(), (4, "caps.fan_out"));
        settings.caps.fan_out = 8;
        settings.caps.total = 5;
        assert_eq!(settings.spread_limit(), (5, "caps.total"));
    }

    #[test]
    fn hosted_spread_limit_prefers_the_first_name_on_a_tie() {
        let mut settings = HostedSettings::default();
        settings.fan.max_branches = 5;
        settings.caps.fan_out = 5;
        settings.caps.total = 5;
        assert_eq!(settings.spread_limit(), (5, "fan.max_branches"));
        settings.fan.max_branches = 9;
        assert_eq!(settings.spread_limit(), (5, "caps.fan_out"));
    }

    #[test]
    fn hosted_validate_checks_a_value_built_in_code() {
        let mut settings = HostedSettings::default();
        assert!(settings.validate().is_empty());
        settings.timing.job_minutes = 400;
        assert_eq!(settings.validate().len(), 1);
    }

    fn alerts_text(body: &str) -> String {
        format!("schema = 1\n[alerts]\n{body}")
    }

    #[test]
    fn hosted_absent_alerts_table_is_off_with_defaults() {
        let parsed = HostedSettings::parse("schema = 1\n").unwrap();
        assert_eq!(parsed.alerts, Alerts::default());
        assert!(!parsed.alerts.is_on());
        assert_eq!(parsed.alerts.update_every_hours, 24);
        assert!(parsed.alerts.assignees.is_empty());
    }

    #[test]
    fn hosted_alerts_keys_without_a_repository_parse() {
        let parsed = HostedSettings::parse(&alerts_text(
            "assignees = [\"octocat\", \"a-b\"]\ntoken = \"ALERTS\"\nupdate_every_hours = 6\n",
        ))
        .unwrap();
        assert_eq!(parsed.alerts.assignees, ["octocat", "a-b"]);
        assert_eq!(parsed.alerts.token.as_deref(), Some("ALERTS"));
        assert_eq!(parsed.alerts.update_every_hours, 6);
        assert!(!parsed.alerts.is_on());
    }

    #[test]
    fn hosted_alerts_on_for_tests_is_on_and_valid() {
        let alerts = Alerts::on_for_tests("owner/issues");
        assert!(alerts.is_on());
        let settings = HostedSettings {
            alerts,
            ..HostedSettings::default()
        };
        assert_eq!(settings.validate(), Vec::new());
        assert!(settings.alerts.token_is_any_of(["X", "ALERTS_TOKEN"]));
        assert!(!settings.alerts.token_is_any_of(["X"]));
    }

    #[test]
    fn hosted_a_set_issue_repository_is_accepted_and_carried_through() {
        let parsed = HostedSettings::parse(&alerts_text(
            "\nissue_repository = \"owner/issues\"\ntoken = \"ALERTS\"\n",
        ))
        .unwrap();
        assert_eq!(
            parsed.alerts.issue_repository.as_deref(),
            Some("owner/issues")
        );
        assert!(parsed.alerts.is_on());
    }

    #[test]
    fn hosted_a_bad_alert_slug_is_refused_with_its_line() {
        assert_error_at(
            &alerts_text("issue_repository = \"no-slash\"\ntoken = \"ALERTS\"\n"),
            3,
            "owner/name",
        );
    }

    #[test]
    fn hosted_write_roots_are_normalized_and_system_folders_refused() {
        let with = |entry: &str| format!("schema = 1\n[cache]\nwrite_roots = [\"{entry}\"]\n");
        let parsed = HostedSettings::parse(&with("/mnt//data/")).unwrap();
        assert_eq!(parsed.cache.write_roots, ["/mnt/data"]);
        assert_eq!(
            HostedSettings::parse(&with("/mnt"))
                .unwrap()
                .cache
                .write_roots,
            ["/mnt"]
        );
        for entry in [
            "/",
            "//",
            "/etc/x",
            "/usr",
            "/var/",
            "rel/x",
            "/mnt/../etc",
            "/a/./b",
        ] {
            assert_error_at(&with(entry), 3, &format!("write_roots entry \"{entry}\""));
        }
    }

    #[test]
    fn hosted_a_bad_assignee_login_is_refused_with_its_line() {
        for login in ["-lead", "has space", "", "under_score", &"a".repeat(40)] {
            assert_error_at(
                &alerts_text(&format!("\nassignees = [\"{login}\"]\n")),
                4,
                "not a GitHub login",
            );
        }
    }

    #[test]
    fn hosted_a_missing_alert_token_is_refused_with_a_line() {
        assert_error_at(
            &alerts_text("issue_repository = \"owner/issues\"\n"),
            3,
            "token is required",
        );
    }

    #[test]
    fn hosted_an_alert_token_equal_to_another_token_name_is_refused() {
        assert_error_at(
            "schema = 1\n[tokens]\nwake = \"WAKE\"\n[alerts]\nissue_repository = \"owner/issues\"\ntoken = \"WAKE\"\n",
            6,
            "already a name in [tokens]",
        );
    }

    #[test]
    fn hosted_zero_update_every_hours_is_refused_with_its_line() {
        assert_error_at(&alerts_text("\nupdate_every_hours = 0\n"), 4, "at least 1");
    }

    #[test]
    fn hosted_an_unknown_alerts_key_is_refused_with_its_line() {
        assert_error_at(&alerts_text("\nbogus = 1\n"), 4, "[alerts]");
    }
}
