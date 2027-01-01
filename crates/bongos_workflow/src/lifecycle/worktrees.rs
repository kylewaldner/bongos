use super::*;

/// Run worktrees made with git ([`worktrees::create_run`]): a new branch from the task branch,
/// after the free-space check.
pub struct GitWorktrees {
    pub git: Git,
    pub free_space: FreeSpace,
}

impl GitWorktrees {
    /// Git from `PATH` and the real free-space check.
    pub fn system() -> Self {
        Self {
            git: Git::new("git"),
            free_space: Arc::new(worktrees::disk_free_bytes),
        }
    }
}

impl RunWorktrees for GitWorktrees {
    fn create(
        &mut self,
        task: &TaskCheckout,
        run_id: &str,
        attempt: u32,
        settings: &WorkflowsSettings,
    ) -> Result<RunWorktree, WorktreeError> {
        let free_space = self.free_space.clone();
        futures::executor::block_on(worktrees::create_run(
            &self.git,
            task,
            run_id,
            attempt,
            settings,
            &move |path: &Path| free_space(path),
        ))
    }

    fn discard(&mut self, task: &TaskCheckout, made: &RunWorktree) -> Result<(), WorktreeError> {
        futures::executor::block_on(worktrees::discard_run(&self.git, task, made))
    }

    fn base_branch(&mut self, repo: &Path) -> Option<String> {
        futures::executor::block_on(worktrees::checked_out_branch(&self.git, repo))
    }

    fn group_run(
        &mut self,
        repo: &Path,
        slug: &str,
        group_branch: &str,
        run_id: &str,
        attempt: u32,
        settings: &WorkflowsSettings,
    ) -> Result<RunWorktree, WorktreeError> {
        let free_space = self.free_space.clone();
        futures::executor::block_on(worktrees::create_group_run(
            &self.git,
            repo,
            slug,
            group_branch,
            run_id,
            attempt,
            settings,
            &move |path: &Path| free_space(path),
        ))
    }

    fn lane(
        &mut self,
        task: &TaskCheckout,
        run_id: &str,
        attempt: u32,
        path: &Path,
        common_dir: Option<&Path>,
        settings: &WorkflowsSettings,
    ) -> Result<RunWorktree, WorktreeError> {
        let free_space = self.free_space.clone();
        futures::executor::block_on(worktrees::lane_run(
            &self.git,
            task,
            run_id,
            attempt,
            path,
            common_dir,
            settings,
            &move |path: &Path| free_space(path),
        ))
    }
}

impl<R: Runner> Lifecycle<R> {
    pub(super) fn create_worktree(
        &mut self,
        checkout: &TaskCheckout,
        run: &str,
        attempt: u32,
    ) -> Result<RunWorktree, Refusal> {
        self.worktrees
            .create(checkout, run, attempt, &self.settings)
            .map_err(worktree_refusal)
    }

    /// The trees of attempt `attempt` of a task run in fresh worktrees: none for a task in one
    /// repository (`repos` empty); else the run worktree `primary` of `primary_repo`, then a run
    /// worktree of each repository of `repos`, made from the task's own tree there as the
    /// primary's is ([`worktrees::create_run`]), in a run directory of its own named for the
    /// repository. A refusal removes every tree made for the attempt, the primary's included, so
    /// nothing is left behind ([`RunWorktrees::discard`]).
    pub(super) fn fresh_repo_trees(
        &mut self,
        checkout: &TaskCheckout,
        run: &str,
        attempt: u32,
        primary_repo: &str,
        primary: &RunWorktree,
        repos: &[RepoTree],
    ) -> Result<Vec<RepoTree>, Refusal> {
        if repos.is_empty() {
            return Ok(Vec::new());
        }
        let mut made = vec![(checkout.clone(), primary.clone())];
        let result = self.further_repo_trees(checkout, run, attempt, repos, &mut made);
        match result {
            Ok(further) => {
                let mut trees = vec![RepoTree {
                    repo: primary_repo.to_string(),
                    path: primary.path.clone(),
                    branch: primary.branch.clone(),
                }];
                trees.extend(further);
                Ok(trees)
            }
            Err(refusal) => {
                for (task, tree) in made.iter().rev() {
                    if let Err(error) = self.worktrees.discard(task, tree) {
                        log::warn!(
                            "removing the run worktree {} of a refused start: {error}",
                            tree.path.display()
                        );
                    }
                }
                Err(refusal)
            }
        }
    }

    /// The run worktree of each repository of `repos` for [`Self::fresh_repo_trees`]; each one
    /// made is pushed to `made` with the task checkout it was made from.
    pub(super) fn further_repo_trees(
        &mut self,
        checkout: &TaskCheckout,
        run: &str,
        attempt: u32,
        repos: &[RepoTree],
        made: &mut Vec<(TaskCheckout, RunWorktree)>,
    ) -> Result<Vec<RepoTree>, Refusal> {
        let mut trees = Vec::new();
        for source in repos {
            let task = TaskCheckout {
                slug: format!("{}-{}", checkout.slug, source.repo),
                worktree: Some(source.path.clone()),
                branch: Some(source.branch.clone()),
            };
            let tree = self
                .worktrees
                .create(&task, run, attempt, &self.settings)
                .map_err(|error| match error {
                    WorktreeError::NotStarted => Refusal::new(
                        RefusalKind::NoTaskWorktree,
                        format!("This task has no worktree in {}.", source.repo),
                        "Start the task again so each of its repositories gets its worktree.",
                    ),
                    error => {
                        let mut refusal = worktree_refusal(error);
                        refusal.message = format!("{}: {}", source.repo, refusal.message);
                        refusal
                    }
                })?;
            trees.push(RepoTree {
                repo: source.repo.clone(),
                path: tree.path.clone(),
                branch: tree.branch.clone(),
            });
            made.push((task, tree));
        }
        Ok(trees)
    }

    /// The first attempt's run worktree in the lane's tree at `path`.
    pub(super) fn lane_worktree(
        &mut self,
        checkout: &TaskCheckout,
        run: &str,
        path: &Path,
        common_dir: Option<&Path>,
    ) -> Result<RunWorktree, Refusal> {
        self.worktrees
            .lane(checkout, run, 1, path, common_dir, &self.settings)
            .map_err(worktree_refusal)
    }

    /// Writes attempt `n` of `entry` (the definition copy, `run.toml`) and hands it to the
    /// runtime.
    pub(super) fn begin_attempt(
        &mut self,
        entry: &mut RunEntry,
        n: u32,
        source: &Path,
        definition: Definition,
        created: String,
        definition_commit: Option<String>,
    ) -> Result<(), Refusal> {
        let attempt_dir = attempt_dir(&entry.dir, n);
        let loop_bound = self.settings.limits.loop_bound;
        let copy = definition_copy_dir(&attempt_dir, 0);
        copy_dir(source, &copy).map_err(Refusal::io)?;
        write_schemas(&attempt_dir, 0, &definition).map_err(Refusal::io)?;
        entry.record.attempts.push(Attempt {
            n,
            created,
            definition_hash: hash_dir(&copy),
            definition_commit,
            worktree: entry.worktree.path.to_string_lossy().into_owned(),
            branch: entry.worktree.branch.clone(),
            git_dir: Some(entry.worktree.git_dir.to_string_lossy().into_owned())
                .filter(|git_dir| !git_dir.is_empty()),
            loop_bound: Some(loop_bound),
            trees: entry.setup.trees.clone(),
            bongos_version: Some(self.bongos_version.clone()),
        });
        entry.rev = 0;
        write_record(&entry.dir, &entry.record).map_err(Refusal::io)?;
        self.runtime
            .add(RunSpec {
                id: entry.id.clone(),
                definition,
                attempt_dir,
                loop_bound,
            })
            .map_err(Refusal::runtime)?;
        self.runtime
            .set_started_by(&entry.id, entry.record.started_by);
        self.runtime.set_unattended(
            &entry.id,
            entry.record.unattended.is_some_and(|choice| choice.value),
        );
        self.runtime.bind(&entry.id, entry.binding());
        Ok(())
    }

    /// Copies the latest definition to the next `definition/<rev>/` and continues the run on
    /// it; refused (and the copy removed) when it would lose a completed result.
    pub(super) fn reload_definition(
        &mut self,
        run: &str,
        current: &Definition,
        state: &RunState,
        dirs: &LayerDirs,
        commit: Option<String>,
    ) -> Result<(), Refusal> {
        let index = self.index(run)?;
        let name = self.runs[index].record.workflow.clone();
        let validation = self.settings.validation_context();
        let (resolved, _) = load_definition(dirs, &name, validation, None)?;
        let rev = self.runs[index].rev + 1;
        let copy = definition_copy_dir(&self.runs[index].attempt_dir(), rev);
        // `rev` is one past the log's current revision, so a directory here is the leftover of a
        // reload that crashed before `DefinitionReloaded`; nothing references it.
        if copy.exists() {
            fs::remove_dir_all(&copy).map_err(Refusal::io)?;
        }
        copy_dir(&resolved.dir, &copy).map_err(Refusal::io)?;
        let record = self.runs[index].record.clone();
        let fresh = read_definition(&copy)
            .map_err(Refusal::io)
            .map(|mut fresh| {
                self.reapply_start_overrides(&mut fresh, &record);
                fresh
            });
        let checked = fresh.and_then(|fresh| {
            check_fresh_retry(current, &fresh, state)
                .map(|()| fresh)
                .map_err(|refusal| {
                    Refusal::new(
                        RefusalKind::FreshDefinition,
                        refusal.to_string(),
                        "(workflow: restart)",
                    )
                })
        });
        let attempt_dir = self.runs[index].attempt_dir();
        let fresh = match checked {
            Ok(fresh) => write_schemas(&attempt_dir, rev, &fresh)
                .map(|()| fresh)
                .map_err(Refusal::io),
            Err(refusal) => Err(refusal),
        };
        let fresh = match fresh {
            Ok(fresh) => fresh,
            Err(refusal) => {
                fs::remove_dir_all(&copy).ok();
                fs::remove_dir_all(attempt_dir.join("schemas").join(rev.to_string())).ok();
                return Err(refusal);
            }
        };
        self.runtime
            .reload_definition(run, fresh, rev)
            .map_err(Refusal::runtime)?;
        self.runs[index].rev = rev;
        // The attempt now reads the definition of the commit it was just copied from; a layer
        // that is not a repository's leaves the attempt's own commit as it was.
        let entry = &mut self.runs[index];
        if let Some(commit) = commit.filter(|_| resolved.layer == Layer::Project) {
            let number = entry.attempt();
            if let Some(attempt) = entry
                .record
                .attempts
                .iter_mut()
                .find(|attempt| attempt.n == number)
            {
                attempt.definition_commit = Some(commit);
                write_record(&entry.dir, &entry.record).map_err(Refusal::io)?;
            }
        }
        Ok(())
    }

    pub(super) fn checked_edit(
        &self,
        run: &str,
        key: &NodeKey,
        state: &RunState,
        field: String,
        value: Value,
    ) -> Result<Value, Refusal> {
        let definition = self
            .runtime
            .definition(run)
            .ok_or_else(|| unknown_run(run))?;
        let node = definition.node(&key.node).ok_or_else(|| unknown_run(run))?;
        if !node
            .schema
            .fields()
            .iter()
            .any(|output| output.name == field)
        {
            return Err(Refusal::new(
                RefusalKind::InvalidEdit,
                format!("Node '{}' has no output field '{field}'.", key.node),
                format!(
                    "Edit one of: {}.",
                    node.schema
                        .fields()
                        .iter()
                        .map(|output| output.name.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            ));
        }
        let held = state
            .last_finish(key)
            .and_then(|finished| finished.result.clone());
        let Some(Value::Object(mut result)) = held else {
            return Err(Refusal::new(
                RefusalKind::InvalidEdit,
                format!("Node '{}' has no result to edit yet.", key.node),
                "Approve without an edit.",
            ));
        };
        result.insert(field.clone(), value.clone());
        schema::check(&node.schema, &Value::Object(result)).map_err(|detail| {
            Refusal::new(
                RefusalKind::InvalidEdit,
                format!(
                    "The new '{field}' does not fit the output of '{}': {detail}.",
                    key.node
                ),
                "Give a value of the field's type.",
            )
        })?;
        let mut edit = serde_json::Map::new();
        edit.insert(field, value);
        Ok(Value::Object(edit))
    }

    pub(super) fn open_gate(&self, run: &str, key: &NodeKey) -> Result<RunState, Refusal> {
        let state = self.entry(run).and_then(|_| self.state_of(run))?;
        if !state.open_gates.contains_key(key) {
            return Err(Refusal::new(
                RefusalKind::NoGate,
                format!("No gate is open at {key}."),
                "Act on the gate the run is waiting at.",
            ));
        }
        Ok(state)
    }
}

#[cfg(test)]
#[path = "worktrees_tests.rs"]
mod worktrees_tests;
