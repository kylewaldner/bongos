use super::*;

impl WorkflowEngine {
    /// Stops the try of `key` of `run` and finishes it as failed with `reason`, so the node's own
    /// `retries` follow: a stalled try is stopped this way. `stop` says whether the try uses one
    /// of those retries and whether the retry follows at all (with `hold_retry` the run ends
    /// `Failed`, for a retry step); both are recorded on the try's finish, so replay agrees.
    /// Refused when the run is not running or `key` has no try in flight.
    pub fn stop_try(
        &self,
        run: &RunId,
        key: &NodeKey,
        reason: FailureReason,
        stop: StopOptions,
        cx: &mut App,
    ) -> Result<(), Refusal> {
        self.act(cx, |lifecycle, _| {
            lifecycle.stop_try(run, key, reason, stop)
        })
    }

    /// Resumes `run` for someone who is not a person at a window: a run its judge halted is
    /// refused ([`crate::lifecycle::JUDGE_HALT_NEEDS_PERSON`]).
    pub fn resume(&self, run: &RunId, cx: &mut App) -> Result<(), Refusal> {
        self.resume_by(run, None, cx)
    }

    /// Resumes `run` as `author`. Past a judge's halt only an author of kind
    /// [`AuthorKind::Person`] (a person at this process's keyboard) goes on: the pass is
    /// recorded as theirs (`Verified { Pre, PassedByPerson }`); any other author is refused.
    pub fn resume_as(&self, run: &RunId, author: &Author, cx: &mut App) -> Result<(), Refusal> {
        let person = (author.kind() == AuthorKind::Person).then_some(author.name.as_str());
        self.resume_by(run, person, cx)
    }

    /// Passes the judge's halt of `run` for the person a peer names (a client window's
    /// `workflow: resume`): believed only when `peer` may attest a person, else refused like any
    /// resume that is not a person's. Refused for a run its judge did not halt.
    pub fn pass_judge_for_peer(
        &self,
        run: &RunId,
        person: Option<&str>,
        peer: &PeerIdentity,
        cx: &mut App,
    ) -> Result<(), Refusal> {
        self.load_runs_once(cx);
        let judge_halted = self
            .lifecycle()
            .state(run)
            .is_some_and(|state| state.judge_halt().is_some());
        if !judge_halted {
            return Err(Refusal::new(
                RefusalKind::WrongState,
                crate::lifecycle::NOT_JUDGE_HALTED,
                "",
            ));
        }
        let person = person
            .map(str::trim)
            .filter(|name| peer.may_attest_person() && !name.is_empty());
        self.resume_by(run, person, cx)
    }

    fn resume_by(&self, run: &RunId, person: Option<&str>, cx: &mut App) -> Result<(), Refusal> {
        self.refuse_held_run(run)?;
        self.refuse_deferred(run, cx)?;
        // A resume may let a start that waited on the environment go on.
        self.act_on_start(run, cx, |engine, cx| {
            engine.act(cx, |lifecycle, _| lifecycle.resume_as(run, person))
        })
    }

    /// Cancels `run`; its task records `run cancelled` and the todo stays open.
    /// The graph edit changes still open for it (a landing waiting for approval) are abandoned.
    ///
    /// A run waiting at its end while its graph edits land is not cancelled at once: the sink is
    /// told to abandon the change, and the landing's end decides. An abandoned or refused change
    /// ends the run Cancelled; a change that already held the landing lock (46 refuses to abandon
    /// it) and lands ends it Succeeded with the note "cancel arrived after the graph edits
    /// landed", since a landed change cannot be unlanded.
    pub fn cancel(&self, run: &RunId, cx: &mut App) -> Result<(), Refusal> {
        if self.cancel_at_end(run, cx) {
            return Ok(());
        }
        self.act(cx, |lifecycle, _| lifecycle.cancel(run))?;
        Self::graph_edits_stopped(run, cx);
        Ok(())
    }

    /// Cancels `run` as [`Self::cancel`] does, after noting `reason` in memory for
    /// [`Self::cancel_reason`]. The note is dropped when the cancel is refused.
    pub fn cancel_ending(
        &self,
        run: &RunId,
        reason: FailureReason,
        cx: &mut App,
    ) -> Result<(), Refusal> {
        self.cancel_reasons
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(run.clone(), reason);
        let outcome = self.cancel(run, cx);
        if outcome.is_err() {
            self.cancel_reasons
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(run);
        }
        outcome
    }

    /// The reason [`Self::cancel_ending`] noted for `run`, if any.
    pub fn cancel_reason(&self, run: &str) -> Option<FailureReason> {
        self.cancel_reasons
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(run)
            .copied()
    }

    /// For a run whose run-end landing is in flight here: marks its attempt cancelling and tells
    /// the sink to abandon the change, leaving the end to the landing ([`Self::cancel`]). False
    /// for any other run.
    fn cancel_at_end(&self, run: &str, cx: &mut App) -> bool {
        let Some(attempt) = self.attempt_of(run) else {
            return false;
        };
        let landing = self.still_ending(run, attempt)
            && self
                .landing_ends
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .contains(&(run.to_string(), attempt))
            && GraphEditSinks::is_set(cx);
        if !landing {
            return false;
        }
        self.cancelling
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert((run.to_string(), attempt));
        Self::graph_edits_stopped(run, cx);
        self.publish(cx);
        true
    }

    /// Whether attempt `attempt` of `run` was cancelled while its run-end landing is in flight.
    pub(super) fn is_cancelling(&self, run: &str, attempt: u32) -> bool {
        self.cancelling
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains(&(run.to_string(), attempt))
    }

    /// Tells the graph edit sink that the attempt of `run` it served stopped (cancelled or
    /// restarted): the changes it holds open for the run are abandoned.
    pub(super) fn graph_edits_stopped(run: &str, cx: &mut App) {
        if let Some(sink) = GraphEditSinks::get(cx) {
            sink.run_stopped(run, cx);
        }
    }

    pub fn retry(
        &self,
        run: &RunId,
        node: Option<NodeKey>,
        fresh_definition: bool,
        cx: &mut App,
    ) -> Result<(), Refusal> {
        self.refuse_held_run(run)?;
        // A retry that reads the definition again, and a restart, read the project's verified
        // commit now; any other retry reads nothing and keeps its attempt's commit.
        let task_dirs = if fresh_definition {
            self.run_dirs(run, cx)?
        } else {
            None
        };
        let (dirs, commit) = match &task_dirs {
            Some(task_dirs) => (&task_dirs.dirs, task_dirs.commit.clone()),
            None => (&self.dirs, None),
        };
        self.act(cx, |lifecycle, _| {
            lifecycle.retry(run, node, fresh_definition, dirs, commit)
        })
    }

    /// Reruns the failed `key` of `run` with its definition read fresh at `commit` (the project
    /// layer of the run's task read from that commit, which the attempt records as its
    /// `definition_commit`), keeping every other result. Refused for a run that is not Failed,
    /// and, with the reason and the restart offer, when the new graph drops a completed node.
    pub fn retry_fresh_at(
        &self,
        run: &RunId,
        key: &NodeKey,
        commit: &str,
        cx: &mut App,
    ) -> Result<(), Refusal> {
        self.refuse_held_run(run)?;
        let task_dirs = match self.run_task(run) {
            Some((task_id, _, _)) => {
                let tree = self.writes.tree(cx);
                let task = tree.as_ref().and_then(|tree| tree.task_by_id(&task_id));
                Some(self.dirs_at(task, Some(CommitId(commit.to_string())), cx)?)
            }
            None => None,
        };
        // Without a task the definition comes from `self.dirs`, not read at `commit`, so no
        // commit is recorded for it.
        let (dirs, commit) = match &task_dirs {
            Some(task_dirs) => (
                &task_dirs.dirs,
                Some(
                    task_dirs
                        .commit
                        .clone()
                        .unwrap_or_else(|| commit.to_string()),
                ),
            ),
            None => (&self.dirs, None),
        };
        self.act(cx, |lifecycle, _| {
            lifecycle.retry_fresh_at(run, key.clone(), dirs, commit)
        })
    }

    pub fn restart(&self, run: &RunId, cx: &mut App) -> Result<RunId, Refusal> {
        self.refuse_held_run(run)?;
        let task_dirs = self.run_dirs(run, cx)?;
        let (dirs, commit) = match &task_dirs {
            Some(task_dirs) => (&task_dirs.dirs, task_dirs.commit.clone()),
            None => (&self.dirs, None),
        };
        // Not `act`: its tick would start the new attempt's first nodes before its documents view
        // exists, and they would read the previous attempt's view.
        self.load_runs_once(cx);
        let settings = WorkflowsSettings::get_global(cx).clone();
        let restarted = {
            let mut lifecycle = self.lifecycle();
            lifecycle.set_settings(settings);
            lifecycle.set_checkouts(checkouts_of(cx));
            lifecycle.restart(run, dirs, commit)
        };
        let restarted = match restarted {
            Ok(restarted) => restarted,
            Err(refusal) => {
                self.tick_runs(cx);
                self.publish(cx);
                return Err(refusal);
            }
        };
        if let Err(reason) = self.start_documents_view(&restarted, cx) {
            self.lifecycle().cancel(&restarted).ok();
            Self::graph_edits_stopped(&restarted, cx);
            self.tick_runs(cx);
            self.publish(cx);
            return Err(Self::documents_view_refusal(reason));
        }
        self.tick_runs(cx);
        self.publish(cx);
        self.record_start_fingerprint(&restarted, cx);
        // The earlier attempt's changes (a run-end landing waiting for approval) are its own.
        Self::graph_edits_stopped(run, cx);
        Ok(restarted)
    }

    /// Refuses work in a project a restore holds new work back in.
    pub(super) fn refuse_held(&self, repo: &ProjectRepo) -> Result<(), Refusal> {
        if self.holds.is_held(&repo.location().id) {
            return Err(Refusal::new(
                RefusalKind::Held,
                "This project is being restored, so no workflow work starts in it.",
                "Try again when the restore is over.",
            ));
        }
        Ok(())
    }

    /// [`Self::refuse_held`] for the project of `run`, when it has one.
    fn refuse_held_run(&self, run: &str) -> Result<(), Refusal> {
        let repo = self
            .projects
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(run)
            .cloned();
        match repo {
            Some(repo) => self.refuse_held(&repo),
            None => Ok(()),
        }
    }

    /// The layers `run`'s task reads now, `None` when the run is not loaded (the lifecycle then
    /// refuses the command by name).
    fn run_dirs(&self, run: &str, cx: &App) -> Result<Option<TaskDirs>, Refusal> {
        let Some((task_id, _, _)) = self.run_task(run) else {
            return Ok(None);
        };
        self.dirs_for_id(&task_id, cx).map(Some)
    }

    pub fn approve(
        &self,
        run: &RunId,
        key: &NodeKey,
        edit: Option<(String, Value)>,
        cx: &mut App,
    ) -> Result<(), Refusal> {
        self.refuse_deferred(run, cx)?;
        self.act(cx, |lifecycle, _| lifecycle.approve(run, key, edit))
    }

    /// Refuses a path that would let `run` go on while it is halted for an approval given in a
    /// verified window elsewhere ([`crate::DeferredApprovalHook`]).
    pub fn refuse_deferred(&self, run: &str, cx: &App) -> Result<(), Refusal> {
        let run_dir = self.lifecycle().run_dir(run).map(Path::to_path_buf);
        crate::DeferredApprovalHook::refuse(run, run_dir.as_deref(), cx)
    }

    pub fn revise(
        &self,
        run: &RunId,
        key: &NodeKey,
        comment: String,
        cx: &mut App,
    ) -> Result<(), Refusal> {
        self.refuse_deferred(run, cx)?;
        self.act(cx, |lifecycle, _| lifecycle.revise(run, key, comment))
    }

    /// Cancels the start gate of a built-in's `key`: the key fails with `GateCancelled`.
    pub fn cancel_gate(&self, run: &RunId, key: &NodeKey, cx: &mut App) -> Result<(), Refusal> {
        self.act(cx, |lifecycle, _| lifecycle.cancel_gate(run, key))
    }

    /// Refuses closing a built-in's start gate at `key` for a peer that cannot attest a person.
    pub fn refuse_unattested(
        &self,
        run: &RunId,
        key: &NodeKey,
        attested: bool,
    ) -> Result<(), Refusal> {
        self.lifecycle().refuse_unattested(run, key, attested)
    }

    /// Answers `run`'s pending ask to run without the OS sandbox ([`Lifecycle::answer_unsandboxed`]):
    /// `allowed` lets every program and wait of the run go without it for the rest of the run in
    /// this process; otherwise its held keys fail `refused: no OS sandbox`. `by` is who answered.
    pub fn answer_unsandboxed(
        &self,
        run: &RunId,
        allowed: bool,
        by: &str,
        cx: &mut App,
    ) -> Result<(), Refusal> {
        self.act(cx, |lifecycle, _| {
            lifecycle.answer_unsandboxed(run, allowed, by)
        })
    }

    /// The keys of `run` holding a question, in key order.
    pub fn held_questions(&self, run: &str) -> Vec<NodeKey> {
        self.lifecycle()
            .state(run)
            .map(|state| state.questions.keys().cloned().collect())
            .unwrap_or_default()
    }

    /// The blocked steps of `run`, in key order.
    pub fn blocked_steps(&self, run: &str) -> Vec<NodeKey> {
        self.lifecycle()
            .state(run)
            .map(|state| state.blocked.keys().cloned().collect())
            .unwrap_or_default()
    }

    /// The worktrees a halted run is edited in.
    pub fn halt_worktrees(&self, run: &RunId) -> Option<HaltWorktrees> {
        self.lifecycle().halt_worktrees(run)
    }

    /// The command that resumes the last agent session of `run`.
    pub fn resume_command(&self, run: &RunId) -> Result<String, Refusal> {
        self.lifecycle().resume_command(run, None)
    }

    /// The open gates of `run`.
    pub fn open_gates(&self, run: &RunId) -> Vec<NodeKey> {
        self.lifecycle().open_gates(run)
    }

    /// The open start gates of built-ins in `run`, which `workflow: cancel gate` cancels.
    pub fn start_gates(&self, run: &RunId) -> Vec<NodeKey> {
        self.lifecycle().start_gates(run)
    }

    /// The fields of the held result of the gate at `key`, which `workflow: approve` may edit.
    pub fn gate_fields(&self, run: &RunId, key: &NodeKey) -> Vec<GateField> {
        self.lifecycle().gate_fields(run, key)
    }

    /// The text of `workflow: dump engine`.
    pub fn dump_text(&self) -> String {
        self.lifecycle().dump_text()
    }

    /// `workflow: clear finished`, the part that needs no question: the runs that ended succeeded
    /// or were cancelled leave the Runs panel ([`Lifecycle::clear_finished`]). The runs on disk
    /// are loaded first when they are not yet; the panel and the live-modes registry are told.
    pub fn clear_finished(&self, cx: &mut App) -> ClearOutcome {
        self.load_runs_once(cx);
        let outcome = self.lifecycle().clear_finished();
        if !outcome.cleared.is_empty() {
            {
                let mut projects = self.projects.lock().unwrap_or_else(PoisonError::into_inner);
                for run in &outcome.cleared {
                    projects.remove(run);
                }
            }
            {
                let mut work_ahead = self
                    .work_ahead
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                for run in &outcome.cleared {
                    work_ahead.remove(run);
                }
            }
            {
                let mut unplaced = self.unplaced.lock().unwrap_or_else(PoisonError::into_inner);
                for run in &outcome.cleared {
                    unplaced.remove(run);
                }
            }
            {
                // A failed run keeps its snapshot for a retry; clearing it ends that.
                let mut pinned = self.pinned.lock().unwrap_or_else(PoisonError::into_inner);
                for run in &outcome.cleared {
                    pinned.remove(run);
                }
            }
            LiveModesRegistry::changed(cx);
            NeedsYouRegistry::changed(cx);
            // The Runs panel and the status chip redraw on this.
            crate::status_item::changed(cx);
        }
        outcome
    }

    /// The cleared runs on disk whose run worktree is still there: what `clear finished` offers
    /// to remove, those it just cleared and those an earlier clear left. Empty while the app has
    /// no work tree. Each recorded run directory is checked before anything is removed
    /// ([`crate::worktrees::plan_clear`]).
    pub fn cleared_runs(&self, cx: &App) -> Vec<ClearedRun> {
        let Some(tree) = self.writes.tree(cx) else {
            return Vec::new();
        };
        find_cleared(&tree)
            .into_iter()
            .filter(|run| run.worktree.path.exists())
            .collect()
    }

    /// The active runs, in start order.
    pub fn active_runs(&self) -> Vec<RunId> {
        self.lifecycle().active_runs()
    }

    /// The runs that move on by itself, not those waiting for a person, in start order.
    pub fn progressing_runs(&self) -> Vec<RunId> {
        self.lifecycle().progressing_runs()
    }

    /// Loads the runs on disk now when they are still to be loaded, before a handover reads
    /// them. False when they cannot be loaded yet (no work tree), so a handover would miss runs
    /// this engine loads later.
    pub fn runs_loaded(&self, cx: &mut App) -> bool {
        self.load_runs_once(cx);
        !self.ticker.load_pending.load(Ordering::SeqCst)
    }

    /// The runs not over whose records are under `files` (a project's files), in start order:
    /// the runs a handover of that project moves.
    pub fn live_runs_under(&self, files: &Path) -> Vec<RunId> {
        let lifecycle = self.lifecycle();
        lifecycle
            .runs_under(files)
            .into_iter()
            .filter(|run| lifecycle.state(run).is_some_and(|state| !state.is_over()))
            .collect()
    }

    /// Run `run` as it is live in this engine: its record, its current attempt and its replayed
    /// state. `None` for a run this engine does not hold.
    pub fn live_run(&self, run: &str) -> Option<LiveRun> {
        self.live_run_index().live_run(run)
    }

    /// The handle [`Self::live_run`] reads, which any thread may hold.
    pub fn live_run_index(&self) -> LiveRunIndex {
        LiveRunIndex {
            runs: self.runs.clone(),
            projects: self.projects.clone(),
        }
    }

    /// How many of `runs` have a node process in flight.
    pub fn runs_in_flight(&self, runs: &[RunId]) -> usize {
        let lifecycle = self.lifecycle();
        runs.iter()
            .filter(|run| !lifecycle.runtime().in_flight(run).is_empty())
            .count()
    }

    /// Starts no new node in any run until [`Self::undrain`]; resolves once no node process runs
    /// ([`crate::runtime::Runtime::drain`]).
    pub fn drain(&self) -> futures::channel::oneshot::Receiver<()> {
        self.lifecycle().runtime_mut().drain()
    }

    /// Lets nodes start again after [`Self::drain`].
    pub fn undrain(&self) {
        self.lifecycle().runtime_mut().undrain();
    }

    /// Records that a drain stopped the check of checks key `key` of `run`
    /// ([`crate::runtime::Runtime::checks_drained`]): the key counts as parked, and the run starts
    /// it again from its checkpoint, with no person, wherever it is loaded next.
    pub fn checks_drained(&self, run: &str, key: &NodeKey, cx: &mut App) -> Result<(), String> {
        let recorded = self
            .lifecycle()
            .runtime_mut()
            .checks_drained(run, key)
            .map_err(|error| error.to_string());
        self.publish(cx);
        recorded
    }

    /// "Interrupt them now" at a handover: the processes of `runs` stop and the runs with a node
    /// in flight are recorded interrupted, as at quit.
    pub fn interrupt_runs(&self, runs: &[RunId], cx: &mut App) {
        if self.lifecycle().interrupt_runs(runs) {
            self.publish(cx);
        }
    }

    /// Hands `runs` over to the process `to_pid`: `HandedOver` to each, then they leave this
    /// engine, which appends nothing to them again.
    ///
    /// A run waiting at its end while its graph edits land is handed over like a run at a gate,
    /// never interrupted: its `Ending` stays, the sink drops its landing here without touching the
    /// change, and the process that loads it re-enters `before_end` and lands the change once.
    pub fn hand_over_runs(&self, to_pid: u32, runs: &[RunId], cx: &mut App) {
        self.lifecycle().hand_over_runs(to_pid, runs);
        if let Some(sink) = GraphEditSinks::get(cx) {
            for run in runs {
                sink.run_handed_over(run, cx);
            }
        }
        self.publish(cx);
    }

    /// While `on`, no run starts or restarts under `files` (a project's files): its writer moves
    /// to another process ([`Lifecycle::refuse_starts_under`]).
    pub fn refuse_starts_under(&self, files: &Path, on: bool) {
        self.lifecycle().refuse_starts_under(files, on);
    }

    /// Loads again `runs`, those on disk this engine does not hold: after a handover the other
    /// process never took, the runs it handed over come back and continue. Runs another handover
    /// moved away stay away. The runs loaded.
    pub fn reload_runs(&self, runs: &[RunId], cx: &mut App) -> Vec<RunId> {
        let Some(tree) = self.writes.tree(cx) else {
            log::error!("workflows: no work tree to load the runs again from");
            return Vec::new();
        };
        let loaded = match self.lifecycle().load_new_runs(&tree, runs) {
            Ok(report) => {
                for (path, reason) in &report.skipped {
                    log::warn!("workflows: did not load {}: {reason}", path.display());
                }
                report.loaded
            }
            Err(error) => {
                log::error!("workflows: could not load the runs again: {error}");
                Vec::new()
            }
        };
        self.publish(cx);
        loaded
    }

    /// Runs `command` on the lifecycle, then ticks once so what it set going begins at once, then
    /// publishes. The runs on disk are loaded first when they are not yet.
    pub(crate) fn act<T>(
        &self,
        cx: &mut App,
        command: impl FnOnce(&mut Lifecycle<EngineRunner>, &LayerDirs) -> Result<T, Refusal>,
    ) -> Result<T, Refusal> {
        self.load_runs_once(cx);
        let settings = WorkflowsSettings::get_global(cx).clone();
        let result = {
            let mut lifecycle = self.lifecycle();
            lifecycle.set_settings(settings);
            lifecycle.set_checkouts(checkouts_of(cx));
            command(&mut lifecycle, &self.dirs)
        };
        self.tick_runs(cx);
        self.publish(cx);
        result
    }

    /// Hands the lifecycle's events on: the live-modes registry recomputes, then the observers.
    /// A run that failed or was cancelled records it on its task; a run held at a succeeded end
    /// is settled ([`WorkflowEngine::settle_run`]).
    pub fn publish(&self, cx: &mut App) {
        self.drive_env_waits(cx);
        self.submit_graph_edits(cx);
        let (events, settling, decisions) = {
            let mut lifecycle = self.lifecycle();
            (
                lifecycle.take_events(),
                lifecycle.take_settling(),
                lifecycle.take_new_decisions(),
            )
        };
        for run in settling {
            self.settle_run(run, cx);
        }
        if !decisions.is_empty() {
            let observers: Vec<_> = cx
                .try_global::<DecisionObservers>()
                .map(|observers| observers.0.clone())
                .unwrap_or_default();
            for decision in &decisions {
                for observer in &observers {
                    observer(decision, cx);
                }
            }
        }
        if events.is_empty() {
            return;
        }
        for event in &events {
            let WorkflowEvent::Changed {
                run,
                task_id,
                state,
            } = event;
            self.export_run(run, *state, cx);
            self.end_landing_wait(run, *state);
            self.watch_pull_requests_at_end(run, *state, cx);
            if matches!(state, RunStatus::Succeeded | RunStatus::Cancelled) {
                self.pinned
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .remove(run);
            }
            let failure = match state {
                RunStatus::Failed => self
                    .lifecycle()
                    .state(run)
                    .and_then(|state| state.ended)
                    .map(|(_, failure)| failure),
                RunStatus::Cancelled => None,
                _ => continue,
            };
            let Some((_, _, workflow)) = self.run_task(run) else {
                continue;
            };
            let task_id = task_id.clone();
            let command: WriteCommand = match failure {
                Some(failure) => Box::new(move |tree, ctx| {
                    task_link::failed_change(tree, ctx, &task_id, failure.as_ref())
                }),
                None => Box::new(move |tree, ctx| task_link::cancelled_change(tree, ctx, &task_id)),
            };
            self.write_detached(&workflow, command, cx);
        }
        LiveModesRegistry::changed(cx);
        NeedsYouRegistry::changed(cx);
        let observers: Vec<_> = cx
            .try_global::<Observers>()
            .map(|observers| observers.0.clone())
            .unwrap_or_default();
        for event in &events {
            for observer in &observers {
                observer(event, cx);
            }
        }
    }
}

impl WorkflowEngine {
    /// Records the state of `run` in the project's state (the `runs.toml` of its snapshots), and
    /// takes a snapshot when the run ended (a job end).
    fn export_run(&self, run: &str, state: RunStatus, cx: &mut App) {
        let Some(repo) = self
            .projects
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(run)
            .cloned()
        else {
            return;
        };
        let Some((task_id, _, workflow)) = self.run_task(run) else {
            return;
        };
        let row = project_sources::run_row(&task_id, &workflow, state);
        if let Err(error) = project_sources::export_run(&repo, run, row) {
            log::warn!("workflows: {error:#}");
        }
        if matches!(
            state,
            RunStatus::Succeeded | RunStatus::Failed | RunStatus::Cancelled
        ) {
            cx.background_spawn(async move {
                if let Err(error) = repo
                    .snapshot_now(SnapshotReason::JobEnd, chrono::Utc::now())
                    .await
                {
                    log::warn!("workflows: snapshot at the end of run: {error:#}");
                }
            })
            .detach();
        }
    }

    /// When a `ship PR` or `babysit PR` run ends, reads the pull requests of the tasks' results
    /// once ([`bongos_work::pr_watch`]): a pull request the run merged, or one merged meanwhile,
    /// is then recorded as merged. A no-op while `github_lanes.enabled` is off.
    fn watch_pull_requests_at_end(&self, run: &str, state: RunStatus, cx: &mut App) {
        if !matches!(
            state,
            RunStatus::Succeeded | RunStatus::Cancelled | RunStatus::Failed
        ) {
            return;
        }
        let Some(workflow) = self
            .lifecycle()
            .record(run)
            .map(|record| record.workflow.clone())
        else {
            return;
        };
        if workflow != crate::shipped::SHIP_PR && workflow != crate::shipped::BABYSIT_PR {
            return;
        }
        let authority = match self
            .projects
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(run)
        {
            Some(repo) if bongos_work::branch_sync::shares_remotely(Some(repo)) => {
                bongos_work::pr_watch::Authority::Remote
            }
            _ => bongos_work::pr_watch::Authority::Local,
        };
        if let Some(watching) =
            bongos_work::pr_watch::run(bongos_work::pr_watch::Trigger::RunEnded, authority, cx)
        {
            watching.detach();
        }
    }

    /// Tells the landing check waiting on `run` how it ended.
    fn end_landing_wait(&self, run: &str, state: RunStatus) {
        if !matches!(
            state,
            RunStatus::Succeeded | RunStatus::Cancelled | RunStatus::Failed
        ) {
            return;
        }
        let waiter = self
            .landing_waiters
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(run);
        let Some(waiter) = waiter else {
            return;
        };
        let mut failure_end = false;
        let end = match state {
            RunStatus::Succeeded => LandingRunEnd::Succeeded,
            RunStatus::Cancelled => LandingRunEnd::Cancelled,
            _ => {
                let state = self.lifecycle().state(run);
                let failure = state
                    .as_ref()
                    .and_then(|state| state.ended.clone())
                    .and_then(|(_, failure)| failure);
                failure_end = failure
                    .as_ref()
                    .is_some_and(|failure| failure.reason == FailureReason::FailureEndReached);
                let mut detail = failure
                    .as_ref()
                    .map(|failure| failure.detail.clone())
                    .unwrap_or_default();
                let text = waiter
                    .failure_text
                    .as_deref()
                    .and_then(|field| failure_text(state.as_ref()?, failure.as_ref()?, field));
                if let Some(text) = text {
                    detail = format!("{detail}: {text}");
                }
                LandingRunEnd::Failed(detail)
            }
        };
        let result = waiter
            .result_of
            .as_deref()
            .and_then(|node| self.last_result_of(run, node));
        waiter.send_report(LandingRunReport {
            run: Some(run.to_string()),
            end,
            result,
            failure_end,
        });
    }

    /// The last result of the node `node` of `run` names: the node of that name, else the
    /// program node whose `use` is `node`.
    fn last_result_of(&self, run: &str, node: &str) -> Option<serde_json::Value> {
        let lifecycle = self.lifecycle();
        let name = lifecycle
            .shown_definition(run)
            .and_then(|definition| {
                definition
                    .nodes
                    .iter()
                    .find(|candidate| candidate.name == node)
                    .or_else(|| {
                        definition.nodes.iter().find(|candidate| {
                            candidate
                                .use_node
                                .as_ref()
                                .is_some_and(|used| used.value == node)
                        })
                    })
                    .map(|found| found.name.clone())
            })
            .unwrap_or_else(|| node.to_string());
        let state = lifecycle.shown_state(run)?;
        state
            .finished
            .iter()
            .rev()
            .find(|finished| finished.key.node == name && finished.result.is_some())
            .and_then(|finished| finished.result.clone())
    }

    /// Makes the engine start the runs of `workflow` landing checks ([`crate::landing`]): each
    /// request is started on the main thread with `StartedBy::Landing`, and the check hears how
    /// the run ends.
    pub(crate) fn install_landing_runs(&self, cx: &mut App) {
        let (requests, mut incoming) = futures::channel::mpsc::unbounded::<LandingRequest>();
        let engine = self.clone();
        cx.spawn(async move |cx| {
            while let Some(request) = incoming.next().await {
                cx.update(|cx| engine.start_landing_run(request, cx));
            }
        })
        .detach();
        set_landing_runs(Some(Arc::new(EngineLandingRuns { requests })));
        crate::landing::set_resolver_dirs(Some(self.dirs.clone()));
    }

    pub(crate) fn start_landing_run(&self, request: LandingRequest, cx: &mut App) {
        let (start, failure_text, result_of) = match request.target {
            LandingTarget::Task(task_id) => (
                StartRequest {
                    workflow: Some(request.workflow),
                    started_by: StartedBy::Landing,
                    ..StartRequest::new(task_id)
                },
                None,
                None,
            ),
            LandingTarget::Change(change) => {
                let project = self.landing_project(&change.project, cx);
                (
                    StartRequest {
                        workflow: Some(request.workflow),
                        started_by: StartedBy::Landing,
                        overrides: change.inputs,
                        tree: RunTree::Snapshot {
                            path: change.snapshot,
                        },
                        ..StartRequest::project(project)
                    },
                    change.failure_text,
                    change.result_of,
                )
            }
        };
        let mut reply = Some(LandingWaiter {
            reply: request.reply,
            failure_text,
            result_of,
        });
        if let Err(refusal) = self.start_waited(start, &mut reply, cx) {
            if let Some(reply) = reply {
                reply.send(LandingRunEnd::NotStarted(refusal.to_string()));
            }
        }
    }

    /// The id a project run on `project` is started with: the id of the loaded project's top
    /// task, found by that id or by its repository's id (a `project.toml` id), else `project`.
    pub fn landing_project(&self, project: &str, cx: &App) -> String {
        match self.writes.tree(cx) {
            Some(tree) => self.project_task_id(&tree, project, cx),
            None => project.to_string(),
        }
    }

    /// [`Self::landing_project`] in `tree`.
    pub(super) fn project_task_id(&self, tree: &WorkTree, project: &str, cx: &App) -> String {
        tree.projects
            .iter()
            .map(|loaded| &loaded.task)
            .find_map(|task| {
                let id = task.id()?;
                let matches = id == project
                    || (self.lookup.repo_of)(task, cx)
                        .is_some_and(|repo| repo.location().id == project);
                matches.then(|| id.to_string())
            })
            .unwrap_or_else(|| project.to_string())
    }

    /// Registers what runs tell a project repository: the live source of active runs and the
    /// activity source a restore waits on.
    pub(crate) fn register_project_sources(&self, cx: &mut App) {
        *LIVE_RUN_INDEX
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(self.live_run_index());
        LiveSources::register(Arc::new(self.live_source()), cx);
        ActivitySources::global().register(Arc::new(self.activity_source()));
    }

    pub(crate) fn live_source(&self) -> WorkflowLiveSource {
        WorkflowLiveSource {
            runs: self.runs.clone(),
        }
    }

    pub(crate) fn activity_source(&self) -> WorkflowActivity {
        WorkflowActivity {
            runs: self.runs.clone(),
            projects: self.projects.clone(),
            holds: self.holds.clone(),
        }
    }
}
