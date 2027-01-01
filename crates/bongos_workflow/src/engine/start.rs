use super::*;

impl WorkflowEngine {
    /// The routing table landed for the project of each run, read at every refresh through the
    /// app's [`crate::model_routing::RoutingSeam`]; empty while none is set.
    pub(super) fn routing_of_runs(
        &self,
        cx: &App,
    ) -> BTreeMap<RunId, crate::model_routing::LandedRouting> {
        if !cx.has_global::<crate::model_routing::RoutingSeam>() {
            return BTreeMap::new();
        }
        let projects = self
            .projects
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        projects
            .into_iter()
            .filter_map(|(run, repo)| {
                crate::model_routing::RoutingSeam::read(&repo, cx).map(|landed| (run, landed))
            })
            .collect()
    }

    /// The runs whose project's `runs.unsandboxed` refuses unsandboxed starts, read at every
    /// refresh ([`sandbox_switch::refusing_runs`]). The loaded runs whose project is not known
    /// yet are placed again first; those still unplaced refuse too (fail closed).
    pub(super) fn refusing_runs(&self, cx: &App) -> BTreeSet<RunId> {
        self.place_unplaced(cx);
        let projects = self
            .projects
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let values = projects
            .into_iter()
            .map(|(run, repo)| {
                let value = (self.lookup.switch_of)(&repo);
                (run, value)
            })
            .collect::<Vec<_>>();
        let mut misread = self.misread.lock().unwrap_or_else(PoisonError::into_inner);
        let mut refusing = sandbox_switch::refusing_runs(values, &misread);
        *misread = refusing.misread;
        drop(misread);
        for warning in refusing.warnings {
            log::warn!("workflows: {warning}");
        }
        refusing.runs.extend(
            self.unplaced
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .iter()
                .cloned(),
        );
        refusing.runs
    }

    /// [`Self::place_runs`] of the loaded runs whose project is not known yet, when there are any
    /// and the work tree is loaded.
    pub(super) fn place_unplaced(&self, cx: &App) {
        let unplaced = self
            .unplaced
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        if unplaced.is_empty() {
            return;
        }
        if let Some(tree) = self.writes.tree(cx) {
            self.place_runs(unplaced, &tree, cx);
        }
    }

    /// Records the project repository of each of `runs` (loaded from disk, so the start never
    /// recorded it) for [`Self::refusing_runs`] and the restore holds. A run whose subject is not
    /// in `tree`, or whose new-format project's repository is not open yet, stays unplaced: it
    /// refuses unsandboxed starts and is placed again at every refresh. A run of an old-format
    /// project has no project repository and nothing to place.
    pub(super) fn place_runs(
        &self,
        runs: impl IntoIterator<Item = RunId>,
        tree: &WorkTree,
        cx: &App,
    ) {
        let subjects: Vec<(RunId, Option<RunSubject>)> = {
            let lifecycle = self.lifecycle();
            runs.into_iter()
                .map(|run| {
                    let subject = lifecycle.record(&run).map(|record| record.subject.clone());
                    (run, subject)
                })
                .collect()
        };
        let mut placed = Vec::new();
        let mut unplaced = Vec::new();
        let mut done = Vec::new();
        for (run, subject) in subjects {
            let task = match &subject {
                // A run no longer loaded has nothing to place.
                None => None,
                Some(RunSubject::Task { id }) => tree.task_by_id(id),
                Some(RunSubject::Project { id }) => tree
                    .projects
                    .iter()
                    .map(|project| &project.task)
                    .find(|task| task.id() == Some(id.as_str())),
            };
            match (subject.is_some(), task) {
                (false, _) => done.push(run),
                (true, None) => unplaced.push(run),
                (true, Some(task)) => match (self.lookup.repo_of)(task, cx) {
                    Some(repo) => placed.push((run, repo)),
                    None if task.definition.is_some() => unplaced.push(run),
                    None => done.push(run),
                },
            }
        }
        {
            let mut projects = self.projects.lock().unwrap_or_else(PoisonError::into_inner);
            for (run, repo) in &placed {
                projects.insert(run.clone(), repo.clone());
            }
        }
        let mut waiting = self.unplaced.lock().unwrap_or_else(PoisonError::into_inner);
        for run in placed.iter().map(|(run, _)| run).chain(&done) {
            waiting.remove(run);
        }
        for run in unplaced {
            if waiting.insert(run.clone()) {
                log::warn!(
                    "workflows: run {run}: its project is not open yet, so it starts nothing unsandboxed until it is"
                );
            }
        }
    }

    /// Reads again, from their records, the runs of the projects another process writes (a
    /// window that is a client of an engine host), so the Runs panel, the status item, the
    /// needs-you list and the run view show them ([`Lifecycle::observe_runs`]). Only the runs whose
    /// files changed are read again; nothing is written, no lock is taken and nothing drives them
    /// here. A change tells the views, never the engine's observers: those act on runs this
    /// process drives.
    pub fn refresh_observed_runs(&self, cx: &mut App) {
        let held = files_held_elsewhere(cx);
        let changed = if held.is_empty() {
            self.lifecycle().observe_runs(&WorkTree::default(), &[])
        } else {
            let Some(tree) = self.writes.tree(cx) else {
                return;
            };
            self.lifecycle().observe_runs(&tree, &held)
        };
        if changed {
            NeedsYouRegistry::changed(cx);
            crate::status_item::changed(cx);
            crate::run_view::refresh_views(cx);
        }
    }
}

impl WorkflowEngine {
    /// Lands a document for `node` of `run` in the task's folder or its group's folder, through
    /// the document sink, with the run's documents view as its base. What the `document-write`
    /// built-in and the document MCP tool share. Refusals are failures of the node.
    pub fn write_document(
        &self,
        run: &str,
        node: &NodeKey,
        path: &str,
        folder: bongos_project_repo_model::documents::DocumentFolder,
        content: Vec<u8>,
        cx: &mut App,
    ) -> gpui::Task<Result<crate::project_writes::DocumentReceipt, bongos_workflow_model::Failure>>
    {
        let Some(binding) = self.lifecycle().binding(run) else {
            return gpui::Task::ready(Err(bongos_workflow_model::Failure::new(
                bongos_workflow_model::FailureReason::DocumentRefused,
                Some(node.clone()),
                format!("{run} is not a loaded run"),
            )));
        };
        crate::builtin_document_write::write_in_view(
            crate::builtin_document_write::ViewWrite {
                run_dir: binding.run_dir.clone(),
                run: run.to_string(),
                key: node.clone(),
                attempt: crate::builtin_document_write::attempt_of_dir(&binding.attempt_dir),
                path: path.to_string(),
                folder,
                content,
            },
            cx,
        )
    }

    /// Pushes an item onto `queue` for `node` of `run` through the queue push sink, as the run's
    /// workflow, with the run's unattended state. What the `queue-push` built-in and the queue
    /// MCP tool share. Refusals are failures of the node.
    pub fn push_queue_item(
        &self,
        run: &str,
        node: &NodeKey,
        args: crate::project_writes::QueuePushArgs,
        cx: &mut App,
    ) -> gpui::Task<Result<crate::builtin_queue_push::PushOutcome, bongos_workflow_model::Failure>>
    {
        let Some(binding) = self.lifecycle().binding(run) else {
            return gpui::Task::ready(Err(bongos_workflow_model::Failure::new(
                bongos_workflow_model::FailureReason::QueuePushRefused,
                Some(node.clone()),
                format!("{run} is not a loaded run"),
            )));
        };
        crate::builtin_queue_push::push(
            crate::builtin_queue_push::PushRequest {
                run: run.to_string(),
                workflow: binding.workflow.clone(),
                key: node.clone(),
                unattended: binding.setup.facts.unattended,
                queue: args.queue,
                fields: args.fields,
                before: args.before,
                after: args.after,
                areas: args.areas,
                paths: args.paths,
            },
            cx,
        )
    }

    /// Appends one line to the record log `name` through the record sink, as the request `id`
    /// (the sink lands a line once per id). On a hosted job the strings of `fields` are scrubbed
    /// first; a local run stores them as given. Needs no node: what the `record-append` built-in
    /// and the record agent tools share.
    pub fn append_record(
        &self,
        id: String,
        name: String,
        fields: serde_json::Value,
        cx: &mut App,
    ) -> gpui::Task<
        Result<crate::project_writes::RecordReceipt, crate::project_writes::RecordRefusal>,
    > {
        crate::builtin_records::append(id, name, fields, false, cx)
    }

    /// The lines of the record log `name` that `query` selects at `now`, oldest first, read from
    /// the project's records source. An error is why they could not be read, naming the log.
    pub async fn read_records(
        &self,
        name: &bongos_project_repo_model::records::LogName,
        query: bongos_project_repo_model::records::Query,
        now: chrono::DateTime<chrono::Utc>,
        cx: &gpui::AsyncApp,
    ) -> Result<Vec<bongos_project_repo_model::records::RecordLine>, String> {
        crate::builtin_records::read(name, query, now, cx).await
    }

    /// Builds the documents view of `run`'s new attempt when `workflows.project_writes` is on and
    /// the run's task is in an open project, and removes any view an earlier attempt left in every
    /// other case, so a restart never keeps the previous attempt's view or base. Never on a
    /// resume. An error is why a view that should exist could not be read: the run does not start.
    pub(super) fn start_documents_view(&self, run: &str, cx: &mut App) -> Result<(), String> {
        use bongos_project_repo_model::documents::TaskFolder;
        let Some(binding) = self.lifecycle().binding(run) else {
            return Ok(());
        };
        let none = |binding: &crate::runtime::RunBinding| {
            crate::documents_view::remove_view(&binding.run_dir);
            Ok(())
        };
        if !WorkflowsSettings::get_global(cx).project_writes {
            return none(&binding);
        }
        let loaded = bongos_work::OpenProjectRepos::global(cx)
            .list()
            .into_iter()
            .find(|loaded| {
                binding
                    .task_dir
                    .starts_with(&loaded.repo().location().files)
            });
        let Some(loaded) = loaded else {
            return none(&binding);
        };
        let tree = loaded.definitions();
        let Some(node) = tree.node(&binding.task_id) else {
            return none(&binding);
        };
        let Some(task_folder) = TaskFolder::new(&node.folder) else {
            return none(&binding);
        };
        let trees: Vec<PathBuf> = std::iter::once(binding.worktree.path.clone())
            .chain(binding.setup.trees.iter().map(|tree| tree.path.clone()))
            .collect();
        let source: Arc<dyn crate::project_writes::DocumentsSource> =
            match crate::project_writes::documents_source(cx) {
                Some(source) => source,
                None => Arc::new(crate::documents_source::RepoDocumentsSource::new(
                    loaded.repo().clone(),
                )),
            };
        // The reads are blocking git reads on the app's thread: the view must exist before the
        // run's first node starts, and `materialize` takes a synchronous source.
        if let Err(failure) = crate::documents_view::materialize(
            &binding.run_dir,
            &trees,
            source.as_ref(),
            &task_folder,
            !node.children.is_empty(),
        ) {
            crate::documents_view::remove_view(&binding.run_dir);
            // A hosted job's refusal names no document, task, run directory or worktree.
            return Err(match crate::project_writes::write_filter(cx) {
                Some(filter) => filter.text(&crate::documents_view::hosted_failure_text(&failure)),
                None => failure.to_string(),
            });
        }
        Ok(())
    }

    pub(super) fn documents_view_refusal(reason: String) -> Refusal {
        Refusal::new(
            RefusalKind::Invalid,
            format!("The run's documents could not be read: {reason}"),
            "Try again; the project repository could not be read.",
        )
    }

    /// Whether `run` has a record on disk: it is loaded, or a task or project of the loaded work
    /// tree has a `runs/<id>` directory for it (a run whose log could not be loaded still has one).
    /// `None` when no work tree is loaded, so it cannot be told.
    pub fn run_recorded(&self, run: &str, cx: &App) -> Option<bool> {
        if self.lifecycle().status(run).is_some() {
            return Some(true);
        }
        let tree = self.writes.tree(cx)?;
        // An id that is not one path component names no run directory.
        if run.is_empty() || run == "." || run == ".." || run.contains(['/', '\\']) {
            return Some(false);
        }
        Some(tree.tasks().into_iter().any(|task| {
            bongos_work_model::layout::runs_dir(&task.dir)
                .join(run)
                .exists()
        }))
    }

    /// Checks the definition `name`, or every definition with no name.
    pub fn validate(&self, name: Option<&str>) -> Result<Report, DefinitionError> {
        definitions::validate_definitions(&self.dirs, name)
    }

    /// [`Self::validate`] over `dirs`, such as the layers [`Self::dirs_for`] built, under
    /// `context`, such as `WorkflowsSettings::validation_context`, with the hooks of `rules`.
    pub fn validate_in(
        &self,
        dirs: &LayerDirs,
        name: Option<&str>,
        context: &ValidationContext,
        rules: &bongos_project_repo::DefinitionRuleSet,
    ) -> Result<Report, DefinitionError> {
        definitions::validate_definitions_in(dirs, name, context, rules)
    }

    /// Creates a definition in the profile layer from the minimal template, or with `template`
    /// from a shipped definition.
    pub fn new_definition(
        &self,
        name: Option<&str>,
        template: Option<&Template>,
    ) -> Result<NewDefinition, DefinitionError> {
        definitions::new_definition_from(self.dirs.profile.as_deref(), name, template)
    }

    /// The `workflow.toml` of the definition `name`, or of the first by name with no name (until
    /// the run picker exists).
    pub fn definition_path(&self, name: Option<&str>) -> Result<PathBuf, DefinitionError> {
        definitions::definition_path(&self.dirs, name)
    }

    /// What `workflow: edit definition` opens for the definition `name` (the first by name with
    /// none): its `workflow.toml`, or for a definition of a project repository's layer the
    /// repository and the definition's folder inside `definitions/`, to open in a working copy
    /// (master is never edited in place).
    pub fn edit_target(
        &self,
        name: Option<&str>,
        task: Option<&Task>,
        cx: &App,
    ) -> Result<EditTarget, String> {
        let task_dirs = self
            .dirs_for(task, cx)
            .map_err(|refusal| refusal.to_string())?;
        let resolved = definitions::find_definition(&task_dirs.dirs, name)
            .map_err(|error| error.to_string())?;
        let folder = resolved.dir.file_name().map(PathBuf::from);
        match (resolved.layer, task_dirs.repo, folder) {
            (Layer::Project, Some(repo), Some(folder)) if task_dirs.commit.is_some() => {
                Ok(EditTarget::WorkingCopy {
                    repo,
                    folder: PathBuf::from(WORKFLOWS_DIR).join(folder),
                })
            }
            _ => Ok(EditTarget::File(resolved.dir.join(DEFINITION_FILE))),
        }
    }

    /// Calls `f` with every event of the engine, for the life of the app.
    pub fn observe(cx: &mut App, f: impl Fn(&WorkflowEvent, &mut App) + 'static) {
        cx.default_global::<Observers>().0.push(Rc::new(f));
    }

    /// Calls `f` with every decision a run records, for the life of the app. A reload hands the
    /// decisions of each loaded run on again ([`crate::NewDecision`]).
    pub fn observe_decisions(cx: &mut App, f: impl Fn(&crate::NewDecision, &mut App) + 'static) {
        cx.default_global::<DecisionObservers>().0.push(Rc::new(f));
    }

    /// The active run of `task_id` as the `workflows` source reports it.
    pub fn active_run(&self, task_id: &str) -> Option<ActiveRun> {
        self.lifecycle().active_run(task_id)
    }

    /// The id of the active run of `task_id`.
    pub fn active_run_id(&self, task_id: &str) -> Option<RunId> {
        self.lifecycle().active_run_id(task_id)
    }

    /// The id and the worktree path of the active run of `task_id`.
    pub fn active_run_worktree(&self, task_id: &str) -> Option<(RunId, PathBuf)> {
        let lifecycle = self.lifecycle();
        let run = lifecycle.active_run_id(task_id)?;
        let path = lifecycle.worktree(&run)?.path.clone();
        Some((run, path))
    }

    /// Starts a run on the task of `request` in the loaded work tree ([`Self::start_in`]).
    pub fn start(&self, request: StartRequest, cx: &mut App) -> Result<RunId, Refusal> {
        let tree = self.writes.tree(cx).ok_or_else(|| {
            Refusal::new(
                RefusalKind::UnknownTask,
                "The task tree is not loaded yet.",
                "Try again in a moment.",
            )
        })?;
        self.start_in(request, &tree, cx)
    }

    /// [`Self::start`] for a landing check's run: `reply` is registered as the run's waiter as
    /// soon as the run exists, before any event of it is handed on, so a run that ends at once
    /// still reaches the check. `reply` is left in place when the start is refused.
    pub(super) fn start_waited(
        &self,
        request: StartRequest,
        reply: &mut Option<LandingWaiter>,
        cx: &mut App,
    ) -> Result<RunId, Refusal> {
        let tree = self.writes.tree(cx).ok_or_else(|| {
            Refusal::new(
                RefusalKind::UnknownTask,
                "The task tree is not loaded yet.",
                "Try again in a moment.",
            )
        })?;
        self.start_with_waiter(request, &tree, reply, cx)
    }

    /// Starts a run on the task of `request` in `tree`. A run another source reports on the task
    /// (`can_start_run`) refuses it, with the run's workflow, state and node.
    pub fn start_in(
        &self,
        request: StartRequest,
        tree: &WorkTree,
        cx: &mut App,
    ) -> Result<RunId, Refusal> {
        self.start_with_waiter(request, tree, &mut None, cx)
    }

    pub(super) fn start_with_waiter(
        &self,
        mut request: StartRequest,
        tree: &WorkTree,
        reply: &mut Option<LandingWaiter>,
        cx: &mut App,
    ) -> Result<RunId, Refusal> {
        // The runs on disk are loaded before any new one exists, so the load never meets it.
        self.load_runs_once(cx);
        // A project run's subject is its project's top task. A start naming the project by its
        // repository's id (`project.toml`'s, as lanes and triggers know it) runs on that task,
        // whose id is another in a project the product made.
        if let StartSubject::Project { id } = &mut request.subject {
            *id = self.project_task_id(tree, id, cx);
        }
        // A run with no task holds no task, so no other source's run can refuse it.
        let active_run = request.task_id().and_then(|task_id| {
            if LiveModesRegistry::can_start_run(task_id, cx).allowed {
                None
            } else {
                LiveModesRegistry::live_modes(task_id, cx).run
            }
        });
        let checks = AppChecks::read(&self.mcp.cache, cx);
        let settings = WorkflowsSettings::get_global(cx).clone();
        // The project layer is read from the verified commit, or the commit the request names,
        // and stays materialized until the run's definition has been copied into its first
        // attempt.
        let subject_task = match &request.subject {
            StartSubject::Task { id, .. } => tree.task_by_id(id),
            StartSubject::Project { id } => tree
                .projects
                .iter()
                .map(|project| &project.task)
                .find(|task| task.id() == Some(id.as_str())),
        };
        let task_dirs = self.dirs_at(subject_task, request.definition_commit.clone(), cx)?;
        if let Some(repo) = &task_dirs.repo {
            self.refuse_held(repo)?;
            let reason = self
                .start_refusals
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .get(&repo.location().id)
                .cloned();
            if let Some(reason) = reason {
                return Err(Refusal::new(
                    RefusalKind::Held,
                    reason,
                    "Change the setting named above, then try again.",
                ));
            }
        }
        // A start that states no choice (a hand start) records the project's, whoever started it.
        if request.unattended.is_none() {
            let project = task_dirs
                .repo
                .as_ref()
                .map(|repo| repo.location().id.clone());
            request.unattended = Some(crate::ProjectUnattended::choice(
                project.as_deref().unwrap_or_default(),
                cx,
            ));
        }
        // A lane run takes the trees of its further repositories from its job's trees in the
        // request, which the lane made from the task's branch in each; the task's own trees there
        // (which a branch-only start never made) are read for a run in fresh worktrees alone.
        let repos = match (&request.subject, subject_task, &request.tree) {
            (_, _, RunTree::Lane { .. }) => Vec::new(),
            (StartSubject::Task { id, .. }, Some(task), _) => {
                crate::repo_trees::task_repo_sources(id, task, task_dirs.repo.as_ref())?
            }
            _ => Vec::new(),
        };
        // A rebalancer started on a project with no snapshot (a trigger, `workflow: run` on a
        // project) runs on the snapshot of the verified commit its definitions were read from.
        let mut snapshot = None;
        if matches!(request.subject, StartSubject::Project { .. })
            && request.tree == RunTree::default()
            && let (Some(repo), Some(commit)) = (&task_dirs.repo, &task_dirs.commit)
            && crate::lifecycle::names_rebalancer(&task_dirs.dirs, &request, &checks)
        {
            match futures::executor::block_on(repo.materialize(commit)) {
                Ok(pin) => {
                    request.tree = RunTree::Snapshot {
                        path: pin.path().to_path_buf(),
                    };
                    snapshot = Some(pin);
                }
                Err(error) => {
                    return Err(Refusal::new(
                        RefusalKind::Io,
                        format!("Could not materialize the project's master: {error:#}."),
                        "Check the project repository, then try again.",
                    ));
                }
            }
        }
        let work_ahead = request.work_ahead.clone();
        let mut result = {
            let mut lifecycle = self.lifecycle();
            lifecycle.set_settings(settings);
            lifecycle.set_checkouts(checkouts_of(cx));
            lifecycle.set_gating(StartPreflights::any(cx));
            // A test run starts only under the rules loaded now (refused while there are none).
            if request.test_mode {
                let test_rules = crate::tool_policy::TestModeRules::rules(cx);
                if lifecycle.runtime().test_mode_rules() != test_rules.as_slice() {
                    lifecycle.runtime_mut().set_test_mode_rules(test_rules);
                }
            }
            let context = StartContext {
                tree,
                active_run,
                checks: &checks,
                definition_commit: task_dirs.commit.clone(),
                // The project repository's own checkout of its definitions, which stays.
                definitions: task_dirs.repo.as_ref().map(|repo| {
                    repo.location()
                        .repository
                        .join(bongos_project_repo_model::layout::DEFINITIONS_DIR)
                }),
                repos,
            };
            lifecycle.start(request, &task_dirs.dirs, &context)
        };
        if let Ok(run) = &result {
            // The hook is registered before the run's first node starts.
            if let Some(hook) = work_ahead {
                self.work_ahead
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .insert(run.clone(), hook);
            }
            // Both registrations come before any event of the run is handed on.
            if let Some(reply) = reply.take() {
                self.landing_waiters
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .insert(run.clone(), reply);
            }
            if let Some(repo) = task_dirs.repo.clone() {
                self.projects
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .insert(run.clone(), repo.clone());
                // A restore may have taken its hold while the run was starting, after the
                // check above: the run counts as work now, so it is cancelled and refused.
                if let Err(refusal) = self.refuse_held(&repo) {
                    let run = run.clone();
                    let waiter = self
                        .landing_waiters
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .remove(&run);
                    *reply = waiter.or(reply.take());
                    self.lifecycle().cancel(&run).ok();
                    Self::graph_edits_stopped(&run, cx);
                    result = Err(refusal);
                }
            }
        }
        drop(task_dirs);
        if let (Ok(run), Some(pin)) = (&result, snapshot) {
            self.pinned
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(run.clone(), pin);
        }
        if let Ok(run) = &result {
            if let Err(reason) = self.start_documents_view(run, cx) {
                let run = run.clone();
                let waiter = self
                    .landing_waiters
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .remove(&run);
                *reply = waiter.or(reply.take());
                self.lifecycle().cancel(&run).ok();
                Self::graph_edits_stopped(&run, cx);
                self.publish(cx);
                return Err(Self::documents_view_refusal(reason));
            }
            self.gate_start(run, cx);
            self.link_start(run, cx);
            self.keep_mcp_fresh(cx);
            // The run's first nodes begin now, not at the loop's next pass.
            self.tick_runs(cx);
        }
        self.publish(cx);
        result
    }
}
