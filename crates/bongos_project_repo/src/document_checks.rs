//! The landing checks of a change that writes documents a run read: `document-confined` keeps
//! it inside its task folder's `documents/`, and `document-unchanged` refuses it when a path it
//! touches changed on main since the run read it. Both run in the queue, after the rebase, so
//! they judge the change against the latest main.
//!
//! A change counts as a document write only because the engine recorded it here, by change id,
//! with the task folder and the commit the run read: the caller's text never carries the
//! `Bongos-Document-Write` and `Bongos-Document-Base` trailers (every `Bongos-` line of it is
//! dropped), and the landing commit takes them from this record.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context as _, Result, bail};
use bongos_project_repo_model::checks::{CheckOutcome, CheckPhase, Stamp};
use bongos_project_repo_model::documents::{
    DOCUMENT_BASE_TRAILER, DOCUMENT_WRITE_TRAILER, DocumentPath, TaskFolder,
};
use bongos_project_repo_model::layout::{DEFINITIONS_DIR, DOCUMENTS_DIR};
use futures::FutureExt as _;
use futures::future::BoxFuture;
use serde::{Deserialize, Serialize};

use crate::changes::ChangeState;
use crate::create::ProjectRepo;
use crate::git::{CommitId, Git};
use crate::landing_checks::{CheckInput, LandingCheck};
use crate::state::StateRead;

/// The `kv` namespace of the document writes, keyed by change id. Only the engine writes it.
pub const DOCUMENT_WRITES_NAMESPACE: &str = "document-writes";
/// The check that keeps a document write inside its task folder's `documents/`.
pub const DOCUMENT_CONFINED_CHECK: &str = "document-confined";
/// The check that refuses a document write whose paths changed on main since its base.
pub const DOCUMENT_UNCHANGED_CHECK: &str = "document-unchanged";
/// The code a refusal of `document-unchanged` starts with.
pub const DOCUMENT_CHANGED: &str = "DOCUMENT_CHANGED";

/// What a change that writes documents was made from: the task folder (relative to
/// `definitions/`) whose `documents/` it writes, and the commit the run read them at.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocumentWrite {
    pub folder: TaskFolder,
    pub base: String,
}

impl DocumentWrite {
    /// The folder the change may write, from the repository root, with a trailing `/`.
    pub fn documents_prefix(&self) -> String {
        format!("{DEFINITIONS_DIR}/{}/{DOCUMENTS_DIR}/", self.folder)
    }

    /// The trailers the landing commit of the change carries.
    pub fn trailers(&self) -> Vec<String> {
        vec![
            format!("{DOCUMENT_WRITE_TRAILER}: {}", self.folder),
            format!("{DOCUMENT_BASE_TRAILER}: {}", self.base),
        ]
    }

    fn validate(&self) -> Result<()> {
        let hex = self.base.bytes().all(|byte| byte.is_ascii_hexdigit());
        if !hex || !matches!(self.base.len(), 40 | 64) {
            bail!("{:?} is not a commit id", self.base);
        }
        Ok(())
    }
}

/// The document write recorded for `change_id`.
pub(crate) fn read_write(read: &StateRead, change_id: &str) -> Result<Option<DocumentWrite>> {
    let Some(value) = read.kv(DOCUMENT_WRITES_NAMESPACE).get(change_id)? else {
        return Ok(None);
    };
    let write: DocumentWrite = value
        .try_into()
        .with_context(|| format!("reading the document write of change {change_id}"))?;
    write.validate()?;
    Ok(Some(write))
}

/// The refusal of a document write on a landing that cannot carry it safely: one that does not
/// squash (its commit would not carry the trailers), or one that sends a pull request (the
/// checks judge main when it is sent, and the forge merges later without a second look, so two
/// writes from one base could both land). A record append is routed the same way: its
/// compare-and-swap holds only for the one commit the checks judged against main. `None` for any
/// other landing, or neither a document write nor a record append.
pub(crate) fn route_refusal(
    document: Option<&DocumentWrite>,
    record: Option<&crate::record_checks::RecordAppend>,
    squash: bool,
    sends_requests: bool,
) -> Option<crate::LandingResult> {
    let reason = match (document.is_some(), record.is_some()) {
        (false, false) => return None,
        (true, _) if sends_requests => {
            "a document write lands only where the landing engine merges it itself, and this \
             project lands by pull request"
        }
        (true, _) if !squash => {
            "a document write lands only as a squashed commit, which carries its trailers, and \
             this project lands without squashing"
        }
        (_, true) if sends_requests => {
            "a record append lands only where the landing engine merges it itself, and this \
             project lands by pull request"
        }
        (_, true) if !squash => {
            "a record append lands only as one squashed commit, the one its checks judged, and \
             this project lands without squashing"
        }
        _ => return None,
    };
    Some(crate::LandingResult::Refused {
        reasons: vec![reason.to_string()],
    })
}

/// The two document checks, which a landing of a change with a document write runs.
pub(crate) fn checks() -> [Arc<dyn LandingCheck>; 2] {
    [Arc::new(DocumentConfined), Arc::new(DocumentUnchanged)]
}

impl ProjectRepo {
    /// Records that the change `change_id` writes the documents of `folder`, read at `base`.
    /// Its landing then runs `document-confined` and `document-unchanged`, and its commit
    /// carries the `Bongos-Document-Write` and `Bongos-Document-Base` trailers. Recording
    /// again replaces the record; a change that landed, was abandoned or is landing now is
    /// refused.
    pub fn record_document_write(
        &self,
        change_id: &str,
        folder: &TaskFolder,
        base: &CommitId,
    ) -> Result<()> {
        let write = DocumentWrite {
            folder: folder.clone(),
            base: base.0.clone(),
        };
        write.validate()?;
        let Some(row) = self.change(change_id)? else {
            bail!("there is no change {change_id}");
        };
        if matches!(row.state, ChangeState::Landed | ChangeState::Abandoned) {
            bail!(
                "change {change_id} is {:?}; its document write is fixed",
                row.state
            );
        }
        if self.engine.is_landing(change_id) {
            bail!("change {change_id} is landing now; record its document write before landing");
        }
        let value = toml::Value::try_from(&write).context("serializing a document write")?;
        self.writer_or_error()?.transact(|tx| {
            tx.engine_kv(DOCUMENT_WRITES_NAMESPACE)
                .put(change_id, value)
        })
    }

    /// The document write recorded for `change_id`.
    pub fn document_write(&self, change_id: &str) -> Result<Option<DocumentWrite>> {
        self.read_state(|read| read_write(read, change_id))
    }
}

/// Refuses a document write that touches a path outside its task folder's `documents/`.
pub(crate) struct DocumentConfined;

impl LandingCheck for DocumentConfined {
    fn name(&self) -> &str {
        DOCUMENT_CONFINED_CHECK
    }

    fn phase(&self) -> CheckPhase {
        CheckPhase::InQueue
    }

    /// Main is part of it: the touched paths are read against main.
    fn stamp(&self, input: &CheckInput) -> Stamp {
        let folder = input
            .document
            .map(|write| write.folder.to_string())
            .unwrap_or_default();
        Stamp(format!("{}:{}:{folder}", input.tree.0, input.master.0))
    }

    fn run(&self, input: CheckInput) -> BoxFuture<'static, CheckOutcome> {
        let outcome = match input.document {
            None => CheckOutcome::Pass,
            Some(write) => confined_outcome(
                write,
                input
                    .changed
                    .iter()
                    .map(|file| (&*file.path, file.mode.as_deref())),
            ),
        };
        async move { outcome }.boxed()
    }
}

/// The modes of a regular file, the only kind a document write changes.
const REGULAR_MODES: [&str; 2] = ["100644", "100755"];

/// `document-confined` on the paths (from the repository root) a change touches, each with its
/// mode in the change (`None`: removed).
pub(crate) fn confined_outcome<'a>(
    write: &DocumentWrite,
    files: impl IntoIterator<Item = (&'a str, Option<&'a str>)>,
) -> CheckOutcome {
    let prefix = write.documents_prefix();
    let refusal = |path: &str, mode: Option<&str>| {
        let Some(rel) = path.strip_prefix(&prefix) else {
            return Some(format!(
                "{path} is outside {prefix}; a document write changes only that folder"
            ));
        };
        // A name git printed that is not UTF-8 reads with replacement characters, which two
        // names could share: refused rather than judged by a name that is not its own.
        if path.contains(char::REPLACEMENT_CHARACTER) {
            return Some(format!(
                "{path} is not a UTF-8 path; a document write names only UTF-8 paths"
            ));
        }
        if let Err(refused) = DocumentPath::parse(&write.folder, rel) {
            return Some(format!("{path} is not a document path: {refused}"));
        }
        match mode {
            Some(mode) if !REGULAR_MODES.contains(&mode) => Some(format!(
                "{path} is not a regular file (mode {mode}); a document write changes only \
                 regular files"
            )),
            _ => None,
        }
    };
    CheckOutcome::from_refusals(
        files
            .into_iter()
            .filter_map(|(path, mode)| refusal(path, mode))
            .collect(),
    )
}

/// Refuses a document write when a path it touches differs on main from the run's base.
pub(crate) struct DocumentUnchanged;

impl LandingCheck for DocumentUnchanged {
    fn name(&self) -> &str {
        DOCUMENT_UNCHANGED_CHECK
    }

    fn phase(&self) -> CheckPhase {
        CheckPhase::InQueue
    }

    /// Main is part of it: a pass on an older main is never counted.
    fn stamp(&self, input: &CheckInput) -> Stamp {
        let base = input
            .document
            .map(|write| write.base.as_str())
            .unwrap_or_default();
        Stamp(format!("{}:{}:{base}", input.tree.0, input.master.0))
    }

    fn run(&self, input: CheckInput) -> BoxFuture<'static, CheckOutcome> {
        let Some(write) = input.document else {
            return async { CheckOutcome::Pass }.boxed();
        };
        unchanged_outcome(
            input.git.clone(),
            input.repository.to_path_buf(),
            input.master.0.clone(),
            write.base.clone(),
            input.changed.iter().map(|file| file.path.clone()).collect(),
        )
        .boxed()
    }
}

/// `document-unchanged` on `paths` (from the repository root): each must have the same mode and
/// blob, or be absent, at `main` and at `base`, and `base` must be in the history of `main`. A
/// failed read of either is no verdict, never a pass: the change waits and lands again.
pub(crate) async fn unchanged_outcome(
    git: Git,
    repository: PathBuf,
    main: String,
    base: String,
    paths: Vec<String>,
) -> CheckOutcome {
    match changed_since(&git, &repository, &main, &base, &paths).await {
        Ok(Since::Unchanged) => CheckOutcome::Pass,
        Ok(Since::Changed(changed)) => CheckOutcome::fail(format!(
            "{DOCUMENT_CHANGED}: {} changed since this run read it; rerun to build on the newer \
             version",
            changed.join(", ")
        )),
        Ok(Since::NotAncestor) => CheckOutcome::fail(format!(
            "{DOCUMENT_CHANGED}: the run read its documents at {base}, which is not in the \
             history of main ({main}); rerun on main"
        )),
        Err(error) => CheckOutcome::no_verdict(format!(
            "could not read the documents at main or at the run's base ({error:#}); land again"
        )),
    }
}

/// What `document-unchanged` read.
enum Since {
    Unchanged,
    /// The paths whose mode or blob differ.
    Changed(Vec<String>),
    /// The base is not in the history of main.
    NotAncestor,
}

/// Whether any of `paths` differs at `main` from `base`, read from one `git ls-tree -r -z` of
/// each (whole entries, never a name looked up by text).
async fn changed_since(
    git: &Git,
    repository: &Path,
    main: &str,
    base: &str,
    paths: &[String],
) -> Result<Since> {
    if paths.is_empty() {
        return Ok(Since::Unchanged);
    }
    // A missing commit would read as every path absent: both are verified first.
    for commit in [main, base] {
        git.rev_parse(repository, &format!("{commit}^{{commit}}"))
            .await
            .with_context(|| format!("reading commit {commit}"))?;
    }
    // A commit of `base` that main lacks: the run read a history main never had.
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
    let entries = |commit: &str| {
        let commit = commit.to_string();
        async move {
            let entries = git
                .ls_tree_r(repository, &commit)
                .await
                .with_context(|| format!("listing {commit}"))?;
            anyhow::Ok(
                entries
                    .into_iter()
                    .map(|entry| (entry.path, (entry.mode, entry.object)))
                    .collect::<BTreeMap<_, _>>(),
            )
        }
    };
    let at_main = entries(main).await?;
    let at_base = entries(base).await?;
    let changed: Vec<String> = paths
        .iter()
        .filter(|path| at_main.get(*path) != at_base.get(*path))
        .cloned()
        .collect();
    Ok(if changed.is_empty() {
        Since::Unchanged
    } else {
        Since::Changed(changed)
    })
}
