//! The steps of one publish, from the refusals to the page and the record written back to the
//! diagram with `DiagramEdit::SetPublished`, outside the undo history.
//!
//! [`publish`] refuses first, writing and starting nothing: a human-only diagram, Claude not usable,
//! a publish of the same diagram going on, a skill that is too old. Then it scans the diagram's job
//! directories ([`scan_jobs`]): a valid result of an earlier run that the record does not hold yet
//! is adopted, so the next publish updates that page instead of making another; a job without a
//! result older than the timeout is removed, and a younger one is left, since another process may
//! still own it. Then the page is built from the shared snapshot, its summary is shown and Cancel or
//! Publish is asked. Cancel writes nothing. Publish writes the job directory (`request.json` and
//! `diagram.html`), runs the skill, checks its result against the request and records the url.
//! The diagram is published anew when it has no record for its task and slug, and updated in place
//! otherwise, where only the recorded url is accepted. Anything short of a recorded url leaves the
//! record and the clipboard alone and keeps the job directory, so a result that arrives late is
//! adopted by the next publish; the job directory of a recorded publish is removed.
//!
//! The flow talks to the app through [`PublishPorts`] (the checks, the page, the question, the
//! message line and the clipboard) and [`RecordPort`] (the diagram's record), so it runs in tests
//! without a window, a chat or a process.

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
use gpui::{App, AppContext as _, Entity, Task};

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
}

/// The diagram's publish record.
pub trait RecordPort {
    /// The record as the diagram holds it now.
    fn current(&self, cx: &App) -> Option<Published>;
    /// Writes `published` as the record, as an edit of the diagram as it is when written, so an
    /// edit made meanwhile is kept, and outside the undo history.
    fn write(&self, published: Published, cx: &mut App) -> Task<Result<(), String>>;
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

    fn write(&self, published: Published, cx: &mut App) -> Task<Result<(), String>> {
        let edits = vec![DiagramEdit::SetPublished(Some(published))];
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

/// What [`scan_jobs`] found in the diagram's job directories.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct JobScan {
    /// The newest valid result the record does not hold, to adopt.
    pub adopt: Option<String>,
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
/// without a valid result is removed once it started more than `timeout` before `now`, and left
/// while it is younger. Reads and removes files; call it off the main thread.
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
                let old = now.duration_since(started).is_ok_and(|age| age > timeout);
                if old && fs::remove_dir_all(&dir).is_ok() {
                    scan.removed.push(dir);
                }
            }
        }
    }
    found.sort_by_key(|(started, _, _)| *started);
    scan.adopt = found.last().map(|(_, url, _)| url.clone());
    scan.settled = found.into_iter().map(|(_, _, dir)| dir).collect();
    scan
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

        // The record that applies to this diagram here: a copy of the file made for another task
        // or under another slug has none, and is published as a new page.
        let mut recorded = cx
            .update(|cx| env.record.current(cx))
            .and_then(|published| {
                published
                    .applies_to(&target.task_id, &target.slug)
                    .then_some(published.url)
                    .flatten()
            });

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
        if let Some(url) = scan.adopt {
            let published = record_of(&target, &url, env.clock.now());
            let written = cx.update(|cx| env.record.write(published, cx)).await;
            if let Err(error) = written {
                return cx.update(|cx| {
                    fail(
                        format!("Could not record an earlier publish ({url}): {error}"),
                        cx,
                    )
                });
            }
            cx.update(|cx| {
                env.ports
                    .message(format!("Recovered an earlier publish: {url}"), cx)
            });
            remove_dirs(scan.settled, cx).await;
            recorded = Some(url);
        }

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
        if let Err(error) = cx.update(|cx| env.record.write(published, cx)).await {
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

/// Removes the directories `dirs` off the main thread; one that cannot be removed is left.
async fn remove_dirs(dirs: Vec<PathBuf>, cx: &mut gpui::AsyncApp) {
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
