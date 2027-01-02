use super::*;

#[cfg(test)]
#[path = "settlement_tests.rs"]
mod settlement_tests;

impl WorkflowEngine {
    /// The failing tests the checks nodes of `run` reported, one line each (see
    /// `bongos_workflow_model::failing_tests::of`); empty for a run the engine does not know.
    pub fn failing_tests(&self, run: &str) -> Vec<String> {
        self.lifecycle()
            .state(run)
            .map(|state| bongos_workflow_model::failing_tests::of(&state))
            .unwrap_or_default()
    }

    /// Whether `run` has what settling it needs, as a test of which records qualify.
    #[cfg(test)]
    pub(crate) fn can_settle(&self, run: &str, cx: &App) -> bool {
        self.settle_context(run, cx).is_some()
    }

    pub(super) fn settle_context(&self, run: &str, cx: &App) -> Option<SettleContext> {
        let (workflow, task_id, todo, definition, state, checkout, worktree, attempt_dir) = {
            let lifecycle = self.lifecycle();
            let record = lifecycle.record(run)?;
            // Only a group run may have no todo; any other run without one is not settled.
            if record.todo.is_none() && group_run_of(record).is_none() {
                return None;
            }
            (
                record.workflow.clone(),
                record.task_id.clone(),
                record.todo.clone(),
                lifecycle.runtime().definition(run)?.clone(),
                lifecycle.state(run)?,
                lifecycle.task_checkout(run)?.clone(),
                lifecycle.worktree(run)?.clone(),
                lifecycle.current_attempt_dir(run)?,
            )
        };
        let task = self
            .writes
            .tree(cx)
            .and_then(|tree| tree.task_by_id(&task_id).cloned());
        let merge_is_ship = task
            .as_ref()
            .is_none_or(|task| self.writes.merge_is_ship(task, cx));
        Some(SettleContext {
            run: run.to_string(),
            workflow,
            task_id,
            todo,
            task,
            definition,
            state,
            checkout,
            worktree,
            attempt_dir,
            merge_is_ship,
        })
    }

    /// Settles `run`, held at a succeeded end, in the background: final merge, deploy
    /// confirmation, outcomes and todo ([`task_link::next`]), then ends it or waits on Kyle.
    ///
    /// A run that lands its graph edits at its end ([`bongos_graph_model::lands_at_end`]) lands
    /// them first, through the sink's `before_end`, so nothing merges or completes before they
    /// landed; a landing that fails fails the run at its last key. An attempt already being
    /// settled is left to that settlement. A settlement whose attempt was cancelled or restarted
    /// meanwhile settles nothing: a new attempt reaches its own end and is settled by its own.
    pub(super) fn settle_run(&self, run: RunId, cx: &mut App) {
        let Some(attempt) = self.attempt_of(&run) else {
            return;
        };
        let first = match self
            .state()
            .settlements
            .entry(AttemptId::new(run.clone(), attempt))
        {
            std::collections::btree_map::Entry::Vacant(entry) => {
                entry.insert(EndSettlement {
                    phase: SettlePhase::Settling,
                    resettle: false,
                });
                true
            }
            std::collections::btree_map::Entry::Occupied(mut entry) => {
                entry.get_mut().resettle = true;
                false
            }
        };
        if !first {
            log::info!("workflows: run {run}, attempt {attempt} is being settled already");
            return;
        }
        // The verification of the success end (`crate::run_end_checks`), from its markers: a
        // run that may have advanced its todo goes straight to the advance's re-entry (its
        // landing and merge are behind it), one whose checks before the advance passed to what
        // follows them, and any other runs those checks first.
        let state = self.lifecycle().state(&run).unwrap_or_default();
        let verify_first = self.verifies_ends(cx) && state.advancing.is_none() && !state.pre_passed;
        let engine = self.clone();
        if verify_first {
            cx.spawn(async move |cx| {
                if engine.verify_before_advance(&run, attempt, cx).await {
                    let landing = cx.update(|cx| engine.begin_landing(&run, attempt, cx));
                    engine
                        .settle_after_landing(&run, attempt, landing, cx)
                        .await;
                }
                engine.settled(run, attempt, cx);
            })
            .detach();
            return;
        }
        let landing = if state.advancing.is_some() {
            Ok(None)
        } else {
            self.begin_landing(&run, attempt, cx)
        };
        cx.spawn(async move |cx| {
            engine
                .settle_after_landing(&run, attempt, landing, cx)
                .await;
            engine.settled(run, attempt, cx);
        })
        .detach();
    }

    /// The settlement of attempt `attempt` of `run` is over: a request to settle it that came
    /// meanwhile is taken now, while the runtime still offers the run for settling.
    fn settled(&self, run: RunId, attempt: u32, cx: &mut AsyncApp) {
        let key = AttemptId::new(run, attempt);
        let again = self
            .state()
            .settlements
            .remove(&key)
            .is_some_and(|settlement| settlement.resettle);
        if again {
            let AttemptId { run, .. } = key;
            cx.update(|cx| {
                if self.lifecycle().runtime().wants_settling(&run) {
                    self.settle_run(run, cx);
                }
            });
        }
    }

    /// [`Self::run_end_landing`], marking a landing that began in flight, so a cancel from now
    /// on waits for its end (`cancel_at_end`).
    fn begin_landing(
        &self,
        run: &str,
        attempt: u32,
        cx: &mut App,
    ) -> Result<Option<gpui::Task<Result<(), String>>>, String> {
        let landing = self.run_end_landing(run, attempt, cx);
        if matches!(landing, Ok(Some(_))) {
            // Only ever called while `settle_run` settles the attempt, so its entry is there.
            self.state()
                .settlements
                .entry(AttemptId::new(run, attempt))
                .or_insert(EndSettlement {
                    phase: SettlePhase::Settling,
                    resettle: false,
                })
                .phase = SettlePhase::Landing { cancel: false };
        }
        landing
    }

    /// The number of the current attempt of `run`.
    pub(crate) fn attempt_of(&self, run: &str) -> Option<u32> {
        let lifecycle = self.lifecycle();
        lifecycle
            .record(run)
            .map(|record| record.attempts.last().map_or(1, |attempt| attempt.n))
    }

    /// Whether attempt `attempt` of `run` is still waiting at its end while its graph edits land:
    /// false once it was cancelled, restarted or settled.
    pub(super) fn still_ending(&self, run: &str, attempt: u32) -> bool {
        self.attempt_of(run) == Some(attempt)
            && self
                .lifecycle()
                .state(run)
                .is_some_and(|state| state.ending.is_some() && state.ended.is_none())
    }

    async fn settle_after_landing(
        &self,
        run: &str,
        attempt: u32,
        landing: Result<Option<gpui::Task<Result<(), String>>>, String>,
        cx: &mut AsyncApp,
    ) {
        let landed = match landing {
            Ok(Some(task)) => {
                // Marked in flight by `settle_run`, before this task first ran.
                let key = AttemptId::new(run, attempt);
                let landed = task.await;
                // The landing is over, whatever its end: back to settling, taking its cancel.
                let cancelling = self
                    .state()
                    .settlements
                    .get_mut(&key)
                    .is_some_and(|settlement| {
                        match std::mem::replace(&mut settlement.phase, SettlePhase::Settling) {
                            SettlePhase::Landing { cancel } => cancel,
                            SettlePhase::Settling => false,
                        }
                    });
                if !cx.update(|_| self.still_ending(run, attempt)) {
                    // Restarted, handed over or ended while it landed: the result is the old
                    // attempt's.
                    log::info!(
                        "workflows: run {run}, attempt {attempt} stopped while its graph edits \
                         landed; its landing settles nothing"
                    );
                    return;
                }
                if cancelling {
                    cx.update(|cx| self.end_cancelled_landing(run, landed, cx));
                    return;
                }
                landed
            }
            Ok(None) => Ok(()),
            Err(cause) => Err(cause),
        };
        if let Err(cause) = landed {
            let result = cx.update(|cx| {
                let state = self.lifecycle().state(run).unwrap_or_default();
                let failure = crate::graph_edits::run_end_failure(&state, &cause);
                let result = self.lifecycle().settle(run, Settlement::Fail(failure));
                self.publish(cx);
                result
            });
            if let Err(error) = result {
                log::warn!("workflows: could not fail run {run} at its end: {error}");
            }
            return;
        }
        let project_end = cx.update(|_| self.lifecycle().project_end(run));
        if let Some(end) = project_end {
            // A run with no task: its merge, if it names one, and nothing of a task's.
            let mut settled = cx
                .background_spawn(async move {
                    crate::lifecycle::project_settlement(&Git::new("git"), &end).await
                })
                .await;
            if cx.update(|_| self.attempt_of(run)) != Some(attempt) {
                return;
            }
            // It has no todo to advance: the checks after the advance run once its merge and
            // documents are in, before it ends. Its merge is recorded before them, so a crash
            // after they passed never leaves a merge unrecorded.
            if settled.settlement == Settlement::Succeed && cx.update(|cx| self.verifies_ends(cx)) {
                if let Some(head) = settled.merged_head.take() {
                    let recorded = cx.update(|_| {
                        self.lifecycle()
                            .record_merge(run, task_link::MERGE_GATE, head)
                    });
                    if let Err(refusal) = recorded {
                        settled.settlement = Settlement::Fail(Failure::new(
                            FailureReason::WorktreeUnavailable,
                            None,
                            refusal.to_string(),
                        ));
                    }
                }
            }
            if settled.settlement == Settlement::Succeed && cx.update(|cx| self.verifies_ends(cx)) {
                match self.verify_after_advance(run, attempt, cx).await {
                    Some(settlement) => settled.settlement = settlement,
                    None => return,
                }
            }
            let result = cx.update(|cx| {
                let result = self.lifecycle().settle_project(run, settled);
                self.publish(cx);
                result
            });
            if let Err(error) = result {
                log::warn!("workflows: could not settle run {run}: {error}");
            }
            return;
        }
        let Some(settlement) = self.settlement(run, attempt, cx).await else {
            return;
        };
        if cx.update(|_| self.attempt_of(run)) != Some(attempt) {
            return;
        }
        let result = cx.update(|cx| {
            let result = self.lifecycle().settle(run, settlement);
            self.publish(cx);
            result
        });
        if let Err(error) = result {
            log::warn!("workflows: could not settle run {run}: {error}");
        }
    }

    /// Ends `run`, cancelled while its run-end graph edits landed, as the landing ended: landed,
    /// it ends Succeeded with [`crate::graph_edits::RUN_END_CANCEL_NOTE`] and nothing else of its
    /// settlement runs (no merge, no outcomes); otherwise (abandoned, refused) it ends Cancelled.
    fn end_cancelled_landing(&self, run: &str, landed: Result<(), String>, cx: &mut App) {
        let result = match landed {
            Ok(()) => self.lifecycle().settle_noted(
                run,
                Settlement::Succeed,
                Some(crate::graph_edits::RUN_END_CANCEL_NOTE.to_string()),
            ),
            Err(cause) => {
                log::info!("workflows: run {run} cancelled at its end; its graph edits: {cause}");
                self.lifecycle().cancel(run)
            }
        };
        if let Err(error) = result {
            log::warn!("workflows: could not end run {run}, cancelled at its end: {error}");
        }
        self.publish(cx);
    }

    /// The landing of the run-end graph edits of `run`, held at its succeeded end: `None` for a
    /// run that does not land at its end, else the sink's `before_end` once `Ending` is recorded
    /// (at once `Ok` when no node staged a batch). `Err` when the run cannot wait at its end.
    /// The sink is told when `attempt` stops being at its end, and records no change for it then.
    fn run_end_landing(
        &self,
        run: &str,
        attempt: u32,
        cx: &mut App,
    ) -> Result<Option<gpui::Task<Result<(), String>>>, String> {
        let run_project = self
            .projects
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(run)
            .map(|repo| repo.location().id.clone());
        let request = {
            let mut lifecycle = self.lifecycle();
            let (Some(record), Some(definition)) =
                (lifecycle.record(run), lifecycle.runtime().definition(run))
            else {
                return Ok(None);
            };
            if !bongos_graph_model::lands_at_end(definition, record) {
                return Ok(None);
            }
            let (record, definition) = (record.clone(), definition.clone());
            lifecycle
                .begin_ending(run)
                .map_err(|refusal| refusal.to_string())?;
            let state = lifecycle.state(run).unwrap_or_default();
            let batches = crate::graph_edits::run_end_batches(&definition, &state);
            let verified = crate::graph_edits::rebalance_verified(&definition, &state);
            let engine = self.clone();
            let recorded_run = run.to_string();
            let current_engine = self.clone();
            let current_run = run.to_string();
            crate::graph_edits::RunEndRequest {
                run_id: run.to_string(),
                attempt,
                workflow: record.workflow.clone(),
                run_project,
                run_task: record.task_id.clone(),
                decl: definition.graph_edits,
                definition_hash: record
                    .attempts
                    .last()
                    .map(|attempt| attempt.definition_hash.clone())
                    .unwrap_or_default(),
                layer: record.layer.clone(),
                last_key: crate::graph_edits::last_key(&state),
                change_id: state.ending.clone().flatten(),
                earlier_changes: state.ending_changes.clone(),
                batches,
                record_change: Box::new(move |change_id, _cx| {
                    // A later attempt is never told of an earlier one's change.
                    if !engine.still_ending(&recorded_run, attempt)
                        || engine.is_cancelling(&recorded_run, attempt)
                    {
                        return Err(crate::graph_edits::RUN_END_STOPPED.to_string());
                    }
                    engine
                        .lifecycle()
                        .record_ending(&recorded_run, change_id)
                        .map_err(|refusal| refusal.to_string())
                }),
                // A cancel while the change is built lands nothing.
                current: Box::new(move |_cx| {
                    current_engine.still_ending(&current_run, attempt)
                        && !current_engine.is_cancelling(&current_run, attempt)
                }),
                verified,
            }
        };
        LiveModesRegistry::changed(cx);
        NeedsYouRegistry::changed(cx);
        match GraphEditSinks::get(cx) {
            Some(sink) => Ok(Some(sink.before_end(request, cx))),
            None if request.batches.is_empty()
                && request.change_id.is_none()
                && request.verified.is_none() =>
            {
                Ok(Some(gpui::Task::ready(Ok(()))))
            }
            None => Err(GRAPH_EDITS_OFF.to_string()),
        }
    }

    async fn settlement(&self, run: &str, attempt: u32, cx: &mut AsyncApp) -> Option<Settlement> {
        loop {
            let Some(context) = cx.update(|cx| self.settle_context(run, cx)) else {
                return Some(Settlement::Fail(Failure::new(
                    FailureReason::WorktreeUnavailable,
                    None,
                    "the run's task is not loaded",
                )));
            };
            let finale = Finale::read(
                &context.definition,
                context.task.as_ref(),
                context.todo.as_ref(),
                context.merge_is_ship,
            );
            let mut merged = context
                .state
                .merged
                .iter()
                .any(|merged| merged.join == task_link::MERGE_GATE);
            // A read-only run (explain, risk findings, review) makes no commit: there is nothing
            // to merge, so it does not wait on Kyle for the final merge.
            // A ships todo still waits for the sign-off, and a run that left uncommitted edits in
            // its worktree has work to merge; the files the run delivers as its outcomes are not
            // edits.
            if !merged
                && finale.may_skip_merge_gate()
                && let Some(request) = merge_request(&context)
            {
                let git = Git::new("git");
                let run_worktree = context.worktree.path.clone();
                let outputs = outcomes::worktree_outputs(
                    &context.definition,
                    &context.state,
                    &context.worktree,
                );
                merged = cx
                    .background_spawn(async move {
                        builtin_merge::nothing_to_merge(&git, &request, &run_worktree, &outputs)
                            .await
                    })
                    .await;
            }
            let delivered = context.attempt_dir.join(DELIVERED_FILE).exists();
            match task_link::next(&finale, &context.state, merged, delivered) {
                Next::Wait { key, question } => return Some(Settlement::Wait { key, question }),
                Next::Merge => {
                    let Some(request) = merge_request(&context) else {
                        return Some(Settlement::Fail(Failure::new(
                            FailureReason::WorktreeUnavailable,
                            None,
                            "the task has no worktree and branch to merge the run into",
                        )));
                    };
                    let merger = self.merger.clone();
                    let merged = cx.background_spawn(async move { merger(&request) }).await;
                    match merged {
                        Ok(head) => {
                            if let Err(refusal) =
                                self.lifecycle()
                                    .record_merge(run, task_link::MERGE_GATE, head)
                            {
                                return Some(Settlement::Fail(Failure::new(
                                    FailureReason::WorktreeUnavailable,
                                    None,
                                    refusal.to_string(),
                                )));
                            }
                        }
                        Err(refusal) => {
                            let reason = match refusal {
                                MergeRefusal::Conflict(_) => FailureReason::MergeConflict,
                                _ => FailureReason::WorktreeUnavailable,
                            };
                            return Some(Settlement::Fail(Failure::new(
                                reason,
                                None,
                                refusal.to_string(),
                            )));
                        }
                    }
                }
                Next::Deliver => {
                    if let Some(failure) = self.deliver_all(&context, cx).await {
                        return Some(Settlement::Fail(failure));
                    }
                }
                Next::CompleteTodo => {
                    // A group run has no todo to complete: it ends succeeded, and neither @todo
                    // nor @refused opens.
                    let Some(todo) = context.todo.clone() else {
                        return Some(Settlement::Succeed);
                    };
                    let verify = cx.update(|cx| self.verifies_ends(cx));
                    let advancing = context.state.advancing.clone();
                    let task_id = context.task_id.clone();
                    let todo_id = task_link::todo_id(context.task.as_ref(), &todo);
                    let command: WriteCommand = match advancing.clone() {
                        // The advance may have happened before a crash or a wait: exactly the
                        // todo `Advancing` named, and only while it is still open.
                        Some(todo_id) => Box::new(move |tree, ctx| {
                            task_link::advance_if_open(
                                tree,
                                ctx,
                                &task_id,
                                todo_id.as_deref(),
                                &todo,
                            )
                        }),
                        None => Box::new(move |tree, ctx| {
                            task_link::complete_change(tree, ctx, &task_id, &todo)
                        }),
                    };
                    if verify && advancing.is_none() {
                        if !cx.update(|_| self.mark_end(run, Event::Advancing { todo_id })) {
                            return None;
                        }
                    }
                    let write = cx.update(|cx| {
                        self.writes.write(
                            WorkContext::new(task_link::by(&context.workflow), now()),
                            command,
                            cx,
                        )
                    });
                    let result = write.await;
                    let advanced = match &result {
                        Err(bongos_work::WriteError::Refused(reason)) => {
                            reason == task_link::ALREADY_ADVANCED
                        }
                        other => other.is_ok(),
                    };
                    if advanced {
                        // The hooks look at the run's worktree, so the run ends only after them.
                        let hooks = cx.update(|cx| {
                            CompletionHooks::after_complete(
                                &context.task_id,
                                &context.run,
                                &context.worktree.path,
                                cx,
                            )
                        });
                        let timeout = cx.background_executor().timer(COMPLETION_HOOKS_TIMEOUT);
                        if let futures::future::Either::Right(_) =
                            futures::future::select(hooks, timeout).await
                        {
                            log::warn!(
                                "workflows: run {} ends without its completion hooks, which \
                                 took longer than {COMPLETION_HOOKS_TIMEOUT:?}",
                                context.run
                            );
                        }
                    }
                    let completed = if advanced {
                        Completed::Done
                    } else {
                        task_link::completed(&context.state, &result)
                    };
                    return match completed {
                        // The checks after the advance, before the run ends.
                        Completed::Done if verify => {
                            self.verify_after_advance(run, attempt, cx).await
                        }
                        Completed::Done => Some(Settlement::Succeed),
                        Completed::Wait { key, question } => {
                            Some(Settlement::Wait { key, question })
                        }
                    };
                }
            }
        }
    }

    /// Delivers every outcome of the run, then records them delivered. The failure when one the
    /// success ends promised could not be delivered; an outcome nobody promised that fails is
    /// logged and skipped.
    async fn deliver_all(&self, context: &SettleContext, cx: &mut AsyncApp) -> Option<Failure> {
        let limits = cx.update(|_| self.lifecycle().runtime().run_limits(&context.run));
        let promised = outcomes::promised(&context.definition, &context.state, &limits);
        let mut delivered: Vec<Outcome> = Vec::new();
        let mut first_failure: Option<(Reported, String)> = None;
        let mut record = Vec::new();
        for reported in outcomes::collect(&context.definition, &context.state) {
            match self.deliver(context, &reported, cx).await {
                Ok(done) => {
                    delivered.push(reported.outcome.kind());
                    record.push(format!("{done:?}"));
                }
                Err(detail) => {
                    log::warn!(
                        "workflows: run {} could not deliver an outcome of {}: {detail}",
                        context.run,
                        reported.key
                    );
                    if first_failure.is_none() {
                        first_failure = Some((reported, detail));
                    }
                }
            }
        }
        if let Some(missing) = promised.iter().find(|outcome| !delivered.contains(outcome)) {
            let (key, detail) = match first_failure {
                Some((reported, detail)) if reported.outcome.kind() == *missing => {
                    (Some(reported.key), detail)
                }
                _ => (None, "no node delivered it".to_string()),
            };
            return Some(Failure::new(
                FailureReason::OutcomePromisedNotDelivered,
                key,
                detail,
            ));
        }
        let marker = context.attempt_dir.join(DELIVERED_FILE);
        let text = serde_json::to_string_pretty(&record).unwrap_or_default();
        if let Err(error) = std::fs::write(&marker, text) {
            log::warn!("workflows: could not write {}: {error}", marker.display());
        }
        None
    }

    /// Delivers one outcome.
    pub(super) async fn deliver(
        &self,
        context: &SettleContext,
        reported: &Reported,
        cx: &mut AsyncApp,
    ) -> Result<Delivered, String> {
        let by = WorkContext::new(task_link::by(&context.workflow), now());
        let task_id = context.task_id.clone();
        match &reported.outcome {
            RunOutcome::Pr {
                url,
                title,
                branch,
                draft,
            } => {
                let result = outcomes::pr_result(url, title.as_deref(), branch.as_deref(), *draft);
                let write = cx.update(|cx| {
                    self.writes.write(
                        by,
                        Box::new(move |tree, ctx| {
                            outcomes::pr_change(tree, ctx, &task_id, result.clone())
                        }),
                        cx,
                    )
                });
                write.await.map_err(|error| error.to_string())?;
                Ok(Delivered::Pr { url: url.clone() })
            }
            RunOutcome::Document { path } => {
                let task = context
                    .task
                    .as_ref()
                    .ok_or("the run's task is not loaded")?;
                let root = outcomes::source_root(&context.worktree, &reported.key, path);
                let source = outcomes::source_file(&root, path)?;
                let name = outcomes::copy_document(&source, &task.dir)?;
                let description = outcomes::document_description(&context.run, &reported.key.node);
                let manifest = outcomes::shared_manifest(&task.dir, &name, &description)?;
                let write = cx.update(|cx| {
                    self.writes.write(
                        by,
                        Box::new(move |tree, ctx| {
                            outcomes::manifest_change(tree, ctx, &task_id, manifest.clone())
                        }),
                        cx,
                    )
                });
                write.await.map_err(|error| error.to_string())?;
                Ok(Delivered::Document { name })
            }
            RunOutcome::Tasks { path } => {
                let task = context
                    .task
                    .as_ref()
                    .ok_or("the run's task is not loaded")?;
                let root = outcomes::source_root(&context.worktree, &reported.key, path);
                let source = outcomes::source_file(&root, path)?;
                let written = outcomes::copy_proposal(task, &source, &context.workflow)?;
                Ok(Delivered::Proposal { path: written })
            }
            // A claim, checked before the advance when success ends are verified: nothing of
            // it is written to the task.
            RunOutcome::MergedPr { url } => Ok(Delivered::Pr { url: url.clone() }),
        }
    }
}

/// The final merge of the run into its task branch.
fn merge_request(context: &SettleContext) -> Option<MergeRequest> {
    Some(MergeRequest {
        task_worktree: context.checkout.worktree.clone()?,
        task_branch: context.checkout.branch.clone()?,
        run_git_dir: context.worktree.git_dir.clone(),
        run_branch: context.worktree.branch.clone(),
        run_id: context.run.clone(),
        workflow: context.workflow.clone(),
        todo: context.todo.as_ref()?.name.clone(),
        style: MergeStyle::default(),
        job: false,
    })
}
