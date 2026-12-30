//! Quick edits: a change to definitions made from a view, a chat or a step, with no working copy
//! checked out. The router's definition ops are written into a temporary index read from the
//! commit the command read, committed with `commit-tree`, and the branch `<prefix><name>` points
//! at that commit. The change's row, its staged state ops and its record (the tasks it marks
//! pending) are written in one state transaction; the landing then runs as for any change. A
//! person at the keyboard writes a `PersonEdit` approval, so the change lands with no further
//! action; anyone else's waits for `project: approve`. A refused landing drops the staged state,
//! and a change that did not land is checked out as a working copy for the person to repair.
//!
//! A person's quick edit from a window of another process takes two rounds: the host makes the
//! branch and answers with the statement the person signs and a token, writing nothing else; the window
//! sends the signed line back with the token, and the host writes the row, the staged state, the record and the approval in the one
//! transaction. A token is kept in memory only, and one left unfinished for
//! [`QUICK_EDIT_APPROVAL_WAIT`] (or finished with a line that is refused) is discarded: its
//! branch is deleted and nothing was written.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, anyhow, bail};
use bongos_approvals_model::{ApprovalStatement, Basis, SignedApproval};
use bongos_project_repo_model::checks::ApprovalBasis;
use bongos_project_repo_model::layout::DEFINITIONS_DIR;
use bongos_project_repo_model::{
    ChangeMeta, DefinitionTree, PersonAtKeyboard, RelPath, split, strip_trailers,
};
use bongos_work_model::TaskId;
use bongos_work_model::commands::{Change, Write};
use bongos_work_model::slug::MAX_SLUG_LEN;
use bongos_work_model::store::{PendingMark, WorkTree};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::approval::{ApprovalRow, PersonGrant};
use crate::changes::{ChangeRow, ChangeState};
use crate::create::ProjectRepo;
use crate::git::Git;
use crate::integrity::same_approval;
use crate::landing::{LandMode, LandRequest, LandingResult, author_identity};
use crate::landing_queue::Engine;
use crate::outcome::LandingWait;
use crate::router::{
    DefinitionOp, FileOp, check_file_op, project_of, staged_file_op, staged_file_ops,
};
use crate::sink::{PersonClaim, RepoCommand, RepoReply};
use crate::state::{StateRead, StateWriter};
use crate::state_ops::StateOp;
use crate::working_copies::{clean_name, fresh_name};

/// The `kv` namespace of the quick edits' records, by change id.
pub const QUICK_EDITS_NAMESPACE: &str = "quick-edits";
/// How long a window's quick edit waits for the person's signed approval before it is discarded.
pub const QUICK_EDIT_APPROVAL_WAIT: chrono::Duration = chrono::Duration::minutes(2);
/// Why a quick edit's signed approval is refused when its token no longer waits.
pub const QUICK_EDIT_APPROVAL_GONE: &str =
    "this quick edit no longer waits for an approval; make the edit again";
/// Why a window's quick edit cannot be approved when the host asks for the person's signature.
pub const QUICK_EDIT_NEEDS_A_SIGNATURE: &str =
    "approving the quick edit needs the person's approval key, and this machine has none";
/// The mark of a task whose quick edit is landing or waits to.
pub const LANDING_MARK: &str = "landing";
/// The mark of a task whose quick edit was refused or stopped.
pub const NOT_LANDED_MARK: &str = "not landed";
/// Why a write computed on an older snapshot of a task's definition is refused.
pub const STALE_SNAPSHOT: &str = "changed since it was read; try again";

/// A quick edit as the router computed it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct QuickEdit {
    /// The commit whose definitions the command read: the branch starts there, and the landing
    /// rebases it onto the verified commit.
    pub base: String,
    pub definition: Vec<DefinitionOp>,
    pub state: Vec<StateOp>,
    pub files: Vec<FileOp>,
    pub meta: ChangeMeta,
    /// The tasks whose rows show the change as pending.
    pub tasks: Vec<TaskId>,
    /// The name asked for the change's branch and row (cleaned, and numbered when taken); a
    /// generated one when `None`.
    #[serde(default)]
    pub name: Option<String>,
}

/// A quick edit whose branch and row exist.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QuickEditStarted {
    pub change_id: String,
    pub name: String,
    pub branch: String,
    pub commit: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct QuickEditRecord {
    subject: String,
    tasks: Vec<TaskId>,
    label: String,
    /// Why it did not land (the failing check's message, the conflicting files), once it did not.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
}

/// A quick edit whose branch exists, and whose row, staged state and record are made but not
/// written.
struct PreparedQuickEdit {
    row: ChangeRow,
    state: Vec<StateOp>,
    record: toml::Value,
    commit: String,
}

/// A window's quick edit waiting for the person's signed approval of `statement`, since
/// `since` on the host's clock.
pub(crate) struct AwaitingApproval {
    prepared: PreparedQuickEdit,
    approver: String,
    statement: ApprovalStatement,
    since: DateTime<Utc>,
}

/// The quick edits waiting for a signed approval, by token.
pub(crate) type AwaitingApprovals = HashMap<String, AwaitingApproval>;

/// Deletes the branch of a quick edit that was never written and takes it off the list of
/// those whose landing follows.
async fn discard_prepared(engine: &Engine, git: &Git, repository: &Path, row: &ChangeRow) {
    engine.quick_edits_to_land.lock().remove(&row.change_id);
    if let Err(error) = git.branch_delete(repository, &row.branch).await {
        log::error!(
            "deleting the branch {} of a discarded quick edit: {error:#}",
            row.branch
        );
    }
}

/// Discards every quick edit that waited [`QUICK_EDIT_APPROVAL_WAIT`] or longer for its
/// approval, at `now` on the engine's clock when one is set.
async fn expire_awaiting(engine: &Engine, git: &Git, repository: &Path, now: DateTime<Utc>) {
    let now = engine.clock_or(now);
    let expired: Vec<AwaitingApproval> = {
        let mut awaiting = engine.quick_edit_approvals.lock();
        let tokens: Vec<String> = awaiting
            .iter()
            .filter(|(_, waiting)| now - waiting.since >= QUICK_EDIT_APPROVAL_WAIT)
            .map(|(token, _)| token.clone())
            .collect();
        tokens
            .iter()
            .filter_map(|token| awaiting.remove(token))
            .collect()
    };
    for waiting in expired {
        log::info!(
            "discarding the quick edit {} of {}: its approval did not come in time",
            waiting.prepared.row.change_id,
            waiting.approver
        );
        discard_prepared(engine, git, repository, &waiting.prepared.row).await;
    }
}

/// The tasks a change writes (a task file of each), for the pending marks.
pub fn written_tasks(change: &Change) -> Vec<TaskId> {
    let mut tasks: Vec<TaskId> = change
        .writes
        .iter()
        .filter_map(|write| match write {
            Write::Task { file, .. } => Some(file.id.clone()),
            _ => None,
        })
        .collect();
    tasks.dedup();
    tasks
}

/// Refuses `change`, computed on `tree`, when a definition it writes is no longer the one in
/// `definitions` (the commit the quick edit starts from): the command read an older snapshot,
/// and writing the whole definition would undo the newer one.
pub fn check_fresh(
    tree: &WorkTree,
    change: &Change,
    definitions: &DefinitionTree,
) -> Result<(), String> {
    for write in &change.writes {
        let file = match write {
            Write::Task { file, .. } => file,
            // The router writes the whole project file when the change alters it: refused when
            // the one read is not the one at the commit the quick edit starts from.
            Write::Project { dir, file } => {
                let read = project_of(tree, dir);
                if read != Some(file) && read != definitions.project.as_ref() {
                    return Err(format!("the project {STALE_SNAPSHOT}"));
                }
                continue;
            }
            _ => continue,
        };
        let Some(task) = tree.task_by_id(&file.id) else {
            continue;
        };
        let (Some(folder), Some(read)) = (task.definition.as_ref(), task.file.as_ref()) else {
            continue;
        };
        let fresh = definitions.node(&file.id).is_some_and(|node| {
            Path::new(&node.folder) == folder.as_path() && node.definition == split(read).0
        });
        if !fresh {
            return Err(format!("{} {STALE_SNAPSHOT}", task.named_goal()));
        }
    }
    Ok(())
}

/// Refuses `base` unless it is a full commit id (40 or 64 hex digits): a quick edit from
/// another process names it, and git must never read it as an option or a revision expression.
pub(crate) fn check_commit_id(base: &str) -> Result<()> {
    if !matches!(base.len(), 40 | 64) || !base.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        bail!("{base:?} is not a commit id");
    }
    Ok(())
}

/// Sets the pending mark of every task an open quick edit marks.
pub(crate) fn mark_pending(tree: &mut WorkTree, read: &StateRead) -> Result<()> {
    let mut marks: Vec<(TaskId, PendingMark)> = Vec::new();
    for row in read.changes()? {
        if !matches!(row.state, ChangeState::Open | ChangeState::Requested) {
            continue;
        }
        let Some(value) = read.kv(QUICK_EDITS_NAMESPACE).get(&row.change_id)? else {
            continue;
        };
        let Ok(record) = value.try_into::<QuickEditRecord>() else {
            continue;
        };
        for task in record.tasks {
            marks.push((
                task,
                PendingMark {
                    change_id: row.change_id.clone(),
                    label: record.label.clone(),
                    reason: record.reason.clone(),
                },
            ));
        }
    }
    if marks.is_empty() {
        return Ok(());
    }
    for project in &mut tree.projects {
        project.task.walk_mut(&mut |task| {
            if let Some(id) = task.id()
                && let Some((_, mark)) = marks.iter().rev().find(|(task_id, _)| task_id == id)
            {
                task.pending = Some(mark.clone());
            }
        });
    }
    Ok(())
}

fn index_line(mode: &str, object: &str, path: &str) -> Vec<u8> {
    let mut line = format!("{mode} {object}\t{path}").into_bytes();
    line.push(0);
    line
}

fn definitions_path(path: &str) -> String {
    format!("{DEFINITIONS_DIR}/{path}")
}

impl PersonGrant {
    /// The grant of a person at the keyboard whose marker the write carried; none for a marker
    /// built while agent input ran.
    pub(crate) fn from_marker(
        author: &bongos_project_repo_model::Author,
        marker: PersonAtKeyboard,
    ) -> Option<Self> {
        (!marker.is_refused() && author.kind() == bongos_project_repo_model::AuthorKind::Person)
            .then(|| Self::attested(author.name.clone()))
    }
}

/// Takes a quick edit off the list of those whose landing follows, when its landing returns.
struct QuickEditToLand {
    engine: std::sync::Arc<crate::landing_queue::Engine>,
    change_id: String,
}

impl Drop for QuickEditToLand {
    fn drop(&mut self) {
        self.engine
            .quick_edits_to_land
            .lock()
            .remove(&self.change_id);
    }
}

impl ProjectRepo {
    /// Makes the branch, the row and the staged state of `edit`, and its `PersonEdit` approval
    /// when `attestation` is the marker of the person who wrote it. Does not land it; see
    /// [`Self::land_quick_edit`]. An attestation built while agent input ran is refused before
    /// anything is made.
    pub async fn quick_edit(
        &self,
        edit: QuickEdit,
        attestation: Option<PersonAtKeyboard>,
        now: DateTime<Utc>,
    ) -> Result<QuickEditStarted> {
        if attestation
            .as_ref()
            .is_some_and(PersonAtKeyboard::is_refused)
        {
            bail!(crate::approval::NEEDS_A_WINDOW);
        }
        let grant =
            attestation.and_then(|marker| PersonGrant::from_marker(&edit.meta.author, marker));
        self.start_quick_edit(edit, grant, now).await
    }

    pub(crate) async fn start_quick_edit(
        &self,
        edit: QuickEdit,
        grant: Option<PersonGrant>,
        now: DateTime<Utc>,
    ) -> Result<QuickEditStarted> {
        let writer = self.writer_or_error()?;
        // A person's edit carries its approval: refused, before a branch is made, while
        // approvals are given elsewhere.
        if grant.is_some() {
            self.refuse_deferred_approval()?;
        }
        let prepared = self.prepare_quick_edit(edit, now).await?;
        // Everything that can fail runs before the one transaction that writes the row, the
        // staged state, the record and the approval: a failure leaves nothing open.
        let approval = match grant {
            Some(grant) => self
                .person_approval(&prepared.row, ApprovalBasis::PersonEdit, grant, now)
                .await
                .map(Some),
            None => Ok(None),
        };
        self.write_quick_edit(&writer, prepared, approval).await
    }

    /// Makes the branch of `edit` and its row, staged state and record, writing no state. A
    /// failure leaves no branch.
    async fn prepare_quick_edit(
        &self,
        edit: QuickEdit,
        now: DateTime<Utc>,
    ) -> Result<PreparedQuickEdit> {
        if edit.definition.is_empty() {
            bail!("a quick edit needs a change to definitions");
        }
        check_commit_id(&edit.base)?;
        // Every file op (a move, a new task folder, a written file) waits for the landing, with
        // the state: a change that does not land makes none. Each is checked here, and again at
        // the landing, so none leaves the files root, whoever sent it.
        let mut state = edit.state.clone();
        state.extend(edit.files.iter().map(staged_file_op));
        for op in staged_file_ops(&state) {
            check_file_op(&self.location.files, &op)?;
        }
        let repository = self.location.repository.clone();
        let prefix = self.land_options().branch_prefix;
        let wanted = edit.name.as_deref().and_then(|name| clean_name(name).ok());
        let mut name = wanted.clone().unwrap_or_else(fresh_name);
        let mut attempt = 1;
        while self
            .git
            .branch_exists(&repository, &format!("{prefix}{name}"))
            .await
            || self.working_copy_path(&name).exists()
        {
            attempt += 1;
            name = match &wanted {
                // Cleaned again, the stem shortened first so the suffix survives the length
                // limit: a name that cleaned to the same text every time would never be free.
                Some(wanted) => {
                    let suffix = format!("-{attempt}");
                    let stem: String = wanted
                        .chars()
                        .take(MAX_SLUG_LEN.saturating_sub(suffix.len()))
                        .collect();
                    clean_name(&format!("{stem}{suffix}"))?
                }
                None => fresh_name(),
            };
        }
        let branch = format!("{prefix}{name}");
        let scratch = self.location.state.join("quick-edits").join(&name);
        std::fs::create_dir_all(&scratch)
            .with_context(|| format!("creating {}", scratch.display()))?;
        let tree = self
            .quick_edit_tree(&edit.base, &edit.definition, &scratch)
            .await;
        std::fs::remove_dir_all(&scratch).ok();
        let tree = tree?;
        let subject = strip_trailers(&edit.meta.subject);
        let message = if subject.trim().is_empty() {
            format!("Quick edit {name}")
        } else {
            subject.clone()
        };
        let identity = author_identity(&edit.meta.author);
        let record = QuickEditRecord {
            subject: edit.meta.subject.clone(),
            tasks: edit.tasks.clone(),
            label: LANDING_MARK.to_string(),
            reason: None,
        };
        let record = toml::Value::try_from(&record).context("serializing a quick edit")?;
        let commit = self
            .git
            .commit_tree(&repository, &tree, &[&edit.base], &message, &identity)
            .await?;
        // Created only while no branch of that name exists.
        self.git
            .run(
                &repository,
                &["update-ref", &format!("refs/heads/{branch}"), &commit, ""],
            )
            .await?;

        let row = ChangeRow {
            change_id: bongos_work_model::new_id(),
            name,
            branch,
            author: edit.meta.author.clone(),
            created: now,
            updated: now,
            state: ChangeState::Open,
            commit: None,
            amend_commits: Vec::new(),
        };
        Ok(PreparedQuickEdit {
            row,
            state,
            record,
            commit,
        })
    }

    /// Writes the row, the staged state, the record and `approval` of `prepared` in one
    /// transaction. When `approval` failed, or the transaction does, nothing is written and the
    /// branch is deleted.
    async fn write_quick_edit(
        &self,
        writer: &StateWriter,
        prepared: PreparedQuickEdit,
        approval: Result<Option<(String, ApprovalRow)>>,
    ) -> Result<QuickEditStarted> {
        let PreparedQuickEdit {
            row,
            state,
            record,
            commit,
        } = prepared;
        let change_id = row.change_id.clone();
        // Listed before its row exists, so nothing sees the row without knowing its landing
        // follows (`landing_in_process`); `land_quick_edit` takes it off.
        self.engine
            .quick_edits_to_land
            .lock()
            .insert(change_id.clone());
        let written = approval.and_then(|approval| {
            writer.transact(|tx| {
                tx.set_change(&row)?;
                if !state.is_empty() {
                    tx.stage(&change_id, &state)?;
                }
                tx.kv(QUICK_EDITS_NAMESPACE)
                    .put(&change_id, record.clone())?;
                if let Some((text, _)) = &approval {
                    tx.add_approval(&change_id, text)?;
                }
                Ok(())
            })?;
            Ok(approval)
        });
        match written {
            Ok(Some((_, approval))) => self.approval_recorded(&approval, &row),
            Ok(None) => {}
            Err(error) => {
                discard_prepared(&self.engine, &self.git, &self.location.repository, &row).await;
                return Err(error);
            }
        }
        Ok(QuickEditStarted {
            change_id,
            name: row.name,
            branch: row.branch,
            commit,
        })
    }

    /// The first round of `approver`'s quick edit from a window of another process, while
    /// signed approvals are enforced: makes its branch and the statement `approver` signs to
    /// approve it, and returns a new token with the statement in its signed form. No state is
    /// written. Everything that can fail runs before the token is kept; a failure leaves no
    /// branch. The edit waits [`QUICK_EDIT_APPROVAL_WAIT`] on the engine's clock for
    /// [`Self::finish_quick_edit_approval`], and is discarded after.
    pub(crate) async fn await_quick_edit_approval(
        &self,
        edit: QuickEdit,
        approver: String,
        now: DateTime<Utc>,
    ) -> Result<(String, String)> {
        self.writer_or_error()?;
        self.expire_quick_edit_approvals(now).await;
        let since = self.engine.clock_or(now);
        let prepared = self.prepare_quick_edit(edit, now).await?;
        // Listed from now on, as a quick edit whose row is about to be written is.
        self.engine
            .quick_edits_to_land
            .lock()
            .insert(prepared.row.change_id.clone());
        let statement = async {
            let (statement, _) = self
                .approval_statement(&prepared.row, ApprovalBasis::PersonEdit, &approver, now)
                .await?;
            let text = String::from_utf8(statement.signing_bytes())
                .context("writing the approval statement")?;
            anyhow::Ok((statement, text))
        }
        .await;
        let (statement, text) = match statement {
            Ok(statement) => statement,
            Err(error) => {
                discard_prepared(
                    &self.engine,
                    &self.git,
                    &self.location.repository,
                    &prepared.row,
                )
                .await;
                return Err(error);
            }
        };
        let token = uuid::Uuid::new_v4().to_string();
        log::info!(
            "quick edit {} of {approver} waits for the person's signed approval",
            prepared.row.change_id
        );
        self.engine.quick_edit_approvals.lock().insert(
            token.clone(),
            AwaitingApproval {
                prepared,
                approver,
                statement,
                since,
            },
        );
        self.spawn_quick_edit_expiry();
        Ok((token, text))
    }

    /// Discards the quick edits awaiting approval once their wait ran out, on the engine's own
    /// handles only, so a project closed meanwhile is not held open.
    fn spawn_quick_edit_expiry(&self) {
        let engine = self.engine.clone();
        let git = self.git.clone();
        let repository = self.location.repository.clone();
        let wait = QUICK_EDIT_APPROVAL_WAIT
            .to_std()
            .unwrap_or(std::time::Duration::from_secs(120));
        // Armed now, before the answer goes back.
        let deadline = (engine.timer())(wait);
        smol::spawn(async move {
            deadline.await;
            expire_awaiting(&engine, &git, &repository, Utc::now()).await;
        })
        .detach();
    }

    /// Discards every quick edit that waited [`QUICK_EDIT_APPROVAL_WAIT`] or longer for its
    /// approval at `now` (the engine's clock when one is set): its branch is deleted and it is
    /// taken off the quick edits whose landing follows. Nothing of it was written.
    pub async fn expire_quick_edit_approvals(&self, now: DateTime<Utc>) {
        expire_awaiting(&self.engine, &self.git, &self.location.repository, now).await;
    }

    /// The second round: `line`, the signed approval of the quick edit `token` waits for. Taken
    /// only when it reads, is of exactly the statement given for `token`, and is taken as the host
    /// takes any window's signed line (of the change as it is now, dated near `now`, verifying
    /// against the trusted approvers). Then the row, the staged state, the record and the
    /// approval are written in one transaction. The token is used up either way: a refused line
    /// discards the edit, writing nothing. Does not land it.
    pub(crate) async fn finish_quick_edit_approval(
        &self,
        token: &str,
        line: &str,
        now: DateTime<Utc>,
    ) -> Result<QuickEditStarted> {
        let writer = self.writer_or_error()?;
        self.expire_quick_edit_approvals(now).await;
        let Some(waiting) = self.engine.quick_edit_approvals.lock().remove(token) else {
            bail!(QUICK_EDIT_APPROVAL_GONE);
        };
        let AwaitingApproval {
            prepared,
            approver,
            statement,
            ..
        } = waiting;
        let approval = self
            .take_quick_edit_line(&prepared.row, &approver, &statement, line, now)
            .await;
        if let Err(error) = &approval {
            log::info!(
                "discarding the quick edit {} of {approver}: {error:#}",
                prepared.row.change_id
            );
        }
        self.write_quick_edit(&writer, prepared, approval.map(Some))
            .await
    }

    /// The approval row of `line`, `approver`'s signed approval of `statement`, the statement of
    /// the quick edit `row`, when it is taken at `now`.
    async fn take_quick_edit_line(
        &self,
        row: &ChangeRow,
        approver: &str,
        statement: &ApprovalStatement,
        line: &str,
        now: DateTime<Utc>,
    ) -> Result<(String, ApprovalRow)> {
        let signed = SignedApproval::from_line(line)
            .map_err(|_| anyhow!("the signed approval of the quick edit does not read"))?;
        if !same_approval(&signed.statement, statement) {
            bail!("the signed approval is not of this quick edit's statement");
        }
        let refused = self
            .signed_line_refusal(row, ApprovalBasis::PersonEdit, approver, &signed, line, now)
            .await?;
        if let Some(refused) = refused {
            return Err(refused.into());
        }
        let grant = PersonGrant::for_signed_peer(approver.to_string(), signed);
        self.person_approval(row, ApprovalBasis::PersonEdit, grant, now)
            .await
    }

    /// A quick edit of a window that does not hold the writer, sent to the process that does,
    /// with `person`'s claim when the person at the keyboard made it; returns its change. While
    /// that process enforces signed approvals it answers a person's edit with the statement the
    /// person signs: it is checked to be this person's quick edit approval in this project,
    /// signed here, and sent back. With no way to sign here the edit is left to expire there.
    pub async fn quick_edit_through_host(
        &self,
        edit: QuickEdit,
        person: Option<PersonClaim>,
        now: DateTime<Utc>,
    ) -> Result<String> {
        let reply = self
            .send_command(RepoCommand::QuickEdit {
                edit,
                person: person.clone(),
            })
            .await?;
        let (token, statement) = match reply {
            RepoReply::Started { change_id } => return Ok(change_id),
            RepoReply::NeedsApproval { token, statement } => (token, statement),
            other => bail!("unexpected answer to a quick edit: {other:?}"),
        };
        let Some(person) = person else {
            bail!("the host asked for a person's approval of a quick edit no person made");
        };
        let statement = ApprovalStatement::from_signing_bytes(statement.as_bytes())
            .context("reading the host's approval statement")?;
        if statement.project_id != self.location.id
            || statement.approver != person.name
            || statement.basis != Basis::Edit
        {
            bail!("the host's statement is not of this quick edit; try again");
        }
        let at = statement.at;
        if at > now + crate::approval::SIGNED_LINE_SKEW
            || at < now - crate::approval::SIGNED_LINE_SKEW
        {
            bail!("the host's statement is dated {at}, too far from this machine's clock");
        }
        let signed = self
            .sign_approval(statement)
            .await?
            .ok_or_else(|| anyhow!(QUICK_EDIT_NEEDS_A_SIGNATURE))?;
        let reply = self
            .send_command(RepoCommand::QuickEditFinish { token, signed })
            .await?;
        match reply {
            RepoReply::Started { change_id } => Ok(change_id),
            other => bail!("unexpected answer to a quick edit's approval: {other:?}"),
        }
    }

    /// The tree of `base` with `ops` made in `definitions/`, built in a temporary index in
    /// `scratch`: a constant number of git processes, however many files change.
    async fn quick_edit_tree(
        &self,
        base: &str,
        ops: &[DefinitionOp],
        scratch: &Path,
    ) -> Result<String> {
        let repository = &self.location.repository;
        let index = scratch.join("index");
        // `base` is a checked commit id, so the null id of its hash has its length.
        let zero = "0".repeat(base.len());
        self.git
            .run_on_index(repository, &index, &["read-tree", base], None)
            .await?;
        // The moves first, each against the index the earlier ones left: the writes name the
        // paths after them.
        for op in ops {
            let DefinitionOp::Move { from, to } = op else {
                continue;
            };
            for folder in [from, to] {
                RelPath::new(folder.clone())
                    .ok_or_else(|| anyhow!("{folder} is not a definitions folder"))?;
            }
            let from_prefix = format!("{}/", definitions_path(from));
            let listed = self
                .git
                .run_on_index(
                    repository,
                    &index,
                    &["ls-files", "-s", "-z", "--", &from_prefix],
                    None,
                )
                .await?;
            let mut info = Vec::new();
            for entry in listed
                .split(|byte| *byte == 0)
                .filter(|entry| !entry.is_empty())
            {
                let text = std::str::from_utf8(entry).context("reading the index")?;
                let (meta, path) = text
                    .split_once('\t')
                    .ok_or_else(|| anyhow!("reading the index entry {text}"))?;
                let mut parts = meta.split(' ');
                let (Some(mode), Some(object)) = (parts.next(), parts.next()) else {
                    bail!("reading the index entry {text}");
                };
                let rest = path
                    .strip_prefix(&from_prefix)
                    .ok_or_else(|| anyhow!("{path} is not under {from_prefix}"))?;
                info.extend(index_line("0", &zero, path));
                info.extend(index_line(
                    mode,
                    object,
                    &format!("{}/{rest}", definitions_path(to)),
                ));
            }
            if info.is_empty() {
                bail!("there is no task folder {from} to move");
            }
            self.git
                .run_on_index(
                    repository,
                    &index,
                    &["update-index", "-z", "--index-info"],
                    Some(info),
                )
                .await?;
        }
        let mut info = Vec::new();
        let mut blobs: Vec<PathBuf> = Vec::new();
        let mut targets: Vec<&RelPath> = Vec::new();
        for (number, op) in ops.iter().enumerate() {
            match op {
                DefinitionOp::Write { path, bytes } => {
                    let blob = scratch.join(format!("blob-{number}"));
                    std::fs::write(&blob, bytes)
                        .with_context(|| format!("writing {}", blob.display()))?;
                    blobs.push(blob);
                    targets.push(path);
                }
                DefinitionOp::Delete { path } => {
                    info.extend(index_line("0", &zero, &definitions_path(path.as_str())));
                }
                DefinitionOp::Move { .. } => {}
            }
        }
        let objects = self.git.hash_objects(repository, &blobs).await?;
        if objects.len() != targets.len() {
            bail!("git wrote {} of {} files", objects.len(), targets.len());
        }
        for (object, path) in objects.iter().zip(targets) {
            info.extend(index_line(
                "100644",
                object,
                &definitions_path(path.as_str()),
            ));
        }
        if !info.is_empty() {
            self.git
                .run_on_index(
                    repository,
                    &index,
                    &["update-index", "-z", "--index-info"],
                    Some(info),
                )
                .await?;
        }
        let tree = self
            .git
            .run_on_index(repository, &index, &["write-tree"], None)
            .await?;
        Ok(String::from_utf8_lossy(&tree).trim().to_string())
    }

    /// Lands the quick edit `change_id`. A refusal drops its staged state; a change that did not
    /// land is marked "not landed" and stays checked out for the person to repair.
    pub async fn land_quick_edit(
        &self,
        change_id: &str,
        now: DateTime<Utc>,
    ) -> Result<LandingResult> {
        let _to_land = QuickEditToLand {
            engine: self.engine.clone(),
            change_id: change_id.to_string(),
        };
        let request = (|| {
            let row = self
                .change(change_id)?
                .ok_or_else(|| anyhow!("there is no change {change_id}"))?;
            let record = self.quick_edit_record(change_id)?;
            let subject = record.map(|record| record.subject).unwrap_or_default();
            anyhow::Ok(LandRequest {
                meta: ChangeMeta::new(subject, row.author),
                mode: LandMode::Land,
            })
        })();
        let request = match request {
            Ok(request) => request,
            Err(error) => {
                // The landing never started, so no landing reports its end, unless a landing
                // of the change already runs: that one reports its own.
                if !self.engine.is_landing(change_id) {
                    self.engine.emit(
                        change_id,
                        crate::LandingEvent::Ended {
                            reason: format!("the landing failed: {error:#}"),
                        },
                    );
                }
                return Err(error);
            }
        };
        let result = self.land_now(change_id, request, now).await?;
        let not_landed = match &result {
            LandingResult::Refused { reasons } => {
                let writer = self.writer_or_error()?;
                writer.transact(|tx| {
                    if tx.staged(change_id)?.is_some() {
                        tx.drop_staged(change_id)?;
                    }
                    Ok(())
                })?;
                Some(
                    reasons
                        .iter()
                        .map(ToString::to_string)
                        .collect::<Vec<_>>()
                        .join("; "),
                )
            }
            LandingResult::Conflict { files } => Some(format!("conflict in {}", files.join(", "))),
            LandingResult::NoVerdict { reason } if *reason != LandingWait::AlreadyLanding => {
                Some(format!("no verdict: {reason}"))
            }
            _ => None,
        };
        if let Some(reason) = not_landed {
            self.relabel_quick_edit(change_id, NOT_LANDED_MARK, Some(reason))?;
            self.check_out_change(change_id).await?;
        }
        Ok(result)
    }

    fn quick_edit_record(&self, change_id: &str) -> Result<Option<QuickEditRecord>> {
        let value = self.read_state(|read| read.kv(QUICK_EDITS_NAMESPACE).get(change_id))?;
        value
            .map(|value| value.try_into().context("reading a quick edit"))
            .transpose()
    }

    /// The mark (`landing` or `not landed`) of the quick edit `change_id`, when it is one, and
    /// why it did not land.
    pub(crate) fn quick_edit_label(&self, change_id: &str) -> Option<(String, Option<String>)> {
        let record = self.quick_edit_record(change_id).ok().flatten()?;
        Some((record.label, record.reason))
    }

    fn relabel_quick_edit(
        &self,
        change_id: &str,
        label: &str,
        reason: Option<String>,
    ) -> Result<()> {
        let Some(mut record) = self.quick_edit_record(change_id)? else {
            return Ok(());
        };
        record.label = label.to_string();
        record.reason = reason;
        let value = toml::Value::try_from(&record).context("serializing a quick edit")?;
        self.writer_or_error()?
            .transact(|tx| tx.kv(QUICK_EDITS_NAMESPACE).put(change_id, value.clone()))
    }

    /// Checks out the working copy of `change_id` when only its branch exists (a quick edit,
    /// or `o` in the landing view), and returns where it is.
    pub async fn check_out_change(&self, change_id: &str) -> Result<PathBuf> {
        let row = self
            .change(change_id)?
            .ok_or_else(|| anyhow!("there is no change {change_id}"))?;
        let path = self.working_copy_path(&row.name);
        if path.is_dir() {
            return Ok(path);
        }
        if !matches!(row.state, ChangeState::Open | ChangeState::Requested) {
            bail!("change {change_id} is no longer open");
        }
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("creating {}", parent.display()))?;
        }
        self.git
            .worktree_checkout(&self.location.repository, &path, &row.branch)
            .await?;
        Ok(path)
    }
}
