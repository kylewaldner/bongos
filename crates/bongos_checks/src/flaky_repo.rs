//! The registry writer's repository in the app: master, the writer's working copies and their
//! landings in an open project, through its [`ProjectRepo`].
//!
//! Master's registry is read at the commit a working copy is made from (the shown commit), so
//! the writer's edit is always made on the text it read. The open copies are the writer's `Open`
//! and `Requested` changes that no landing of this process holds, other than those sent as a
//! pull request (which wait for the request). A landing sent as a pull request is not a failure.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::rc::Rc;

use anyhow::Context as _;
use bongos_checks_model::flaky::REGISTRY_PATH;
use bongos_project_repo::{ChangeFilter, LandMode, LandRequest, ProjectRepo};
use bongos_project_repo_model::layout::DEFINITIONS_DIR;
use bongos_project_repo_model::{Author, ChangeMeta};
use gpui::{App, AppContext as _, Task};

use crate::flaky_writer::{LandOutcome, RegistryRepo, land_outcome};
use crate::task_source::TaskSource;

/// The projects of a [`TaskSource`] as the registry writer reaches them.
pub(crate) struct ProjectRegistryRepo {
    source: Rc<dyn TaskSource>,
    /// The folder of each working copy this process made, by change id.
    copies: Rc<RefCell<BTreeMap<String, PathBuf>>>,
    /// The changes sent as a pull request; they are not discarded as leftovers.
    sent: Rc<RefCell<BTreeSet<String>>>,
}

impl ProjectRegistryRepo {
    pub(crate) fn new(source: Rc<dyn TaskSource>) -> Self {
        Self {
            source,
            copies: Rc::default(),
            sent: Rc::default(),
        }
    }

    fn repo(&self, project: &str, cx: &App) -> Result<ProjectRepo, String> {
        self.source
            .project(project, cx)
            .ok_or_else(|| format!("the project {project} is not open here"))
    }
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
    fn master_registry(&self, project: &str, cx: &mut App) -> Task<Result<Option<String>, String>> {
        let repo = match self.repo(project, cx) {
            Ok(repo) => repo,
            Err(error) => return Task::ready(Err(error)),
        };
        cx.background_spawn(async move {
            read_master(&repo)
                .await
                .map_err(|error| format!("reading flaky.toml at master: {error:#}"))
        })
    }

    fn open_copies(
        &self,
        project: &str,
        author: &Author,
        cx: &mut App,
    ) -> Result<Vec<String>, String> {
        let repo = self.repo(project, cx)?;
        let filter = ChangeFilter {
            author_kind: Some(author.kind()),
            author_name: Some(author.name.clone()),
            ..ChangeFilter::default()
        };
        let sent = self.sent.borrow();
        Ok(repo
            .changes(&filter)
            .map_err(|error| format!("listing the changes: {error:#}"))?
            .into_iter()
            .filter(|row| !repo.landing_in_process(&row.change_id))
            .filter(|row| !sent.contains(&row.change_id))
            .map(|row| row.change_id)
            .collect())
    }

    fn create_copy(
        &self,
        project: &str,
        author: &Author,
        cx: &mut App,
    ) -> Task<Result<String, String>> {
        let repo = match self.repo(project, cx) {
            Ok(repo) => repo,
            Err(error) => return Task::ready(Err(error)),
        };
        let author = author.clone();
        let name = format!("checks-flaky-{}", uuid::Uuid::now_v7().simple());
        let made = cx.background_spawn(async move {
            let prefix = repo.land_options().branch_prefix;
            repo.create_working_copy(&name, &prefix, &author, chrono::Utc::now())
                .await
                .map_err(|error| format!("making the working copy: {error:#}"))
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

    fn write_registry(&self, _project: &str, change_id: &str, text: &str) -> Result<(), String> {
        let folder = self
            .copies
            .borrow()
            .get(change_id)
            .cloned()
            .ok_or_else(|| format!("no working copy of the change {change_id} is known"))?;
        let path = folder.join(registry_path());
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|error| format!("creating {}: {error}", parent.display()))?;
        }
        std::fs::write(&path, text).map_err(|error| format!("writing {}: {error}", path.display()))
    }

    fn land(
        &self,
        project: &str,
        change_id: &str,
        meta: ChangeMeta,
        cx: &mut App,
    ) -> Task<Result<LandOutcome, String>> {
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
        let sent = self.sent.clone();
        let change_id = change_id.to_string();
        cx.spawn(async move |_| {
            let outcome = land_outcome(
                landing
                    .await
                    .map_err(|error| format!("landing the change {change_id}: {error:#}"))?,
            );
            if matches!(outcome, LandOutcome::Sent { .. }) {
                sent.borrow_mut().insert(change_id);
            }
            Ok(outcome)
        })
    }

    fn discard(&self, project: &str, change_id: &str, cx: &mut App) -> Task<Result<(), String>> {
        self.copies.borrow_mut().remove(change_id);
        let repo = match self.repo(project, cx) {
            Ok(repo) => repo,
            Err(error) => return Task::ready(Err(error)),
        };
        let abandoning = repo.abandon(change_id, cx);
        cx.background_spawn(async move {
            abandoning
                .await
                .map_err(|error| format!("abandoning the change: {error}"))
        })
    }
}
