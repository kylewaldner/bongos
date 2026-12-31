//! Carrying out a remove that was planned and shown: under the project's host lock, with new
//! work held back, it checks again that the project is as the plan showed it, renames the state
//! folder aside, deletes the parts the plan deletes, and forgets the registration last. Any
//! failure stops it with the registration kept, so running remove again plans from what is left
//! and finishes the job.

use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use bongos_project_repo_model::layout::HOST_LOCK_FILE;

use crate::locations::Location;
use crate::registries::ActivitySource;
use crate::remove::{
    Part, PartAction, PartKind, Refusal, RemovePlan, RemoveReport, RemoveRequest, fingerprint,
};
use crate::remove_checks::{RemoveFacts, path_guards, plan_removal, tombstone_of};
use crate::remove_paths::{Guards, Outcome, check_target, remove_empty_dir, remove_tree};
use crate::state::{LockWait, OpenError, take_host_lock};

/// What a remove answers when the project is no longer as the listing showed it.
pub const CHANGED_SINCE_LISTING: &str = "The project changed since the listing; run remove again.";

/// A step of a remove, in the order they run, at which a test makes it fail.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Phase {
    HoldNewWork,
    Lock,
    Recheck,
    Rename,
    WorkingCopies,
    Repository,
    Files,
    Records,
    Tombstone,
    Folder,
    Forget,
}

impl Phase {
    #[cfg(test)]
    pub(crate) const ALL: [Phase; 11] = [
        Phase::HoldNewWork,
        Phase::Lock,
        Phase::Recheck,
        Phase::Rename,
        Phase::WorkingCopies,
        Phase::Repository,
        Phase::Files,
        Phase::Records,
        Phase::Tombstone,
        Phase::Folder,
        Phase::Forget,
    ];
}

/// The test seams of a remove: a phase to fail at, and a call made as each phase starts.
#[derive(Clone, Copy, Default)]
pub(crate) struct Seams<'a> {
    pub fail_at: Option<Phase>,
    pub before: Option<&'a (dyn Fn(Phase) + Sync)>,
}

impl Seams<'_> {
    fn enter(&self, phase: Phase) -> Result<(), String> {
        if let Some(before) = self.before {
            before(phase);
        }
        if self.fail_at == Some(phase) {
            return Err(format!("failing at {phase:?} as the test asked"));
        }
        Ok(())
    }
}

/// Carries out `plan`, made for `request` from `facts`. The registration is forgotten only when
/// everything else is done; the report says what was deleted, missing, not deleted and kept, and
/// the error that stopped it.
pub async fn execute_removal(
    request: &RemoveRequest,
    plan: &RemovePlan,
    facts: &mut RemoveFacts,
) -> RemoveReport {
    execute_with(request, plan, facts, Seams::default()).await
}

pub(crate) async fn execute_with(
    request: &RemoveRequest,
    plan: &RemovePlan,
    facts: &mut RemoveFacts,
    seams: Seams<'_>,
) -> RemoveReport {
    let mut removal = Removal {
        request,
        seams,
        report: RemoveReport::default(),
        location: plan.location.clone(),
        parts: plan.parts.clone(),
        guards: None,
        renamed: false,
    };
    if let Err(error) = removal.run(plan, facts).await {
        removal.report.error = Some(error);
    }
    removal.finish()
}

struct Removal<'a> {
    request: &'a RemoveRequest,
    seams: Seams<'a>,
    report: RemoveReport,
    /// The project and its parts as checked under the lock (the plan's until then).
    location: Location,
    parts: Vec<Part>,
    guards: Option<(Vec<PathBuf>, Guards)>,
    /// This run renamed the state folder to its tombstone.
    renamed: bool,
}

impl Removal<'_> {
    /// The steps in order; the hold on new work and the locks are let go on every return.
    async fn run(&mut self, plan: &RemovePlan, facts: &mut RemoveFacts) -> Result<(), String> {
        let id = plan.location.id.clone();
        self.seams.enter(Phase::HoldNewWork)?;
        let _hold = NewWorkHold::take(&facts.activity_sources(), &id);

        self.seams.enter(Phase::Lock)?;
        let state = plan.location.state.clone();
        let tombstone = tombstone_of(&state);
        let locks = lock_folders(&[&tombstone, &state])?;

        self.seams.enter(Phase::Recheck)?;
        self.recheck(plan, facts, !locks.is_empty()).await?;

        self.seams.enter(Phase::Rename)?;
        if tombstone.symlink_metadata().is_err() && state.symlink_metadata().is_ok() {
            std::fs::rename(&state, &tombstone).map_err(|error| {
                format!(
                    "renaming {} to {}: {error}",
                    state.display(),
                    tombstone.display()
                )
            })?;
            self.renamed = true;
        }

        self.seams.enter(Phase::WorkingCopies)?;
        let location = self.location.clone();
        self.delete(&location.working_copies, &PartKind::WorkingCopies)?;
        if !self.request.delete_repository && location.repository.is_dir() {
            // The kept clone must not list the deleted working copies.
            facts
                .git
                .worktree_prune(&location.repository)
                .await
                .map_err(|error| {
                    format!(
                        "pruning the deleted working copies from {}: {error}",
                        location.repository.display()
                    )
                })?;
        }

        self.seams.enter(Phase::Repository)?;
        if self.request.delete_repository {
            self.delete(&location.repository, &PartKind::Repository)?;
        }

        self.seams.enter(Phase::Files)?;
        if self.request.delete_files {
            self.delete(&location.files, &PartKind::Files)?;
        }

        self.seams.enter(Phase::Records)?;
        for source in facts.record_sources() {
            let kind = PartKind::Record(source.name().to_string());
            for path in source.paths(&id) {
                self.delete(&path, &kind)?;
            }
            source.forget(&id).map_err(|error| {
                format!(
                    "forgetting the records of {} for the project: {error:#}",
                    source.name()
                )
            })?;
        }

        self.seams.enter(Phase::Tombstone)?;
        self.delete_state(&state, &tombstone)?;

        self.seams.enter(Phase::Folder)?;
        if self.request.delete_repository && self.request.delete_files {
            self.delete_empty_folder(&location.folder)?;
        }

        self.seams.enter(Phase::Forget)?;
        facts
            .locations
            .forget_id(&id)
            .map_err(|error| format!("forgetting the registration of {id}: {error}"))?;
        self.report.removed = true;
        Ok(())
    }

    /// Plans again from the record on disk and the project as it is now, and refuses when the
    /// plan is not the one shown or something refuses it.
    async fn recheck(
        &mut self,
        plan: &RemovePlan,
        facts: &mut RemoveFacts,
        locked: bool,
    ) -> Result<(), String> {
        facts
            .locations
            .reload()
            .map_err(|error| format!("reading the project record: {error}"))?;
        let mut fresh = plan_removal(self.request, facts)
            .await
            .map_err(|error| error.to_string())?;
        if locked {
            // The probe of the lock this remove holds names this process.
            let me = std::process::id();
            fresh.refusals.retain(|refusal| {
                !matches!(refusal, Refusal::LiveHost { pid, window: false } if *pid == me)
            });
            fresh.fingerprint = fingerprint(&fresh.parts, &fresh.refusals, &fresh.lost);
        }
        if fresh.fingerprint != plan.fingerprint {
            return Err(CHANGED_SINCE_LISTING.to_string());
        }
        if let Some(refusal) = fresh
            .refusals
            .iter()
            .find(|refusal| !(refusal.overridable() && self.request.discard))
        {
            return Err(format!("{} {}", refusal.describe(), refusal.how_to_clear()));
        }
        self.guards = Some(path_guards(&fresh.location, &fresh.parts, facts));
        self.location = fresh.location;
        self.parts = fresh.parts;
        Ok(())
    }

    /// Deletes the tree at `path`, the part `kind`, after checking again that it may.
    fn delete(&mut self, path: &Path, kind: &PartKind) -> Result<(), String> {
        let Some((others, guards)) = &self.guards else {
            return Err("the remove deletes nothing before it checked the project".to_string());
        };
        if let Err(refusal) = check_target(path, kind, others, guards) {
            let text = Refusal::from(refusal).describe();
            self.report
                .not_deleted
                .push((path.to_path_buf(), text.clone()));
            return Err(text);
        }
        match remove_tree(path) {
            Ok(removal) => {
                match removal.outcome {
                    Outcome::Removed => self.report.deleted.push(path.to_path_buf()),
                    Outcome::Missing => self.report.missing.push(path.to_path_buf()),
                }
                Ok(())
            }
            Err(error) => {
                let text = error.to_string();
                self.report
                    .not_deleted
                    .push((path.to_path_buf(), text.clone()));
                Err(text)
            }
        }
    }

    /// Deletes the tombstone, and a state folder made again beside it; the report names the
    /// state folder for a tombstone this run made.
    fn delete_state(&mut self, state: &Path, tombstone: &Path) -> Result<(), String> {
        let had_tombstone = tombstone.symlink_metadata().is_ok();
        let had_state = state.symlink_metadata().is_ok();
        if had_tombstone {
            self.delete(tombstone, &PartKind::State)?;
            if self.renamed {
                self.report.deleted.retain(|path| path != tombstone);
                self.report.deleted.push(state.to_path_buf());
            }
        }
        if had_state || !had_tombstone {
            self.delete(state, &PartKind::State)?;
        } else if !self.renamed {
            self.report.missing.push(state.to_path_buf());
        }
        Ok(())
    }

    /// Removes the project folder when it is empty; one with something left in it is kept.
    fn delete_empty_folder(&mut self, folder: &Path) -> Result<(), String> {
        let Some((others, guards)) = &self.guards else {
            return Err("the remove deletes nothing before it checked the project".to_string());
        };
        if let Err(refusal) = check_target(folder, &PartKind::Folder, others, guards) {
            let text = Refusal::from(refusal).describe();
            self.report
                .not_deleted
                .push((folder.to_path_buf(), text.clone()));
            return Err(text);
        }
        match remove_empty_dir(folder) {
            Ok(true) => self.report.deleted.push(folder.to_path_buf()),
            Ok(false) if folder.symlink_metadata().is_ok() => {
                self.report.kept.push(folder.to_path_buf())
            }
            Ok(false) => self.report.missing.push(folder.to_path_buf()),
            Err(error) => {
                let text = format!("removing {}: {error}", folder.display());
                self.report
                    .not_deleted
                    .push((folder.to_path_buf(), text.clone()));
                return Err(text);
            }
        }
        Ok(())
    }

    /// The report, with the parts still there that a remove that stopped did not delete, and
    /// the parts it keeps.
    fn finish(mut self) -> RemoveReport {
        if self.report.error.is_some() {
            let mut left: Vec<PathBuf> = self
                .parts
                .iter()
                .filter(|part| part.action == PartAction::Delete)
                .map(|part| part.path.clone())
                .collect();
            left.push(tombstone_of(&self.location.state));
            for path in left {
                let named = self
                    .report
                    .not_deleted
                    .iter()
                    .any(|(known, _)| *known == path)
                    || self.report.kept.contains(&path);
                if !named && path.symlink_metadata().is_ok() {
                    self.report
                        .not_deleted
                        .push((path, "the remove stopped before deleting it".to_string()));
                }
            }
        }
        for part in &self.parts {
            if part.action == PartAction::Keep
                && part.path.symlink_metadata().is_ok()
                && !self.report.kept.contains(&part.path)
            {
                self.report.kept.push(part.path.clone());
            }
        }
        self.report
    }
}

/// Takes the host lock of each of `folders` that is a folder (a link is not followed), without
/// waiting: a holder refuses the remove and is named.
fn lock_folders(folders: &[&Path]) -> Result<Vec<File>, String> {
    let mut locks = Vec::new();
    for folder in folders {
        if !folder
            .symlink_metadata()
            .is_ok_and(|metadata| metadata.is_dir())
        {
            continue;
        }
        let path = folder.join(HOST_LOCK_FILE);
        match take_host_lock(&path, LockWait::No) {
            Ok(file) => locks.push(file),
            Err(OpenError::HeldBy { pid: Some(pid) }) => {
                let refusal = Refusal::LiveHost { pid, window: false };
                return Err(format!("{} {}", refusal.describe(), refusal.how_to_clear()));
            }
            Err(OpenError::HeldBy { pid: None }) => {
                return Err(format!(
                    "A process whose pid could not be read holds {}. {}",
                    path.display(),
                    Refusal::LiveHost {
                        pid: 0,
                        window: false
                    }
                    .how_to_clear()
                ));
            }
            Err(error) => return Err(format!("locking {}: {error:#}", path.display())),
        }
    }
    Ok(locks)
}

/// New work held back in every activity source of a project; dropping it, on any return,
/// releases the sources.
struct NewWorkHold {
    project: String,
    held: Vec<Arc<dyn ActivitySource>>,
}

impl NewWorkHold {
    fn take(sources: &[Arc<dyn ActivitySource>], project: &str) -> Self {
        for source in sources {
            source.hold_new_work(project);
        }
        Self {
            project: project.to_string(),
            held: sources.to_vec(),
        }
    }
}

impl Drop for NewWorkHold {
    fn drop(&mut self) {
        for source in self.held.drain(..) {
            source.release_new_work(&self.project);
        }
    }
}
