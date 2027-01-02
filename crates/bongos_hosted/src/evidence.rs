//! The evidence record of a hosted run's stop, and when it is written.
//!
//! A hosted run that stops leaves `hosted/evidence-<run id>` behind, so whoever answers the stop
//! (a heal run, a person) sees what the run saw without the machine it ran on. This module holds
//! the pure part:
//!
//! - [`build`] renders the record from a plain [`EvidenceInput`]: the run's facts (run id,
//!   workflow, task, failure reason and class, failed node, stop item, the text of its
//!   `run.toml`, the failing tests of its checks nodes) and the newest lines of its
//!   `events.jsonl` that fit `evidence_max_kib`. The oldest events are dropped first;
//!   `events_dropped` says how many (0 when none) and a comment line in `events` marks the gap.
//!   When the facts alone pass the cap, they are cut (at char boundaries, in a fixed order, the
//!   failing tests last) and `truncated` names the fields that were cut.
//! - [`Scrub`] runs last, over every string of the rendered record: each secret value the job
//!   holds reads `<secret>`, also in its TOML-escaped and JSON-escaped forms, and, when the
//!   hosted settings name a `workflow_host`, every private repository (the project repository
//!   and every code repository other than the host) reads `<repository N>` by its key, its
//!   `owner/name` slug, its bare name and its URL, matched ASCII case-insensitively; a key or
//!   bare name only as a whole token, so a short key never garbles a longer word.
//! - [`EvidenceWriter`] decides when to write: only with a live or just-ended run, only when the
//!   record changed since the last successful write, at most every `evidence_every_minutes`
//!   (unless forced, at give-back), and never two writes at once.
//! - [`evidence_name`]: the name of the record under `hosted/`.

use crate::progress::WriteResult;
use crate::scrub::toml_escape;
pub use crate::scrub::{SECRET, Scrub};
use bongos_hosted_model::healing::{ITEM_TESTS_CAP, TEST_LINE_CHARS};

/// The start of the name of an evidence record, `evidence-<run id>`, under `hosted/`.
pub const EVIDENCE_PREFIX: &str = "evidence-";

/// How old, in seconds, an evidence record may be before the health pass deletes it (3 days).
pub const EVIDENCE_MAX_AGE_SECS: u64 = 3 * 24 * 60 * 60;

/// How many evidence records the health pass keeps, the newest; the rest are deleted.
pub const EVIDENCE_KEPT: usize = 200;

/// The name, under `hosted/`, of the evidence record of the hosted run `run_id`. The name is a
/// valid record segment whatever the id holds: a slash, whitespace or a control character reads
/// `_`, and so does a `.` right after another `.`. A run id without those (every id the engine
/// makes) gives `evidence-<run id>` unchanged, like the run's cancel record.
pub fn evidence_name(run_id: &str) -> String {
    let mut name = String::from(EVIDENCE_PREFIX);
    for c in run_id.chars() {
        let unsafe_char =
            c == '/' || c.is_whitespace() || c.is_control() || (c == '.' && name.ends_with('.'));
        name.push(if unsafe_char { '_' } else { c });
    }
    name
}

/// Whether `run_id` is one whose record name [`evidence_name`] keeps as it is: not empty, with no
/// slash, whitespace or control character, and no `..`. A refused id names no record to read.
pub fn check_run_id(run_id: &str) -> Result<(), String> {
    if run_id.is_empty() {
        return Err("the run id is empty".to_string());
    }
    if evidence_name(run_id) != format!("{EVIDENCE_PREFIX}{run_id}") {
        return Err(format!("{run_id:?} is not a run id"));
    }
    Ok(())
}

/// What the host reads of a stopped run. An empty field is unknown.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EvidenceInput {
    pub run: String,
    pub workflow: String,
    pub task: String,
    /// The failure reason, as a word.
    pub reason: String,
    /// The failure class, as a word.
    pub class: String,
    /// The key of the node that failed.
    pub failed_node: String,
    /// The stop-list item the run met.
    pub stop_item: String,
    /// The text of the run's `run.toml`, as read.
    pub run_toml: String,
    /// The lines of the run's `events.jsonl`, oldest first, each without its newline. Blank
    /// lines are not events and are left out.
    pub events: Vec<String>,
    /// The failing test lines of the run's checks nodes, one each (empty with
    /// `github_lanes.run_reporting` off). The record lists them as `failing_tests`, capped like a
    /// filed item's, with `failing_tests_more` for the lines left out; with none it has neither.
    pub failing_tests: Vec<String>,
    /// When the record was first made, in Unix seconds; the health pass ages the record by it.
    /// 0 is unknown, and the record then has no `created` line.
    pub created: u64,
}

/// The fact fields in the order the record lists them.
const FACTS: [&str; 8] = [
    "run",
    "workflow",
    "task",
    "reason",
    "class",
    "failed_node",
    "stop_item",
    "run_toml",
];

/// The order in which facts are cut when they alone pass the cap: the bulkiest and least needed
/// first, the run id last.
const CUT_ORDER: [usize; 8] = [7, 3, 5, 6, 2, 1, 4, 0];

/// The key of the failing test lines, cut after every fact.
const TESTS_KEY: &str = "failing_tests";

impl EvidenceInput {
    fn facts(&self) -> [&str; 8] {
        [
            &self.run,
            &self.workflow,
            &self.task,
            &self.reason,
            &self.class,
            &self.failed_node,
            &self.stop_item,
            &self.run_toml,
        ]
    }
}

/// The failing test lines a record keeps: the first [`ITEM_TESTS_CAP`], each cut at
/// [`TEST_LINE_CHARS`] characters (never inside a replaced value) with `...` after the cut, and
/// how many were left out, as [`bongos_hosted_model::healing::cap_tests`] keeps them for an item.
fn capped_tests(scrub: &Scrub, lines: &[String]) -> (Vec<String>, u32) {
    let mut kept = Vec::new();
    let mut more = 0u32;
    for line in lines {
        if kept.len() == ITEM_TESTS_CAP {
            more = more.saturating_add(1);
            continue;
        }
        kept.push(match line.char_indices().nth(TEST_LINE_CHARS) {
            Some((at, _)) => format!("{}...", cut(scrub, line, at)),
            None => line.clone(),
        });
    }
    (kept, more)
}

/// The record before the scrub.
fn render(
    created: u64,
    facts: &[&str; 8],
    tests: &[&str],
    tests_more: u32,
    truncated: &[&str],
    events: &[&str],
    dropped: usize,
) -> String {
    let mut out = String::new();
    for (key, value) in FACTS.iter().zip(facts) {
        out.push_str(&format!("{key} = \"{}\"\n", toml_escape(value)));
    }
    if created > 0 {
        out.push_str(&format!("created = {created}\n"));
    }
    if !tests.is_empty() || tests_more > 0 {
        out.push_str(&format!("{TESTS_KEY} = [\n"));
        for test in tests {
            out.push_str(&format!("    \"{}\",\n", toml_escape(test)));
        }
        out.push_str("]\n");
        if tests_more > 0 {
            out.push_str(&format!("{TESTS_KEY}_more = {tests_more}\n"));
        }
    }
    let truncated: Vec<String> = truncated.iter().map(|key| format!("\"{key}\"")).collect();
    out.push_str(&format!("truncated = [{}]\n", truncated.join(", ")));
    out.push_str(&format!("events_dropped = {dropped}\n"));
    if events.is_empty() && dropped == 0 {
        out.push_str("events = []\n");
        return out;
    }
    out.push_str("events = [\n");
    if dropped > 0 {
        out.push_str(&format!("    # {dropped} earlier events dropped\n"));
    }
    for event in events {
        out.push_str(&format!("    \"{}\",\n", toml_escape(event)));
    }
    out.push_str("]\n");
    out
}

/// The first `at` bytes of `value` (a char boundary), less any part of a replaced value.
fn cut<'a>(scrub: &Scrub, value: &'a str, at: usize) -> &'a str {
    &value[..scrub.safe_cut(value, at)]
}

/// The evidence record of `input`, scrubbed by `scrub`, never longer than `max_kib` KiB (1024
/// bytes each; below 1 reads as 1). It keeps the newest events that fit, and cuts the facts only
/// when they alone do not fit, the failing tests last.
pub fn build(input: &EvidenceInput, scrub: &Scrub, max_kib: u32) -> String {
    let cap = max_kib.max(1) as usize * 1024;
    let events: Vec<&str> = input
        .events
        .iter()
        .map(String::as_str)
        .filter(|line| !line.trim().is_empty())
        .collect();
    let mut facts = input.facts();
    let (tests, tests_more) = capped_tests(scrub, &input.failing_tests);
    let tests: Vec<&str> = tests.iter().map(String::as_str).collect();
    let all_tests = tests.len();
    // The `truncated` list holds field names only: it is added after the scrub, so a secret
    // or repository name that matches a field name never changes it. `kept` is how many of the
    // failing test lines are kept; the rest count in `failing_tests_more`.
    let finished_with = |facts: &[&str; 8], kept: usize, truncated: &[&str], dropped: usize| {
        let more = tests_more.saturating_add(u32::try_from(all_tests - kept).unwrap_or(u32::MAX));
        let scrubbed = scrub.document(&render(
            input.created,
            facts,
            &tests[..kept],
            more,
            &[],
            &events[dropped..],
            dropped,
        ));
        if truncated.is_empty() {
            return scrubbed;
        }
        let names: Vec<String> = truncated.iter().map(|key| format!("\"{key}\"")).collect();
        scrubbed.replacen(
            "\ntruncated = []\n",
            &format!("\ntruncated = [{}]\n", names.join(", ")),
            1,
        )
    };
    let finished = |facts: &[&str; 8], truncated: &[&str], dropped: usize| {
        finished_with(facts, all_tests, truncated, dropped)
    };
    let fits = |text: &String| text.len() <= cap;

    let whole = finished(&facts, &[], 0);
    if fits(&whole) {
        return whole;
    }
    let all = events.len();
    let facts_only = finished(&facts, &[], all);
    if all > 0 && fits(&facts_only) {
        // Dropping none does not fit, dropping all does: find the fewest to drop.
        let (mut lo, mut hi) = (0, all);
        while hi - lo > 1 {
            let mid = lo + (hi - lo) / 2;
            if fits(&finished(&facts, &[], mid)) {
                hi = mid;
            } else {
                lo = mid;
            }
        }
        return finished(&facts, &[], hi);
    }

    // The facts alone pass the cap: cut them, one field at a time, in a fixed order.
    let mut truncated: Vec<&str> = Vec::new();
    for index in CUT_ORDER {
        let full = facts[index];
        if full.is_empty() {
            continue;
        }
        truncated.push(FACTS[index]);
        truncated.sort_by_key(|key| FACTS.iter().position(|fact| fact == key));
        let bounds: Vec<usize> = full
            .char_indices()
            .map(|(at, _)| at)
            .chain([full.len()])
            .collect();
        let prefix = |chars: usize| cut(scrub, full, bounds[chars]);
        let with = |facts: &[&str; 8], chars: usize| {
            let mut facts = *facts;
            facts[index] = prefix(chars);
            finished(&facts, &truncated, all)
        };
        if !fits(&with(&facts, 0)) {
            facts[index] = "";
            continue;
        }
        // Keeping no char fits, keeping all does not: find a long prefix that fits.
        let (mut lo, mut hi) = (0, bounds.len() - 1);
        while hi - lo > 1 {
            let mid = lo + (hi - lo) / 2;
            if fits(&with(&facts, mid)) {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        facts[index] = prefix(lo);
        return finished(&facts, &truncated, all);
    }
    // Every fact is empty and the failing tests still pass the cap: keep the first lines that
    // fit (none kept fits, as the frame alone is far below 1 KiB).
    if all_tests > 0 && !fits(&finished(&facts, &truncated, all)) {
        truncated.push(TESTS_KEY);
        let (mut lo, mut hi) = (0, all_tests);
        while hi - lo > 1 {
            let mid = lo + (hi - lo) / 2;
            if fits(&finished_with(&facts, mid, &truncated, all)) {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        return finished_with(&facts, lo, &truncated, all);
    }
    // Every fact is empty: the frame alone is far below 1 KiB.
    finished(&facts, &truncated, all)
}

/// What the host answers for a tick while self-healing is off; the job's detail file does not
/// record it.
pub const OFF_TEXT: &str = "self-healing is off: no evidence written";

/// What one tick of the writer did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// No live or just-ended run: nothing is written.
    NoRun,
    /// The record is what the last successful write carried.
    Unchanged,
    /// It changed, but the last attempt was less than the interval ago.
    NotDue,
    /// An earlier write has not ended yet.
    InFlight,
    Written,
    BudgetSpent,
    NoClaim,
    Failed(String),
}

impl Outcome {
    /// One line for the job's detail file; no task text.
    pub fn text(&self) -> String {
        match self {
            Outcome::NoRun => "no live run: no evidence to write".to_string(),
            Outcome::Unchanged => "evidence unchanged: nothing written".to_string(),
            Outcome::NotDue => "evidence changed, not due yet".to_string(),
            Outcome::InFlight => "the last evidence write is still running".to_string(),
            Outcome::Written => "evidence written".to_string(),
            Outcome::BudgetSpent => "the write budget is spent: evidence skipped".to_string(),
            Outcome::NoClaim => "the lane holds no claim: no evidence written".to_string(),
            Outcome::Failed(error) => format!("the evidence write failed: {error}"),
        }
    }
}

impl From<WriteResult> for Outcome {
    fn from(result: WriteResult) -> Self {
        match result {
            WriteResult::Written => Outcome::Written,
            WriteResult::BudgetSpent => Outcome::BudgetSpent,
            WriteResult::NoClaim => Outcome::NoClaim,
            WriteResult::Failed(error) => Outcome::Failed(error),
        }
    }
}

/// What [`EvidenceWriter::begin`] decided.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Begin {
    /// Nothing to write (the reason).
    Skip(Outcome),
    /// Write this record; end it with [`EvidenceWriter::finish`].
    Write(String),
}

/// The write of an evidence record through the store, for [`EvidenceWriter::tick`].
pub trait EvidenceSink {
    fn write(&mut self, record: &str) -> WriteResult;
}

/// Decides when the evidence of a run is written. `now` is Unix seconds, passed in by the caller.
#[derive(Debug)]
pub struct EvidenceWriter {
    /// Seconds between attempts.
    interval: u64,
    /// The run whose record is written, and when it was first seen.
    first_seen: Option<(String, u64)>,
    /// What the last successful write carried.
    written: Option<String>,
    /// When the last write was handed out, whatever it gave.
    last_attempt: Option<u64>,
    in_flight: bool,
}

impl EvidenceWriter {
    /// A writer that writes at most every `every_minutes` (at least one).
    pub fn new(every_minutes: u32) -> Self {
        Self {
            interval: Self::seconds(every_minutes),
            first_seen: None,
            written: None,
            last_attempt: None,
            in_flight: false,
        }
    }

    fn seconds(every_minutes: u32) -> u64 {
        u64::from(every_minutes.max(1)) * 60
    }

    /// When run `run` was first seen, `now` for the first call of that run; the record carries it
    /// as `created`, so it does not change from one write to the next. A different run id starts
    /// over at `now`, even with no no-run tick between two runs.
    pub fn stamp(&mut self, run: &str, now: u64) -> u64 {
        match &self.first_seen {
            Some((seen_run, at)) if seen_run == run => *at,
            _ => {
                self.first_seen = Some((run.to_string(), now));
                now
            }
        }
    }

    /// The interval follows the settings.
    pub fn set_interval(&mut self, every_minutes: u32) {
        self.interval = Self::seconds(every_minutes);
    }

    /// Whether a write is handed out and not ended yet.
    pub fn in_flight(&self) -> bool {
        self.in_flight
    }

    /// Whether an unforced [`Self::begin`] at `now` could hand out a write: none is in flight and
    /// the interval from the last attempt has passed. A caller that is not due skips building the
    /// record.
    pub fn due(&self, now: u64) -> bool {
        !self.in_flight
            && self
                .last_attempt
                .is_none_or(|last| now.saturating_sub(last) >= self.interval)
    }

    /// Decides at `now` what to do with `current`, the record of the live or just-ended run
    /// (`None` when there is none). `force` (at give-back) skips the interval only: an unchanged
    /// record is still not written, and never while a write is in flight. A [`Begin::Write`]
    /// marks a write in flight until [`Self::finish`], and counts as an attempt for the interval.
    pub fn begin(&mut self, now: u64, current: Option<&str>, force: bool) -> Begin {
        let Some(current) = current else {
            // No run: the next run starts from nothing written.
            self.written = None;
            self.last_attempt = None;
            self.first_seen = None;
            return Begin::Skip(Outcome::NoRun);
        };
        if self.in_flight {
            return Begin::Skip(Outcome::InFlight);
        }
        if self.written.as_deref() == Some(current) {
            return Begin::Skip(Outcome::Unchanged);
        }
        if !force
            && self
                .last_attempt
                .is_some_and(|last| now.saturating_sub(last) < self.interval)
        {
            return Begin::Skip(Outcome::NotDue);
        }
        self.in_flight = true;
        self.last_attempt = Some(now);
        Begin::Write(current.to_string())
    }

    /// Ends the write [`Self::begin`] handed out, whatever it gave: only a written record is
    /// remembered, so one that was skipped or failed is offered again once the interval from
    /// its attempt has passed.
    pub fn finish(&mut self, record: String, result: &WriteResult) {
        self.in_flight = false;
        if *result == WriteResult::Written {
            self.written = Some(record);
        }
    }

    /// [`Self::begin`], the write through `sink` and [`Self::finish`], for a caller that writes
    /// in line.
    pub fn tick(
        &mut self,
        now: u64,
        current: Option<&str>,
        force: bool,
        sink: &mut dyn EvidenceSink,
    ) -> Outcome {
        match self.begin(now, current, force) {
            Begin::Skip(outcome) => outcome,
            Begin::Write(record) => {
                let result = sink.write(&record);
                self.finish(record, &result);
                result.into()
            }
        }
    }
}
