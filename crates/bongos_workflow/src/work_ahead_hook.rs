//! The work-ahead hook mode: `bongos --work-ahead-hook <try dir>`, which the Claude CLI runs
//! before every tool call (`PreToolUse`) and when the agent stops (`Stop`) in a try of a leaf a
//! lane works ahead of its parent ([`crate::runner_claude::WorkAheadHook`]).
//!
//! [`run_if_invoked`] is called at the top of `main`, beside the policy hook's, before any GPUI,
//! settings or store. It reads the event on standard input, answers it and exits. The hook never
//! waits for the engine: everything it knows is in files of the try directory, which the engine's
//! watcher writes and the hook reads.
//!
//! - `notices/<n>.json` ([`Notice`], `n` from 1): the parent changed. The hook tells the agent of
//!   each notice once, in numeric order, and then writes `notices/<n>.delivered` (the time, in unix
//!   seconds), only after its own output was written and flushed. A lost `.delivered` write
//!   repeats a notice; a delivered notice is never told again.
//! - `merge-pending` ([`Marker`]): the parent's tip waits to be merged into the child's tree. A
//!   marker of another try (its `try_id` is not the try directory's name) or one that does not
//!   parse is ignored. `PreToolUse` never merges; once a marker is
//!   [`DEFAULT_SAFE_POINT_WAIT_SECONDS`] old it asks the agent to commit and end its turn. `Stop`
//!   makes the merge with [`bongos_work::forward_merge::merge_in_tree_blocking`], one per stop.
//! - `merged/<n>.json` ([`MergedRecord`]): what the merge of marker `n` did, written (to a
//!   temporary file, then renamed) before the marker is removed, so a lost write repeats a merge
//!   check and never drops one; a merge record not told yet is never replaced by an up-to-date
//!   one. A delayed merge (also one waiting for a merge, rebase or cherry-pick left unfinished in
//!   the tree) keeps its marker and is tried again at the next stop. `merged/<n>.told` is
//!   written once the agent was told of the record.
//!
//! A `Stop` with something to tell blocks the stop (`{"decision":"block"}`), so the agent goes
//! on; a stop the CLI already blocked once this turn (`stop_hook_active`) is allowed when all
//! there is to tell is a merge that still waits. An event the hook does not know, or input it
//! cannot read, is answered with nothing (exit 0), and a try with no notice and no marker is
//! answered with nothing and left unchanged. A try directory argument that is missing or not
//! absolute is answered with nothing, and no file is read or written.
//!
//! A CLI started with no settings file, and a program node, get no hook calls: the engine
//! prepends [`prompt_prefix`] to the next agent node's prompt instead and calls
//! [`mark_prompt_told`] with its numbers once that prompt is handed over.

use std::ffi::{OsStr, OsString};
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};

use bongos_confine::safe_git::SafeGit;
use bongos_work::forward_merge::{
    ForwardOutcome, ForwardRequest, merge_in_tree_blocking, tree_git_dir,
};
use serde::{Deserialize, Serialize};

pub use bongos_unattended_model::enforcement::WORK_AHEAD_HOOK_FLAG as HOOK_FLAG;
use bongos_unattended_model::hook::HookOutput;

/// The directory of a try that holds the notices.
pub const NOTICES_DIR: &str = "notices";
/// The marker file of a pending forward merge.
pub const MARKER_FILE: &str = "merge-pending";
/// The directory of a try that holds the merge records.
pub const MERGED_DIR: &str = "merged";
/// How long a marker waits, in seconds, before `PreToolUse` asks the agent for a safe point.
pub const DEFAULT_SAFE_POINT_WAIT_SECONDS: u64 = 30;

const DELIVERED_SUFFIX: &str = "delivered";
const TOLD_SUFFIX: &str = "told";
const CONFLICT_ADVICE: &str = "resolve keeping the parent's change, then commit";
const SAFE_POINT_LINE: &str = "The parent task's newer work is ready to merge into your branch: \
                               commit your work and end your turn so the merge can be made.";

/// `notices/<n>.json`: the parent task `parent` (branch `parent_branch`) moved on. `commits` are
/// the subjects of its new commits, `files` the paths they changed, `findings` what its review
/// found, and `conflicts` the paths that will conflict with the child's work.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Notice {
    pub n: u32,
    pub parent: String,
    pub parent_branch: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub commits: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub findings: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub conflicts: Vec<String>,
}

/// `merge-pending`: the parent's tip `parent_tip` (of `parent_branch`) waits to be merged into
/// `child_branch`, checked out in `worktree`, of the repository checkout `repository`. Written for
/// the try `try_id` and notice `n`, at `since` (unix seconds).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Marker {
    pub try_id: String,
    pub n: u32,
    pub repository: PathBuf,
    pub worktree: PathBuf,
    pub child_branch: String,
    pub parent_branch: String,
    pub parent_tip: String,
    pub since: u64,
}

/// `merged/<n>.json`: what the merge of marker `n` of the parent `parent` did, at `merged_at`
/// (unix seconds). `commits` of the parent's commits came in, changing `files`; `conflicts` are
/// the paths left conflicted in the tree; `delayed` is why the merge waits (its marker is kept).
/// All empty is a child that already held the parent's tip.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MergedRecord {
    pub n: u32,
    pub parent: String,
    #[serde(default)]
    pub commits: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub conflicts: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delayed: Option<String>,
    pub merged_at: u64,
}

impl MergedRecord {
    /// Whether the agent has anything to learn from it: an up-to-date child has not.
    fn is_news(&self) -> bool {
        self.commits > 0 || !self.conflicts.is_empty() || self.delayed.is_some()
    }

    fn text(&self) -> String {
        if let Some(reason) = &self.delayed {
            format!(
                "The merge of the parent task {} into your branch waits: {reason}. Commit your \
                 work and end your turn so the merge can be made.",
                self.parent
            )
        } else if !self.conflicts.is_empty() {
            format!(
                "Merging the parent task {} into your branch conflicted on: {} ({CONFLICT_ADVICE}).",
                self.parent,
                self.conflicts.join(", ")
            )
        } else {
            let mut text = format!(
                "The parent task {} was merged into your branch: {} new commit{}",
                self.parent,
                self.commits,
                if self.commits == 1 { "" } else { "s" }
            );
            if !self.files.is_empty() {
                text.push_str(&format!(", changing {}", self.files.join(", ")));
            }
            text.push('.');
            text
        }
    }
}

impl Notice {
    fn text(&self) -> String {
        let mut lines = vec![format!(
            "Work-ahead notice {}: the parent task {} (branch {}) has new work.",
            self.n, self.parent, self.parent_branch
        )];
        if !self.commits.is_empty() {
            lines.push("Its new commits:".to_string());
            lines.extend(self.commits.iter().map(|subject| format!("- {subject}")));
        }
        if !self.files.is_empty() {
            lines.push(format!("Changed files: {}", self.files.join(", ")));
        }
        if let Some(findings) = &self.findings {
            lines.push(format!("Findings: {findings}"));
        }
        if !self.conflicts.is_empty() {
            lines.push(format!(
                "Conflicted paths: {} ({CONFLICT_ADVICE})",
                self.conflicts.join(", ")
            ));
        }
        lines.join("\n")
    }
}

/// The text to prepend to the next agent node's prompt, and the numbers to give
/// [`mark_prompt_told`] once it was handed over.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromptPrefix {
    pub text: String,
    pub numbers: Vec<u32>,
}

/// The fields of the CLI's hook event the hook reads; the rest (`cwd`, `session_id`, the tool)
/// are ignored.
#[derive(Deserialize)]
struct HookInput {
    hook_event_name: String,
    #[serde(default)]
    stop_hook_active: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct PreToolUseOutput<'a> {
    hook_specific_output: AdditionalContext<'a>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct AdditionalContext<'a> {
    hook_event_name: &'a str,
    additional_context: &'a str,
}

#[derive(Serialize)]
struct StopOutput<'a> {
    decision: &'a str,
    reason: &'a str,
}

/// The git the hook merges with: git on the `PATH`. [`merge_in_tree_blocking`] replaces its git
/// directory by the repository's own.
pub fn hook_git() -> SafeGit {
    SafeGit::without_work_tree(PathBuf::new())
}

/// What the hook answers to `input`, the event the CLI wrote, for the try whose record directory
/// is `try_dir`, at `now` (unix seconds), and the numbers to give [`mark_delivered`] once the
/// answer was written. Only a `Stop` merges, with `git`.
pub fn answer(
    try_dir: &Path,
    input: &str,
    now: u64,
    safe_point_wait_seconds: u64,
    git: &SafeGit,
) -> (HookOutput, Vec<u32>) {
    let Ok(event) = serde_json::from_str::<HookInput>(input) else {
        return (HookOutput::default(), Vec::new());
    };
    match event.hook_event_name.as_str() {
        "PreToolUse" => pre_tool_use(try_dir, now, safe_point_wait_seconds),
        "Stop" => stop(try_dir, event.stop_hook_active, now, git),
        _ => (HookOutput::default(), Vec::new()),
    }
}

/// Marks the notices and merge records `numbers` as told, at `now`: each that exists and is not
/// marked yet. Called only after the answer that told them was written.
pub fn mark_delivered(try_dir: &Path, numbers: &[u32], now: u64) {
    for &n in numbers {
        for (dir, suffix) in [(NOTICES_DIR, DELIVERED_SUFFIX), (MERGED_DIR, TOLD_SUFFIX)] {
            let dir = try_dir.join(dir);
            let mark = dir.join(format!("{n}.{suffix}"));
            if dir.join(format!("{n}.json")).is_file() && !mark.exists() {
                if let Err(error) = std::fs::write(&mark, now.to_string()) {
                    log::warn!("work-ahead hook: marking {}: {error}", mark.display());
                }
            }
        }
    }
}

/// The text of every notice not delivered and every merge record not told, for the next agent
/// node's prompt of a try that gets no hook calls; `None` when there is none. Marks nothing:
/// [`mark_prompt_told`] does once the prompt was handed over. `_now` is the caller's clock; the
/// text does not depend on it.
pub fn prompt_prefix(try_dir: &Path, _now: u64) -> Option<PromptPrefix> {
    let pending = Pending::read(try_dir);
    if pending.is_empty() {
        return None;
    }
    Some(PromptPrefix {
        text: pending.text(),
        numbers: pending.numbers(),
    })
}

/// Marks what a [`prompt_prefix`] told, at `now`.
pub fn mark_prompt_told(try_dir: &Path, numbers: &[u32], now: u64) {
    mark_delivered(try_dir, numbers, now);
}

/// The try directory of the hook mode's argument: `None` when it is missing or not absolute, and
/// the hook then answers nothing and touches no file.
fn try_dir_argument(argument: Option<OsString>) -> Option<PathBuf> {
    let try_dir = PathBuf::from(argument?);
    try_dir.is_absolute().then_some(try_dir)
}

/// Runs the hook mode and exits when this process was started as
/// `bongos --work-ahead-hook <try dir>`; returns at once otherwise.
pub fn run_if_invoked() {
    let mut args = std::env::args_os().skip(1);
    if args.next().as_deref() != Some(OsStr::new(HOOK_FLAG)) {
        return;
    }
    let mut input = String::new();
    // An unreadable event stays empty; the hook answers nothing either way.
    let _ = std::io::stdin().read_to_string(&mut input);
    let Some(try_dir) = try_dir_argument(args.next()) else {
        std::process::exit(0);
    };
    let try_dir = try_dir.as_path();
    let now = unix_now();
    let (output, told) = answer(
        try_dir,
        &input,
        now,
        DEFAULT_SAFE_POINT_WAIT_SECONDS,
        &hook_git(),
    );
    let mut stdout = std::io::stdout();
    let written = stdout.write_all(output.stdout.as_bytes()).is_ok() && stdout.flush().is_ok();
    let mut stderr = std::io::stderr();
    let _ = stderr.write_all(output.stderr.as_bytes());
    let _ = stderr.flush();
    // Told only once the answer is out: a lost write repeats a notice, never drops one.
    if written {
        mark_delivered(try_dir, &told, unix_now().max(now));
    }
    std::process::exit(output.code);
}

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or_default()
}

fn pre_tool_use(try_dir: &Path, now: u64, wait: u64) -> (HookOutput, Vec<u32>) {
    let pending = Pending::read(try_dir);
    let mut text = pending.text();
    let safe_point =
        valid_marker(try_dir).is_some_and(|marker| now.saturating_sub(marker.since) >= wait);
    if safe_point {
        if !text.is_empty() {
            text.push_str("\n\n");
        }
        text.push_str(SAFE_POINT_LINE);
    }
    if text.is_empty() {
        return (HookOutput::default(), Vec::new());
    }
    let stdout = serde_json::to_string(&PreToolUseOutput {
        hook_specific_output: AdditionalContext {
            hook_event_name: "PreToolUse",
            additional_context: &text,
        },
    })
    .unwrap_or_default();
    (
        HookOutput {
            stdout,
            ..HookOutput::default()
        },
        pending.numbers(),
    )
}

fn stop(try_dir: &Path, stop_hook_active: bool, now: u64, git: &SafeGit) -> (HookOutput, Vec<u32>) {
    if let Some(marker) = valid_marker(try_dir) {
        forward_merge(try_dir, &marker, now, git);
    }
    let pending = Pending::read(try_dir);
    if pending.is_empty() {
        return (HookOutput::default(), Vec::new());
    }
    let only_waiting = pending.notices.is_empty()
        && pending
            .records
            .iter()
            .all(|record| record.delayed.is_some());
    if stop_hook_active && only_waiting {
        return (HookOutput::default(), Vec::new());
    }
    let text = pending.text();
    let stdout = serde_json::to_string(&StopOutput {
        decision: "block",
        reason: &text,
    })
    .unwrap_or_default();
    (
        HookOutput {
            stdout,
            ..HookOutput::default()
        },
        pending.numbers(),
    )
}

/// The marker of this try, if there is one that parses.
fn valid_marker(try_dir: &Path) -> Option<Marker> {
    let marker = read_marker(try_dir)?;
    let try_id = try_dir.file_name()?.to_str()?;
    (marker.try_id == try_id).then_some(marker)
}

fn read_marker(try_dir: &Path) -> Option<Marker> {
    let contents = std::fs::read_to_string(try_dir.join(MARKER_FILE)).ok()?;
    serde_json::from_str(&contents).ok()
}

/// Merges the marker's parent tip into its tree and records what happened; removes the marker
/// unless the merge waits.
fn forward_merge(try_dir: &Path, marker: &Marker, now: u64, git: &SafeGit) {
    let request = ForwardRequest {
        repository: &marker.repository,
        child_branch: &marker.child_branch,
        parent_branch: &marker.parent_branch,
        parent_tip: &marker.parent_tip,
    };
    let parent = read_notice(&try_dir.join(NOTICES_DIR).join(format!("{}.json", marker.n)))
        .map(|notice| notice.parent)
        .unwrap_or_else(|| marker.parent_branch.clone());
    let mut record = MergedRecord {
        n: marker.n,
        parent,
        merged_at: now,
        ..MergedRecord::default()
    };
    let unfinished = unfinished_operation(marker);
    let merged_dir = try_dir.join(MERGED_DIR);
    // A merge the agent was not told of yet (the hook stopped before its answer was out) is
    // kept: an up-to-date check of the same marker, or a tree that still holds its conflict,
    // would hide it.
    let untold = read_untold_finished(&merged_dir, marker.n);
    if let Some(operation) = unfinished {
        if untold {
            return;
        }
        record.delayed = Some(format!(
            "a {operation} is in progress in the tree; resolve and commit it first"
        ));
    } else {
        match merge_in_tree_blocking(git, &request, &marker.worktree) {
            Ok(merge) => match merge.outcome {
                ForwardOutcome::Merged { commits, files } => {
                    record.commits = commits;
                    record.files = files;
                }
                ForwardOutcome::Conflicted { paths } => record.conflicts = paths,
                ForwardOutcome::Delayed { files } => record.delayed = Some(delay_reason(&files)),
                ForwardOutcome::Deferred => {
                    record.delayed = Some("the tree has uncommitted changes".to_string());
                }
                ForwardOutcome::UpToDate => {}
            },
            Err(error) => record.delayed = Some(error.to_string()),
        }
    }
    // A merge that waits (a leftover lock, a tree off its branch) would hide the untold one too:
    // both the record and the marker stay, so the next stop checks the merge again.
    if untold && record.delayed.is_some() {
        return;
    }
    if untold && !record.is_news() {
        remove_marker_if_unchanged(try_dir, marker);
        return;
    }
    let json = serde_json::to_vec_pretty(&record).unwrap_or_default();
    if let Err(error) = write_atomically(&merged_dir, &format!("{}.json", record.n), &json) {
        // The marker stays: the next stop checks the merge again.
        log::warn!(
            "work-ahead hook: recording the merge in {}: {error}",
            merged_dir.display()
        );
        return;
    }
    // A record written again is news again.
    let _ = std::fs::remove_file(merged_dir.join(format!("{}.{TOLD_SUFFIX}", record.n)));
    if record.delayed.is_none() {
        remove_marker_if_unchanged(try_dir, marker);
    }
}

/// Removes the marker when it is still `marker`: one the watcher wrote meanwhile is a new merge
/// to make, not this one.
fn remove_marker_if_unchanged(try_dir: &Path, marker: &Marker) {
    if read_marker(try_dir).as_ref() == Some(marker) {
        if let Err(error) = std::fs::remove_file(try_dir.join(MARKER_FILE)) {
            log::warn!("work-ahead hook: removing the merge marker: {error}");
        }
    }
}

/// Whether `merged/<n>.json` is a finished merge (commits came in, or it conflicted) the agent
/// was not told of yet.
fn read_untold_finished(merged_dir: &Path, n: u32) -> bool {
    if merged_dir.join(format!("{n}.{TOLD_SUFFIX}")).exists() {
        return false;
    }
    std::fs::read_to_string(merged_dir.join(format!("{n}.json")))
        .ok()
        .and_then(|contents| serde_json::from_str::<MergedRecord>(&contents).ok())
        .is_some_and(|record| record.commits > 0 || !record.conflicts.is_empty())
}

/// The git operation left unfinished in the marker's tree, if any: a merge, rebase or
/// cherry-pick there makes a new merge fail, so it waits until the agent concludes it. A tree
/// whose git directory cannot be found has none here; the merge reports it.
fn unfinished_operation(marker: &Marker) -> Option<&'static str> {
    let git_dir = tree_git_dir(&marker.repository, &marker.worktree).ok()?;
    [
        ("MERGE_HEAD", "merge"),
        ("rebase-merge", "rebase"),
        ("rebase-apply", "rebase"),
        ("CHERRY_PICK_HEAD", "cherry-pick"),
        ("REVERT_HEAD", "revert"),
    ]
    .into_iter()
    .find(|(name, _)| std::fs::symlink_metadata(git_dir.join(name)).is_ok())
    .map(|(_, operation)| operation)
}

fn delay_reason(files: &[String]) -> String {
    match files {
        [lock] if lock.ends_with("index.lock") => format!(
            "a leftover git lock file {lock}, which may be stale after an interrupted git \
             command; remove it if no git command is running"
        ),
        files => format!("uncommitted edits to {}", files.join(", ")),
    }
}

fn write_atomically(dir: &Path, name: &str, contents: &[u8]) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let temporary = dir.join(format!(".{name}.tmp"));
    std::fs::write(&temporary, contents)?;
    std::fs::rename(&temporary, dir.join(name))
}

fn read_notice(path: &Path) -> Option<Notice> {
    serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()
}

/// The notices not delivered and the merge records with news not told, each in numeric order.
struct Pending {
    notices: Vec<(u32, Notice)>,
    records: Vec<MergedRecord>,
    record_numbers: Vec<u32>,
}

impl Pending {
    fn read(try_dir: &Path) -> Self {
        let notices_dir = try_dir.join(NOTICES_DIR);
        let notices = numbered(&notices_dir, DELIVERED_SUFFIX)
            .into_iter()
            .filter_map(|n| Some((n, read_notice(&notices_dir.join(format!("{n}.json")))?)))
            .collect();
        let merged_dir = try_dir.join(MERGED_DIR);
        let (record_numbers, records) = numbered(&merged_dir, TOLD_SUFFIX)
            .into_iter()
            .filter_map(|n| {
                let contents =
                    std::fs::read_to_string(merged_dir.join(format!("{n}.json"))).ok()?;
                let record: MergedRecord = serde_json::from_str(&contents).ok()?;
                record.is_news().then_some((n, record))
            })
            .unzip();
        Self {
            notices,
            records,
            record_numbers,
        }
    }

    fn is_empty(&self) -> bool {
        self.notices.is_empty() && self.records.is_empty()
    }

    fn text(&self) -> String {
        self.notices
            .iter()
            .map(|(_, notice)| notice.text())
            .chain(self.records.iter().map(MergedRecord::text))
            .collect::<Vec<_>>()
            .join("\n\n")
    }

    fn numbers(&self) -> Vec<u32> {
        let mut numbers: Vec<u32> = self
            .notices
            .iter()
            .map(|(n, _)| *n)
            .chain(self.record_numbers.iter().copied())
            .collect();
        numbers.sort_unstable();
        numbers.dedup();
        numbers
    }
}

/// The numbers `n` of the `<n>.json` files in `dir` with no `<n>.<mark>` beside them, ascending.
fn numbered(dir: &Path, mark: &str) -> Vec<u32> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut numbers: Vec<u32> = entries
        .filter_map(|entry| {
            let name = entry.ok()?.file_name();
            name.to_str()?.strip_suffix(".json")?.parse().ok()
        })
        .filter(|n| !dir.join(format!("{n}.{mark}")).exists())
        .collect();
    numbers.sort_unstable();
    numbers
}

#[cfg(test)]
#[path = "work_ahead_hook_tests.rs"]
mod tests;
