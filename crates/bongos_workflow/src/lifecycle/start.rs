use super::*;

impl<R: Runner> Lifecycle<R> {
    /// Starts a run on the task and todo of `request`. A request whose own fields cannot be
    /// honored (a lane tree, a snapshot or repository tree for a task, lane directories with no
    /// lane, a taken or malformed run id, a definition commit the
    /// layers were not read from) is refused first, and a project subject goes to
    /// [`Self::start_project`], and a group run on a branch group's own branch with no todo named
    /// ([`group_run_tree`]) to [`Self::start_group`]. Then refused, in this order: a group, no open
    /// todo, an active run, an unknown workflow, a definition with errors, a missing required
    /// input, an agent CLI that cannot run, a missing interpreter, an allowed MCP server not
    /// installed, the workflow at its `instances` in the project (a hand start that asks to queue
    /// is let through and waits Queued until a run of the workflow ends), too little free space,
    /// no task worktree. Nothing is written before every check
    /// passed but the last two, which the worktree creation makes.
    pub fn start(
        &mut self,
        request: StartRequest,
        dirs: &LayerDirs,
        context: &StartContext<'_>,
    ) -> Result<RunId, Refusal> {
        self.check_request(&request, context)?;
        let (task_id, todo_index) = match &request.subject {
            StartSubject::Task { id, todo_index } => (id.clone(), *todo_index),
            StartSubject::Project { id } => {
                let id = id.clone();
                return self.start_project(request, &id, dirs, context);
            }
        };
        let tree = context.tree;
        let task = tree.task_by_id(&task_id).ok_or_else(|| {
            Refusal::new(
                RefusalKind::UnknownTask,
                format!("No task {task_id} is loaded."),
                "Pick a task in the Work view.",
            )
        })?;
        self.refuse_moving(&task.dir)?;
        if todo_index.is_none()
            && let Some((repo, group_branch)) = group_run_tree(&request, tree)
        {
            return self.start_group(request, task, repo, group_branch, dirs, context);
        }
        if derive::shape(task, tree) == Shape::Group {
            return Err(Refusal::new(
                RefusalKind::Group,
                "Groups have no todos.",
                "Pick a leaf, or use `task: run`.",
            ));
        }
        let (todo_index, todo) = open_todo(task, todo_index).ok_or_else(|| {
            Refusal::new(
                RefusalKind::NoOpenTodo,
                "This task has no open todo for a workflow to complete.",
                "Add one (todo: add), or reopen one.",
            )
        })?;
        let reported = context.active_run.clone();
        if let Some(refusal) = self.active_refusal(&task_id, reported) {
            return Err(refusal);
        }
        let name = request
            .workflow
            .clone()
            .or_else(|| todo.workflow.clone())
            .ok_or_else(|| {
                Refusal::new(
                    RefusalKind::UnknownWorkflow,
                    format!("The todo '{}' names no workflow.", todo.name),
                    "Set its `workflow`, or name one when starting.",
                )
            })?;
        let (resolved, mut definition) = load_definition(
            dirs,
            &name,
            context.checks.validation(),
            Some(context.checks),
        )?;
        self.apply_start_overrides(&mut definition, &request)?;
        refuse_dispatcher(&name, &definition)?;
        if is_rebalancer(&definition) {
            return Err(Refusal::new(
                RefusalKind::BadRequest,
                "the rebalancer runs on a project, not a task: use graph: rebalance",
                "",
            ));
        }
        let inputs = start_inputs(
            &name,
            &definition,
            Some(task),
            tree,
            Some(todo_index),
            &request.overrides,
            context.checks.merge_method(tree, &task_id).as_deref(),
        )?;
        check_machine(&definition, context.checks)?;
        let project = project_of(tree, &task_id);
        let held_back = self.check_instances(&name, &definition, project.as_deref(), &request)?;

        let file = task.file.as_ref().ok_or_else(|| {
            Refusal::new(
                RefusalKind::NoTaskWorktree,
                "This task has no worktree.",
                "Start the task first (task: start).",
            )
        })?;
        let repositories = bongos_graph_model::repos::task_repositories(file);
        crate::repo_trees::check_worktree_variables(&repositories)?;
        crate::merge_repos::check_definition(&definition, &repositories).map_err(|message| {
            Refusal::new(
                RefusalKind::Invalid,
                format!("The workflow {name} cannot merge this task: {message}."),
                "Name only the task's repositories in the merge node's with.repos.",
            )
        })?;
        let checkout = TaskCheckout::from_task(task.slug.clone(), file);
        let gate = self.gates(&request, &definition);
        let deferred = gate.then(|| DeferredTrees::Task {
            checkout: checkout.clone(),
            primary_repo: bongos_graph_model::repos::task_repositories(file)
                .into_iter()
                .next()
                .unwrap_or_default(),
            repos: context.repos.clone(),
        });
        let id = request.run_id.clone().unwrap_or_else(new_id);
        let (worktree, tree_record) = match &request.tree {
            RunTree::Lane {
                path, common_dir, ..
            } => {
                let worktree = self.lane_worktree(&checkout, &id, path, common_dir.as_deref())?;
                let record = RunTreeRecord::Lane {
                    path: worktree.path.clone(),
                    run_dir: worktree.run_dir.clone(),
                };
                (worktree, Some(record))
            }
            _ => {
                check_repo_sources(&context.repos)?;
                if gate {
                    (RunWorktree::pending(), None)
                } else {
                    (self.create_worktree(&checkout, &id, 1)?, None)
                }
            }
        };
        let primary_repo = bongos_graph_model::repos::task_repositories(file)
            .into_iter()
            .next()
            .unwrap_or_default();
        let trees = match &request.tree {
            RunTree::Lane { .. } => lane_repo_trees(&request.trees, &worktree)?,
            _ if gate => Vec::new(),
            _ => {
                self.fresh_repo_trees(&checkout, &id, 1, &primary_repo, &worktree, &context.repos)?
            }
        };
        let dir = task.dir.join(RUNS_DIR).join(&id);
        let created = now().to_string();
        let record = RunToml {
            schema: RUN_SCHEMA,
            id: id.clone(),
            workflow: name,
            layer: resolved.layer.label().to_string(),
            subject: RunSubject::Task {
                id: task_id.clone(),
            },
            task_id: task_id.clone(),
            created: created.clone(),
            started_by: request.started_by,
            parent: request.parent.clone(),
            lane: request.lane.clone(),
            unattended: request.unattended,
            origin: request.origin.clone(),
            tree: tree_record,
            // A task of a new-format project keeps its `task.toml` under the definitions, the
            // path its agents are told.
            definitions: task.definition.as_ref().and(context.definitions.clone()),
            env: request.env.clone(),
            lane_dirs: request.lane_dirs,
            todo: Some(TodoRef {
                index: todo_index,
                name: todo.name.clone(),
            }),
            repos: context.repos.clone(),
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
        let mut setup = setup_of(&record, tree, &task.dir, &self.checkouts);
        setup.trees = trees;
        let mut entry = RunEntry {
            id: id.clone(),
            task_id,
            project,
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
            .filter(|_| resolved.layer == Layer::Project);
        self.begin_attempt(&mut entry, 1, &resolved.dir, definition, created, commit)?;
        self.hold_for_start(&id, held_back, gate, deferred);
        self.runs.push(entry);
        self.note(&id);
        Ok(id)
    }

    /// A group run: a task run on the branch-owning group `task` in a fresh tree of the checkout
    /// `repo`, cut from `group_branch` as the remote has it ([`group_run_tree`]). The workflow comes
    /// from the request (a group has no todos), its inputs read no todo, and it must give the run
    /// back with a `group-give-back` node, which is its merge node. Then the same refusals as
    /// [`Self::start`] in the same order (an active run, the definition, its inputs, the machine,
    /// `instances`), and the tree ([`RunWorktrees::group_run`]), made at once even when the
    /// start waits on its preflight. The record names the repository and the group branch as its
    /// base and no todo, so its end completes none.
    pub(super) fn start_group(
        &mut self,
        request: StartRequest,
        task: &Task,
        repo: PathBuf,
        group_branch: String,
        dirs: &LayerDirs,
        context: &StartContext<'_>,
    ) -> Result<RunId, Refusal> {
        let tree = context.tree;
        let task_id = task.id().unwrap_or_default().to_string();
        if let Some(refusal) = self.active_refusal(&task_id, context.active_run.clone()) {
            return Err(refusal);
        }
        let name = request.workflow.clone().ok_or_else(|| {
            Refusal::new(
                RefusalKind::UnknownWorkflow,
                "A group run has no todo to name its workflow.",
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
        refuse_dispatcher(&name, &definition)?;
        if is_rebalancer(&definition) {
            return Err(Refusal::new(
                RefusalKind::BadRequest,
                "the rebalancer runs on a project, not a task: use graph: rebalance",
                "",
            ));
        }
        if !crate::task_link::has_group_give_back(&definition) {
            return Err(Refusal::new(
                RefusalKind::Invalid,
                "a group workflow must end with group-give-back",
                "Add a `use = \"group-give-back\"` node before the workflow's success end.",
            ));
        }
        let inputs = start_inputs(
            &name,
            &definition,
            Some(task),
            tree,
            None,
            &request.overrides,
            context.checks.merge_method(tree, &task_id).as_deref(),
        )?;
        check_machine(&definition, context.checks)?;
        let project = project_of(tree, &task_id);
        let held_back = self.check_instances(&name, &definition, project.as_deref(), &request)?;

        let checkout = TaskCheckout {
            slug: task.slug.clone(),
            worktree: Some(repo.clone()),
            branch: Some(group_branch.clone()),
        };
        let gate = self.gates(&request, &definition);
        let id = request.run_id.clone().unwrap_or_else(new_id);
        let worktree = self
            .worktrees
            .group_run(&repo, &task.slug, &group_branch, &id, 1, &self.settings)
            .map_err(|error| group_tree_refusal(&group_branch, error))?;
        let dir = task.dir.join(RUNS_DIR).join(&id);
        let created = now().to_string();
        let record = RunToml {
            schema: RUN_SCHEMA,
            id: id.clone(),
            workflow: name,
            layer: resolved.layer.label().to_string(),
            subject: RunSubject::Task {
                id: task_id.clone(),
            },
            task_id: task_id.clone(),
            created: created.clone(),
            started_by: request.started_by,
            parent: request.parent.clone(),
            lane: request.lane.clone(),
            unattended: request.unattended,
            origin: request.origin.clone(),
            tree: Some(RunTreeRecord::Repository {
                repo,
                base: group_branch,
                merge_into: None,
            }),
            definitions: task.definition.as_ref().and(context.definitions.clone()),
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
        let setup = setup_of(&record, tree, &task.dir, &self.checkouts);
        let mut entry = RunEntry {
            id: id.clone(),
            task_id,
            project,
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
            .filter(|_| resolved.layer == Layer::Project);
        if let Err(refusal) =
            self.begin_attempt(&mut entry, 1, &resolved.dir, definition, created, commit)
        {
            if let Err(error) = self.worktrees.discard(&entry.task, &entry.worktree) {
                log::warn!(
                    "removing the run worktree {} of a refused group run: {error}",
                    entry.worktree.path.display()
                );
            }
            return Err(refusal);
        }
        // The tree is made already: a preflight that holds the start has nothing left to make.
        self.hold_for_start(&id, held_back, gate, None);
        self.runs.push(entry);
        self.note(&id);
        Ok(id)
    }

    /// Whether the start of `request` of `definition` waits for its start preflight: gating is on
    /// and the run is none of another source's (a lane's, a trigger's, a landing check's, the
    /// dispatcher's), which that source checks itself.
    pub(super) fn gates(&self, request: &StartRequest, definition: &Definition) -> bool {
        self.gating
            && !definition.dispatcher
            && !matches!(request.tree, RunTree::Lane { .. })
            && !matches!(
                request.started_by,
                StartedBy::Lane | StartedBy::Trigger | StartedBy::Landing
            )
    }

    /// Holds a new run `id` back: for its instance slot when `held_back`, and for its start
    /// preflight when `gate`.
    pub(super) fn hold_for_start(
        &mut self,
        id: &str,
        held_back: bool,
        gate: bool,
        trees: Option<DeferredTrees>,
    ) {
        if held_back || gate {
            self.runtime.hold_back(id);
        }
        if gate {
            self.gated
                .insert(id.to_string(), Gated { held_back, trees });
        }
    }

    /// Makes start preflights hold the starts that are checked from now on.
    pub fn set_gating(&mut self, gating: bool) {
        self.gating = gating;
    }

    /// The project slug and the record of run `id` while it waits for its start preflight.
    pub fn gate_subject(&self, run: &str) -> Option<(String, RunToml)> {
        if !self.gated.contains_key(run) {
            return None;
        }
        let entry = self.entry(run).ok()?;
        Some((entry.project.clone()?, entry.record.clone()))
    }

    /// Whether run `id` waits for its start preflight.
    pub fn is_gated(&self, run: &str) -> bool {
        self.gated.contains_key(run)
    }

    /// The start preflight of `run` passed: makes the trees the start left, then lets the run
    /// start. A tree that cannot be made refuses the start instead.
    pub fn release_gate(&mut self, run: &str) {
        let Some(gated) = self.gated.remove(run) else {
            return;
        };
        // A run cancelled while its preflight ran gets no tree and never starts.
        if !self.status(run).is_some_and(RunStatus::is_active) {
            return;
        }
        if let Some(trees) = gated.trees
            && let Err(refusal) = self.make_deferred(run, trees)
        {
            self.refuse_start_of(
                run,
                bongos_workflow_model::FailureReason::WorktreeUnavailable,
                refusal.message,
            );
            return;
        }
        if !gated.held_back {
            self.runtime.let_start(run);
        }
        self.note(run);
    }

    /// The start preflight of `run` refused it with `detail`: the run ends failed with `reason`
    /// and is cancelled, so it never counts as active and no tree, branch or process is made.
    pub fn refuse_gate(
        &mut self,
        run: &str,
        reason: bongos_workflow_model::FailureReason,
        detail: String,
    ) {
        // A run no longer gated (cancelled or restarted meanwhile) is left alone.
        if self.gated.remove(run).is_none() {
            return;
        }
        self.refuse_start_of(run, reason, detail);
    }

    /// The start preflight of `run` refused it with `failure`, and the run waits on the
    /// environment instead of ending: the trees its start left are written to its log, then a
    /// wait of the whole run (action `Ask`, since now by the lifecycle's clock). It stays held
    /// with no tree, worktree, pool, session or run slot until [`Self::clear_wait`] of the `None`
    /// key makes its trees ([`Self::release_gate`]); the preflight is not asked again. Whether
    /// the run waits now: `false` for a run no longer gated (cancelled meanwhile), and for one
    /// whose wait could not be written, which ends as [`Self::refuse_gate`] ends it.
    pub fn wait_gate(&mut self, run: &str, failure: Failure) -> bool {
        let Some(gated) = self.gated.get(run) else {
            return false;
        };
        if !self.status(run).is_some_and(RunStatus::is_active) {
            self.gated.remove(run);
            return false;
        }
        let trees = DeferredTrees::to_record(gated.trees.as_ref());
        let wait = bongos_workflow_model::EnvWait::for_failure(
            &failure,
            WaitAction::Ask,
            consent::rfc3339((self.clock)()),
        );
        if let Err(error) = self.runtime.wait_start(run, trees, wait) {
            log::warn!("workflows: run {run} could not wait on the environment: {error}");
            self.gated.remove(run);
            self.refuse_start_of(run, failure.reason, failure.detail);
            return false;
        }
        log::info!("workflows: run {run} waits on the environment at its start: {failure}");
        self.note(run);
        true
    }

    /// The problems of the wait of the whole run `run` holds while its start waits on the
    /// environment ([`Self::wait_gate`]); `None` for any other run.
    pub fn start_wait(&self, run: &str) -> Option<String> {
        if !self.gated.contains_key(run) {
            return None;
        }
        self.state(run)?
            .env_waits
            .get(&None)
            .map(|wait| wait.waits_for.clone())
    }

    fn refuse_start_of(
        &mut self,
        run: &str,
        reason: bongos_workflow_model::FailureReason,
        detail: String,
    ) {
        // A run cancelled while its preflight ran has ended already.
        if !self.status(run).is_some_and(RunStatus::is_active) {
            return;
        }
        let failure = bongos_workflow_model::Failure::new(reason, None, detail);
        if let Err(error) = self.runtime.refuse_start(run, failure) {
            log::warn!("workflows: could not refuse the start of run {run}: {error}");
        }
        self.note(run);
    }

    /// Makes the trees a gated start of `run` left and records them on its first attempt. A
    /// refusal removes every tree made for it, so nothing is left behind.
    fn make_deferred(&mut self, run: &str, trees: DeferredTrees) -> Result<(), Refusal> {
        let mut made = Vec::new();
        let result = self
            .deferred_trees(run, trees, &mut made)
            .and_then(|(worktree, repo_trees)| self.record_deferred(run, worktree, repo_trees));
        if result.is_err() {
            for (task, tree) in made.iter().rev() {
                if let Err(error) = self.worktrees.discard(task, tree) {
                    log::warn!(
                        "removing the run worktree {} of a refused start: {error}",
                        tree.path.display()
                    );
                }
            }
        }
        result
    }

    /// The trees of [`Self::make_deferred`]; each one made is pushed to `made` with the checkout
    /// it was made from.
    fn deferred_trees(
        &mut self,
        run: &str,
        trees: DeferredTrees,
        made: &mut Vec<(TaskCheckout, RunWorktree)>,
    ) -> Result<(RunWorktree, Vec<RepoTree>), Refusal> {
        match trees {
            DeferredTrees::Task {
                checkout,
                primary_repo,
                repos,
            } => {
                let worktree = self.create_worktree(&checkout, run, 1)?;
                made.push((checkout.clone(), worktree.clone()));
                if repos.is_empty() {
                    return Ok((worktree, Vec::new()));
                }
                let further = self.further_repo_trees(&checkout, run, 1, &repos, made)?;
                let mut trees = vec![RepoTree {
                    repo: primary_repo,
                    path: worktree.path.clone(),
                    branch: worktree.branch.clone(),
                }];
                trees.extend(further);
                Ok((worktree, trees))
            }
            DeferredTrees::Project { checkout } => {
                let worktree = self.create_project_worktree(&checkout, run)?;
                made.push((checkout, worktree.clone()));
                Ok((worktree, Vec::new()))
            }
        }
    }

    /// Records the trees [`Self::deferred_trees`] made on the first attempt of `run`.
    fn record_deferred(
        &mut self,
        run: &str,
        worktree: RunWorktree,
        repo_trees: Vec<RepoTree>,
    ) -> Result<(), Refusal> {
        let entry = self
            .runs
            .iter_mut()
            .find(|entry| entry.id == run)
            .ok_or_else(|| Refusal::io(format!("No run {run}.")))?;
        if let Some(attempt) = entry.record.attempts.last_mut() {
            attempt.worktree = worktree.path.to_string_lossy().into_owned();
            attempt.branch = worktree.branch.clone();
            attempt.git_dir = Some(worktree.git_dir.to_string_lossy().into_owned())
                .filter(|git_dir| !git_dir.is_empty());
            attempt.trees = repo_trees.clone();
        }
        write_record(&entry.dir, &entry.record).map_err(Refusal::io)?;
        entry.worktree = worktree;
        entry.setup.trees = repo_trees;
        let binding = entry.binding();
        self.runtime.bind(run, binding);
        Ok(())
    }

    /// The active runs of workflow `name` in `project`, in start order. Active is what holds a
    /// task ([`RunStatus::is_active`]): queued, running, pausing, paused, halted, waiting on you
    /// or failed.
    fn active_instances(&self, name: &str, project: Option<&str>) -> Vec<&RunEntry> {
        self.runs
            .iter()
            .filter(|entry| entry.record.workflow == name && entry.project.as_deref() == project)
            .filter(|entry| self.status(&entry.id).is_some_and(RunStatus::is_active))
            .collect()
    }

    /// The instance limit of a start: a definition with no `instances` has none. At the limit a
    /// hand start that asks to queue is let through held back (`Ok(true)`); any other start is
    /// refused naming an active run (one already let start first).
    pub(super) fn check_instances(
        &self,
        name: &str,
        definition: &Definition,
        project: Option<&str>,
        request: &StartRequest,
    ) -> Result<bool, Refusal> {
        let Some(limit) = definition.instances else {
            return Ok(false);
        };
        let active = self.active_instances(name, project);
        if active.len() < limit as usize {
            return Ok(false);
        }
        let by_hand = request.started_by.counts_toward_run_limit();
        if by_hand && request.queue {
            return Ok(true);
        }
        let named = active
            .iter()
            .find(|entry| !self.runtime.is_held_back(&entry.id))
            .or(active.first());
        let (run, task) = named.map_or((String::new(), String::new()), |entry| {
            (worktrees::short_id(&entry.id), entry.task.slug.clone())
        });
        let mut refusal = Refusal::new(
            RefusalKind::InstanceLimit,
            format!(
                "Workflow '{name}' already runs {} of its {limit} allowed in this project: run \
                 {run} on task {task}.",
                active.len()
            ),
            if by_hand {
                "Queue this run to start when one ends, or cancel that run first."
            } else {
                "Start it again once a run of it ends."
            },
        );
        if by_hand && let Some(entry) = named {
            refusal.offers = vec![Offer::Queue, Offer::Cancel(entry.id.clone())];
        }
        Err(refusal)
    }

    /// Lets each held-back run start while its workflow runs fewer than its `instances` in its
    /// project, oldest first (run ids are UUID v7, so time-ordered). A halted held-back run keeps
    /// waiting until it is resumed. Whether any was let start.
    pub(super) fn release_instances(&mut self) -> bool {
        let mut released = false;
        let mut waiting: Vec<RunId> = self
            .runs
            .iter()
            .filter(|entry| {
                // A run waiting for its start preflight is let start by the gate alone.
                !self.gated.contains_key(&entry.id)
                    && self.runtime.is_held_back(&entry.id)
                    && self.runtime.is_queued(&entry.id)
            })
            .map(|entry| entry.id.clone())
            .collect();
        waiting.sort();
        for id in waiting {
            let Ok(entry) = self.entry(&id) else {
                continue;
            };
            let limit = self
                .runtime
                .definition(&id)
                .and_then(|definition| definition.instances);
            let running = self
                .active_instances(&entry.record.workflow, entry.project.as_deref())
                .iter()
                .filter(|other| {
                    // A run waiting for its preflight that was not held back for a slot has one.
                    !self.runtime.is_held_back(&other.id)
                        || self
                            .gated
                            .get(&other.id)
                            .is_some_and(|gated| !gated.held_back)
                })
                .count();
            if limit.is_none_or(|limit| running < limit as usize) {
                self.runtime.let_start(&id);
                released = true;
            }
        }
        released
    }

    /// Applies the overrides a run's record kept to a definition read again (a relaunch or a
    /// reload), which the run's start already checked against the same workflow.
    pub(super) fn reapply_start_overrides(&self, definition: &mut Definition, record: &RunToml) {
        if let Err(message) = crate::start_overrides::apply(
            definition,
            &record.pass_limits,
            &record.node_tiers,
            self.settings.limits.loop_bound,
        ) {
            log::warn!(
                "workflows: run {} keeps an override its definition no longer has: {message}",
                record.id
            );
        }
    }

    /// Applies the request's pass limits and node tiers to the loaded `definition`, refusing a
    /// start that names a route or node the workflow does not have.
    pub(super) fn apply_start_overrides(
        &self,
        definition: &mut Definition,
        request: &StartRequest,
    ) -> Result<(), Refusal> {
        crate::start_overrides::apply(
            definition,
            &request.pass_limits,
            &request.node_tiers,
            self.settings.limits.loop_bound,
        )
        .map_err(|message| {
            Refusal::new(
                RefusalKind::BadRequest,
                message,
                "Name only routes and nodes of the workflow.",
            )
        })
    }

    /// The checks of a request's own fields, before anything is read: a tree this version cannot
    /// make yet (a lane's tree for a run with no task or with a second tree, start or merge
    /// target; a snapshot or a named repository for a task run), a lane's tree or lane
    /// directories with no lane, a base or merge target with no repository, a reserved run id that is not a UUID v7 or is taken, and a definition commit the
    /// caller did not read the layers from. A request that sets none of these passes.
    fn check_request(
        &self,
        request: &StartRequest,
        context: &StartContext<'_>,
    ) -> Result<(), Refusal> {
        if request.test_mode {
            let merges = matches!(
                &request.tree,
                RunTree::Fresh {
                    merge_into: Some(_),
                    ..
                } | RunTree::Lane {
                    merge_into: Some(_),
                    ..
                }
            );
            if request.lane.is_some() || matches!(request.tree, RunTree::Lane { .. }) || merges {
                return Err(Refusal::new(
                    RefusalKind::BadRequest,
                    "A test run belongs to no lane and merges into no branch.",
                    "Start it with no lane and no branch to merge into.",
                ));
            }
            // Test mode fails closed: with no test-mode rules its agents and command waits
            // would be refused nothing.
            if self.runtime.test_mode_rules().is_empty() {
                return Err(Refusal::new(
                    RefusalKind::BadRequest,
                    "No test-mode rules are loaded, so a test run cannot be kept on this machine.",
                    "Turn supervision on so its test-mode rules load, then start the test run again.",
                ));
            }
        }
        match (&request.tree, &request.subject) {
            (
                RunTree::Fresh {
                    repo: None,
                    base: None,
                    merge_into: None,
                },
                _,
            )
            | (RunTree::Fresh { repo: Some(_), .. }, StartSubject::Project { .. })
            | (RunTree::Snapshot { .. }, StartSubject::Project { .. })
            | (RunTree::Existing { .. }, StartSubject::Project { .. }) => {}
            (RunTree::Fresh { repo: None, .. }, StartSubject::Project { .. }) => {
                return Err(Refusal::new(
                    RefusalKind::BadRequest,
                    "The run names a base or a branch to merge into, but no repository.",
                    "Name the repository too, or neither.",
                ));
            }
            // A branch group's run on its own group branch ([`group_run_tree`]).
            (RunTree::Fresh { .. }, StartSubject::Task { .. })
                if group_run_tree(request, context.tree).is_some() => {}
            (RunTree::Fresh { .. }, StartSubject::Task { .. }) => {
                return Err(unsupported(
                    "A task run makes its worktree from the task's own repository and branch.",
                ));
            }
            (
                RunTree::Lane {
                    base: None,
                    start: None,
                    merge_into: None,
                    ..
                },
                StartSubject::Task { .. },
            ) => {
                if request.lane.is_none() {
                    return Err(Refusal::new(
                        RefusalKind::BadRequest,
                        "The run names a lane's tree but no lane.",
                        "Name the lane, or no lane tree.",
                    ));
                }
            }
            (RunTree::Lane { .. }, _) => {
                return Err(unsupported(
                    "Only a task run may run in a lane's tree, with no second tree, start or \
                     merge target yet.",
                ));
            }
            (RunTree::Snapshot { .. }, StartSubject::Task { .. }) => {
                return Err(unsupported(
                    "A task run works in its own run worktree, not on a snapshot.",
                ));
            }
            (RunTree::Existing { .. }, StartSubject::Task { .. }) => {
                return Err(unsupported(
                    "A task run works in its own run worktree, not in an existing directory.",
                ));
            }
        }
        if !request.trees.is_empty() && !matches!(request.tree, RunTree::Lane { .. }) {
            return Err(Refusal::new(
                RefusalKind::BadRequest,
                "The run names the trees of its repositories but no lane tree.",
                "Name the lane's tree too, or no trees.",
            ));
        }
        if !request.lane_dirs.is_empty() && request.lane.is_none() {
            return Err(Refusal::new(
                RefusalKind::BadRequest,
                "The run names lane directories but no lane.",
                "Name the lane, or no directories.",
            ));
        }
        if let Some(id) = &request.run_id {
            if !is_uuid_v7(id) {
                return Err(Refusal::new(
                    RefusalKind::BadRequest,
                    format!("The run id '{id}' is not a UUID v7."),
                    "Reserve a new run id.",
                ));
            }
            if self.runs.iter().any(|entry| &entry.id == id) {
                return Err(Refusal::new(
                    RefusalKind::BadRequest,
                    format!("A run {id} already exists."),
                    "Reserve a new run id.",
                ));
            }
        }
        if let Some(commit) = &request.definition_commit
            && context.definition_commit.as_deref() != Some(commit.0.as_str())
        {
            return Err(Refusal::new(
                RefusalKind::BadRequest,
                format!(
                    "The run asks for the definitions of commit {}, which were not read.",
                    commit.0
                ),
                "Start it from a project whose repository has that commit.",
            ));
        }
        Ok(())
    }

    /// Refuses to go on with the test-mode run `run` (a resume, retry or restart) while no
    /// test-mode rules are loaded, as [`Self::check_request`] refuses to start one: its agents
    /// would be refused nothing. A run that is not in test mode passes.
    pub(super) fn check_test_mode_rules(&self, run: &str) -> Result<(), Refusal> {
        let test_mode = self.runtime.is_test_mode(run) || self.is_test_run(run);
        if test_mode && self.runtime.test_mode_rules().is_empty() {
            return Err(Refusal::new(
                RefusalKind::BadRequest,
                "No test-mode rules are loaded, so a test run cannot be kept on this machine.",
                "Turn supervision on so its test-mode rules load, then try again.",
            ));
        }
        Ok(())
    }

    pub(super) fn active_refusal(
        &self,
        task_id: &str,
        reported: Option<ActiveRun>,
    ) -> Option<Refusal> {
        let own = self.active_run_id(task_id);
        let active = reported.or_else(|| self.active_run(task_id))?;
        let at = if active.step.is_empty() {
            String::new()
        } else {
            format!(" at node {}", active.step)
        };
        let mut refusal = Refusal::new(
            RefusalKind::ActiveRun,
            format!(
                "This task already has an active workflow: {}, {}{at}. A task runs one \
                 workflow at a time.",
                active.workflow, active.status
            ),
            "Resume it, or cancel it first.",
        );
        if let Some(id) = own {
            refusal.offers = vec![Offer::Resume(id.clone()), Offer::Cancel(id)];
        }
        Some(refusal)
    }
}

#[cfg(test)]
#[path = "start_tests.rs"]
mod start_tests;
