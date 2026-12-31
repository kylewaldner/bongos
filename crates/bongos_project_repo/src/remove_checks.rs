//! The plan of a remove: which parts of the project it deletes and keeps, and the checks that
//! refuse it (work running, a live host, working copies not landed, commits not pushed, paths
//! not safe to delete). Planning only reads: it never pushes, fetches or asks a forge anything,
//! and a check that cannot tell (a git command that failed) refuses instead of passing.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use bongos_project_repo_model::authority::{AuthorityRecord, GITHUB};
use bongos_project_repo_model::layout::{
    DEFINITIONS_DIR, HOST_LOCK_FILE, PROJECT_FILE, STATE_DB_FILE,
};
use bongos_project_repo_model::repo_ref_of_url;

use crate::changes::{ChangeRow, ChangeState};
use crate::git::{Git, GitError};
use crate::landing::MAIN_REF;
use crate::locations::{Location, RepositoryLocations};
use crate::registries::{
    ActivitySource, ActivitySources, MachineRecordSource, MachineRecordSources,
};
use crate::remove::{
    LostItem, LostKind, Part, PartAction, PartKind, Refusal, RemovePlan, RemoveRequest, fingerprint,
};
use crate::remove_paths::{Guards, check_target};
use crate::state::{OpenError, StateStore, probe_host_lock};

/// The process holding a project's writer, as this process knows it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LiveWriter {
    pub pid: u32,
    /// The holder is a bongos window.
    pub window: bool,
}

/// What a plan is made from besides the project's files: the record, git, and what this
/// process knows about the project.
pub struct RemoveFacts {
    pub locations: RepositoryLocations,
    pub git: Git,
    /// The project's writer, when a window or host of this process holds it.
    pub writer: Option<LiveWriter>,
    pub activity: Vec<Arc<dyn ActivitySource>>,
    pub records: Vec<Arc<dyn MachineRecordSource>>,
    /// Folders a remove never deletes, nor any folder holding them.
    pub protected: Vec<PathBuf>,
    /// The project is the one-offs project.
    pub oneoffs: bool,
    /// Files of the project with unsaved changes in a buffer of this process, each refusing the
    /// remove until it is saved or closed (a discard goes ahead and loses the changes).
    pub unsaved: Vec<PathBuf>,
    /// The project hooks, whose activity and record sources are asked besides the two lists
    /// above, at each use.
    pub hooks: Arc<crate::ProjectHooks>,
}

impl RemoveFacts {
    /// The facts of this machine: the registered activity and record sources, and the home,
    /// data and state folders protected.
    pub fn machine(
        locations: RepositoryLocations,
        git: Git,
        hooks: Arc<crate::ProjectHooks>,
    ) -> Self {
        let protected = Guards::machine(locations.path().to_path_buf(), Vec::new()).protected;
        Self {
            locations,
            git,
            writer: None,
            activity: ActivitySources::global().all(),
            records: MachineRecordSources::global().all(),
            protected,
            oneoffs: false,
            unsaved: Vec::new(),
            hooks,
        }
    }

    /// The activity sources asked: `activity`, then those of the hooks now.
    pub fn activity_sources(&self) -> Vec<Arc<dyn ActivitySource>> {
        let mut sources = self.activity.clone();
        crate::extend_unique(&mut sources, &self.hooks.activity_sources.snapshot());
        sources
    }

    /// The record sources asked: `records`, then those of the hooks now.
    pub fn record_sources(&self) -> Vec<Arc<dyn MachineRecordSource>> {
        let mut sources = self.records.clone();
        crate::extend_unique(&mut sources, &self.hooks.machine_record_sources.snapshot());
        sources
    }
}

/// Why no plan could be made.
#[derive(Debug, thiserror::Error)]
pub enum PlanError {
    #[error("no project with id {0} is registered on this machine; register it with project: add")]
    UnknownProject(String),
}

pub(crate) use bongos_project_repo_model::removal::tombstone_of;

/// The plan of `request`: its parts, what refuses it, and what a discarding remove loses.
pub async fn plan_removal(
    request: &RemoveRequest,
    facts: &RemoveFacts,
) -> Result<RemovePlan, PlanError> {
    let location = facts
        .locations
        .location(&request.project_id)
        .cloned()
        .ok_or_else(|| PlanError::UnknownProject(request.project_id.clone()))?;
    let mut draft = Draft::default();
    let repository_present = location.repository.is_dir();
    let (title, authority) = read_project_file(&location, &mut draft);

    let parts = parts_of(&location, request, facts);

    check_running(&location, facts, &mut draft);
    check_live_host(&location, facts, &mut draft);
    draft.refusals.extend(
        facts
            .unsaved
            .iter()
            .map(|path| Refusal::UnsavedBuffer(path.clone())),
    );
    if repository_present {
        check_working_copies(&location, &facts.git, &mut draft).await;
    } else {
        draft
            .skipped
            .push("no repository: working copies not checked".to_string());
    }
    if request.delete_repository {
        if repository_present {
            let remote = authority.remote.clone().or_else(|| location.remote.clone());
            check_unpushed(&location, &facts.git, remote.as_deref(), &mut draft).await;
        } else {
            draft
                .skipped
                .push("no repository: unpushed commits not checked".to_string());
        }
    }
    check_paths(&location, &parts, facts, &mut draft);

    let hosted = authority.system == GITHUB;
    let authority_note = if hosted {
        github_repository(&location, &authority, &facts.git, &mut draft).await
    } else {
        None
    };
    let lost = if request.discard {
        draft.lost
    } else {
        Vec::new()
    };
    let counts = facts
        .records
        .iter()
        .flat_map(|source| source.count(&location.id))
        .collect();
    let fingerprint = fingerprint(&parts, &draft.refusals, &lost);
    let hosted_lanes = hosted && has_hosted_lanes(&location);
    Ok(RemovePlan {
        location,
        title,
        parts,
        refusals: draft.refusals,
        lost,
        skipped_checks: draft.skipped,
        counts,
        authority_note,
        hosted_lanes,
        oneoffs: facts.oneoffs,
        fingerprint,
    })
}

/// The project's lane table names a lane kind with a hosted runner (a `runner` key).
fn has_hosted_lanes(location: &Location) -> bool {
    let path = location
        .repository
        .join(DEFINITIONS_DIR)
        .join(bongos_project_repo_model::layout::LANES_TABLE_FILE);
    let Ok(text) = std::fs::read_to_string(path) else {
        return false;
    };
    let Ok(table) = text.parse::<toml::Table>() else {
        return false;
    };
    table
        .get("kind")
        .and_then(|kinds| kinds.as_array())
        .is_some_and(|kinds| {
            kinds.iter().any(|kind| {
                kind.get("runner")
                    .and_then(|runner| runner.as_str())
                    .is_some_and(|runner| !runner.is_empty())
            })
        })
}

#[derive(Default)]
struct Draft {
    refusals: Vec<Refusal>,
    lost: Vec<LostItem>,
    skipped: Vec<String>,
}

impl Draft {
    fn failed(&mut self, check: impl Into<String>, error: impl std::fmt::Display) {
        self.refusals.push(Refusal::CheckFailed {
            check: check.into(),
            error: error.to_string(),
        });
    }
}

/// The title and authority in the checkout's `project.toml`: the id and a local authority when
/// it cannot be read.
fn read_project_file(location: &Location, draft: &mut Draft) -> (String, AuthorityRecord) {
    let path = location.repository.join(DEFINITIONS_DIR).join(PROJECT_FILE);
    let fallback = (location.id.clone(), AuthorityRecord::default());
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return fallback,
        Err(error) => {
            draft.skipped.push(format!(
                "{} unreadable: the authority not read ({error})",
                path.display()
            ));
            return fallback;
        }
    };
    let title = text
        .parse::<toml::Table>()
        .ok()
        .and_then(|table| table.get("title")?.as_str().map(str::to_string))
        .unwrap_or_else(|| location.id.clone());
    match AuthorityRecord::parse_project_toml(&text) {
        Ok(authority) => (title, authority),
        Err(error) => {
            draft.skipped.push(format!(
                "{} unreadable: the authority not read ({error})",
                path.display()
            ));
            (title, AuthorityRecord::default())
        }
    }
}

fn parts_of(location: &Location, request: &RemoveRequest, facts: &RemoveFacts) -> Vec<Part> {
    let action = |delete: bool| {
        if delete {
            PartAction::Delete
        } else {
            PartAction::Keep
        }
    };
    let mut parts = vec![
        part(PartKind::State, &location.state, PartAction::Delete),
        part(
            PartKind::WorkingCopies,
            &location.working_copies,
            PartAction::Delete,
        ),
        part(
            PartKind::Repository,
            &location.repository,
            action(request.delete_repository),
        ),
        part(
            PartKind::Files,
            &location.files,
            action(request.delete_files),
        ),
    ];
    let tombstone = tombstone_of(&location.state);
    if tombstone.symlink_metadata().is_ok() {
        parts.push(part(PartKind::State, &tombstone, PartAction::Delete));
    }
    if request.delete_repository && request.delete_files {
        parts.push(part(PartKind::Folder, &location.folder, PartAction::Delete));
    }
    for source in facts.record_sources() {
        for path in source.paths(&location.id) {
            parts.push(part(
                PartKind::Record(source.name().to_string()),
                &path,
                PartAction::Delete,
            ));
        }
    }
    parts
}

fn part(kind: PartKind, path: &Path, action: PartAction) -> Part {
    let present = path.symlink_metadata().is_ok();
    let size = match (present, &kind) {
        (true, PartKind::Folder) | (false, _) => None,
        (true, _) => tree_size(path),
    };
    Part {
        kind,
        path: path.to_path_buf(),
        size,
        present,
        action,
    }
}

/// The bytes of the regular files under `path`, without following links; `None` when a folder
/// cannot be read.
fn tree_size(path: &Path) -> Option<u64> {
    let metadata = path.symlink_metadata().ok()?;
    if !metadata.is_dir() {
        return Some(if metadata.is_file() {
            metadata.len()
        } else {
            0
        });
    }
    let mut total = 0;
    for entry in std::fs::read_dir(path).ok()? {
        total += tree_size(&entry.ok()?.path())?;
    }
    Some(total)
}

fn check_running(location: &Location, facts: &RemoveFacts, draft: &mut Draft) {
    let lines: Vec<String> = facts
        .activity_sources()
        .iter()
        .flat_map(|source| source.activity(&location.id))
        .collect();
    if !lines.is_empty() {
        draft.refusals.push(Refusal::Running(lines));
    }
}

/// A writer this process knows refuses; otherwise a non-blocking probe of each `host.lock`
/// there is, read-only and released at once. Off unix the probe cannot detect a holder.
fn check_live_host(location: &Location, facts: &RemoveFacts, draft: &mut Draft) {
    if let Some(writer) = facts.writer {
        draft.refusals.push(Refusal::LiveHost {
            pid: writer.pid,
            window: writer.window,
        });
        return;
    }
    for folder in [location.state.clone(), tombstone_of(&location.state)] {
        let lock = folder.join(HOST_LOCK_FILE);
        // A holder creates the file before it locks it: without the file nobody holds it.
        if !lock.is_file() {
            continue;
        }
        match probe_host_lock(&lock) {
            Ok(()) => {}
            Err(OpenError::HeldBy { pid: Some(pid) }) => {
                draft
                    .refusals
                    .push(Refusal::LiveHost { pid, window: false });
            }
            Err(OpenError::HeldBy { pid: None }) => draft.failed(
                "the host",
                format!(
                    "a process whose pid could not be read holds {}",
                    lock.display()
                ),
            ),
            Err(error) => draft.failed("the host", format!("{}: {error:#}", lock.display())),
        }
    }
}

/// A working copy to check: a worktree in the working copies folder, or an open change.
struct Copy {
    name: String,
    row: Option<ChangeRow>,
    worktree: bool,
}

async fn check_working_copies(location: &Location, git: &Git, draft: &mut Draft) {
    let mut copies: BTreeMap<PathBuf, Copy> = BTreeMap::new();
    if let Ok(entries) = std::fs::read_dir(&location.working_copies) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() && path.join(".git").exists() {
                copies.insert(
                    path,
                    Copy {
                        name: entry.file_name().to_string_lossy().into_owned(),
                        row: None,
                        worktree: true,
                    },
                );
            }
        }
    }
    if location.state.join(STATE_DB_FILE).is_file() {
        let rows =
            StateStore::open_reader(location).and_then(|reader| reader.read(|r| r.changes()));
        match rows {
            Ok(rows) => {
                for row in rows {
                    let path = location.working_copies.join(&row.name);
                    let open = matches!(row.state, ChangeState::Open | ChangeState::Requested);
                    match copies.get_mut(&path) {
                        Some(copy) => {
                            if copy.row.is_none() || open {
                                copy.row = Some(row);
                            }
                        }
                        None if open => {
                            copies.insert(
                                path,
                                Copy {
                                    name: row.name.clone(),
                                    row: Some(row),
                                    worktree: false,
                                },
                            );
                        }
                        None => {}
                    }
                }
            }
            Err(error) => draft.skipped.push(format!(
                "the state store is unreadable: open changes not read ({error:#})"
            )),
        }
    }
    for (path, copy) in copies {
        let check = format!("the working copy {}", copy.name);
        let dirty = if copy.worktree {
            match git.is_clean(&path).await {
                Ok(clean) => !clean,
                Err(error) => {
                    draft.failed(check, error);
                    continue;
                }
            }
        } else {
            false
        };
        let ahead = match unlanded_commits(location, git, &path, &copy).await {
            Ok(ahead) => ahead,
            Err(error) => {
                draft.failed(check, error);
                continue;
            }
        };
        if dirty || ahead > 0 {
            let task = copy
                .row
                .as_ref()
                .and_then(|row| row.author.proposal.as_ref())
                .map(|(task, _)| task.clone());
            draft.refusals.push(Refusal::UnlandedCopy {
                name: copy.name.clone(),
                task,
                path,
            });
            draft.lost.push(LostItem {
                kind: LostKind::WorkingCopy,
                name: copy.name,
                commits: ahead,
            });
        }
    }
}

/// The commits of the copy's branch that the trunk does not have; none for a landed change or
/// a copy on no branch.
async fn unlanded_commits(
    location: &Location,
    git: &Git,
    path: &Path,
    copy: &Copy,
) -> Result<usize, GitError> {
    if copy
        .row
        .as_ref()
        .is_some_and(|row| row.state == ChangeState::Landed)
    {
        return Ok(0);
    }
    let branch = match &copy.row {
        Some(row) => row.branch.clone(),
        None => {
            let head = git
                .run(path, &["rev-parse", "--abbrev-ref", "HEAD"])
                .await?;
            if head == "HEAD" {
                return Ok(0);
            }
            head
        }
    };
    let repository = &location.repository;
    if !git.has_branch(repository, &branch).await? {
        return Ok(0);
    }
    let commits = git
        .commits_between(repository, MAIN_REF, &format!("refs/heads/{branch}"))
        .await?;
    Ok(commits.len())
}

/// The local branches with commits no remote-tracking ref of `remote` holds. A remote given as
/// an address (a URL or a path) is read through the configured remote with that address: a push
/// straight to an address updates no remote-tracking ref, so without one the check is skipped.
async fn check_unpushed(location: &Location, git: &Git, remote: Option<&str>, draft: &mut Draft) {
    let remote = match remote {
        Some(address) if address.contains('/') || address.contains(':') => {
            match git.remote_with_url(&location.repository, address).await {
                Ok(Some(name)) => Some(name),
                Ok(None) => {
                    draft.skipped.push(format!(
                        "no configured remote has the address {}: unpushed commits not checked",
                        crate::backup::shown_remote(&address)
                    ));
                    return;
                }
                Err(error) => {
                    draft.failed("unpushed commits", error);
                    return;
                }
            }
        }
        other => other.map(str::to_string),
    };
    match git
        .unpushed_counts(&location.repository, remote.as_deref())
        .await
    {
        Ok(counts) => {
            for (branch, count) in counts.into_iter().filter(|(_, count)| *count > 0) {
                draft.refusals.push(Refusal::Unpushed {
                    branch: branch.clone(),
                    count,
                });
                draft.lost.push(LostItem {
                    kind: LostKind::Branch,
                    name: branch,
                    commits: count,
                });
            }
        }
        Err(error) => draft.failed("unpushed commits", error),
    }
}

/// Every part the plan deletes must pass [`check_target`] against the other projects' parts,
/// the protected folders, the record file and the kept parts.
fn check_paths(location: &Location, parts: &[Part], facts: &RemoveFacts, draft: &mut Draft) {
    let (others, guards) = path_guards(location, parts, facts);
    for part in parts
        .iter()
        .filter(|part| part.action == PartAction::Delete)
    {
        if let Err(refusal) = check_target(&part.path, &part.kind, &others, &guards) {
            draft.refusals.push(refusal.into());
        }
    }
}

/// What [`check_target`] checks the parts of `location` against: the other projects' parts, and
/// the protected folders, the record file and the parts the remove keeps.
pub(crate) fn path_guards(
    location: &Location,
    parts: &[Part],
    facts: &RemoveFacts,
) -> (Vec<PathBuf>, Guards) {
    let others: Vec<PathBuf> = facts
        .locations
        .locations()
        .iter()
        .filter(|other| other.id != location.id)
        .flat_map(|other| {
            [
                other.folder.clone(),
                other.repository.clone(),
                other.working_copies.clone(),
                other.state.clone(),
                other.files.clone(),
            ]
        })
        .collect();
    let guards = Guards {
        protected: facts.protected.clone(),
        record_file: facts.locations.path().to_path_buf(),
        kept: parts
            .iter()
            .filter(|part| part.action == PartAction::Keep)
            .map(|part| part.path.clone())
            .collect(),
    };
    (others, guards)
}

/// The `owner/repo` of a GitHub authority's remote, read from the repository's configuration.
async fn github_repository(
    location: &Location,
    authority: &AuthorityRecord,
    git: &Git,
    draft: &mut Draft,
) -> Option<String> {
    let remote = authority
        .remote
        .clone()
        .or_else(|| location.remote.clone())
        .unwrap_or_else(|| "origin".to_string());
    let url = if remote.contains('/') || remote.contains(':') {
        remote.clone()
    } else if location.repository.is_dir() {
        match git
            .run(&location.repository, &["remote", "get-url", &remote])
            .await
        {
            Ok(url) => url,
            Err(error) => {
                draft.failed("the GitHub remote", error);
                return None;
            }
        }
    } else {
        draft
            .skipped
            .push("no repository: the GitHub repository not read".to_string());
        return None;
    };
    match repo_ref_of_url(&url) {
        Some(repo) => Some(repo.to_string()),
        None => {
            draft.skipped.push(format!(
                "the remote {} ({}) does not name a GitHub repository",
                crate::backup::shown_remote(&remote),
                crate::backup::shown_remote(&url)
            ));
            None
        }
    }
}
