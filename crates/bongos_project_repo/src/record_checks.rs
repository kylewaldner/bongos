//! The landing checks of a change that appends a record to a log under `definitions/records/`:
//! `record-confined` keeps it to one new line at the end of its log's newest segment (and the
//! whole old segments it prunes), `record-unchanged` refuses it when its log's folder changed on
//! main since the append read it, and `records-by-append` refuses any other change to
//! `definitions/records/` that is not a person's. All three run in the queue, after the rebase,
//! so they judge the change against the latest main: together they are the compare-and-swap an
//! append relies on.
//!
//! A change counts as a record append only because the engine recorded it here, by change id,
//! with the log, the commit the append read, the record's id and the segments it prunes.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context as _, Result, bail};
use bongos_project_repo_model::checks::{CheckOutcome, CheckPhase, Stamp};
use bongos_project_repo_model::records::{
    LogName, MAX_LINE_LIMIT, MAX_LOGS, RECORD_DIR, RecordLine,
};
use bongos_project_repo_model::{Author, AuthorKind, author_kind_word};
use chrono::NaiveDate;
use futures::FutureExt as _;
use futures::future::BoxFuture;
use serde::{Deserialize, Serialize};

use crate::changes::ChangeState;
use crate::create::ProjectRepo;
use crate::git::{CommitId, Git};
use crate::landing_checks::{CheckInput, LandingCheck};
use crate::protected::judged_kind;
use crate::state::StateRead;

/// The `kv` namespace of the record appends, keyed by change id. Only the engine writes it.
pub const RECORD_APPENDS_NAMESPACE: &str = "record-appends";
/// The check that keeps a record append to one line at the end of its log's newest segment.
pub const RECORD_CONFINED_CHECK: &str = "record-confined";
/// The check that refuses a record append whose log changed on main since its base.
pub const RECORD_UNCHANGED_CHECK: &str = "record-unchanged";
/// The check that refuses a change to `definitions/records/` that is neither a recorded append
/// nor a person's.
pub const RECORDS_BY_APPEND_CHECK: &str = "records-by-append";
/// The code a refusal of `record-unchanged` starts with.
pub const RECORD_CHANGED: &str = "RECORD_CHANGED";

impl crate::outcome::CheckFailure {
    /// The kind of failure the check named `check` reported with `message`: the codes
    /// [`RECORD_CHANGED`] and [`crate::DOCUMENT_CHANGED`] begin the message of the two
    /// `unchanged` checks, and `record-confined` says a project has at most [`MAX_LOGS`] logs.
    // string-errors-check: decoder (D4)
    pub fn classify(check: &str, message: &str) -> Self {
        if message.starts_with(&format!("{RECORD_CHANGED}: ")) {
            Self::RecordChanged
        } else if message.starts_with(&format!("{}: ", crate::DOCUMENT_CHANGED)) {
            Self::DocumentChanged
        } else if check == RECORD_CONFINED_CHECK
            && message.contains(&format!("at most {MAX_LOGS} logs"))
        {
            Self::TooManyLogs
        } else {
            Self::Other
        }
    }
}

/// The modes of a regular file, the only kind a record append writes.
const REGULAR_MODES: [&str; 2] = ["100644", "100755"];

/// What a change that appends a record was made from: the log it appends to, the commit the
/// append read the log at, the id of the record, and the segments (paths from the repository
/// root) it deletes as expired.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordAppend {
    pub name: String,
    pub base: String,
    pub id: String,
    #[serde(default)]
    pub prune: Vec<String>,
}

impl RecordAppend {
    /// The log the append writes.
    pub fn log(&self) -> Result<LogName> {
        LogName::parse(&self.name).map_err(anyhow::Error::msg)
    }

    /// The folder of the log, from the repository root, with a trailing `/`.
    pub fn log_prefix(&self) -> String {
        format!("{RECORD_DIR}/{}/", self.name)
    }

    fn validate(&self) -> Result<()> {
        self.log()?;
        let hex = self.base.bytes().all(|byte| byte.is_ascii_hexdigit());
        if !hex || !matches!(self.base.len(), 40 | 64) {
            bail!("{:?} is not a commit id", self.base);
        }
        if self.id.is_empty() {
            bail!("a record append names the id of its record");
        }
        let prefix = self.log_prefix();
        for path in &self.prune {
            let segment = path.strip_prefix(&prefix).and_then(segment_day);
            if segment.is_none() {
                bail!("{path} is not a segment of log {}", self.name);
            }
        }
        Ok(())
    }
}

/// The day of a segment's file name (`YYYY-MM-DD.jsonl`, nothing else), or `None`.
fn segment_day(file: &str) -> Option<NaiveDate> {
    let stem = file.strip_suffix(".jsonl")?;
    let day = NaiveDate::parse_from_str(stem, "%Y-%m-%d").ok()?;
    (day.format("%Y-%m-%d").to_string() == stem).then_some(day)
}

/// The record append recorded for `change_id`.
pub(crate) fn read_append(read: &StateRead, change_id: &str) -> Result<Option<RecordAppend>> {
    let Some(value) = read.kv(RECORD_APPENDS_NAMESPACE).get(change_id)? else {
        return Ok(None);
    };
    let append: RecordAppend = value
        .try_into()
        .with_context(|| format!("reading the record append of change {change_id}"))?;
    append.validate()?;
    Ok(Some(append))
}

/// The two checks a landing of a change with a record append runs besides
/// [`RecordsByAppend`].
pub(crate) fn checks() -> [Arc<dyn LandingCheck>; 2] {
    [Arc::new(RecordConfined), Arc::new(RecordUnchanged)]
}

/// Whether any of `paths` (from the repository root) is `definitions/records` or under it.
pub(crate) fn touches_records<'a>(paths: impl IntoIterator<Item = &'a str>) -> bool {
    let prefix = format!("{RECORD_DIR}/");
    paths
        .into_iter()
        .any(|path| path == RECORD_DIR || path.starts_with(&prefix))
}

impl ProjectRepo {
    /// Records that the change `change_id` appends the record `id` to the log `name`, read at
    /// `base`, and deletes the expired segments `prune` (paths from the repository root). Its
    /// landing then runs `record-confined` and `record-unchanged`. Recording again replaces the
    /// record, so a crash between recording and landing is harmless; a change that landed, was
    /// abandoned or is landing now is refused.
    pub fn record_record_append(
        &self,
        change_id: &str,
        name: &LogName,
        base: &CommitId,
        id: &str,
        prune: &[String],
    ) -> Result<()> {
        let append = RecordAppend {
            name: name.to_string(),
            base: base.0.clone(),
            id: id.to_string(),
            prune: prune.to_vec(),
        };
        append.validate()?;
        let Some(row) = self.change(change_id)? else {
            bail!("there is no change {change_id}");
        };
        if matches!(row.state, ChangeState::Landed | ChangeState::Abandoned) {
            bail!(
                "change {change_id} is {:?}; its record append is fixed",
                row.state
            );
        }
        if self.engine.is_landing(change_id) {
            bail!("change {change_id} is landing now; record its record append before landing");
        }
        let value = toml::Value::try_from(&append).context("serializing a record append")?;
        self.writer_or_error()?
            .transact(|tx| tx.engine_kv(RECORD_APPENDS_NAMESPACE).put(change_id, value))
    }

    /// The record append recorded for `change_id`.
    pub fn record_append(&self, change_id: &str) -> Result<Option<RecordAppend>> {
        self.read_state(|read| read_append(read, change_id))
    }
}

/// The `record-confined` stamp: the tree, main, and the record append with the segments it prunes.
pub(crate) fn confined_stamp(tree: &str, master: &str, record: Option<&RecordAppend>) -> Stamp {
    let (name, id, prune) = record
        .map(|append| (append.name.as_str(), append.id.as_str(), &append.prune[..]))
        .unwrap_or_default();
    Stamp(format!("{tree}:{master}:{name}:{id}:{prune:?}"))
}

/// Refuses a record append that does more than add one line to its log's newest segment and
/// delete the segments it prunes, or that would create a log past [`MAX_LOGS`].
pub(crate) struct RecordConfined;

impl LandingCheck for RecordConfined {
    fn name(&self) -> &str {
        RECORD_CONFINED_CHECK
    }

    fn phase(&self) -> CheckPhase {
        CheckPhase::InQueue
    }

    /// Main is part of it: the new blob is compared with main's.
    fn stamp(&self, input: &CheckInput) -> Stamp {
        confined_stamp(&input.tree.0, &input.master.0, input.record)
    }

    fn run(&self, input: CheckInput) -> BoxFuture<'static, CheckOutcome> {
        let Some(append) = input.record else {
            return async { CheckOutcome::Pass }.boxed();
        };
        confined_outcome(
            input.git.clone(),
            input.repository.to_path_buf(),
            input.master.0.clone(),
            append.clone(),
            input
                .changed
                .iter()
                .map(|file| WrittenFile {
                    path: file.path.clone(),
                    mode: file.mode.clone(),
                    bytes: file.bytes.clone(),
                })
                .collect(),
        )
        .boxed()
    }
}

/// A path a change touches, from the repository root, with its mode and bytes in the change
/// (`None`: removed).
pub(crate) struct WrittenFile {
    pub(crate) path: String,
    pub(crate) mode: Option<String>,
    pub(crate) bytes: Option<Vec<u8>>,
}

/// `record-confined` on the files a change touches, against `main`. A failed read of main is
/// no verdict, never a pass: the change waits and lands again.
pub(crate) async fn confined_outcome(
    git: Git,
    repository: PathBuf,
    main: String,
    append: RecordAppend,
    files: Vec<WrittenFile>,
) -> CheckOutcome {
    match confined_refusals(&git, &repository, &main, &append, &files).await {
        Ok(refusals) => CheckOutcome::from_refusals(refusals),
        Err(error) => CheckOutcome::no_verdict(format!(
            "could not read the log at main ({error:#}); land again"
        )),
    }
}

async fn confined_refusals(
    git: &Git,
    repository: &Path,
    main: &str,
    append: &RecordAppend,
    files: &[WrittenFile],
) -> Result<Vec<String>> {
    let prefix = append.log_prefix();
    let mut refusals = Vec::new();
    let mut writes = Vec::new();
    let mut deletes = Vec::new();
    for file in files {
        let Some(rel) = file.path.strip_prefix(&prefix) else {
            refusals.push(format!(
                "{} is outside {prefix}; a record append changes only its log",
                file.path
            ));
            continue;
        };
        if file.path.contains(char::REPLACEMENT_CHARACTER) || segment_day(rel).is_none() {
            refusals.push(format!(
                "{} is not a segment of log {}; a log holds only YYYY-MM-DD.jsonl files",
                file.path, append.name
            ));
            continue;
        }
        match &file.mode {
            None => deletes.push(file),
            Some(mode) if REGULAR_MODES.contains(&mode.as_str()) => writes.push(file),
            Some(mode) => refusals.push(format!(
                "{} is not a regular file (mode {mode}); a record append writes only regular \
                 files",
                file.path
            )),
        }
    }
    if !refusals.is_empty() {
        return Ok(refusals);
    }

    let entries = git
        .ls_tree_r(repository, main)
        .await
        .with_context(|| format!("listing {main}"))?;
    let records = format!("{RECORD_DIR}/");
    let mut logs = BTreeSet::new();
    let mut segments = BTreeMap::new();
    for entry in &entries {
        let Some(rest) = entry.path.strip_prefix(&records) else {
            continue;
        };
        if let Some((log, _)) = rest.split_once('/') {
            logs.insert(log.to_string());
        }
        if entry.path.starts_with(&prefix) {
            segments.insert(entry.path.clone(), entry.object.clone());
        }
    }
    if segments.is_empty() && logs.len() >= MAX_LOGS {
        refusals.push(format!(
            "creating log {} would make {} logs; a project has at most {MAX_LOGS} logs",
            append.name,
            logs.len() + 1
        ));
    }
    let newest_at_main = segments.keys().next_back().cloned();
    for file in &deletes {
        if newest_at_main.as_deref() == Some(file.path.as_str()) {
            refusals.push(format!(
                "{} is the newest segment of log {}, which a record append never deletes",
                file.path, append.name
            ));
        } else if !append.prune.contains(&file.path) {
            refusals.push(format!(
                "{} is deleted, but the record append prunes only {}",
                file.path,
                if append.prune.is_empty() {
                    "nothing".to_string()
                } else {
                    append.prune.join(", ")
                }
            ));
        }
    }
    let [written] = writes.as_slice() else {
        refusals.push(format!(
            "a record append writes exactly one segment of log {}, and this change writes {}",
            append.name,
            writes.len()
        ));
        return Ok(refusals);
    };
    // The newest segment once the change lands: main's, less those deleted, with the written.
    let deleted: BTreeSet<&str> = deletes.iter().map(|file| file.path.as_str()).collect();
    let newest = segments
        .keys()
        .map(String::as_str)
        .filter(|path| !deleted.contains(path))
        .chain([written.path.as_str()])
        .max();
    if newest != Some(written.path.as_str()) {
        refusals.push(format!(
            "{} is not the newest segment of log {}; a record append adds only to the newest",
            written.path, append.name
        ));
        return Ok(refusals);
    }
    let before = match segments.get(&written.path) {
        None => Vec::new(),
        Some(object) => git
            .cat_file_batch(repository, std::slice::from_ref(object))
            .await
            .with_context(|| format!("reading {} at {main}", written.path))?
            .into_iter()
            .next()
            .flatten()
            .with_context(|| format!("{} is missing at {main}", written.path))?,
    };
    let after = written.bytes.as_deref().unwrap_or_default();
    if let Err(reason) = appended_line(&before, after, &append.id) {
        refusals.push(format!(
            "{}: {reason}; a record append adds exactly one line at the end",
            written.path
        ));
    }
    Ok(refusals)
}

/// Whether `after` is `before` and one more well-formed record line of the record `id`.
fn appended_line(before: &[u8], after: &[u8], id: &str) -> Result<(), String> {
    if !before.is_empty() && !before.ends_with(b"\n") {
        return Err("main's segment does not end with a newline".to_string());
    }
    let Some(added) = after.strip_prefix(before) else {
        return Err("the lines already in the segment changed".to_string());
    };
    let Some(line) = added.strip_suffix(b"\n") else {
        return Err("the added text does not end with a newline".to_string());
    };
    if line.is_empty() {
        return Err("no line was added".to_string());
    }
    if line.contains(&b'\n') {
        return Err("more than one line was added".to_string());
    }
    if line.len() > MAX_LINE_LIMIT {
        return Err(format!(
            "the added line is {} bytes, limit {MAX_LINE_LIMIT}",
            line.len()
        ));
    }
    let line = std::str::from_utf8(line).map_err(|_| "the added line is not UTF-8".to_string())?;
    let record = RecordLine::decode(line)?;
    if record.id != id {
        return Err(format!(
            "the added record has id {:?}, not the recorded {id:?}",
            record.id
        ));
    }
    Ok(())
}

/// Refuses a record append when the folder of a log it touches differs on main from its base.
pub(crate) struct RecordUnchanged;

impl LandingCheck for RecordUnchanged {
    fn name(&self) -> &str {
        RECORD_UNCHANGED_CHECK
    }

    fn phase(&self) -> CheckPhase {
        CheckPhase::InQueue
    }

    /// Main is part of it: a pass on an older main is never counted.
    fn stamp(&self, input: &CheckInput) -> Stamp {
        let base = input
            .record
            .map(|append| append.base.as_str())
            .unwrap_or_default();
        Stamp(format!("{}:{}:{base}", input.tree.0, input.master.0))
    }

    fn run(&self, input: CheckInput) -> BoxFuture<'static, CheckOutcome> {
        let Some(append) = input.record else {
            return async { CheckOutcome::Pass }.boxed();
        };
        let mut logs: BTreeSet<String> = touched_logs(input.changed.iter().map(|f| &*f.path));
        logs.insert(append.name.clone());
        unchanged_outcome(
            input.git.clone(),
            input.repository.to_path_buf(),
            input.master.0.clone(),
            append.base.clone(),
            logs.into_iter().collect(),
        )
        .boxed()
    }
}

/// The names of the log folders among `paths` (from the repository root).
fn touched_logs<'a>(paths: impl IntoIterator<Item = &'a str>) -> BTreeSet<String> {
    let records = format!("{RECORD_DIR}/");
    paths
        .into_iter()
        .filter_map(|path| path.strip_prefix(&records)?.split_once('/'))
        .map(|(log, _)| log.to_string())
        .collect()
}

/// `record-unchanged` on the log folders `logs`: each must hold the same entries (every path,
/// mode and blob) at `main` and at `base`, and `base` must be in the history of `main`. A failed
/// read of either is no verdict, never a pass: the change waits and lands again.
pub(crate) async fn unchanged_outcome(
    git: Git,
    repository: PathBuf,
    main: String,
    base: String,
    logs: Vec<String>,
) -> CheckOutcome {
    match logs_changed(&git, &repository, &main, &base, &logs).await {
        Ok(Since::Unchanged) => CheckOutcome::Pass,
        Ok(Since::Changed(changed)) => CheckOutcome::fail(format!(
            "{RECORD_CHANGED}: log {} changed on main since this append read it; append again \
             on the newer version",
            changed.join(", ")
        )),
        Ok(Since::NotAncestor) => CheckOutcome::fail(format!(
            "{RECORD_CHANGED}: the append read its log at {base}, which is not in the history of \
             main ({main}); append again on main"
        )),
        Err(error) => CheckOutcome::no_verdict(format!(
            "could not read the log at main or at the append's base ({error:#}); land again"
        )),
    }
}

/// What `record-unchanged` read.
enum Since {
    Unchanged,
    /// The logs whose folders differ.
    Changed(Vec<String>),
    /// The base is not in the history of main.
    NotAncestor,
}

async fn logs_changed(
    git: &Git,
    repository: &Path,
    main: &str,
    base: &str,
    logs: &[String],
) -> Result<Since> {
    if logs.is_empty() {
        return Ok(Since::Unchanged);
    }
    // A missing commit would read as every log absent: both are verified first.
    for commit in [main, base] {
        git.rev_parse(repository, &format!("{commit}^{{commit}}"))
            .await
            .with_context(|| format!("reading commit {commit}"))?;
    }
    let outside = git
        .run(
            repository,
            &["rev-list", "--max-count=1", &format!("{main}..{base}")],
        )
        .await
        .with_context(|| format!("reading whether {base} is in the history of {main}"))?;
    if !outside.trim().is_empty() {
        return Ok(Since::NotAncestor);
    }
    let folders = |commit: &str| {
        let commit = commit.to_string();
        async move {
            let entries = git
                .ls_tree_r(repository, &commit)
                .await
                .with_context(|| format!("listing {commit}"))?;
            let records = format!("{RECORD_DIR}/");
            let mut folders: BTreeMap<String, BTreeMap<String, (String, String)>> = BTreeMap::new();
            for entry in entries {
                let Some((log, _)) = entry
                    .path
                    .strip_prefix(&records)
                    .and_then(|rest| rest.split_once('/'))
                else {
                    continue;
                };
                let log = log.to_string();
                folders
                    .entry(log)
                    .or_default()
                    .insert(entry.path, (entry.mode, entry.object));
            }
            anyhow::Ok(folders)
        }
    };
    let at_main = folders(main).await?;
    let at_base = folders(base).await?;
    let changed: Vec<String> = logs
        .iter()
        .filter(|log| at_main.get(*log) != at_base.get(*log))
        .cloned()
        .collect();
    Ok(if changed.is_empty() {
        Since::Unchanged
    } else {
        Since::Changed(changed)
    })
}

/// Refuses a change to `definitions/records/` without a recorded append, unless a person
/// made it.
pub(crate) struct RecordsByAppend;

impl LandingCheck for RecordsByAppend {
    fn name(&self) -> &str {
        RECORDS_BY_APPEND_CHECK
    }

    fn phase(&self) -> CheckPhase {
        CheckPhase::InQueue
    }

    fn stamp(&self, input: &CheckInput) -> Stamp {
        let kind = author_kind_word(by_append_kind(input.summary.author.as_ref(), input.meta));
        let recorded = input.record.is_some();
        Stamp(format!("{}:{kind}:{recorded}", input.tree.0))
    }

    fn run(&self, input: CheckInput) -> BoxFuture<'static, CheckOutcome> {
        let outcome = by_append_outcome(
            input.record.is_some(),
            by_append_kind(input.summary.author.as_ref(), input.meta),
            input.changed.iter().map(|file| &*file.path),
        );
        async move { outcome }.boxed()
    }
}

fn by_append_kind(
    change_author: Option<&Author>,
    meta: &bongos_project_repo_model::ChangeMeta,
) -> AuthorKind {
    judged_kind(change_author.map(Author::kind), meta.author.kind())
}

/// `records-by-append` on the paths (from the repository root) a change touches.
pub(crate) fn by_append_outcome<'a>(
    recorded: bool,
    kind: AuthorKind,
    paths: impl IntoIterator<Item = &'a str>,
) -> CheckOutcome {
    if recorded || kind == AuthorKind::Person || !touches_records(paths) {
        return CheckOutcome::Pass;
    }
    CheckOutcome::fail(format!(
        "a {} changes {RECORD_DIR}/ only by appending a record; only a person edits the logs \
         by hand",
        author_kind_word(kind)
    ))
}
