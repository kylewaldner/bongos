//! [`Documents`], the document sink: one request is one document a workflow node writes into the
//! `documents/` folder of its task (or group) in the run's project repository. In order: refuse
//! "project writes are off" with nothing written; refuse a document over the size limits
//! (`size-and-kind`, judged before anything is made); resolve the run's project; make a working
//! copy as the workflow (never a run tree or a code worktree), refuse a symlink in the document's
//! path, write the document there; record the document write of the change
//! (`ProjectRepo::record_document_write`, so the landing runs `document-confined` and
//! `document-unchanged` and its commit carries the `Bongos-Document-*` trailers; the text of the
//! change never carries them); write the row `graph/submitted/<change id>` in the run's project
//! state; then land it, waiting through a landing with no verdict.
//!
//! A write is found again by its [`write_key`]: the run, node, attempt and path give the name of
//! its working copy (`doc-<key>`), so a write that came back after a crash (or [`state`] asked
//! after one) finds its change. As a resubmitted graph edit does, it lets go of every earlier
//! change of the key that is still open (waiting for a landing of it to end) and lands a new
//! one, built from the commit the first read the document at; one that landed gives its receipt
//! back, so a key never has two commits. A refused landing abandons its change, so no working
//! copy remains; a document that changed on main since the run read it is refused as
//! [`DocumentRefusal::Conflict`].
//!
//! [`state`]: DocumentSink::state

use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;

use bongos_project_repo::{
    AbandonRefused, ChangeFilter, ChangeRow, ChangeState, CommitId, DOCUMENT_CHANGED,
    LANDING_ABANDONED, LandingResult, ProjectRepo,
};
use bongos_project_repo_model::ChangeMeta;
use bongos_project_repo_model::checks::{
    BINARY_SNIFF_BYTES, CheckOutcome, FileFacts, IMAGE_EXTENSIONS, SizeLimits, size_and_kind,
};
use bongos_work_model::Author;
use bongos_workflow::WorkflowsSettings;
use bongos_workflow::project_writes::{
    DocumentReceipt, DocumentRefusal, DocumentSink, DocumentWrite, DocumentWriteState,
};
use chrono::{DateTime, Utc};
use gpui::{App, AsyncApp, Task};
use settings::Settings as _;

use crate::edits::{
    OpenProject, PendingLanding, PendingLandings, ProjectList, SubmittedRow, abandon, land_change,
    landing_cause, named_after, next_end, submitted_row, workflow_author, working_copy_named,
    write_submitted_row,
};
use crate::scope_hook::{GraphRun, RunLookup};

/// The working copy name a write's change is made under, before it is made free: `doc-<key>`.
fn copy_name(key: &str) -> String {
    format!("doc-{key}")
}

/// The key of a document write, the same for the same write after a crash: derived from the run,
/// the node, the attempt and the path, so two documents of one node never share a change. Its
/// change is found by this key ([`Documents::state`]).
pub fn write_key(request: &DocumentWrite) -> String {
    let name = format!(
        "bongos-document-write\n{}\n{}\n{}\n{}",
        request.run,
        request.node,
        request.attempt,
        request.path.as_str()
    );
    uuid::Uuid::new_v5(&uuid::Uuid::NAMESPACE_OID, name.as_bytes()).to_string()
}

/// Whether `workflows.project_writes` is on now.
pub fn project_writes_on(cx: &App) -> bool {
    WorkflowsSettings::try_get(cx).is_some_and(|settings| settings.project_writes)
}

fn other(cause: impl std::fmt::Display) -> DocumentRefusal {
    DocumentRefusal::Other(format!("{cause}"))
}

/// The document sink.
pub struct Documents {
    projects: ProjectList,
    runs: Arc<dyn RunLookup>,
    pending: PendingLandings,
    now: Rc<dyn Fn() -> DateTime<Utc>>,
    limits: SizeLimits,
}

impl Documents {
    /// A sink landing in the project of the run it is asked about, found through `runs` among
    /// `projects`.
    pub fn new(projects: ProjectList, runs: Arc<dyn RunLookup>) -> Self {
        Self {
            projects,
            runs,
            pending: PendingLandings::default(),
            now: Rc::new(Utc::now),
            limits: SizeLimits::default(),
        }
    }

    /// The same sink, reading the time from `now`.
    pub fn with_clock(mut self, now: Rc<dyn Fn() -> DateTime<Utc>>) -> Self {
        self.now = now;
        self
    }

    /// The landings in flight, by run, key and path.
    pub fn pending(&self) -> PendingLandings {
        self.pending.clone()
    }

    /// The run's project and the run, or why the write cannot be made.
    fn target(&self, request: &DocumentWrite, cx: &App) -> Result<Target, DocumentRefusal> {
        let run = self.runs.run(&request.run).ok_or_else(|| {
            other(format!(
                "the run {} is not live in this process",
                request.run
            ))
        })?;
        let project_id = run
            .project
            .as_ref()
            .map(|repo| repo.location().id.clone())
            .ok_or_else(|| other("the run's project is not an open project repository"))?;
        let project = (self.projects)(cx)
            .into_iter()
            .find(|project| project.id() == project_id)
            .ok_or_else(|| other("the run's project is not an open project repository"))?;
        Ok(Target { project, run })
    }
}

/// The project a write lands in, and its run.
struct Target {
    project: OpenProject,
    run: GraphRun,
}

impl DocumentSink for Documents {
    fn write(
        &self,
        request: DocumentWrite,
        cx: &mut App,
    ) -> Task<Result<DocumentReceipt, DocumentRefusal>> {
        if !project_writes_on(cx) {
            return Task::ready(Err(DocumentRefusal::Off));
        }
        if let Err(refusal) = check_size(&request, self.limits) {
            return Task::ready(Err(refusal));
        }
        let target = match self.target(&request, cx) {
            Ok(target) => target,
            Err(refusal) => return Task::ready(Err(refusal)),
        };
        let pending = self.pending.clone();
        let now = (self.now)();
        cx.spawn(async move |cx| {
            let key = (
                request.run.clone(),
                request.node.clone(),
                request.path.as_str().to_string(),
            );
            let result = submit(&request, &target, &pending, now, cx).await;
            pending.borrow_mut().remove(&key);
            cx.update(|cx| {
                bongos_work_engine::registry_engine::NeedsYouRegistry::changed(cx);
                bongos_workflow::NodeStatusSources::changed(cx);
            });
            result
        })
    }

    /// Landed or abandoned as the change's row says; open while its change is open and the
    /// engine recorded it as submitted. A key with no change, or one made but not yet recorded
    /// (a write that comes again carries on from it), is unknown.
    fn state(&self, change_id: &str, cx: &mut App) -> Task<DocumentWriteState> {
        let projects = (self.projects)(cx);
        let base = copy_name(change_id);
        let state = projects
            .iter()
            .filter_map(|project| {
                earlier_changes(&project.repo, &base)
                    .ok()?
                    .into_iter()
                    .map(|row| state_of(&project.repo, &row))
                    .max_by_key(|state| rank(*state))
            })
            .max_by_key(|state| rank(*state))
            .unwrap_or(DocumentWriteState::Unknown);
        Task::ready(state)
    }
}

/// How far a change got, to pick the one that counts among the changes of a key.
fn rank(state: DocumentWriteState) -> u8 {
    match state {
        DocumentWriteState::Landed => 3,
        DocumentWriteState::Open => 2,
        DocumentWriteState::Abandoned => 1,
        DocumentWriteState::Unknown => 0,
    }
}

fn state_of(repo: &ProjectRepo, row: &ChangeRow) -> DocumentWriteState {
    match row.state {
        ChangeState::Landed => DocumentWriteState::Landed,
        ChangeState::Abandoned => DocumentWriteState::Abandoned,
        ChangeState::Open | ChangeState::Requested => match submitted_row(repo, &row.change_id) {
            Ok(Some(_)) => DocumentWriteState::Open,
            Ok(None) | Err(_) => DocumentWriteState::Unknown,
        },
    }
}

/// The changes of the key (whatever their state) whose working copy name is `base`, or `base`
/// made free with a number.
fn earlier_changes(repo: &ProjectRepo, base: &str) -> anyhow::Result<Vec<ChangeRow>> {
    let mut found = Vec::new();
    for state in [
        ChangeState::Landed,
        ChangeState::Open,
        ChangeState::Requested,
        ChangeState::Abandoned,
    ] {
        let filter = ChangeFilter {
            state: Some(state),
            ..ChangeFilter::default()
        };
        found.extend(
            repo.changes(&filter)?
                .into_iter()
                .filter(|row| named_after(&row.name, base)),
        );
    }
    Ok(found)
}

/// Refuses a document that is over its limit, or not a kind that lands, before anything is made.
fn check_size(request: &DocumentWrite, limits: SizeLimits) -> Result<(), DocumentRefusal> {
    let path = request.path.repo_path();
    let bytes = request.content.as_bytes();
    let len = bytes.len() as u64;
    let facts = FileFacts {
        path: &path,
        len,
        head: &bytes[..bytes.len().min(BINARY_SNIFF_BYTES)],
    };
    let CheckOutcome::Fail { message, .. } = size_and_kind([facts], limits) else {
        return Ok(());
    };
    let name = request.path.as_str();
    let image = name.rsplit_once('.').is_some_and(|(_, extension)| {
        IMAGE_EXTENSIONS.contains(&extension.to_ascii_lowercase().as_str())
    });
    let (limit, what) = if image {
        (limits.image_limit_bytes, "images")
    } else {
        (limits.text_file_limit_bytes, "text documents")
    };
    Err(DocumentRefusal::Other(if len > limit {
        format!(
            "{name} is {}; {what} are limited to {}",
            mib(len),
            mib(limit)
        )
    } else {
        message
    }))
}

/// `bytes` in MiB, with one decimal unless it is whole.
fn mib(bytes: u64) -> String {
    const MIB: u64 = 1024 * 1024;
    if bytes.is_multiple_of(MIB) {
        format!("{} MiB", bytes / MIB)
    } else {
        format!("{:.1} MiB", bytes as f64 / MIB as f64)
    }
}

/// Refuses a path (`repo_path`, from the root of `root`) whose target or any existing prefix is a
/// symlink: a write would go through it.
pub(crate) fn refuse_symlinks(root: &Path, repo_path: &str) -> Result<(), DocumentRefusal> {
    let mut current = root.to_path_buf();
    for segment in repo_path.split('/') {
        current.push(segment);
        match std::fs::symlink_metadata(&current) {
            Ok(meta) if meta.file_type().is_symlink() => return Err(DocumentRefusal::Symlink),
            Ok(_) => {}
            // Nothing of the path exists from here on.
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => break,
            Err(error) => return Err(other(format!("reading {}: {error}", current.display()))),
        }
    }
    Ok(())
}

/// Writes the document in the working copy at `root`, with the folders above it.
fn write_file(root: &Path, request: &DocumentWrite) -> Result<(), DocumentRefusal> {
    let repo_path = request.path.repo_path();
    refuse_symlinks(root, &repo_path)?;
    let path = root.join(&repo_path);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|error| other(format!("making {}: {error}", parent.display())))?;
    }
    // The folders just made may have been made through a link that appeared meanwhile.
    refuse_symlinks(root, &repo_path)?;
    std::fs::write(&path, request.content.as_bytes())
        .map_err(|error| other(format!("writing {}: {error}", path.display())))
}

/// Whether `repo_path` existed in the parent of `commit`: whether the commit replaced it.
async fn existed_before(repo: &ProjectRepo, commit: &str, repo_path: &str) -> bool {
    let listing = repo
        .git()
        .run(
            &repo.location().repository,
            &[
                "ls-tree",
                "--name-only",
                &format!("{commit}^"),
                "--",
                repo_path,
            ],
        )
        .await;
    match listing {
        Ok(listing) => !listing.trim().is_empty(),
        Err(error) => {
            log::warn!("documents: reading what {commit} replaced: {error}");
            false
        }
    }
}

async fn receipt(repo: &ProjectRepo, request: &DocumentWrite, commit: String) -> DocumentReceipt {
    let replaced = existed_before(repo, &commit, &request.path.repo_path()).await;
    DocumentReceipt {
        path: request.path.as_str().to_string(),
        commit,
        replaced,
    }
}

/// The refusal of a landing that ended without landing the document.
fn landing_refusal(
    request: &DocumentWrite,
    result: &anyhow::Result<LandingResult>,
) -> DocumentRefusal {
    let conflict = || DocumentRefusal::Conflict {
        path: request.path.as_str().to_string(),
    };
    match result {
        Ok(LandingResult::Refused { reasons })
            if reasons
                .iter()
                .any(|reason| reason.contains(DOCUMENT_CHANGED)) =>
        {
            conflict()
        }
        Ok(LandingResult::Conflict { files })
            if files
                .iter()
                .any(|file| *file == request.path.repo_path() || file == request.path.as_str()) =>
        {
            conflict()
        }
        other_result => other(landing_cause(other_result)),
    }
}

/// What an earlier try of a write left: its change landed (the commit), or a new change to land
/// through, made after the earlier open ones were let go of.
enum Change {
    Landed(String),
    New {
        change_id: String,
        path: std::path::PathBuf,
        /// The commit the let go change was read at, when the request names none.
        base: Option<String>,
    },
}

/// Lets go of the change `row` of an earlier try, as a resubmitted graph edit does: abandoned, so
/// no working copy remains, once any landing of it ended. `Some(commit)` when it landed after
/// all: its document is in main, and that landing is the write's.
async fn let_go_of(
    repo: &ProjectRepo,
    row: &ChangeRow,
    cx: &mut AsyncApp,
) -> Result<Option<String>, DocumentRefusal> {
    let id = &row.change_id;
    let mut events = repo.landing_events();
    loop {
        match cx.update(|cx| repo.abandon(id, cx)).await {
            Ok(()) | Err(AbandonRefused::Unknown(_)) => return Ok(None),
            Err(AbandonRefused::Landed { commit }) => return Ok(Some(commit)),
            // It holds the landing lock: its landing ends first, then it is let go of.
            Err(AbandonRefused::Landing) => {
                next_end(&mut events, id)
                    .await
                    .map_err(|error| other(format!("{error:#}")))?;
            }
            Err(AbandonRefused::Failed(error)) => {
                return Err(other(format!(
                    "abandoning the earlier change {id}: {error}"
                )));
            }
        }
    }
}

/// The change `request` lands through: the one that landed already (given back, never made a
/// second time), else a new one once every earlier open change of the key is let go of.
async fn change_of(
    repo: &ProjectRepo,
    request: &DocumentWrite,
    author: &Author,
    now: DateTime<Utc>,
    cx: &mut AsyncApp,
) -> Result<Change, DocumentRefusal> {
    let name = copy_name(&write_key(request));
    let earlier = earlier_changes(repo, &name).map_err(|error| other(format!("{error:#}")))?;
    if let Some(row) = earlier.iter().find(|row| row.state == ChangeState::Landed) {
        return Ok(Change::Landed(row.commit.clone().unwrap_or_default()));
    }
    let mut inherited = None;
    for row in earlier
        .iter()
        .filter(|row| matches!(row.state, ChangeState::Open | ChangeState::Requested))
    {
        // The first read of the document stays the one the write is judged against.
        let recorded = repo.document_write(&row.change_id).ok().flatten();
        if let Some(commit) = let_go_of(repo, row, cx).await? {
            return Ok(Change::Landed(commit));
        }
        inherited = inherited.or(recorded.map(|write| write.base));
    }
    let copy = working_copy_named(repo, &name, author, now)
        .await
        .map_err(|error| other(format!("making the working copy: {error:#}")))?;
    Ok(Change::New {
        change_id: copy.change_id,
        path: copy.path,
        base: inherited,
    })
}

async fn submit(
    request: &DocumentWrite,
    target: &Target,
    pending: &PendingLandings,
    now: DateTime<Utc>,
    cx: &mut AsyncApp,
) -> Result<DocumentReceipt, DocumentRefusal> {
    let repo = target.project.repo.clone();
    let run = &target.run;
    let author = workflow_author(&run.workflow, &request.run, &request.node.node);
    let (change_id, path, inherited) = match change_of(&repo, request, &author, now, cx).await? {
        Change::Landed(commit) => return Ok(receipt(&repo, request, commit).await),
        Change::New {
            change_id,
            path,
            base,
        } => (change_id, path, base),
    };
    match stage(&repo, request, target, &change_id, &path, inherited).await {
        Ok(()) => {}
        Err(refusal) => {
            abandon(&repo, &change_id, cx).await;
            return Err(refusal);
        }
    }

    pending.borrow_mut().insert(
        (
            request.run.clone(),
            request.node.clone(),
            request.path.as_str().to_string(),
        ),
        PendingLanding {
            repo: repo.clone(),
            project_title: target.project.title.clone(),
            change_id: change_id.clone(),
            task_id: run.run_task.clone().unwrap_or_default(),
            run_end: false,
            stopped: Rc::default(),
        },
    );
    // The landing commits the working copy: the text of the change names the writer and no
    // `Bongos-Document-*` line, which the landing adds from the record of the write.
    let meta = ChangeMeta {
        body: format!(
            "Written by node {} of run {}, attempt {}.",
            request.node, request.run, request.attempt
        ),
        ..ChangeMeta::new(
            format!("document: {} by {}", request.path.as_str(), run.workflow),
            author,
        )
    };
    let landed = land_change(&repo, &change_id, meta, cx).await;
    match landed {
        Ok(LandingResult::Landed { commit }) => Ok(receipt(&repo, request, commit).await),
        // Abandoned by a person: whoever abandoned it removes what is left of it.
        Ok(LandingResult::Abandoned) => Err(other(LANDING_ABANDONED)),
        other_result => {
            let refusal = landing_refusal(request, &other_result);
            abandon(&repo, &change_id, cx).await;
            Err(refusal)
        }
    }
}

/// Writes the document into the working copy and records the change: the document write, then the
/// row of the run's project state. The commit the document was read at is the request's, else the
/// one an earlier try of the write was made from, else main now.
async fn stage(
    repo: &ProjectRepo,
    request: &DocumentWrite,
    target: &Target,
    change_id: &str,
    path: &Path,
    inherited: Option<String>,
) -> Result<(), DocumentRefusal> {
    write_file(path, request)?;
    let base = match request.base_commit.clone().or(inherited) {
        Some(base) => CommitId(base),
        None => repo
            .shown_commit()
            .await
            .map_err(|error| other(format!("reading main: {error:#}")))?,
    };
    repo.record_document_write(change_id, request.path.folder(), &base)
        .map_err(|error| other(format!("{error:#}")))?;
    write_submitted_row(
        repo,
        change_id,
        SubmittedRow {
            run_id: &request.run,
            node: &request.node.node,
            decl: None,
            definition_hash: &target.run.definition_hash,
            layer: &target.run.layer,
            submission: None,
        },
        target.project.id(),
    )
    .map_err(|error| other(format!("{error:#}")))
}
