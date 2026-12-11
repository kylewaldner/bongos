//! The steps of one publish, from the refusals to the page and the record written back to the
//! diagram with `DiagramEdit::SetPublished`, outside the undo history.
//!
//! [`publish`] refuses first, writing and starting nothing: a human-only diagram, Claude not usable,
//! a publish of the same diagram going on, a skill that is too old. Then it scans the diagram's job
//! directories ([`scan_jobs`]): a valid result of an earlier run that the record does not hold yet
//! is adopted, so the next publish updates that page instead of making another (the urls of any
//! other such results are named in the message); a job without a result older than twice the
//! timeout is removed, and a younger one is left, since another process may still own it. Then the
//! page is built from the shared snapshot, its summary is shown and Cancel or
//! Publish is asked. Cancel writes nothing. Publish writes the job directory (`request.json` and
//! `diagram.html`), runs the skill, checks its result against the request and records the url.
//! The diagram is published anew when it has no record for its task and slug, and updated in place
//! otherwise, where only the recorded url is accepted. Anything short of a recorded url leaves the
//! record and the clipboard alone and keeps the job directory, so a result that arrives late is
//! adopted by the next publish; the job directory of a recorded publish is removed.
//!
//! [`open_published`] opens the recorded page. [`unpublish`] runs the same scan, then clears the
//! record before it asks whether to delete the page or keep it live, unlinked, and purges the
//! diagram's job directories once the record is clear; deleting runs the skill on the recorded url
//! only. A crash after the clear leaves the page live and unlinked, as
//! keeping it does.
//!
//! The flow talks to the app through [`PublishPorts`] (the checks, the page, the questions, the
//! message line, the clipboard and the browser) and [`RecordPort`] (the diagram's record), so it
//! runs in tests without a window, a chat or a process.

use std::collections::hash_map::RandomState;
use std::fs;
use std::hash::{BuildHasher as _, Hasher as _};
use std::io;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use bongos_diagram_model::{Published, format_rfc3339};
use bongos_diagram_share::result::{PublishRequest, RequestMode, SkillOutcome, UrlPolicy, parse};
use bongos_diagram_share::summary::SummaryMode;
use bongos_review_model::clock::Clock;
use bongos_work_model::files::write_atomic;
use gpui::{App, AppContext as _, AsyncApp, Entity, Task};

use crate::publish::html_export::BuiltHtml;
use crate::publish::skill_run::{REQUEST_FILE, RunError, RunGuard, SkillJob, SkillRunner};
use crate::store::DiagramStore;
use crate::store::artifacts::publish_dir_key;
use crate::store::edit::DiagramEdit;

/// The page a job uploads, in its job directory.
pub const HTML_FILE: &str = "diagram.html";

/// The file the skill writes its result to, in the job directory.
pub const RESULT_FILE: &str = "result.json";

/// The schema of the request files this flow writes.
const REQUEST_SCHEMA: u32 = 1;

/// The diagram a publish is for.
#[derive(Clone, Debug, PartialEq)]
pub struct PublishTarget {
    pub task_dir: PathBuf,
    pub task_id: String,
    pub slug: String,
    /// The diagram's title, for messages.
    pub title: String,
}

impl PublishTarget {
    /// The folder of the diagram's job directories: `<task dir>/exports/.publish/<slug>`.
    pub fn jobs_dir(&self) -> PathBuf {
        self.task_dir.join(publish_dir_key(&self.slug))
    }
}

/// What the flow needs from the app around it.
pub trait PublishPorts {
    /// Whether the diagram is human-only now, or whether it is cannot be told.
    fn human_only(&self, cx: &App) -> bool;
    /// Builds the page from the diagram's shared snapshot.
    fn build(&self, cx: &mut App) -> Task<Result<BuiltHtml, String>>;
    /// Shows `summary` and asks Cancel or go on; resolves `true` only for going on.
    fn confirm(&self, summary: String, mode: SummaryMode, cx: &mut App) -> Task<bool>;
    /// Shows `text` on the message line.
    fn message(&self, text: String, cx: &mut App);
    /// Puts `text` on the clipboard.
    fn copy(&self, text: String, cx: &mut App);
    /// Asks whether the unlinked page at `url` of the diagram `title` is deleted
    /// ([`DELETE_CHOICE`]) or kept live ([`KEEP_CHOICE`]); resolves `true` only for deleting.
    fn choose_delete(&self, title: String, url: String, cx: &mut App) -> Task<bool>;
    /// Opens `url` in the browser.
    fn open_url(&self, url: &str, cx: &mut App);
}

/// The diagram's publish record.
pub trait RecordPort {
    /// The record as the diagram holds it now.
    fn current(&self, cx: &App) -> Option<Published>;
    /// Writes `published` as the record (`None` clears it), as an edit of the diagram as it is
    /// when written, so an edit made meanwhile is kept, and outside the undo history.
    fn write(&self, published: Option<Published>, cx: &mut App) -> Task<Result<(), String>>;
}

/// The row of the unpublish question that deletes the page.
pub const DELETE_CHOICE: &str = "Delete the artifact";

/// The row of the unpublish question that keeps the page live, unlinked.
pub const KEEP_CHOICE: &str = "Keep it live (unlinked)";

/// The url of `published` when it is a complete https record for the diagram `slug` of the task
/// `task_id`: the record publish updates, open published opens, unpublish takes down and the
/// list shows. Any other record is treated as none.
pub fn applicable_url<'a>(published: &'a Published, task_id: &str, slug: &str) -> Option<&'a str> {
    let url = published.url.as_deref()?;
    (published.applies_to(task_id, slug) && url.starts_with("https://")).then_some(url)
}

/// The message a diagram without an applicable record gets from open published and unpublish.
pub fn not_published_message(title: &str) -> String {
    format!("{title} is not published")
}

/// The message of an adopted earlier publish at `url`, naming the urls of the other results found.
pub fn recovered_message(url: &str, also: &[String]) -> String {
    if also.is_empty() {
        format!("Recovered an earlier publish: {url}")
    } else {
        format!(
            "Recovered an earlier publish: {url} (also left: {})",
            also.join(", ")
        )
    }
}

/// The message of a page that was unlinked but not deleted by a run.
pub fn delete_in_claude_message(url: &str) -> String {
    format!("Delete it in Claude: {url}")
}

/// The record of the diagram `slug` of the task in `task_dir`, kept in the diagram store.
pub struct StoreRecord {
    pub store: Entity<DiagramStore>,
    pub task_dir: PathBuf,
    pub slug: String,
}

impl RecordPort for StoreRecord {
    fn current(&self, cx: &App) -> Option<Published> {
        let diagram = self.store.read(cx).diagram(&self.task_dir, &self.slug)?;
        diagram.bongos.as_ref()?.published.clone()
    }

    fn write(&self, published: Option<Published>, cx: &mut App) -> Task<Result<(), String>> {
        let edits = vec![DiagramEdit::SetPublished(published)];
        let write = self.store.update(cx, |store, cx| {
            store.edit_once(&self.task_dir, &self.slug, edits, cx)
        });
        cx.background_spawn(async move { write.await.map(drop).map_err(|error| error.to_string()) })
    }
}

/// Everything a publish runs with.
pub struct PublishEnv {
    pub ports: Rc<dyn PublishPorts>,
    pub record: Rc<dyn RecordPort>,
    pub runner: Rc<dyn SkillRunner>,
    pub clock: Arc<dyn Clock>,
    /// `diagram.publish_timeout_secs`: how long a job without a result may be another run's.
    pub timeout: Duration,
    pub policy: UrlPolicy,
}

/// How a publish ended.
#[derive(Clone, Debug, PartialEq)]
pub enum PublishOutcome {
    /// Refused before anything was written or started; holds the message shown.
    Refused(String),
    /// Cancel was chosen: nothing was written or started.
    Cancelled,
    /// The page is at `url`, which is recorded and copied.
    Published { url: String },
    /// Something failed; holds the message shown. The record and the clipboard are as they were.
    Failed(String),
}

/// How an unpublish ended.
#[derive(Clone, Debug, PartialEq)]
pub enum UnpublishOutcome {
    /// Refused before anything was written or started; holds the message shown.
    Refused(String),
    /// The diagram has no applicable record; nothing was written or started.
    NotPublished,
    /// The record is cleared and the page at `url` is left live, unlinked.
    KeptLive { url: String },
    /// The record is cleared and the page at `url` is deleted.
    Deleted { url: String },
    /// The record is cleared but the page at `url` may still be live; holds the message shown.
    DeleteFailed { url: String, message: String },
    /// Something failed before the record was cleared; holds the message shown.
    Failed(String),
}

/// What [`scan_jobs`] found in the diagram's job directories.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct JobScan {
    /// The newest valid result the record does not hold, to adopt.
    pub adopt: Option<String>,
    /// The urls of the other valid results the record does not hold, oldest first, without the
    /// adopted one; named in the message, since only one page can be recorded.
    pub also: Vec<String>,
    /// The job directories holding a valid result that the record does not hold yet; removed once
    /// the record holds the adopted one.
    pub settled: Vec<PathBuf>,
    /// The job directories removed by the scan.
    pub removed: Vec<PathBuf>,
}

/// Scans the job directories in `jobs_dir` of the diagram `slug` of the task `task_id`. A job is the
/// diagram's when its `request.json` reads and names this task and slug; others are left alone.
/// A job whose `result.json` is a valid created or updated result for its request is adopted unless
/// its url is `recorded`, the url the record holds; then the job is done and is removed. A job
/// without a valid result is removed once it started more than twice `timeout` before `now`, and
/// left while it is younger: a run stamps its start before it writes its job, so another process
/// still within its timeout keeps its job. Reads and removes files; call it off the main thread.
pub fn scan_jobs(
    jobs_dir: &Path,
    task_id: &str,
    slug: &str,
    recorded: Option<&str>,
    now: SystemTime,
    timeout: Duration,
    policy: &UrlPolicy,
) -> JobScan {
    let mut scan = JobScan::default();
    let Ok(entries) = fs::read_dir(jobs_dir) else {
        return scan;
    };
    let mut found: Vec<(u64, String, PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        // A symbolic link is never followed, so nothing outside the folder is read or removed.
        if !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            continue;
        }
        let dir = entry.path();
        let Some(request) = read_request(&dir) else {
            continue;
        };
        if request.task.as_deref() != Some(task_id) || request.slug.as_deref() != Some(slug) {
            continue;
        }
        let outcome = fs::read(dir.join(RESULT_FILE))
            .ok()
            .and_then(|bytes| parse(&bytes, &request, policy).ok());
        match outcome {
            Some(SkillOutcome::Created { url } | SkillOutcome::Updated { url }) => {
                if recorded == Some(url.as_str()) {
                    if fs::remove_dir_all(&dir).is_ok() {
                        scan.removed.push(dir);
                    }
                } else {
                    found.push((request.started.unwrap_or(0), url, dir));
                }
            }
            _ => {
                let Some(started) = request.started else {
                    continue;
                };
                let started = SystemTime::UNIX_EPOCH + Duration::from_secs(started);
                let old = now
                    .duration_since(started)
                    .is_ok_and(|age| age > timeout.saturating_mul(2));
                if old && fs::remove_dir_all(&dir).is_ok() {
                    scan.removed.push(dir);
                }
            }
        }
    }
    found.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.2.cmp(&b.2)));
    scan.adopt = found.last().map(|(_, url, _)| url.clone());
    for (_, url, _) in &found {
        if Some(url) != scan.adopt.as_ref() && !scan.also.contains(url) {
            scan.also.push(url.clone());
        }
    }
    scan.settled = found.into_iter().map(|(_, _, dir)| dir).collect();
    scan
}

/// Removes every job directory in `jobs_dir` of the diagram `slug` of the task `task_id`, with or
/// without a result; one that cannot be removed is left.
fn purge_jobs(jobs_dir: &Path, task_id: &str, slug: &str) {
    let Ok(entries) = fs::read_dir(jobs_dir) else {
        return;
    };
    for entry in entries.flatten() {
        if !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            continue;
        }
        let dir = entry.path();
        let Some(request) = read_request(&dir) else {
            continue;
        };
        if request.task.as_deref() == Some(task_id) && request.slug.as_deref() == Some(slug) {
            fs::remove_dir_all(&dir).ok();
        }
    }
}

fn read_request(dir: &Path) -> Option<PublishRequest> {
    let bytes = fs::read(dir.join(REQUEST_FILE)).ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// A nonce no other run has: random, never derived from the clock.
fn new_nonce() -> String {
    let mut hasher = RandomState::new().build_hasher();
    hasher.write_u64(std::process::id().into());
    let first = hasher.finish();
    let second = RandomState::new().build_hasher().finish();
    format!("{first:016x}{second:016x}")
}

/// Writes the job directory `dir`: its request first, then the page.
fn write_job(dir: &Path, request: &PublishRequest, html: &str) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    let json = serde_json::to_vec_pretty(request).map_err(io::Error::other)?;
    write_atomic(&dir.join(REQUEST_FILE), &json)?;
    write_atomic(&dir.join(HTML_FILE), html.as_bytes())
}

/// The record of a publish of `target` at `url`, made at `at`.
fn record_of(target: &PublishTarget, url: &str, at: SystemTime) -> Published {
    Published {
        url: Some(url.to_string()),
        at: Some(format_rfc3339(at)),
        task: Some(target.task_id.clone()),
        slug: Some(target.slug.clone()),
        ..Published::default()
    }
}

/// The message a human-only diagram is refused with.
pub fn human_only_message(title: &str) -> String {
    format!("{title} is human-only; share it with `C-c d h` to publish")
}

/// `diagram: publish` on `target`. See the module's documentation for the steps.
pub fn publish(target: PublishTarget, env: PublishEnv, cx: &mut App) -> Task<PublishOutcome> {
    let refuse = |text: String, cx: &mut App| {
        env.ports.message(text.clone(), cx);
        Task::ready(PublishOutcome::Refused(text))
    };
    if env.ports.human_only(cx) {
        return refuse(human_only_message(&target.title), cx);
    }
    if !env.runner.claude_ready(cx) {
        return refuse(RunError::ClaudeOnly.to_string(), cx);
    }
    let Some(guard) = RunGuard::acquire_publish(&target.task_dir, &target.slug) else {
        let title = target.title;
        return refuse(RunError::AlreadyRunning { title }.to_string(), cx);
    };
    if let Err(error) = env.runner.check_skill(cx) {
        return refuse(error.to_string(), cx);
    }
    cx.spawn(async move |cx| {
        let _guard = guard;
        let fail = |text: String, cx: &mut App| {
            env.ports.message(text.clone(), cx);
            PublishOutcome::Failed(text)
        };

        // A copy of the file made for another task or under another slug has no record here, and
        // is published as a new page.
        let recorded = match recover(&target, &env, cx).await {
            Ok(recorded) => recorded,
            Err(text) => return PublishOutcome::Failed(text),
        };

        let mode = match &recorded {
            Some(url) => RequestMode::Update { url: url.clone() },
            None => RequestMode::Create,
        };
        let built = match cx.update(|cx| env.ports.build(cx)).await {
            Ok(built) => built,
            Err(error) => return cx.update(|cx| fail(format!("Could not publish: {error}"), cx)),
        };
        let summary_mode = SummaryMode::Publish {
            update: recorded.clone(),
        };
        let summary = built.summary(&summary_mode);
        let confirmed = cx
            .update(|cx| env.ports.confirm(summary, summary_mode, cx))
            .await;
        if !confirmed {
            return PublishOutcome::Cancelled;
        }
        // The diagram may have been hidden while the question was up.
        if cx.update(|cx| env.ports.human_only(cx)) {
            let text = human_only_message(&target.title);
            return cx.update(|cx| {
                env.ports.message(text.clone(), cx);
                PublishOutcome::Refused(text)
            });
        }

        let started = env
            .clock
            .now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map_or(0, |since| since.as_secs());
        let nonce = new_nonce();
        let job_dir = target.jobs_dir().join(&nonce);
        let request = PublishRequest {
            schema: REQUEST_SCHEMA,
            nonce,
            mode,
            html: job_dir.join(HTML_FILE).display().to_string(),
            result: job_dir.join(RESULT_FILE).display().to_string(),
            started: Some(started),
            task: Some(target.task_id.clone()),
            slug: Some(target.slug.clone()),
        };
        let written = {
            let (dir, request, html) = (job_dir.clone(), request.clone(), built.html);
            cx.background_spawn(async move { write_job(&dir, &request, &html) })
                .await
        };
        if let Err(error) = written {
            return cx.update(|cx| fail(format!("Could not publish: {error}"), cx));
        }

        let job = SkillJob {
            request: request.clone(),
            job_dir: job_dir.clone(),
            task_id: target.task_id.clone(),
            task_dir: target.task_dir.clone(),
            slug: target.slug.clone(),
            title: target.title.clone(),
        };
        let bytes = match cx.update(|cx| env.runner.run(job, cx)).await {
            Ok(bytes) => bytes,
            Err(error) => return cx.update(|cx| fail(error.to_string(), cx)),
        };
        let url = match parse(&bytes, &request, &env.policy) {
            Ok(SkillOutcome::Created { url } | SkillOutcome::Updated { url }) => url,
            Ok(SkillOutcome::Failed { reason }) => {
                return cx.update(|cx| fail(format!("Publishing failed: {reason}"), cx));
            }
            Ok(SkillOutcome::Deleted { .. }) => {
                let error = bongos_diagram_share::result::ResultError::ActionMismatch;
                return cx.update(|cx| fail(format!("Could not publish: {error}"), cx));
            }
            Err(error) => return cx.update(|cx| fail(format!("Could not publish: {error}"), cx)),
        };
        let published = record_of(&target, &url, env.clock.now());
        if let Err(error) = cx.update(|cx| env.record.write(Some(published), cx)).await {
            return cx.update(|cx| {
                fail(
                    format!("Published {url}, but it could not be recorded: {error}"),
                    cx,
                )
            });
        }
        remove_dirs(vec![job_dir], cx).await;
        cx.update(|cx| {
            env.ports.copy(url.clone(), cx);
            env.ports.message(format!("Published {url} (copied)"), cx);
        });
        PublishOutcome::Published { url }
    })
}

/// The url of the record that applies to `target` now, if any.
fn recorded_url(target: &PublishTarget, record: &dyn RecordPort, cx: &App) -> Option<String> {
    let published = record.current(cx)?;
    applicable_url(&published, &target.task_id, &target.slug).map(str::to_string)
}

/// Scans the job directories of `target` ([`scan_jobs`]) and records the result it adopts, saying
/// so. Resolves to the url of the applicable record after that, or to the message shown when the
/// adopted result could not be recorded.
async fn recover(
    target: &PublishTarget,
    env: &PublishEnv,
    cx: &mut AsyncApp,
) -> Result<Option<String>, String> {
    let recorded = cx.update(|cx| recorded_url(target, env.record.as_ref(), cx));
    let scan = {
        let (jobs_dir, task_id, slug) = (
            target.jobs_dir(),
            target.task_id.clone(),
            target.slug.clone(),
        );
        let (recorded, now) = (recorded.clone(), env.clock.now());
        let (timeout, policy) = (env.timeout, env.policy.clone());
        cx.background_spawn(async move {
            scan_jobs(
                &jobs_dir,
                &task_id,
                &slug,
                recorded.as_deref(),
                now,
                timeout,
                &policy,
            )
        })
        .await
    };
    let Some(url) = scan.adopt else {
        return Ok(recorded);
    };
    let published = record_of(target, &url, env.clock.now());
    if let Err(error) = cx.update(|cx| env.record.write(Some(published), cx)).await {
        let text = format!("Could not record an earlier publish ({url}): {error}");
        cx.update(|cx| env.ports.message(text.clone(), cx));
        return Err(text);
    }
    cx.update(|cx| env.ports.message(recovered_message(&url, &scan.also), cx));
    remove_dirs(scan.settled, cx).await;
    Ok(Some(url))
}

/// `diagram: open published` on `target`: opens the page of its applicable record, else says it is
/// not published. Resolves to the url opened.
pub fn open_published(
    target: &PublishTarget,
    ports: &dyn PublishPorts,
    record: &dyn RecordPort,
    cx: &mut App,
) -> Option<String> {
    match recorded_url(target, record, cx) {
        Some(url) => {
            ports.open_url(&url, cx);
            Some(url)
        }
        None => {
            ports.message(not_published_message(&target.title), cx);
            None
        }
    }
}

/// Writes the request of a delete job in `dir`; no page is written.
fn write_request(dir: &Path, request: &PublishRequest) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    let json = serde_json::to_vec_pretty(request).map_err(io::Error::other)?;
    write_atomic(&dir.join(REQUEST_FILE), &json)
}

/// `diagram: unpublish` on `target`. Refused while a publish or unpublish of the same diagram goes
/// on. Runs the scan of [`publish`] first, so an earlier publish left unrecorded is taken down too.
/// Without an applicable record it says so and does nothing else. Otherwise it clears the record
/// before anything else, keeping the url in memory only, then asks: keeping the page live runs
/// nothing; deleting runs the skill in `Delete` mode on the recorded url and accepts only a result
/// for that url. A delete that fails names the url so it can be deleted by hand; the record stays
/// cleared. The job directory is removed after a delete that went through.
pub fn unpublish(target: PublishTarget, env: PublishEnv, cx: &mut App) -> Task<UnpublishOutcome> {
    let Some(guard) = RunGuard::acquire_publish(&target.task_dir, &target.slug) else {
        let text = RunError::AlreadyRunning {
            title: target.title,
        }
        .to_string();
        env.ports.message(text.clone(), cx);
        return Task::ready(UnpublishOutcome::Refused(text));
    };
    cx.spawn(async move |cx| {
        let _guard = guard;
        let url = match recover(&target, &env, cx).await {
            Ok(Some(url)) => url,
            Ok(None) => {
                let text = not_published_message(&target.title);
                cx.update(|cx| env.ports.message(text, cx));
                return UnpublishOutcome::NotPublished;
            }
            Err(text) => return UnpublishOutcome::Failed(text),
        };

        // Cleared first: from here on a crash leaves the page live and unlinked, as keeping it does.
        if let Err(error) = cx.update(|cx| env.record.write(None, cx)).await {
            let text = format!("Could not unpublish {}: {error}", target.title);
            cx.update(|cx| env.ports.message(text.clone(), cx));
            return UnpublishOutcome::Failed(text);
        }

        // Left behind, a late result of an earlier publish would be adopted by the next publish and
        // record the page again; the recovery above already took the one worth unpublishing.
        {
            let jobs_dir = target.jobs_dir();
            let (task_id, slug) = (target.task_id.clone(), target.slug.clone());
            cx.background_spawn(async move { purge_jobs(&jobs_dir, &task_id, &slug) })
                .await;
        }

        let delete = cx
            .update(|cx| {
                env.ports
                    .choose_delete(target.title.clone(), url.clone(), cx)
            })
            .await;
        if !delete {
            cx.update(|cx| {
                env.ports.message(
                    format!("Unpublished {}; {url} stays live (unlinked)", target.title),
                    cx,
                )
            });
            return UnpublishOutcome::KeptLive { url };
        }

        let delete_failed = |reason: String, cx: &mut App| {
            let message = format!("{reason}. {}", delete_in_claude_message(&url));
            env.ports.message(message.clone(), cx);
            UnpublishOutcome::DeleteFailed {
                url: url.clone(),
                message,
            }
        };
        let started = env
            .clock
            .now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map_or(0, |since| since.as_secs());
        let nonce = new_nonce();
        let job_dir = target.jobs_dir().join(&nonce);
        let request = PublishRequest {
            schema: REQUEST_SCHEMA,
            nonce,
            mode: RequestMode::Delete { url: url.clone() },
            html: job_dir.join(HTML_FILE).display().to_string(),
            result: job_dir.join(RESULT_FILE).display().to_string(),
            started: Some(started),
            task: Some(target.task_id.clone()),
            slug: Some(target.slug.clone()),
        };
        let written = {
            let (dir, request) = (job_dir.clone(), request.clone());
            cx.background_spawn(async move { write_request(&dir, &request) })
                .await
        };
        if let Err(error) = written {
            return cx
                .update(|cx| delete_failed(format!("Could not delete the page: {error}"), cx));
        }
        let job = SkillJob {
            request: request.clone(),
            job_dir: job_dir.clone(),
            task_id: target.task_id.clone(),
            task_dir: target.task_dir.clone(),
            slug: target.slug.clone(),
            title: target.title.clone(),
        };
        let bytes = match cx.update(|cx| env.runner.run(job, cx)).await {
            Ok(bytes) => bytes,
            Err(error) => return cx.update(|cx| delete_failed(error.to_string(), cx)),
        };
        match parse(&bytes, &request, &env.policy) {
            Ok(SkillOutcome::Deleted { url: deleted }) if deleted == url => {}
            Ok(SkillOutcome::Failed { reason }) => {
                return cx.update(|cx| delete_failed(format!("Deleting failed: {reason}"), cx));
            }
            Ok(_) => {
                let error = bongos_diagram_share::result::ResultError::ActionMismatch;
                return cx.update(|cx| delete_failed(format!("Could not delete: {error}"), cx));
            }
            Err(error) => {
                return cx.update(|cx| delete_failed(format!("Could not delete: {error}"), cx));
            }
        }
        remove_dirs(vec![job_dir], cx).await;
        cx.update(|cx| env.ports.message(format!("Deleted {url}"), cx));
        UnpublishOutcome::Deleted { url }
    })
}

/// Removes the directories `dirs` off the main thread; one that cannot be removed is left.
async fn remove_dirs(dirs: Vec<PathBuf>, cx: &mut AsyncApp) {
    cx.background_spawn(async move {
        for dir in dirs {
            fs::remove_dir_all(&dir).ok();
        }
    })
    .await;
}

#[cfg(test)]
#[path = "flow_tests.rs"]
mod tests;
