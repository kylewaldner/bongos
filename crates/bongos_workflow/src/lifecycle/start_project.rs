use super::*;

impl<R: Runner> Lifecycle<R> {
    /// A start with a project subject: the project must be loaded, the workflow named, and every
    /// input given in `overrides` or `literal:`; a workflow with a `task.*` or `todo.*` input is
    /// refused naming it. Then the workflow's `instances`, and the tree:
    /// - `RunTree::Fresh` with a repository: a run worktree of that repository on a new run branch
    ///   ([`worktrees::run_branch_name`]) from `base`, by default the branch its main checkout has
    ///   out. The success end merges the run branch into `merge_into` when it is set
    ///   ([`crate::builtin_merge::merge_project_run`]), never before.
    /// - `RunTree::Snapshot`: the nodes run in the snapshot, which no program may write; there is
    ///   no run branch and nothing is merged.
    /// - `RunTree::Fresh` with no repository: no worktree and no branch; the nodes run in the
    ///   run's work directory ([`project_work_dir`]), the only part of the project folder its
    ///   programs may write, and nothing is merged.
    ///
    /// The record is written under the
    /// project's own folder, `runs/<id>`; the agents are pointed at the snapshot, else at
    /// [`StartContext::definitions`].
    pub(super) fn start_project(
        &mut self,
        request: StartRequest,
        project_id: &str,
        dirs: &LayerDirs,
        context: &StartContext<'_>,
    ) -> Result<RunId, Refusal> {
        let tree = context.tree;
        let Some(project) = tree
            .projects
            .iter()
            .find(|project| project.task.id() == Some(project_id))
        else {
            return Err(Refusal::new(
                RefusalKind::UnknownProject,
                format!("No project {project_id} is loaded."),
                "Pick a project in the Work view.",
            ));
        };
        self.refuse_moving(&project.task.dir)?;
        let name = request.workflow.clone().ok_or_else(|| {
            Refusal::new(
                RefusalKind::UnknownWorkflow,
                "A run with no task has no todo to name its workflow.",
                "Name the workflow when starting.",
            )
        })?;
        let (resolved, mut definition) = load_definition(
            dirs,
            &name,
            context.checks.validation(),
            Some(context.checks),
        )?;
        self.apply_start_overrides(&mut definition, &request)?;
        // A dispatcher is refused on a task but starts on a project: the lanes' dispatcher run
        // is a project run.
        if let Some(problem) = project_subject_problems(&definition).into_iter().next() {
            return Err(Refusal::new(
                RefusalKind::NeedsTask,
                problem.message,
                "Start it on a task, or pick a workflow that does not read one.",
            ));
        }
        let on_snapshot = matches!(request.tree, RunTree::Snapshot { .. });
        // A rebalancer always runs on a snapshot of the tree it rebalances (the engine gives a
        // start that names none the snapshot of its pinned master); a snapshot is never merged.
        if is_rebalancer(&definition) && !on_snapshot {
            return Err(Refusal::new(
                RefusalKind::BadRequest,
                "the rebalancer runs on a snapshot of the project's master, and this start has none",
                "Start it with graph: rebalance.",
            ));
        }
        if on_snapshot && has_merge_node(&definition) {
            return Err(Refusal::new(
                RefusalKind::BadRequest,
                format!(
                    "Workflow '{name}' has a merge node, and a run on a snapshot has nothing to merge."
                ),
                "Pick a workflow with no merge node.",
            ));
        }
        let inputs = start_inputs(
            &name,
            &definition,
            None,
            tree,
            None,
            &request.overrides,
            None,
        )?;
        check_machine(&definition, context.checks)?;
        let slug = project.slug.clone();
        let held_back = self.check_instances(&name, &definition, Some(&slug), &request)?;

        let project_dir = project.task.dir.clone();
        let gate = self.gates(&request, &definition);
        let mut deferred = None;
        let id = request.run_id.clone().unwrap_or_else(new_id);
        let (checkout, worktree, record_tree) = match &request.tree {
            RunTree::Snapshot { path } => {
                if !path.is_dir() {
                    return Err(Refusal::new(
                        RefusalKind::BadRequest,
                        format!("The snapshot {} is not a directory.", path.display()),
                        "Materialize the snapshot first.",
                    ));
                }
                let scratch = project_work_dir(&project_dir, &id);
                let writable = [project_dir.as_path(), scratch.as_path()]
                    .into_iter()
                    .chain(request.lane_dirs.values().map(PathBuf::as_path));
                if let Some(shared) = snapshot_overlap(path, writable) {
                    return Err(Refusal::new(
                        RefusalKind::BadRequest,
                        format!(
                            "The snapshot {} overlaps {}, which the run may write.",
                            path.display(),
                            shared.display()
                        ),
                        "Materialize the snapshot outside the project folder and the lane directories.",
                    ));
                }
                let checkout = TaskCheckout {
                    slug: slug.clone(),
                    worktree: None,
                    branch: None,
                };
                let worktree = RunWorktree {
                    run_dir: scratch,
                    path: path.clone(),
                    branch: String::new(),
                    // No repository of the run's: nothing for host git to name.
                    git_dir: PathBuf::new(),
                };
                let record = RunTreeRecord::Snapshot { path: path.clone() };
                (checkout, worktree, record)
            }
            RunTree::Fresh {
                repo: Some(repo),
                base,
                merge_into,
            } => {
                let base = match base.clone().or_else(|| self.worktrees.base_branch(repo)) {
                    Some(base) => base,
                    None => {
                        return Err(Refusal::new(
                            RefusalKind::BadRequest,
                            format!(
                                "The repository {} has no branch checked out to start from.",
                                repo.display()
                            ),
                            "Name the base branch.",
                        ));
                    }
                };
                let checkout = TaskCheckout {
                    slug: slug.clone(),
                    worktree: Some(repo.clone()),
                    branch: Some(base.clone()),
                };
                let worktree = if gate {
                    deferred = Some(DeferredTrees::Project {
                        checkout: checkout.clone(),
                    });
                    RunWorktree::pending()
                } else {
                    self.create_project_worktree(&checkout, &id)?
                };
                let record = RunTreeRecord::Repository {
                    repo: repo.clone(),
                    base,
                    merge_into: merge_into.clone(),
                };
                (checkout, worktree, record)
            }
            RunTree::Fresh {
                repo: None,
                base: None,
                merge_into: None,
            } => {
                let work = project_work_dir(&project_dir, &id);
                // The work directory is the only part of the project folder the run may write:
                // a lane directory may not share files with the rest of it.
                let folder = crate::lifecycle::resolved(&project_dir);
                let own = crate::lifecycle::resolved(&work);
                if let Some(shared) = request.lane_dirs.values().find(|dir| {
                    let dir = crate::lifecycle::resolved(dir);
                    folder.starts_with(&dir) || (dir.starts_with(&folder) && !dir.starts_with(&own))
                }) {
                    return Err(Refusal::new(
                        RefusalKind::BadRequest,
                        format!(
                            "The lane directory {} overlaps the project folder {}, which holds \
                             the project's runs.",
                            shared.display(),
                            project_dir.display()
                        ),
                        "Keep the lane directories outside the project folder.",
                    ));
                }
                let work = create_project_work_dir(&project_dir, &id).map_err(|error| {
                    Refusal::new(
                        RefusalKind::BadRequest,
                        format!(
                            "The work directory {} cannot be made: {error}.",
                            work.display()
                        ),
                        "Make the project's work folder a plain directory.",
                    )
                })?;
                let checkout = TaskCheckout {
                    slug: slug.clone(),
                    worktree: None,
                    branch: None,
                };
                let worktree = RunWorktree {
                    run_dir: work.clone(),
                    path: work,
                    branch: String::new(),
                    git_dir: PathBuf::new(),
                };
                (checkout, worktree, RunTreeRecord::Work)
            }
            RunTree::Existing { path } => {
                if !path.is_dir() {
                    return Err(Refusal::new(
                        RefusalKind::BadRequest,
                        format!("The directory {} does not exist.", path.display()),
                        "Name a directory the run is to work in.",
                    ));
                }
                let checkout = TaskCheckout {
                    slug: slug.clone(),
                    worktree: None,
                    branch: None,
                };
                let worktree = RunWorktree {
                    run_dir: project_work_dir(&project_dir, &id),
                    path: path.clone(),
                    branch: String::new(),
                    git_dir: PathBuf::new(),
                };
                let record = RunTreeRecord::Existing { path: path.clone() };
                (checkout, worktree, record)
            }
            RunTree::Fresh { repo: None, .. } | RunTree::Lane { .. } => {
                return Err(unsupported(
                    "A run with no task cannot be made in this tree.",
                ));
            }
        };
        let definitions = match &record_tree {
            RunTreeRecord::Snapshot { path } => path.clone(),
            RunTreeRecord::Repository { .. }
            | RunTreeRecord::Work
            | RunTreeRecord::Existing { .. }
            | RunTreeRecord::Lane { .. } => context
                .definitions
                .clone()
                .unwrap_or_else(|| project_dir.clone()),
        };
        let dir = project_dir.join(RUNS_DIR).join(&id);
        let created = now().to_string();
        let subject = RunSubject::Project {
            id: project_id.to_string(),
        };
        let record = RunToml {
            schema: RUN_SCHEMA,
            id: id.clone(),
            workflow: name,
            layer: resolved.layer.label().to_string(),
            task_id: subject.task_id_mirror(),
            subject,
            created: created.clone(),
            started_by: request.started_by,
            parent: request.parent.clone(),
            lane: request.lane.clone(),
            unattended: request.unattended,
            origin: request.origin.clone(),
            tree: Some(record_tree),
            definitions: Some(definitions),
            env: request.env.clone(),
            lane_dirs: request.lane_dirs,
            todo: None,
            repos: Vec::new(),
            inputs: inputs
                .into_iter()
                .map(|input| RecordedInput {
                    name: input.name,
                    source: input.source,
                    value: input.value,
                })
                .collect(),
            attempts: Vec::new(),
            test_mode: request.test_mode,
            pass_limits: request.pass_limits.clone(),
            node_tiers: request.node_tiers.clone(),
        };
        let setup = setup_of(&record, tree, &project_dir, &self.checkouts);
        let mut entry = RunEntry {
            id: id.clone(),
            task_id: String::new(),
            project: Some(slug),
            task: checkout,
            dir,
            record,
            worktree,
            rev: 0,
            setup,
        };
        let commit = context
            .definition_commit
            .clone()
            // A rebalancer reads the master its start pinned whatever layer defines it.
            .filter(|_| resolved.layer == Layer::Project || is_rebalancer(&definition));
        if let Err(refusal) =
            self.begin_attempt(&mut entry, 1, &resolved.dir, definition, created, commit)
        {
            // The run never began: its empty work directory goes with it.
            if entry.setup.work_dir {
                remove_project_work_dir(&project_dir, &id).ok();
            }
            return Err(refusal);
        }
        self.hold_for_start(&id, held_back, gate, deferred);
        self.runs.push(entry);
        self.note(&id);
        Ok(id)
    }

    /// The run worktree of a project run on a repository, with the refusals named for a
    /// repository rather than a task.
    pub(super) fn create_project_worktree(
        &mut self,
        checkout: &TaskCheckout,
        run: &str,
    ) -> Result<RunWorktree, Refusal> {
        let repo = checkout
            .worktree
            .as_deref()
            .map(|path| path.display().to_string())
            .unwrap_or_default();
        self.worktrees
            .create(checkout, run, 1, &self.settings)
            .map_err(|error| match error {
                WorktreeError::NotStarted => Refusal::new(
                    RefusalKind::BadRequest,
                    format!("{repo} is not a repository directory."),
                    "Name a repository this machine has.",
                ),
                WorktreeError::LowDiskSpace { .. } => Refusal::new(
                    RefusalKind::LowDiskSpace,
                    format!("Not enough free space: {error}."),
                    "Free some space, or lower workflows.min_free_disk_mb.",
                ),
                other => Refusal::io(other),
            })
    }
}

#[cfg(test)]
#[path = "start_project_tests.rs"]
mod start_project_tests;
