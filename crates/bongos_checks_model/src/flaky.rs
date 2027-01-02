//! The flaky test registry: the file `checks/flaky.toml` (relative to `definitions/`) that names
//! the tests known to fail without a cause in the code, and the signature of a test. Parsing keeps
//! the line of every entry so a problem can be shown where it is.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use toml::Spanned;

use crate::decl::{Finding, FlakyPolicy, line_of};
use crate::evidence::EvidenceRecord;
use crate::verdict::Verdict;

/// The registry file, relative to `definitions/`.
pub const REGISTRY_PATH: &str = "checks/flaky.toml";
const REGISTRY_FILE: &str = REGISTRY_PATH;

const TOP_KEYS: &[&str] = &["version", "registry", "test"];
const REGISTRY_KEYS: &[&str] = &["queue"];
const ENTRY_KEYS: &[&str] = &["check", "key", "group", "first_seen", "evidence", "item"];

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Registry {
    pub queue: String,
    pub tests: Vec<Entry>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Entry {
    pub check: String,
    pub key: String,
    pub group: Option<String>,
    pub first_seen: Option<String>,
    pub evidence: Vec<String>,
    pub item: Option<String>,
    /// The platform the entry is for; the registry file names none, so it is the default.
    pub platform: Platform,
    /// The line of the entry's table in the file.
    pub line: usize,
}

impl Registry {
    /// The entry for exactly this check and key on this platform: byte-equal, with no trimming,
    /// case folding, prefix match or other normalization. An entry of another platform is ignored.
    pub fn lookup(&self, id: &FlakeId, platform: Platform) -> Option<&Entry> {
        self.tests.iter().find(|entry| {
            entry.platform == platform && entry.check == id.check && entry.key == id.key
        })
    }

    /// `"flaky-"` and the first 16 hex digits of the SHA-256 of the check, a 0 byte and the key.
    /// The default platform adds nothing to the hash, so its signature is the one always written.
    pub fn signature(id: &FlakeId, platform: Platform) -> String {
        let mut hasher = Sha256::new();
        hasher.update(id.check.as_bytes());
        hasher.update([0u8]);
        hasher.update(id.key.as_bytes());
        if !platform.is_default() {
            hasher.update([0u8]);
            hasher.update(platform.label().as_bytes());
        }
        let digest = hasher.finalize();
        let mut out = String::from("flaky-");
        for byte in digest.iter().take(8) {
            out.push_str(&format!("{byte:02x}"));
        }
        out
    }
}

#[derive(Deserialize)]
struct Raw {
    version: Option<i64>,
    registry: Option<Spanned<toml::Table>>,
    #[serde(default)]
    test: Vec<Spanned<toml::Table>>,
}

fn error(line: usize, message: impl Into<String>) -> Finding {
    Finding::error(REGISTRY_FILE, Some(line), None, message)
}

/// The line of `key` in the text from `start` on, or the line of `start`.
fn key_line(text: &str, start: usize, key: &str) -> usize {
    let start = start.min(text.len());
    let mut offset = start;
    for line in text[start..].split_inclusive('\n') {
        let trimmed = line.trim_start();
        if let Some(rest) = trimmed.strip_prefix(key)
            && rest.trim_start().starts_with('=')
        {
            return line_of(text, offset);
        }
        offset += line.len();
    }
    line_of(text, start)
}

/// Parses the text of the registry file. A file that is not TOML gives an empty registry and one
/// finding; other problems give findings and keep what is valid.
pub fn parse(text: &str) -> (Registry, Vec<Finding>) {
    let raw: Raw = match toml::from_str(text) {
        Ok(raw) => raw,
        Err(err) => {
            let line = err.span().map_or(1, |span| line_of(text, span.start));
            return (
                Registry::default(),
                vec![error(line, err.message().to_string())],
            );
        }
    };
    let mut findings = Vec::new();
    let mut registry = Registry::default();

    if let Ok(top) = toml::from_str::<toml::Table>(text) {
        for key in top.keys().filter(|k| !TOP_KEYS.contains(&k.as_str())) {
            findings.push(error(
                key_line(text, 0, key),
                format!("unknown key `{key}`"),
            ));
        }
    }
    if raw.version != Some(1) {
        let line = key_line(text, 0, "version");
        let found = raw.version.map_or("none".to_string(), |v| v.to_string());
        findings.push(error(line, format!("version must be 1, found {found}")));
    }
    match &raw.registry {
        Some(spanned) => {
            let line = line_of(text, spanned.span().start);
            for key in spanned
                .get_ref()
                .keys()
                .filter(|k| !REGISTRY_KEYS.contains(&k.as_str()))
            {
                findings.push(error(
                    key_line(text, spanned.span().start, key),
                    format!("unknown key `{key}` in [registry]"),
                ));
            }
            match spanned.get_ref().get("queue").and_then(|v| v.as_str()) {
                Some(queue) if !queue.is_empty() => registry.queue = queue.to_string(),
                _ => findings.push(error(line, "[registry] needs a queue")),
            }
        }
        None => findings.push(error(1, "missing [registry] queue")),
    }

    let mut seen = BTreeSet::new();
    for spanned in &raw.test {
        let start = spanned.span().start;
        let line = line_of(text, start);
        let table = spanned.get_ref();
        let mut ok = true;
        for key in table.keys().filter(|k| !ENTRY_KEYS.contains(&k.as_str())) {
            findings.push(error(
                key_line(text, start, key),
                format!("unknown key `{key}` in [[test]]"),
            ));
            ok = false;
        }
        let string = |name: &str, findings: &mut Vec<Finding>, ok: &mut bool| match table.get(name)
        {
            None => None,
            Some(value) => match value.as_str() {
                Some(s) => Some(s.to_string()),
                None => {
                    findings.push(error(
                        key_line(text, start, name),
                        format!("`{name}` must be a string"),
                    ));
                    *ok = false;
                    None
                }
            },
        };
        let check = string("check", &mut findings, &mut ok);
        let key = string("key", &mut findings, &mut ok);
        let group = string("group", &mut findings, &mut ok);
        let first_seen = string("first_seen", &mut findings, &mut ok);
        let item = string("item", &mut findings, &mut ok);
        let mut evidence = Vec::new();
        match table.get("evidence") {
            None => {}
            Some(toml::Value::Array(values)) => {
                for value in values {
                    match value.as_str() {
                        Some(s) => evidence.push(s.to_string()),
                        None => {
                            findings.push(error(
                                key_line(text, start, "evidence"),
                                "`evidence` must be an array of strings",
                            ));
                            ok = false;
                            break;
                        }
                    }
                }
            }
            Some(_) => {
                findings.push(error(
                    key_line(text, start, "evidence"),
                    "`evidence` must be an array of strings",
                ));
                ok = false;
            }
        }
        for (name, value) in [("check", &check), ("key", &key)] {
            match value {
                None if table.get(name).is_none() => {
                    findings.push(error(line, format!("[[test]] needs a `{name}`")));
                    ok = false;
                }
                Some(v) if v.is_empty() => {
                    findings.push(error(
                        key_line(text, start, name),
                        format!("`{name}` is empty"),
                    ));
                    ok = false;
                }
                Some(v) if v.contains('\n') || v.contains('\r') => {
                    findings.push(error(
                        key_line(text, start, name),
                        format!("`{name}` contains a line break"),
                    ));
                    ok = false;
                }
                _ => {}
            }
        }
        let (Some(check), Some(key)) = (check, key) else {
            continue;
        };
        if !ok {
            continue;
        }
        if !seen.insert((check.clone(), key.clone())) {
            findings.push(error(
                line,
                format!("duplicate entry for check `{check}` and key `{key}`"),
            ));
            continue;
        }
        registry.tests.push(Entry {
            check,
            key,
            group,
            first_seen,
            evidence,
            item,
            platform: Platform::default(),
            line,
        });
    }
    (registry, findings)
}

/// What the reruns decided about one failing test.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum TestVerdict {
    /// Registered, every tip rerun passed; the ids of the rerun records.
    Known { reruns: Vec<String> },
    /// Registered, and the policy does not rerun registered tests.
    KnownNotRerun,
    /// Not registered; passed at the tip and at the base commit (record ids).
    FirstTime { tip: Vec<String>, base: Vec<String> },
    /// A tip rerun failed on this test and a base rerun passed (or none ran); the id of the
    /// failed tip record.
    Regression { rerun: String },
    /// Failed at every tip rerun and every base rerun (each base record naming the test), so
    /// not this branch's regression; the record ids.
    FailsAtBase { tip: Vec<String>, base: Vec<String> },
    /// Mixed, inconclusive, or the base budget was reached.
    Unclassified { why: String },
    /// Past the first-time cap, or over the rate threshold.
    NotAccepted { why: String },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TestOutcome {
    pub check: String,
    pub key: String,
    pub signature: String,
    pub verdict: TestVerdict,
}

/// The outcome of the reruns of one failed run of a check.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlakyOutcome {
    pub pin_commit: String,
    pub tests: Vec<TestOutcome>,
    /// Why the reruns did not happen, when they did not.
    pub skipped: Option<String>,
}

impl FlakyOutcome {
    /// True when every key of `failing` has a Known, KnownNotRerun, FirstTime or FailsAtBase
    /// outcome.
    pub fn clears(&self, failing: &[String]) -> bool {
        failing.iter().all(|key| {
            self.tests.iter().any(|test| {
                test.key == *key
                    && matches!(
                        test.verdict,
                        TestVerdict::Known { .. }
                            | TestVerdict::KnownNotRerun
                            | TestVerdict::FirstTime { .. }
                            | TestVerdict::FailsAtBase { .. }
                    )
            })
        })
    }

    /// True when any test is a Regression, Unclassified or NotAccepted.
    pub fn blocks_accepting(&self) -> bool {
        self.tests.iter().any(|test| {
            matches!(
                test.verdict,
                TestVerdict::Regression { .. }
                    | TestVerdict::Unclassified { .. }
                    | TestVerdict::NotAccepted { .. }
            )
        })
    }

    /// The short note for a passing run, such as `pass, 3 flaky (2 rerun and passed, 1 first
    /// time)`. Empty when no test was flaky.
    pub fn note(&self) -> String {
        self.note_worded("first time")
    }

    /// [`Self::note`] for a cleared slice of a parameterized run, whose first-time flakes are
    /// filed as a whole run's are: such as `pass, 1 flaky (first-time flake, filed)`.
    pub fn slice_note(&self) -> String {
        self.note_worded("first-time flake, filed")
    }

    /// The note, with `first_time` naming the first-time flakes.
    fn note_worded(&self, first_time: &str) -> String {
        let count = |wanted: fn(&TestVerdict) -> bool| {
            self.tests
                .iter()
                .filter(|test| wanted(&test.verdict))
                .count()
        };
        let rerun = count(|v| matches!(v, TestVerdict::Known { .. }));
        let first = count(|v| matches!(v, TestVerdict::FirstTime { .. }));
        let not_rerun = count(|v| matches!(v, TestVerdict::KnownNotRerun));
        let at_base = count(|v| matches!(v, TestVerdict::FailsAtBase { .. }));
        let total = rerun + first + not_rerun + at_base;
        if total == 0 {
            return String::new();
        }
        let kinds: Vec<(usize, &str)> = [
            (rerun, "rerun and passed"),
            (first, first_time),
            (not_rerun, "not rerun"),
            (at_base, "fails at base"),
        ]
        .into_iter()
        .filter(|(n, _)| *n > 0)
        .collect();
        // One kind alone is named without its count, as the total already says it.
        let parts: Vec<String> = match kinds.as_slice() {
            [(_, what)] => vec![(*what).to_string()],
            _ => kinds
                .iter()
                .map(|(n, what)| format!("{n} {what}"))
                .collect(),
        };
        format!("pass, {total} flaky ({})", parts.join(", "))
    }
}

/// The result of one rerun for one test.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum RerunResult {
    Pass,
    Fail,
    Inconclusive,
}

impl RerunResult {
    /// Pass when the record passed; Fail when it failed and names `key` (or names nothing);
    /// anything else is Inconclusive. Never reads output text.
    pub fn of(record: &EvidenceRecord, key: &str) -> RerunResult {
        match &record.verdict {
            Verdict::Pass => RerunResult::Pass,
            Verdict::Fail
                if record.failing.is_empty() || record.failing.iter().any(|k| k == key) =>
            {
                RerunResult::Fail
            }
            _ => RerunResult::Inconclusive,
        }
    }
}

/// One rerun: the id of its evidence record and what it showed for the test.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rerun {
    pub id: String,
    pub result: RerunResult,
}

/// The flake history of registered tests on the default platform: each test's [`FlakeId`] to the
/// outcomes of its past runs, newest last, true when the test flaked. What is stored and frozen
/// stays keyed by the test's signature ([`Registry::signature`] of the id on the default
/// platform); this map is only the in-memory form.
pub type FlakeHistory = BTreeMap<FlakeId, Vec<bool>>;

/// Where a registered test's fix queue item stands, as the list shows it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ItemStatus {
    Open,
    Claimed,
    Done,
    Exhausted,
    Closed,
    Missing,
}

impl ItemStatus {
    pub fn label(self) -> &'static str {
        match self {
            ItemStatus::Open => "open",
            ItemStatus::Claimed => "claimed",
            ItemStatus::Done => "done",
            ItemStatus::Exhausted => "exhausted",
            ItemStatus::Closed => "closed",
            ItemStatus::Missing => "missing",
        }
    }
}

/// One line of the flaky test list: a registry entry with its item and recent flakes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct FlakyRow {
    pub check: String,
    pub key: String,
    pub group: Option<String>,
    pub signature: String,
    pub first_seen: Option<String>,
    /// Runs among the recent ones in which the test flaked.
    pub flaked: u32,
    /// How many recent runs the history holds.
    pub runs: u32,
    /// The fix queue item the entry names.
    pub item: Option<String>,
    /// The item's state; `None` when the entry names no item or its state is not known.
    pub state: Option<ItemStatus>,
}

impl FlakyRow {
    /// The recent flakes as text, such as `4 of 20`.
    pub fn recent(&self) -> String {
        format!("{} of {}", self.flaked, self.runs)
    }
}

/// The rows of the flaky test list, one per registry entry, ordered by check and then key.
/// `items` is keyed by test signature and holds the state of the item of each entry; `histories`
/// holds the flake outcomes of each test, newest last, `true` for a flake. An entry absent
/// from `items` has no known state; one absent from `histories` has no runs. Pure.
pub fn rows(
    registry: &Registry,
    items: &BTreeMap<String, ItemStatus>,
    histories: &FlakeHistory,
) -> Vec<FlakyRow> {
    let mut rows: Vec<FlakyRow> = registry
        .tests
        .iter()
        .map(|entry| {
            let id = FlakeId::new(&entry.check, &entry.key);
            let signature = Registry::signature(&id, Platform::default());
            let history = histories.get(&id).map_or(&[][..], Vec::as_slice);
            FlakyRow {
                check: entry.check.clone(),
                key: entry.key.clone(),
                group: entry.group.clone(),
                first_seen: entry.first_seen.clone(),
                flaked: history.iter().filter(|flaked| **flaked).count() as u32,
                runs: history.len() as u32,
                item: entry.item.clone(),
                state: entry
                    .item
                    .as_ref()
                    .and_then(|_| items.get(&signature).copied()),
                signature,
            }
        })
        .collect();
    rows.sort_by(|a, b| (&a.check, &a.key).cmp(&(&b.check, &b.key)));
    rows
}

/// True when the last `rate_window` entries hold strictly more than `rate_percent` percent
/// flakes. A shorter history is never over.
pub fn over_threshold(history: &[bool], policy: &FlakyPolicy) -> bool {
    let window = policy.rate_window as usize;
    if window == 0 || history.len() < window {
        return false;
    }
    let flaked = history[history.len() - window..]
        .iter()
        .filter(|flaked| **flaked)
        .count() as u64;
    flaked * 100 > u64::from(policy.rate_percent) * window as u64
}

pub struct ClassifyInput<'a> {
    pub check: &'a str,
    pub pin_commit: &'a str,
    /// The failing keys of the run, in order.
    pub failing: &'a [String],
    pub registry: &'a Registry,
    pub policy: &'a FlakyPolicy,
    pub history: &'a FlakeHistory,
    /// The tip reruns per key.
    pub tip: &'a BTreeMap<String, Vec<Rerun>>,
    /// The base reruns per key, or why they could not run (such as the budget).
    pub base: &'a BTreeMap<String, Result<Vec<Rerun>, String>>,
    /// The branch's changed files, repo-relative; None when unknown.
    pub changed: Option<&'a [String]>,
}

/// Why an unregistered failing test is not cleared as a first-time flake.
pub const CHANGED_BY_BRANCH: &str = "test changed by the branch";

/// Whether the file of the test `key` is among the `changed` paths.
///
/// The key is split on spaces, `::`, `.` and `#`. The trailing segments may be an inline module
/// and the test function, so every prefix of the segments is tried as the module path; the path matches
/// when its last segment is the file stem (the directory for `mod`, `lib` and `main`) and the
/// earlier segments appear in order among the path's components. It errs toward matching.
pub fn changed_by_branch(key: &str, changed: &[String]) -> bool {
    let segments: Vec<&str> = key
        .split(|c| matches!(c, ' ' | ':' | '.' | '#'))
        .filter(|s| !s.is_empty())
        .collect();
    if segments.is_empty() {
        return false;
    }
    // Every prefix may be the module path: the rest is an inline module and the test function.
    let candidates: Vec<&[&str]> = (1..=segments.len()).map(|n| &segments[..n]).collect();
    changed.iter().any(|path| {
        let mut parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
        if let Some(last) = parts.last_mut() {
            *last = last.rsplit_once('.').map_or(*last, |(stem, _)| stem);
        }
        while parts.len() > 1 && matches!(parts.last(), Some(&"mod" | &"lib" | &"main")) {
            parts.pop();
        }
        let Some(stem) = parts.last() else {
            return false;
        };
        candidates.iter().any(|module| {
            let Some((last, earlier)) = module.split_last() else {
                return false;
            };
            if last != stem {
                return false;
            }
            let mut rest = parts[..parts.len() - 1].iter();
            earlier
                .iter()
                .all(|segment| rest.any(|part| part == segment))
        })
    })
}

/// What the engine still has to run for one key.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RerunPlan {
    /// Tip reruns still to run.
    pub tip: u32,
    /// Base reruns still to run: once the tip reruns are complete and all passed, or once a tip
    /// rerun failed.
    pub base: u32,
}

pub struct PlanInput<'a> {
    pub check: &'a str,
    pub failing: &'a [String],
    pub registry: &'a Registry,
    pub policy: &'a FlakyPolicy,
    pub history: &'a FlakeHistory,
    /// The tip reruns done so far per key.
    pub tip: &'a BTreeMap<String, Vec<Rerun>>,
    /// The base reruns done so far per key.
    pub base: &'a BTreeMap<String, Vec<Rerun>>,
}

/// Whether the test is registered, its id and its signature.
fn registered_signature(registry: &Registry, check: &str, key: &str) -> (bool, FlakeId, String) {
    let id = FlakeId::new(check, key);
    match registry.lookup(&id, Platform::default()) {
        Some(entry) => {
            let signature = Registry::signature(&id, entry.platform);
            (true, id, signature)
        }
        None => {
            let signature = Registry::signature(&id, Platform::default());
            (false, id, signature)
        }
    }
}

fn is_over(history: &FlakeHistory, id: &FlakeId, policy: &FlakyPolicy) -> bool {
    history
        .get(id)
        .is_some_and(|past| over_threshold(past, policy))
}

fn unregistered_count(registry: &Registry, check: &str, failing: &[String]) -> usize {
    failing
        .iter()
        .filter(|key| {
            registry
                .lookup(&FlakeId::new(check, key), Platform::default())
                .is_none()
        })
        .count()
}

fn remaining(wanted: u32, done: &[Rerun]) -> u32 {
    remaining_while(wanted, done, RerunResult::Pass)
}

/// The reruns left of `wanted` while every one `done` so far had the result `keep`.
fn remaining_while(wanted: u32, done: &[Rerun], keep: RerunResult) -> u32 {
    if done.iter().any(|rerun| rerun.result != keep) {
        return 0;
    }
    wanted.saturating_sub(done.len() as u32)
}

/// The reruns still needed per failing key, from the same rules as [`classify`]: a test already
/// decided (a rerun that did not pass, a registered test that is not rerun or is over the
/// threshold, an unregistered test when more than `first_time_cap` of them failed) needs no more
/// tip reruns. A test whose tip rerun failed is rerun at the base until a base rerun does not
/// fail, whether registered or not; a test not in the registry whose tip reruns all passed is
/// rerun at the base, within the cap, until a base rerun does not pass.
pub fn plan_reruns(input: &PlanInput) -> BTreeMap<String, RerunPlan> {
    let policy = input.policy;
    let over_cap = unregistered_count(input.registry, input.check, input.failing)
        > policy.first_time_cap as usize;
    let none: Vec<Rerun> = Vec::new();
    let mut plans = BTreeMap::new();
    for key in input.failing {
        let (registered, id, _) = registered_signature(input.registry, input.check, key);
        let mut plan = RerunPlan::default();
        let skip = registered && (!policy.rerun_registered || is_over(input.history, &id, policy));
        if !skip {
            let tip = input.tip.get(key).unwrap_or(&none);
            plan.tip = remaining(policy.tip_reruns, tip);
            let tip_passed = plan.tip == 0
                && !tip.is_empty()
                && tip.iter().all(|r| r.result == RerunResult::Pass);
            if tip.iter().any(|r| r.result == RerunResult::Fail) {
                plan.base = remaining_while(
                    policy.base_reruns,
                    input.base.get(key).unwrap_or(&none),
                    RerunResult::Fail,
                );
            } else if !registered && !over_cap && tip_passed {
                plan.base = remaining(policy.base_reruns, input.base.get(key).unwrap_or(&none));
            }
        }
        plans.insert(key.clone(), plan);
    }
    plans
}

fn ids(reruns: &[Rerun]) -> Vec<String> {
    reruns.iter().map(|rerun| rerun.id.clone()).collect()
}

fn all_pass(reruns: &[Rerun]) -> bool {
    !reruns.is_empty() && reruns.iter().all(|rerun| rerun.result == RerunResult::Pass)
}

fn unclassified(why: impl Into<String>) -> TestVerdict {
    TestVerdict::Unclassified { why: why.into() }
}

/// Why a set of reruns is not all passes: a short reason for the first problem.
fn why_not_pass(reruns: &[Rerun], place: &str) -> String {
    if reruns.is_empty() {
        format!("no {place} rerun result")
    } else {
        format!("{place} rerun was inconclusive")
    }
}

/// Decides every failing test of a run from its reruns. Pure.
pub fn classify(input: ClassifyInput) -> FlakyOutcome {
    let policy = input.policy;
    let over_cap = unregistered_count(input.registry, input.check, input.failing)
        > policy.first_time_cap as usize;
    let unregistered = unregistered_count(input.registry, input.check, input.failing);
    let cap_text = format!(
        "{unregistered} tests not in the registry failed; at most {} first-time flakes are accepted per run",
        policy.first_time_cap
    );
    let none: Vec<Rerun> = Vec::new();
    let mut tests = Vec::new();
    for key in input.failing {
        let (registered, id, sig) = registered_signature(input.registry, input.check, key);
        let tip = input.tip.get(key).unwrap_or(&none);
        let verdict = if registered && is_over(input.history, &id, policy) {
            TestVerdict::NotAccepted {
                why: "flaking too often to hide".to_string(),
            }
        } else if registered && !policy.rerun_registered {
            TestVerdict::KnownNotRerun
        } else if let Some(failed) = tip.iter().find(|r| r.result == RerunResult::Fail) {
            let regression = TestVerdict::Regression {
                rerun: failed.id.clone(),
            };
            match input.base.get(key) {
                None => regression,
                Some(Err(why)) => unclassified(why.clone()),
                Some(Ok(base)) if base.iter().any(|r| r.result == RerunResult::Pass) => regression,
                Some(Ok(base))
                    if !base.is_empty() && base.iter().all(|r| r.result == RerunResult::Fail) =>
                {
                    TestVerdict::FailsAtBase {
                        tip: ids(tip),
                        base: ids(base),
                    }
                }
                Some(Ok(base)) => {
                    unclassified(format!("failed at the tip, {}", why_not_pass(base, "base")))
                }
            }
        } else if registered {
            if all_pass(tip) {
                TestVerdict::Known { reruns: ids(tip) }
            } else {
                unclassified(why_not_pass(tip, "tip"))
            }
        } else if over_cap {
            TestVerdict::NotAccepted {
                why: cap_text.clone(),
            }
        } else if !all_pass(tip) {
            unclassified(why_not_pass(tip, "tip"))
        } else if input
            .changed
            .is_some_and(|changed| changed_by_branch(key, changed))
        {
            unclassified(CHANGED_BY_BRANCH)
        } else {
            match input.base.get(key) {
                None => unclassified("no base rerun result"),
                Some(Err(why)) => unclassified(why.clone()),
                Some(Ok(base)) if base.iter().any(|r| r.result == RerunResult::Fail) => {
                    unclassified("passed at the tip, failed at the base commit")
                }
                Some(Ok(base)) if !all_pass(base) => unclassified(why_not_pass(base, "base")),
                Some(Ok(base)) => TestVerdict::FirstTime {
                    tip: ids(tip),
                    base: ids(base),
                },
            }
        };
        tests.push(TestOutcome {
            check: input.check.to_string(),
            key: key.clone(),
            signature: sig,
            verdict,
        });
    }
    FlakyOutcome {
        pin_commit: input.pin_commit.to_string(),
        tests,
        skipped: None,
    }
}

/// The slice of a project run a sighting was seen in: the fan a re-cut slice belongs to and the
/// test key the slice held.
///
/// `fan` is the sighting's `StartedBy::Run.node_key` (`node#pass`, with one `[fan=index]` per fan
/// level before the `#`, as in `review[plan=0][items=2]#1`) with its branch part dropped, so
/// `review#1`: the bare node key every slice of one fan shares.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SliceOf {
    pub fan: String,
    pub key: String,
}

/// The node key `node_key` (as [`SliceOf`] describes) without its branch part, and whether it had
/// one.
pub fn bare_node_key(node_key: &str) -> (String, bool) {
    match (node_key.find('['), node_key.rfind('#')) {
        (Some(open), Some(pass)) if open < pass => {
            (format!("{}{}", &node_key[..open], &node_key[pass..]), true)
        }
        _ => (node_key.to_string(), false),
    }
}

/// The project runs a fix item's test is watched through: the runs after `since` that pass the
/// test again, counted toward closing the item.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WatchRow {
    /// The fix queue item the watch closes.
    pub item: String,
    /// The attempts of the item when the watch started.
    pub attempts: u32,
    pub check: String,
    /// `Some` for a watch of slices of a fan, `None` for one of whole runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slice: Option<SliceOf>,
    /// The id of the newest record when the watch started; only later records count.
    pub since: String,
    /// The ids of the records that counted.
    #[serde(default)]
    pub passes: Vec<String>,
}

/// Whether `record` counts as one pass of `key` toward `watch`: a finished-for-this-test pass of a
/// record [`watch_result`] matches.
pub fn watch_pass(watch: &WatchRow, record: &EvidenceRecord, key: &str) -> bool {
    watch_result(watch, record, key) == Some(RerunResult::Pass)
}

/// What `record` showed for `key` when `watch` watches it, `None` when it does not: a project run
/// after `since`, of the same check on the tip tree, not a flaky rerun; for a slice watch a slice
/// of the same fan that holds `key` (its other items are free), for a whole-run watch a whole run.
pub fn watch_result(watch: &WatchRow, record: &EvidenceRecord, key: &str) -> Option<RerunResult> {
    if record.project_run.is_none()
        || record.id.as_str() <= watch.since.as_str()
        || record.check != watch.check
        || record.tree != crate::evidence::TreeKind::Tip
    {
        return None;
    }
    if record
        .variant
        .params
        .as_ref()
        .is_some_and(|params| params.flaky_rerun)
    {
        return None;
    }
    let slice = match &record.started_by {
        crate::evidence::StartedBy::Run { node_key, .. } => {
            let (fan, sliced) = bare_node_key(node_key);
            sliced.then_some(fan)
        }
        _ => None,
    };
    let fits = match (&watch.slice, slice) {
        (Some(want), Some(fan)) => {
            want.fan == fan
                && record
                    .variant
                    .params
                    .as_ref()
                    .is_some_and(|params| params.items.iter().any(|item| item == key))
        }
        (None, None) => true,
        _ => false,
    };
    fits.then(|| RerunResult::of(record, key))
}

/// The identity of a flaky test: the check that runs it and the test's key within that check.
/// This is the pair a registry entry and a signature are made from.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct FlakeId {
    /// The check that runs the test.
    pub check: String,
    /// The test's key within the check.
    pub key: String,
}

/// The platform a flaky test was seen on. Only the one platform exists today; it is the default,
/// so a record that names no platform reads as this one.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Platform {
    /// Linux on x86-64.
    #[default]
    #[serde(rename = "linux-x86_64")]
    LinuxX86_64,
    /// A platform no entry is for, so a test can tell one platform's entry from another's.
    #[cfg(any(test, feature = "test-support"))]
    #[serde(rename = "test-other")]
    TestOther,
}

impl FlakeId {
    pub fn new(check: impl AsRef<str>, key: impl AsRef<str>) -> Self {
        FlakeId {
            check: check.as_ref().to_owned(),
            key: key.as_ref().to_owned(),
        }
    }
}

impl Platform {
    /// Whether this is the default platform; for `skip_serializing_if`, so the default is left
    /// out of what is written.
    pub fn is_default(&self) -> bool {
        *self == Platform::default()
    }

    /// The platform's stable name, the one it is written as.
    pub fn label(self) -> &'static str {
        match self {
            Platform::LinuxX86_64 => "linux-x86_64",
            #[cfg(any(test, feature = "test-support"))]
            Platform::TestOther => "test-other",
        }
    }
}
