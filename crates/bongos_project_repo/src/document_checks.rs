//! The landing checks of a change that writes documents a run read: `document-confined` keeps
//! it inside its task folder's `documents/`, and `document-unchanged` refuses it when a path it
//! touches changed on main since the run read it. Both run in the queue, after the rebase, so
//! they judge the change against the latest main.
//!
//! A change counts as a document write only because the engine recorded it here, by change id,
//! with the task folder and the commit the run read: the caller's text never carries the
//! `Bongos-Document-Write` and `Bongos-Document-Base` trailers (every `Bongos-` line of it is
//! dropped), and the landing commit takes them from this record.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context as _, Result, anyhow, bail};
use bongos_project_repo_model::checks::{CheckOutcome, CheckPhase, Stamp};
use bongos_project_repo_model::documents::{
    DOCUMENT_BASE_TRAILER, DOCUMENT_WRITE_TRAILER, TaskFolder,
};
use bongos_project_repo_model::layout::{DEFINITIONS_DIR, DOCUMENTS_DIR};
use futures::FutureExt as _;
use futures::future::BoxFuture;
use serde::{Deserialize, Serialize};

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

/// The trailers the landing of `change_id` carries when it writes documents.
pub(crate) fn trailers(read: &StateRead, change_id: &str) -> Result<Vec<String>> {
    Ok(read_write(read, change_id)?
        .map(|write| write.trailers())
        .unwrap_or_default())
}

/// The two document checks, which a landing of a change with a document write runs.
pub(crate) fn checks() -> [Arc<dyn LandingCheck>; 2] {
    [Arc::new(DocumentConfined), Arc::new(DocumentUnchanged)]
}

impl ProjectRepo {
    /// Records that the change `change_id` writes the documents of `folder`, read at `base`.
    /// Its landing then runs `document-confined` and `document-unchanged`, and its commit
    /// carries the `Bongos-Document-Write` and `Bongos-Document-Base` trailers. Recording
    /// again replaces the record.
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
        if self.change(change_id)?.is_none() {
            bail!("there is no change {change_id}");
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

    fn stamp(&self, input: &CheckInput) -> Stamp {
        let folder = input
            .document
            .map(|write| write.folder.to_string())
            .unwrap_or_default();
        Stamp(format!("{}:{folder}", input.tree.0))
    }

    fn run(&self, input: CheckInput) -> BoxFuture<'static, CheckOutcome> {
        let outcome = match input.document {
            None => CheckOutcome::Pass,
            Some(write) => confined_outcome(write, input.changed.iter().map(|file| &*file.path)),
        };
        async move { outcome }.boxed()
    }
}

/// `document-confined` on the paths (from the repository root) a change touches.
pub(crate) fn confined_outcome<'a>(
    write: &DocumentWrite,
    paths: impl IntoIterator<Item = &'a str>,
) -> CheckOutcome {
    let prefix = write.documents_prefix();
    CheckOutcome::from_refusals(
        paths
            .into_iter()
            .filter(|path| !path.starts_with(&prefix))
            .map(|path| {
                format!("{path} is outside {prefix}; a document write changes only that folder")
            })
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

/// `document-unchanged` on `paths` (from the repository root): each must have the same blob,
/// or none, at `main` and at `base`. A failed read of either is no verdict, never a pass: the
/// change waits and lands again.
pub(crate) async fn unchanged_outcome(
    git: Git,
    repository: PathBuf,
    main: String,
    base: String,
    paths: Vec<String>,
) -> CheckOutcome {
    match changed_since(&git, &repository, &main, &base, &paths).await {
        Ok(changed) if changed.is_empty() => CheckOutcome::Pass,
        Ok(changed) => CheckOutcome::fail(format!(
            "{DOCUMENT_CHANGED}: {} changed since this run read it; rerun to build on the newer \
             version",
            changed.join(", ")
        )),
        Err(error) => CheckOutcome::no_verdict(format!(
            "could not read the documents at main or at the run's base ({error:#}); land again"
        )),
    }
}

/// The paths among `paths` whose blob at `main` differs from their blob at `base`.
async fn changed_since(
    git: &Git,
    repository: &Path,
    main: &str,
    base: &str,
    paths: &[String],
) -> Result<Vec<String>> {
    if paths.is_empty() {
        return Ok(Vec::new());
    }
    // A missing commit would read as every path absent: both are verified first.
    for commit in [main, base] {
        git.rev_parse(repository, &format!("{commit}^{{commit}}"))
            .await
            .with_context(|| format!("reading commit {commit}"))?;
    }
    let objects: Vec<String> = paths
        .iter()
        .flat_map(|path| [format!("{main}:{path}"), format!("{base}:{path}")])
        .collect();
    let ids = git.object_ids(repository, &objects).await?;
    let mut ids = ids.chunks(2);
    let mut changed = Vec::new();
    for path in paths {
        let pair = ids
            .next()
            .ok_or_else(|| anyhow!("no object ids for {path}"))?;
        if pair[0] != pair[1] {
            changed.push(path.clone());
        }
    }
    Ok(changed)
}
