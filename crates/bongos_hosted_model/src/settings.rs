use std::collections::BTreeMap;

use toml_edit::{ImDocument, Item, TableLike};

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
    "retries",
    "environment_failures",
    "retry_first_delay_minutes",
    "retry_factor",
    "retry_rounds",
    "retry_on_release",
    "retry_on_definitions",
    "change_rounds",
    "engine_queue",
    "branch_fix",
    "branch_retries",
    "base_failures",
    "base_wait_hours",
    "evidence_file_kib",
    "evidence_value_kib",
];
const TOKEN_KEYS: &[&str] = &["project", "project_repository", "actions", "wake", "agent"];
const TIMING_KEYS: &[&str] = &[
    "timer_minutes",
    "provider_job_limit_minutes",
    "job_minutes",
    "verify_minutes",
    "dispatch_job_minutes",
    "stop_new_work_minutes",
    "push_interval_minutes",
    "progress_seconds",
    "unknown_run_grace_minutes",
    "start_grace_minutes",
    "queued_grace_minutes",
    "idle_exit_seconds",
    "max_pause_minutes",
    "no_reset_pause_minutes",
    "max_attempts",
    "max_limit_ends",
    "max_give_backs",
    "max_failed_starts",
    "unit_minutes",
    "unit_minutes_by_kind",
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
    /// The length of the verify job, within `timing.provider_job_limit_minutes`.
    pub verify_minutes: u32,
    /// The length of the dispatcher job, within `timing.provider_job_limit_minutes`: a hung
    /// step cuts the pass instead of blocking every later one.
    pub dispatch_job_minutes: u32,
    pub stop_new_work_minutes: u32,
    pub push_interval_minutes: u32,
    pub progress_seconds: u32,
    pub unknown_run_grace_minutes: u32,
    pub start_grace_minutes: u32,
    pub queued_grace_minutes: u32,
    pub idle_exit_seconds: u32,
    pub max_pause_minutes: u32,
    /// The minutes a usage limit with no reset time pauses the lanes for, doubled on each
    /// repeat for the same task; the pause never passes `max_pause_minutes` (a value above it
    /// is used as `max_pause_minutes`).
    pub no_reset_pause_minutes: u32,
    pub max_attempts: u32,
    /// How many job-time-limit ends that made progress a task may have in a row before it is
    /// kept halted.
    pub max_limit_ends: u32,
    /// How many workflow give-backs in a row a task may have before it is kept halted.
    pub max_give_backs: u32,
    /// How many runs of a kind in a row may fail before any claim before the kind is held.
    pub max_failed_starts: u32,
    /// The expected minutes one unit of work takes; 0 turns the bound off. A lane starts no
    /// unit later than this many minutes before the job is cut.
    pub unit_minutes: u32,
    /// The expected minutes one unit of work takes, by lane kind; a kind written here uses its
    /// own number in place of `unit_minutes` (0 turns the bound off for that kind).
    pub unit_minutes_by_kind: BTreeMap<String, u32>,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            timer_minutes: 10,
            // GitHub-hosted jobs stop after 6 hours.
            provider_job_limit_minutes: 360,
            job_minutes: 330,
            verify_minutes: 60,
            dispatch_job_minutes: 15,
            stop_new_work_minutes: 210,
            push_interval_minutes: 15,
            progress_seconds: 300,
            unknown_run_grace_minutes: 60,
            start_grace_minutes: 10,
            queued_grace_minutes: 30,
            idle_exit_seconds: 120,
            max_pause_minutes: 360,
            no_reset_pause_minutes: 30,
            max_attempts: 3,
            max_limit_ends: 6,
            max_give_backs: 3,
            max_failed_starts: 3,
            unit_minutes: 0,
            unit_minutes_by_kind: BTreeMap::new(),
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

/// What a task does when its base branch fails its checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BaseFailures {
    /// Wait for a fix item on the base.
    #[default]
    Wait,
    /// Go on as if the base passed.
    Pass,
}

impl BaseFailures {
    /// The word the settings file uses.
    pub fn word(self) -> &'static str {
        match self {
            BaseFailures::Wait => "wait",
            BaseFailures::Pass => "pass",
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
    /// Whether failed runs are retried on a schedule; on unless the file sets `retries = false`,
    /// and only read while `enabled`.
    pub retries: bool,
    /// How many environment failures in a row stop a run for good; at least 1.
    pub environment_failures: u32,
    /// The wait before the first retry, in minutes; at least 5.
    pub retry_first_delay_minutes: u32,
    /// What each wait is multiplied by, 1 to 10.
    pub retry_factor: u32,
    /// How many scheduled retries one stop gets, 0 to 20; 0 means no schedule.
    pub retry_rounds: u32,
    /// Whether a new release of the tool retries a stopped run.
    pub retry_on_release: bool,
    /// Whether a changed definitions directory retries a stopped run.
    pub retry_on_definitions: bool,
    /// How many retries a change of release or definitions may start, 0 to 50.
    pub change_rounds: u32,
    /// The queue engine problems are filed in, if any.
    pub engine_queue: Option<String>,
    /// Whether a failed task is fixed on its task branch; only read while `enabled`.
    pub branch_fix: bool,
    /// Attempts of a fix item on its task branch before it exhausts, 1 to 10.
    pub branch_retries: u32,
    /// What a task does when its base fails: `wait` or `pass`.
    pub base_failures: BaseFailures,
    /// The longest a task waits for a base fix item, in hours, 1 to 72.
    pub base_wait_hours: u32,
    /// The size bound of each evidence file, in KiB, 1 to 256.
    pub evidence_file_kib: u32,
    /// The size bound of each evidence value, in KiB, 1 to 64 and at most `evidence_file_kib`.
    pub evidence_value_kib: u32,
}

/// The commit the dispatcher pass read definitions at and the tree id of its definitions
/// directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DefinitionsAt {
    pub commit: String,
    pub tree: String,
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
            retries: true,
            environment_failures: 5,
            retry_first_delay_minutes: 60,
            retry_factor: 2,
            retry_rounds: 4,
            retry_on_release: true,
            retry_on_definitions: true,
            change_rounds: 8,
            engine_queue: None,
            branch_fix: false,
            branch_retries: 3,
            base_failures: BaseFailures::Wait,
            base_wait_hours: 4,
            evidence_file_kib: 32,
            evidence_value_kib: 8,
        }
    }
}

impl SelfHealing {
    /// Self-healing on, filing in `queue`, every other setting at its default. For the tests
    /// of code that reads the table.
    pub fn on_for_tests(queue: &str) -> SelfHealing {
        SelfHealing {
            enabled: true,
            queue: Some(queue.to_string()),
            ..SelfHealing::default()
        }
    }

    /// The same settings with retries on, whatever they were. For tests.
    pub fn with_retries(self) -> SelfHealing {
        SelfHealing {
            retries: true,
            ..self
        }
    }

    /// The same settings with fixing on the task branch on, whatever they were. For tests: the
    /// file itself cannot turn it on yet.
    pub fn with_branch_fix(self) -> SelfHealing {
        SelfHealing {
            branch_fix: true,
            ..self
        }
    }

    /// Whether a failed task is fixed on its task branch: self-healing is on and so is the key.
    pub fn branch_fix_on(&self) -> bool {
        self.enabled && self.branch_fix
    }

    /// Whether failed runs are retried: self-healing is on and so are retries.
    pub fn retries_on(&self) -> bool {
        self.enabled && self.retries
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
pub(crate) struct KeyLines(BTreeMap<String, usize>);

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
    pub(crate) lines: KeyLines,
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

struct Reader {
    inner: bongos_definition_reader::Reader,
    positions: BTreeMap<String, usize>,
}

impl Reader {
    fn report(&mut self, line: usize, message: String) {
        self.inner.report(line, message);
    }

    fn check_keys(&mut self, table: &dyn TableLike, known: &[&str], place: &str) {
        self.inner.check_keys(table, known, place);
    }

    /// The table `name` of `parent`, if written; wrong type is reported.
    fn section<'t>(&mut self, parent: &'t dyn TableLike, name: &str) -> Option<&'t dyn TableLike> {
        let item = parent.get(name)?;
        let table = item.as_table_like();
        if table.is_none() {
            let line = self.inner.index.of(item.span());
            self.report(line, format!("wrong type: [{name}] must be a table"));
        }
        table
    }

    fn string(&mut self, path: &str, key: &str, item: &Item) -> Option<String> {
        let line = self.inner.index.of(item.span());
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
        let line = self.inner.index.of(item.span());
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
            let line = self.inner.index.of(item.span());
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
            let line = self.inner.index.of(item.span());
            self.positions.insert(path.to_string(), line);
            self.check_keys(table, &["min"], &format!("the share of {key}"));
            let Some(min) = table.get("min") else {
                self.report(line, format!("the share of {key} needs a \"min\""));
                return None;
            };
            let value = self.number(path, "min", min)?;
            if value == 0 {
                let line = self.inner.index.of(min.span());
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
        let line = self.inner.index.of(item.span());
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
        let index = bongos_definition_reader::LineIndex::new(text);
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
            inner: bongos_definition_reader::Reader::new(text),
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
                ("verify_minutes", &mut timing.verify_minutes),
                ("dispatch_job_minutes", &mut timing.dispatch_job_minutes),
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
                ("no_reset_pause_minutes", &mut timing.no_reset_pause_minutes),
                ("max_attempts", &mut timing.max_attempts),
                ("max_limit_ends", &mut timing.max_limit_ends),
                ("max_give_backs", &mut timing.max_give_backs),
                ("max_failed_starts", &mut timing.max_failed_starts),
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

        if let Some(table) = reader.section(root, "timing") {
            if let Some(kinds) = reader.section(table, "unit_minutes_by_kind") {
                for (name, item) in kinds.iter() {
                    let path = format!("timing.unit_minutes_by_kind.{name}");
                    if let Some(value) = reader.number(&path, name, item) {
                        settings
                            .timing
                            .unit_minutes_by_kind
                            .insert(name.to_string(), value);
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
            if let Some(item) = table.get("engine_queue") {
                healing.engine_queue =
                    reader.string("self_healing.engine_queue", "engine_queue", item);
            }
            for (key, slot) in [
                ("retries", &mut healing.retries),
                ("branch_fix", &mut healing.branch_fix),
                ("retry_on_release", &mut healing.retry_on_release),
                ("retry_on_definitions", &mut healing.retry_on_definitions),
            ] {
                if let Some(item) = table.get(key) {
                    let path = format!("self_healing.{key}");
                    if let Some(value) = reader.boolean(&path, key, item) {
                        *slot = value;
                    }
                }
            }
            if let Some(item) = table.get("base_failures") {
                if let Some(text) =
                    reader.string("self_healing.base_failures", "base_failures", item)
                {
                    match text.as_str() {
                        "wait" => healing.base_failures = BaseFailures::Wait,
                        "pass" => healing.base_failures = BaseFailures::Pass,
                        other => {
                            let line = index.of(item.span());
                            reader.report(
                                line,
                                format!(
                                    "base_failures must be \"wait\" or \"pass\", not \"{other}\""
                                ),
                            );
                        }
                    }
                }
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
                ("environment_failures", &mut healing.environment_failures),
                (
                    "retry_first_delay_minutes",
                    &mut healing.retry_first_delay_minutes,
                ),
                ("retry_factor", &mut healing.retry_factor),
                ("retry_rounds", &mut healing.retry_rounds),
                ("change_rounds", &mut healing.change_rounds),
                ("branch_retries", &mut healing.branch_retries),
                ("base_wait_hours", &mut healing.base_wait_hours),
                ("evidence_file_kib", &mut healing.evidence_file_kib),
                ("evidence_value_kib", &mut healing.evidence_value_kib),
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
        let mut diagnostics: Vec<Diagnostic> = std::mem::take(&mut reader.inner.messages)
            .into_iter()
            .map(|found| Diagnostic {
                line: found.line,
                message: found.message,
            })
            .collect();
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
            ("verify_minutes", timing.verify_minutes),
            ("dispatch_job_minutes", timing.dispatch_job_minutes),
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
            ("no_reset_pause_minutes", timing.no_reset_pause_minutes),
            ("max_attempts", timing.max_attempts),
            ("max_limit_ends", timing.max_limit_ends),
            ("max_give_backs", timing.max_give_backs),
            ("max_failed_starts", timing.max_failed_starts),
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
        if timing.verify_minutes > timing.provider_job_limit_minutes {
            problem(
                &["timing.verify_minutes", "timing.provider_job_limit_minutes"],
                format!(
                    "verify_minutes ({}) is above provider_job_limit_minutes ({})",
                    timing.verify_minutes, timing.provider_job_limit_minutes
                ),
            );
        }
        if timing.dispatch_job_minutes > timing.provider_job_limit_minutes {
            problem(
                &[
                    "timing.dispatch_job_minutes",
                    "timing.provider_job_limit_minutes",
                ],
                format!(
                    "dispatch_job_minutes ({}) is above provider_job_limit_minutes ({})",
                    timing.dispatch_job_minutes, timing.provider_job_limit_minutes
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

        for (name, minutes) in &timing.unit_minutes_by_kind {
            if *minutes > 0 && *minutes >= timing.job_minutes.saturating_sub(20) {
                problem(
                    &[&format!("timing.unit_minutes_by_kind.{name}")],
                    format!(
                        "unit_minutes_by_kind.{name} ({minutes}) must be below job_minutes ({}) minus 20",
                        timing.job_minutes
                    ),
                );
            }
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
        if healing.environment_failures < 1 {
            problem(
                &["self_healing.environment_failures"],
                "environment_failures is out of range: it must be at least 1".to_string(),
            );
        }
        if healing.retry_first_delay_minutes < 5 {
            problem(
                &["self_healing.retry_first_delay_minutes"],
                "retry_first_delay_minutes is out of range: it must be at least 5".to_string(),
            );
        }
        for (key, value, most) in [
            ("retry_factor", healing.retry_factor, 10),
            ("retry_rounds", healing.retry_rounds, 20),
            ("change_rounds", healing.change_rounds, 50),
        ] {
            let least = u32::from(key == "retry_factor");
            if value < least || value > most {
                problem(
                    &[&format!("self_healing.{key}")],
                    format!("{key} is out of range: it must be {least} to {most}"),
                );
            }
        }
        if healing.branch_fix {
            problem(
                &["self_healing.branch_fix"],
                "fixing on the task branch is not yet available in this release".to_string(),
            );
        }
        for (key, value, least, most) in [
            ("branch_retries", healing.branch_retries, 1, 10),
            ("base_wait_hours", healing.base_wait_hours, 1, 72),
            ("evidence_file_kib", healing.evidence_file_kib, 1, 256),
            ("evidence_value_kib", healing.evidence_value_kib, 1, 64),
        ] {
            if value < least || value > most {
                problem(
                    &[&format!("self_healing.{key}")],
                    format!("{key} is out of range: it must be {least} to {most}"),
                );
            }
        }
        if healing.evidence_value_kib > healing.evidence_file_kib {
            problem(
                &["self_healing.evidence_value_kib"],
                format!(
                    "evidence_value_kib ({}) is above evidence_file_kib ({})",
                    healing.evidence_value_kib, healing.evidence_file_kib
                ),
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
#[path = "settings_tests.rs"]
mod tests;
