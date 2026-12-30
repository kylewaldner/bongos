//! [`Records`], the record sink: one request appends one line to a record log under
//! `definitions/records/<name>/<YYYY-MM-DD>.jsonl` of the project repository. In order: refuse
//! "records are off (workflows.records)" with nothing written; refuse an invalid log name, fields
//! that are not an object or are over their limit (the hosted write filter scrubs them first);
//! find the project (the one open project repository: a request names none); then try the append,
//! [`RECORD_TRIES`] times at most.
//!
//! One try reads main. A log that already holds the request's id gives that record's receipt back,
//! so an append that comes again after a crash never lands twice; an earlier change of the id that
//! is still open is let go of first. A new log past [`MAX_LOGS`] is refused. The try makes a
//! working copy as [`RECORDS_WRITER`], reads the log at the commit it was made from (its base), and
//! writes the next line there: `seq` one past the newest record (1 for a new log), `at` the later
//! of the injected clock and the newest `at`, into the segment of `at`'s UTC day, deleting the
//! segments past the log's retention in the same change. It records the append
//! (`ProjectRepo::record_record_append`), so the landing runs `record-confined` and
//! `record-unchanged`: the compare-and-swap on the log's whole folder. The landing is landed again
//! after a landing with no verdict (a remote that could not be fetched or written),
//! [`RECORD_LANDINGS`] landings in all, before the append is refused as unreachable.
//!
//! A try lost to another write (the log changed since the base, main moved, or the rebase
//! conflicted in the segment) abandons its change and, after the injected [`Backoff`], tries again
//! from the new main. The last loss is [`RecordRefusal::Contended`]; every refusal abandons the
//! change, so nothing is ever half-written.
//!
//! [`LocalRecordsSource`] reads the logs back from the same project's `main`.

use std::path::Path;
use std::rc::Rc;
use std::time::Duration;

use bongos_project_repo::{
    ChangeState, CheckFailure, CommitId, LANDING_ABANDONED, LandingRefusal, LandingResult,
    ProjectRepo,
};
use bongos_project_repo_model::checks::SIZE_AND_KIND_CHECK;
use bongos_project_repo_model::layout::{DEFINITIONS_DIR, PROJECT_FILE};
use bongos_project_repo_model::records::{
    DEFAULT_RETENTION_DAYS, LogName, MAX_LOGS, RECORD_DIR, RecordLine, RecordsConfig,
    check_size_with, expired_segments, line_limit, next_position, segment_path,
};
use bongos_project_repo_model::{Author, ChangeMeta};
use bongos_work_model::ProjectFile;
use bongos_workflow::builtin_records::HOSTED_LOG;
use bongos_workflow::documents_source::RepoDocumentsSource;
use bongos_workflow::project_writes::{
    RecordAppend, RecordReceipt, RecordRefusal, RecordSink, RecordsSource,
};
use bongos_workflow::{WorkflowsSettings, record_fields_limit};
use chrono::{DateTime, NaiveDate, SubsecRound as _, Utc};
use gpui::{App, AsyncApp, Task};
use serde_json::Value;
use settings::Settings as _;

use crate::documents::{earlier_changes, let_go_of, refuse_symlinks};
use crate::edits::{
    NoVerdictPolicy, OpenProject, ProjectList, abandon, land_change_with, landing_cause,
    working_copy_named,
};

/// How many tries an append gets when other writes keep landing first.
pub const RECORD_TRIES: usize = 8;

/// How many landings one try gets when each ends with no verdict; after the last the append is
/// refused as unreachable.
pub const RECORD_LANDINGS: usize = 3;

/// The workflow name the working copies of record appends are authored by. Such a change names no
/// run: a request carries none.
pub const RECORDS_WRITER: &str = "records";

/// How a landing begins the refusal of a change whose main moved while it landed.

/// The clock an append reads `at` from.
pub type Clock = Rc<dyn Fn() -> DateTime<Utc>>;

/// What an append waits between two tries, given the number of the try that was lost (from 1).
pub type Backoff = Rc<dyn Fn(usize, &mut AsyncApp) -> Task<()>>;

/// Whether `workflows.records` is on now.
pub fn records_on(cx: &App) -> bool {
    WorkflowsSettings::try_get(cx).is_some_and(|settings| settings.records)
}

/// The production [`Backoff`]: 50 ms times the try number, plus up to 50 ms of jitter, so writers
/// that lost to each other do not meet again.
pub fn backoff_with_jitter() -> Backoff {
    Rc::new(|tried, cx| {
        let jitter = (uuid::Uuid::new_v4().as_u128() % 50) as u64;
        let millis = 50 * tried as u64 + jitter;
        cx.background_executor()
            .timer(Duration::from_millis(millis))
    })
}

/// The working copy name an append's change is made under, before it is made free: `rec-<key>`,
/// the key derived from the request id alone, so an append that comes again finds its changes.
fn copy_name(id: &str) -> String {
    let name = format!("bongos-record-append\n{id}");
    format!(
        "rec-{}",
        uuid::Uuid::new_v5(&uuid::Uuid::NAMESPACE_OID, name.as_bytes())
    )
}

fn other(cause: impl std::fmt::Display) -> RecordRefusal {
    RecordRefusal::Other(cause.to_string())
}

/// The record sink.
pub struct Records {
    projects: ProjectList,
    now: Clock,
    backoff: Backoff,
}

impl Records {
    /// A sink appending in the one open project of `projects`.
    pub fn new(projects: ProjectList) -> Self {
        Self {
            projects,
            now: Rc::new(Utc::now),
            backoff: backoff_with_jitter(),
        }
    }

    /// The same sink, reading the time from `now` (once per try).
    pub fn with_clock(mut self, now: Clock) -> Self {
        self.now = now;
        self
    }

    /// The same sink, waiting `backoff` between tries.
    pub fn with_backoff(mut self, backoff: Backoff) -> Self {
        self.backoff = backoff;
        self
    }

    /// The project an append lands in: the one open project repository.
    fn project(&self, cx: &App) -> Result<OpenProject, RecordRefusal> {
        the_one_project(&self.projects, cx).map_err(RecordRefusal::Other)
    }
}

/// The one open project repository of `projects`, read now; else why there is not exactly one.
fn the_one_project(projects: &ProjectList, cx: &App) -> Result<OpenProject, String> {
    let mut projects = projects(cx);
    match projects.len() {
        1 => Ok(projects.remove(0)),
        0 => Err("records need an open project repository, and none is open".to_string()),
        count => Err(format!(
            "records land in the one open project repository, and {count} are open"
        )),
    }
}

/// The records source of a local app: each read goes to the `main` of the one open project
/// repository, found when the read asks, the same project [`Records`] appends to.
pub struct LocalRecordsSource {
    projects: ProjectList,
}

impl LocalRecordsSource {
    pub fn new(projects: ProjectList) -> Self {
        Self { projects }
    }

    /// The source over the one open project now, or why there is none.
    fn source(&self, cx: &App) -> Result<RepoDocumentsSource, String> {
        the_one_project(&self.projects, cx).map(|project| RepoDocumentsSource::new(project.repo))
    }
}

impl RecordsSource for LocalRecordsSource {
    fn main_commit(&self, cx: &mut App) -> Task<Result<String, String>> {
        match self.source(cx) {
            Ok(source) => source.main_commit(cx),
            Err(error) => Task::ready(Err(error)),
        }
    }

    fn read_log(
        &self,
        commit: &str,
        name: &LogName,
        cx: &mut App,
    ) -> Task<Result<Vec<String>, String>> {
        match self.source(cx) {
            Ok(source) => source.read_log(commit, name, cx),
            Err(error) => Task::ready(Err(error)),
        }
    }

    fn project_file(&self, commit: &str, cx: &mut App) -> Task<Result<Option<String>, String>> {
        match self.source(cx) {
            Ok(source) => source.project_file(commit, cx),
            Err(error) => Task::ready(Err(error)),
        }
    }
}

impl RecordSink for Records {
    fn append(
        &self,
        request: RecordAppend,
        cx: &mut App,
    ) -> Task<Result<RecordReceipt, RecordRefusal>> {
        if !records_on(cx) {
            return Task::ready(Err(RecordRefusal::Off));
        }
        let prepared = prepare(request, cx).and_then(|prepared| Ok((prepared, self.project(cx)?)));
        let (append, project) = match prepared {
            Ok(prepared) => prepared,
            Err(refusal) => return Task::ready(Err(refusal)),
        };
        let now = self.now.clone();
        let backoff = self.backoff.clone();
        cx.spawn(async move |cx| {
            let repo = project.repo;
            for tried in 1..=RECORD_TRIES {
                match try_append(&repo, &append, now(), cx).await {
                    Try::Done(result) => return result,
                    Try::Lost if tried < RECORD_TRIES => backoff(tried, cx).await,
                    Try::Lost => {}
                }
            }
            Err(RecordRefusal::Contended)
        })
    }

    /// The receipt of the record the id landed, read from main's log: the log is the one a landed
    /// append of the id recorded.
    fn state(&self, id: &str, cx: &mut App) -> Task<Option<RecordReceipt>> {
        let projects = (self.projects)(cx);
        let id = id.to_string();
        cx.spawn(async move |_| {
            for project in projects {
                let repo = &project.repo;
                let Ok(landed) = earlier_changes(repo, &copy_name(&id), None) else {
                    continue;
                };
                for row in landed.iter().filter(|row| row.state == ChangeState::Landed) {
                    let Some(name) = repo
                        .record_append(&row.change_id)
                        .ok()
                        .flatten()
                        .and_then(|append| append.log().ok())
                    else {
                        continue;
                    };
                    let Ok(main) = repo.shown_commit().await else {
                        continue;
                    };
                    if let Ok(Some(receipt)) = read_log(repo, &main.0, &name)
                        .await
                        .and_then(|log| log.receipt(&id))
                    {
                        return Some(receipt);
                    }
                }
            }
            None
        })
    }
}

/// A request checked and scrubbed, ready to land.
struct Prepared {
    name: LogName,
    fields: serde_json::Map<String, Value>,
    id: String,
    /// What a log line calls the log: its name, or on a hosted job (a write filter is set) the
    /// label [`HOSTED_LOG`], and then no log line carries a field or a reason either.
    label: String,
    /// The log's name as a refusal shows it: the name, passed through the hosted write filter's
    /// `text` when one is set.
    shown: String,
    /// The `fields` limit (`workflows.record_limit_bytes`) read when the append began; the cap on
    /// the encoded line follows from it.
    limit: usize,
}

/// Refuses an invalid name, fields that are not an object or are too large for
/// `workflows.record_limit_bytes` (read now), and an empty id; the fields scrubbed by the hosted
/// write filter when one is set.
fn prepare(request: RecordAppend, cx: &App) -> Result<Prepared, RecordRefusal> {
    let name = LogName::parse(&request.log).map_err(RecordRefusal::Name)?;
    if !request.fields.is_object() {
        return Err(RecordRefusal::NotObject);
    }
    if request.id.is_empty() {
        return Err(other("a record append needs a request id"));
    }
    let hosted = bongos_workflow::project_writes::write_filter(cx);
    let label = match &hosted {
        Some(_) => HOSTED_LOG.to_string(),
        None => name.to_string(),
    };
    // Measured on the fields as given, before any scrubbing, so a local and a hosted job refuse alike.
    let limit = record_fields_limit(cx);
    let shown = match &hosted {
        Some(filter) => filter.text(name.as_str()),
        None => name.to_string(),
    };
    if let Err(reason) = check_size_with(&name, &request.fields, limit) {
        // The message names the log and the sizes, never a field.
        let message = match &hosted {
            Some(filter) => {
                log::warn!("records: a record of {label} is over its size limit");
                filter.text(&reason)
            }
            None => {
                log::warn!("records: {reason}");
                reason
            }
        };
        return Err(RecordRefusal::TooLarge(message));
    }
    let fields = match &hosted {
        Some(filter) => filter.record_fields(request.fields),
        None => request.fields,
    };
    let Value::Object(fields) = fields else {
        return Err(RecordRefusal::NotObject);
    };
    Ok(Prepared {
        name,
        fields,
        id: request.id,
        label,
        shown,
        limit,
    })
}

/// How one try ended.
enum Try {
    Done(Result<RecordReceipt, RecordRefusal>),
    /// Another write landed first; nothing of this try remains.
    Lost,
}

/// One segment of a log at a commit.
struct Segment {
    day: NaiveDate,
    /// From the repository root.
    path: String,
    text: String,
}

/// A log at a commit.
struct LogAt {
    /// How many logs the project has.
    logs: usize,
    /// The log's segments, oldest day first.
    segments: Vec<Segment>,
}

impl LogAt {
    /// The records of the log, oldest first. A malformed line is refused: the log was edited by
    /// hand into something no append extends.
    fn lines(&self) -> Result<Vec<RecordLine>, RecordRefusal> {
        let mut lines = Vec::new();
        for segment in &self.segments {
            for line in segment.text.lines().filter(|line| !line.is_empty()) {
                lines.push(RecordLine::decode(line).map_err(|error| {
                    other(format!(
                        "{} holds a malformed record: {error}",
                        segment.path
                    ))
                })?);
            }
        }
        Ok(lines)
    }

    /// The receipt of the record of `id`, when the log holds it.
    fn receipt(&self, id: &str) -> Result<Option<RecordReceipt>, RecordRefusal> {
        Ok(self
            .lines()?
            .into_iter()
            .find(|line| line.id == id)
            .map(|line| RecordReceipt {
                seq: line.seq,
                at: line.at,
            }))
    }
}

/// The day of a segment's file name (`YYYY-MM-DD.jsonl`, nothing else), or `None`.
fn segment_day(file: &str) -> Option<NaiveDate> {
    let stem = file.strip_suffix(".jsonl")?;
    let day = NaiveDate::parse_from_str(stem, "%Y-%m-%d").ok()?;
    (day.format("%Y-%m-%d").to_string() == stem).then_some(day)
}

fn read_error(error: impl std::fmt::Display) -> RecordRefusal {
    other(format!("reading the project repository: {error}"))
}

/// The log `name` at `commit`.
async fn read_log(
    repo: &ProjectRepo,
    commit: &str,
    name: &LogName,
) -> Result<LogAt, RecordRefusal> {
    let git = repo.git();
    let repository = &repo.location().repository;
    let entries = git
        .ls_tree_r(repository, commit)
        .await
        .map_err(read_error)?;
    let records = format!("{RECORD_DIR}/");
    let prefix = format!("{RECORD_DIR}/{name}/");
    let mut logs = std::collections::BTreeSet::new();
    let mut found = Vec::new();
    for entry in entries {
        let Some(rest) = entry.path.strip_prefix(&records) else {
            continue;
        };
        if let Some((log, _)) = rest.split_once('/') {
            logs.insert(log.to_string());
        }
        if entry.kind != "blob" {
            continue;
        }
        if let Some(day) = entry.path.strip_prefix(&prefix).and_then(segment_day) {
            found.push((day, entry.path, entry.object));
        }
    }
    found.sort();
    let objects: Vec<String> = found.iter().map(|(_, _, object)| object.clone()).collect();
    let contents = git
        .cat_file_batch(repository, &objects)
        .await
        .map_err(read_error)?;
    let mut segments = Vec::new();
    for ((day, path, _), content) in found.into_iter().zip(contents) {
        let content = content.ok_or_else(|| other(format!("{path} is missing at {commit}")))?;
        let text =
            String::from_utf8(content).map_err(|_| other(format!("{path} is not UTF-8 text")))?;
        segments.push(Segment { day, path, text });
    }
    Ok(LogAt {
        logs: logs.len(),
        segments,
    })
}

/// The retention of `name` the project file at `commit` sets, else the default.
async fn retention(repo: &ProjectRepo, commit: &str, name: &LogName) -> u32 {
    let text = repo
        .git()
        .run(
            &repo.location().repository,
            &[
                "show",
                &format!("{commit}:{DEFINITIONS_DIR}/{PROJECT_FILE}"),
            ],
        )
        .await;
    text.ok()
        .and_then(|text| toml::from_str::<ProjectFile>(&text).ok())
        .map_or(DEFAULT_RETENTION_DAYS, |project| {
            RecordsConfig::from_project(&project).retention_for(name)
        })
}

/// Refuses a new log past [`MAX_LOGS`].
fn refuse_too_many(log: &LogAt) -> Result<(), RecordRefusal> {
    if log.segments.is_empty() && log.logs >= MAX_LOGS {
        return Err(RecordRefusal::TooManyLogs);
    }
    Ok(())
}

async fn try_append(
    repo: &ProjectRepo,
    append: &Prepared,
    now: DateTime<Utc>,
    cx: &mut AsyncApp,
) -> Try {
    match staged(repo, append, now, cx).await {
        Ok(Staged::Landed(receipt)) => Try::Done(Ok(receipt)),
        Ok(Staged::New {
            change_id,
            receipt,
            subject,
        }) => land(repo, &change_id, receipt, subject, append, cx).await,
        Err(refusal) => Try::Done(Err(refusal)),
    }
}

/// What staging a try left.
enum Staged {
    /// The log already holds the id.
    Landed(RecordReceipt),
    /// A change with the line, recorded and ready to land.
    New {
        change_id: String,
        receipt: RecordReceipt,
        subject: String,
    },
}

/// Lets go of every earlier open change of the id, gives back the receipt of a record of the id
/// already in main, else stages a new change with the line.
async fn staged(
    repo: &ProjectRepo,
    append: &Prepared,
    now: DateTime<Utc>,
    cx: &mut AsyncApp,
) -> Result<Staged, RecordRefusal> {
    let name = copy_name(&append.id);
    let earlier =
        earlier_changes(repo, &name, None).map_err(|error| other(format!("{error:#}")))?;
    for row in earlier
        .iter()
        .filter(|row| matches!(row.state, ChangeState::Open | ChangeState::Requested))
    {
        // A change that landed after all leaves its line in main, read below.
        let_go_of(repo, row, cx)
            .await
            .map_err(|refusal| other(refusal))?;
    }
    let main = repo
        .shown_commit()
        .await
        .map_err(|error| other(format!("reading main: {error:#}")))?;
    let log = read_log(repo, &main.0, &append.name).await?;
    if let Some(receipt) = log.receipt(&append.id)? {
        return Ok(Staged::Landed(receipt));
    }
    refuse_too_many(&log)?;

    let author = Author::workflow(RECORDS_WRITER);
    let copy = working_copy_named(repo, &name, &author, now)
        .await
        .map_err(|error| other(format!("making the working copy: {error:#}")))?;
    let staged = async {
        let base = repo
            .git()
            .rev_parse(&copy.path, "HEAD")
            .await
            .map_err(read_error)?
            .trim()
            .to_string();
        // Main may have moved between the read and the working copy.
        let log = if base == main.0 {
            log
        } else {
            let log = read_log(repo, &base, &append.name).await?;
            if let Some(receipt) = log.receipt(&append.id)? {
                return Ok(Err(receipt));
            }
            refuse_too_many(&log)?;
            log
        };
        let receipt = write_line(repo, append, &log, &copy.path, &base, now).await?;
        repo.record_record_append(
            &copy.change_id,
            &append.name,
            &CommitId(base),
            &append.id,
            &receipt.1,
        )
        .map_err(|error| other(format!("{error:#}")))?;
        Ok(Ok(receipt.0))
    }
    .await;
    match staged {
        Ok(Ok(receipt)) => Ok(Staged::New {
            change_id: copy.change_id,
            subject: format!("record: {} #{}", append.name, receipt.seq),
            receipt,
        }),
        Ok(Err(receipt)) => {
            abandon(repo, &copy.change_id, cx).await;
            Ok(Staged::Landed(receipt))
        }
        Err(refusal) => {
            abandon(repo, &copy.change_id, cx).await;
            Err(refusal)
        }
    }
}

/// Writes the next line of the log (as it is at `base`) into the working copy at `root`, and
/// deletes the segments past the log's retention; the line's receipt and the deleted paths.
async fn write_line(
    repo: &ProjectRepo,
    append: &Prepared,
    log: &LogAt,
    root: &Path,
    base: &str,
    now: DateTime<Utc>,
) -> Result<(RecordReceipt, Vec<String>), RecordRefusal> {
    let lines = log.lines()?;
    let newest = lines.last().map(|line| (line.seq, line.at));
    let (seq, at) = next_position(newest, now.trunc_subsecs(0))
        .ok_or_else(|| other(format!("log {} has no seq left", append.name)))?;
    let line = RecordLine {
        seq,
        at,
        id: append.id.clone(),
        fields: append.fields.clone(),
    }
    .encode();
    let line_cap = line_limit(append.limit);
    if line.len() > line_cap {
        log::warn!(
            "records: a record line of {} is {} bytes, limit {line_cap}",
            append.label,
            line.len()
        );
        return Err(RecordRefusal::TooLarge(format!(
            "record too large for \"{}\": line of {} bytes, limit {line_cap}",
            append.shown,
            line.len()
        )));
    }
    let path = segment_path(&append.name, at);
    let mut text = log
        .segments
        .iter()
        .find(|segment| segment.path == path)
        .map(|segment| segment.text.clone())
        .unwrap_or_default();
    if !text.is_empty() && !text.ends_with('\n') {
        return Err(other(format!("{path} does not end with a newline")));
    }
    text.push_str(&line);
    text.push('\n');

    let days: Vec<NaiveDate> = log.segments.iter().map(|segment| segment.day).collect();
    let days_kept = retention(repo, base, &append.name).await;
    let prune = expired_segments(&append.name, &days, days_kept, at);

    let map = |refusal: bongos_workflow::project_writes::DocumentRefusal| match refusal {
        bongos_workflow::project_writes::DocumentRefusal::Symlink => {
            other(format!("a path of log {} is a symlink", append.name))
        }
        refusal => other(refusal),
    };
    refuse_symlinks(root, &path).map_err(map)?;
    let file = root.join(&path);
    if let Some(parent) = file.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|error| other(format!("making {}: {error}", parent.display())))?;
    }
    refuse_symlinks(root, &path).map_err(map)?;
    std::fs::write(&file, text)
        .map_err(|error| other(format!("writing {}: {error}", file.display())))?;
    for pruned in &prune {
        refuse_symlinks(root, pruned).map_err(map)?;
        let file = root.join(pruned);
        std::fs::remove_file(&file)
            .map_err(|error| other(format!("deleting {}: {error}", file.display())))?;
    }
    Ok((RecordReceipt { seq, at }, prune))
}

/// Lands the change and judges how it ended; a change that did not land is abandoned.
async fn land(
    repo: &ProjectRepo,
    change_id: &str,
    receipt: RecordReceipt,
    subject: String,
    append: &Prepared,
    cx: &mut AsyncApp,
) -> Try {
    let meta = ChangeMeta::new(subject, Author::workflow(RECORDS_WRITER));
    let landed = land_change_with(
        repo,
        change_id,
        meta,
        NoVerdictPolicy::Retry(RECORD_LANDINGS),
        cx,
    )
    .await;
    let outcome = match &landed {
        Ok(LandingResult::Landed { .. }) => return Try::Done(Ok(receipt)),
        // Abandoned by a person: whoever abandoned it removes what is left of it.
        Ok(LandingResult::Abandoned) => return Try::Done(Err(other(LANDING_ABANDONED))),
        Ok(LandingResult::Conflict { .. }) => Try::Lost,
        Ok(LandingResult::Refused { reasons }) if lost_the_race(reasons) => Try::Lost,
        Ok(LandingResult::Refused { reasons }) => Try::Done(Err(refusal_of(reasons, append))),
        Ok(LandingResult::NoVerdict { reason }) => {
            Try::Done(Err(RecordRefusal::Unreachable(reason.to_string())))
        }
        other_result => Try::Done(Err(other(landing_cause(other_result)))),
    };
    abandon(repo, change_id, cx).await;
    outcome
}

/// Whether the refusals say another writer won the race: the log changed under the append, or
/// master moved during the landing.
pub(crate) fn lost_the_race(reasons: &[LandingRefusal]) -> bool {
    reasons.iter().any(|reason| {
        matches!(
            reason,
            LandingRefusal::Check {
                failure: CheckFailure::RecordChanged,
                ..
            } | LandingRefusal::MasterMoved { .. }
        )
    })
}

/// The refusal of a landing refused for anything but a lost race: the size limit of the segment
/// is [`RecordRefusal::TooLarge`], the cap on logs [`RecordRefusal::TooManyLogs`], and anything
/// else (the secrets check, a landing by pull request or without squashing) its own text.
fn refusal_of(reasons: &[LandingRefusal], append: &Prepared) -> RecordRefusal {
    let label = append.label.as_str();
    let texts = || reasons.iter().map(ToString::to_string).collect::<Vec<_>>();
    if reasons
        .iter()
        .any(|reason| matches!(reason, LandingRefusal::Check { check, .. } if check == SIZE_AND_KIND_CHECK))
    {
        if label == HOSTED_LOG {
            // The reasons name the log's path and its size, and may carry fields.
            log::warn!("records: the segment of {label} is over its size limit");
        } else {
            log::warn!("records: {}", texts().join("; "));
        }
        return RecordRefusal::TooLarge(format!(
            "record too large for \"{}\": the log's segment for the day is over its size limit",
            append.shown
        ));
    }
    if reasons.iter().any(|reason| {
        matches!(
            reason,
            LandingRefusal::Check {
                failure: CheckFailure::TooManyLogs,
                ..
            }
        )
    }) {
        return RecordRefusal::TooManyLogs;
    }
    other(texts().join("; "))
}
