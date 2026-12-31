//! The registry writer's repository in the app: master, the writer's working copies and their
//! landings in an open project, through its [`ProjectRepo`].
//!
//! Master's registry is read at the commit a working copy is made from (the shown commit), so
//! the writer's edit is always made on the text it read. The open copies are the writer's `Open`
//! and `Requested` changes that no landing of this process holds, other than those that wait for
//! the pull request they were sent as. Which changes wait is read from the project's own record
//! of its sent requests ([`ProjectRepo::waits_for_request`]), not kept here, so a later process
//! leaves them alone too. A landing sent as a pull request is not a failure.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::rc::Rc;

use anyhow::Context as _;
use bongos_checks_model::flaky::REGISTRY_PATH;
use bongos_project_repo::{ChangeFilter, LandMode, LandRequest, ProjectRepo};
use bongos_project_repo_model::layout::DEFINITIONS_DIR;
use bongos_project_repo_model::{Author, ChangeMeta};
use chrono::{DateTime, Utc};
use gpui::{App, AppContext as _, Task};

use crate::error::ChecksError;
use crate::flaky_writer::{LandOutcome, RegistryRepo, land_outcome};
use crate::run::Now;
use crate::task_source::TaskSource;

/// The projects of a [`TaskSource`] as the registry writer reaches them.
pub(crate) struct ProjectRegistryRepo {
    source: Rc<dyn TaskSource>,
    now: Now,
    /// The folder of each working copy this process made, by change id.
    copies: Rc<RefCell<BTreeMap<String, PathBuf>>>,
}

impl ProjectRegistryRepo {
    pub(crate) fn new(source: Rc<dyn TaskSource>, now: Now) -> Self {
        Self {
            source,
            now,
            copies: Rc::default(),
        }
    }

    fn repo(&self, project: &str, cx: &App) -> Result<ProjectRepo, ChecksError> {
        self.source
            .project(project, cx)
            .ok_or_else(|| ChecksError::ProjectNotOpen {
                project: project.to_string(),
            })
    }
}

/// The leftovers among `changes` (the writer's open and requested change ids): those no landing
/// of this process holds and that do not wait for a pull request. A change whose wait cannot be
/// read is kept, as discarding a sent change would abandon its request.
pub(crate) fn leftovers<E: std::fmt::Display>(
    changes: Vec<String>,
    landing_here: impl Fn(&str) -> bool,
    waits_for_request: impl Fn(&str) -> Result<bool, E>,
) -> Vec<String> {
    changes
        .into_iter()
        .filter(|id| !landing_here(id))
        .filter(|id| match waits_for_request(id) {
            Ok(waits) => !waits,
            Err(error) => {
                log::warn!("checks: reading whether {id} waits for its pull request: {error}");
                false
            }
        })
        .collect()
}

/// The time a working copy is made at: the injected clock's RFC 3339 text.
pub(crate) fn copy_time(now: &str) -> Result<DateTime<Utc>, String> {
    DateTime::parse_from_rfc3339(now)
        .map(|time| time.with_timezone(&Utc))
        .map_err(|error| format!("the clock's time {now:?} is not RFC 3339: {error}"))
}

/// The registry's path in the repository.
fn registry_path() -> String {
    format!("{DEFINITIONS_DIR}/{REGISTRY_PATH}")
}

/// The registry text at `repo`'s shown commit, the one a working copy is made from.
async fn read_master(repo: &ProjectRepo) -> anyhow::Result<Option<String>> {
    let commit = repo.shown_commit().await?;
    let repository = &repo.location().repository;
    let path = registry_path();
    let listed = repo
        .git()
        .run(
            repository,
            &["ls-tree", "--name-only", &commit.0, "--", &path],
        )
        .await?;
    if listed.trim().is_empty() {
        return Ok(None);
    }
    let bytes = repo
        .git()
        .run_raw(repository, &["show", &format!("{}:{path}", commit.0)])
        .await?;
    Ok(Some(
        String::from_utf8(bytes).context("flaky.toml at master is not UTF-8")?,
    ))
}

impl RegistryRepo for ProjectRegistryRepo {
    fn master_registry(
        &self,
        project: &str,
        cx: &mut App,
    ) -> Task<Result<Option<String>, ChecksError>> {
        let repo = match self.repo(project, cx) {
            Ok(repo) => repo,
            Err(error) => return Task::ready(Err(error)),
        };
        cx.background_spawn(async move {
            read_master(&repo)
                .await
                .map_err(|error| ChecksError::ReadingMaster(format!("{error:#}")))
        })
    }

    fn open_copies(
        &self,
        project: &str,
        author: &Author,
        cx: &mut App,
    ) -> Result<Vec<String>, ChecksError> {
        let repo = self.repo(project, cx)?;
        let filter = ChangeFilter {
            author_kind: Some(author.kind()),
            author_name: Some(author.name.clone()),
            ..ChangeFilter::default()
        };
        let changes = repo
            .changes(&filter)
            .map_err(|error| ChecksError::ListingChanges(format!("{error:#}")))?
            .into_iter()
            .map(|row| row.change_id)
            .collect();
        Ok(leftovers(
            changes,
            |id| repo.landing_in_process(id),
            |id| repo.waits_for_request(id).map_err(ChecksError::Failed),
        ))
    }

    fn create_copy(
        &self,
        project: &str,
        author: &Author,
        cx: &mut App,
    ) -> Task<Result<String, ChecksError>> {
        let repo = match self.repo(project, cx) {
            Ok(repo) => repo,
            Err(error) => return Task::ready(Err(error)),
        };
        let at = match copy_time(&(self.now)()) {
            Ok(at) => at,
            Err(error) => {
                return Task::ready(Err(ChecksError::Failed(anyhow::anyhow!(error))));
            }
        };
        let author = author.clone();
        let name = format!("checks-flaky-{}", uuid::Uuid::now_v7().simple());
        let made = cx.background_spawn(async move {
            let prefix = repo.land_options().branch_prefix;
            repo.create_working_copy(&name, &prefix, &author, at)
                .await
                .map_err(|error| ChecksError::MakingWorkingCopy(format!("{error:#}")))
        });
        let copies = self.copies.clone();
        cx.spawn(async move |_| {
            let copy = made.await?;
            copies
                .borrow_mut()
                .insert(copy.change_id.clone(), copy.path);
            Ok(copy.change_id)
        })
    }

    fn write_registry(
        &self,
        _project: &str,
        change_id: &str,
        text: &str,
    ) -> Result<(), ChecksError> {
        let folder = self
            .copies
            .borrow()
            .get(change_id)
            .cloned()
            .ok_or_else(|| ChecksError::NoWorkingCopy {
                change_id: change_id.to_string(),
            })?;
        let path = folder.join(registry_path());
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|error| ChecksError::CreatingFolder {
                path: parent.display().to_string(),
                why: error.to_string(),
            })?;
        }
        std::fs::write(&path, text).map_err(|error| ChecksError::WritingFile {
            path: path.display().to_string(),
            why: error.to_string(),
        })
    }

    fn land(
        &self,
        project: &str,
        change_id: &str,
        meta: ChangeMeta,
        cx: &mut App,
    ) -> Task<Result<LandOutcome, ChecksError>> {
        let repo = match self.repo(project, cx) {
            Ok(repo) => repo,
            Err(error) => return Task::ready(Err(error)),
        };
        let landing = repo.land(
            change_id,
            LandRequest {
                meta,
                mode: LandMode::Land,
            },
            cx,
        );
        let change_id = change_id.to_string();
        cx.spawn(async move |_| {
            Ok(land_outcome(landing.await.map_err(|error| {
                ChecksError::Landing {
                    change_id,
                    why: format!("{error:#}"),
                }
            })?))
        })
    }

    fn discard(
        &self,
        project: &str,
        change_id: &str,
        cx: &mut App,
    ) -> Task<Result<(), ChecksError>> {
        self.copies.borrow_mut().remove(change_id);
        let repo = match self.repo(project, cx) {
            Ok(repo) => repo,
            Err(error) => return Task::ready(Err(error)),
        };
        let abandoning = repo.abandon(change_id, cx);
        cx.background_spawn(async move {
            abandoning
                .await
                .map_err(|error| ChecksError::Abandoning(error.to_string()))
        })
    }

    fn waits_for_request(
        &self,
        project: &str,
        change_id: &str,
        cx: &mut App,
    ) -> Result<bool, ChecksError> {
        self.repo(project, cx)?
            .waits_for_request(change_id)
            .map_err(|error| ChecksError::ReadingPullRequest {
                change_id: change_id.to_string(),
                why: format!("{error:#}"),
            })
    }
}
