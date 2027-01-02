use super::*;

/// Step loop, commands and stops: one pass of the run loop, halting, pausing, resuming and
/// cancelling runs, removing them, and stopping the tries in flight.
impl<R: Runner> Runtime<R> {
    /// One pass of the run loop: appends the tries that ended, admits queued runs while run slots
    /// are free, and carries out what [`scheduler::step`] gives each executing run, until nothing
    /// changes. Whether anything changed. With no app to freeze in, a fan with a node running a
    /// detached built-in stays here ([`fan_placement::freeze_without_app`]).
    #[cfg(any(test, feature = "test-support"))]
    pub fn tick(&mut self) -> bool {
        let detached = self.detached_programs.clone();
        self.tick_with(&mut fan_placement::freeze_without_app(&detached))
    }

    /// [`Self::tick`], where a spread fan placed elsewhere carries what `freeze` froze for its
    /// built-in nodes ([`fan_placement::frozen_of`]).
    pub fn tick_with(&mut self, freeze: &mut fan_placement::Freeze) -> bool {
        let changed = self.run_rounds(freeze);
        self.notify_drained();
        changed
    }

    fn run_rounds(&mut self, freeze: &mut fan_placement::Freeze) -> bool {
        if self.quitting {
            return false;
        }
        // A spread whose placement asked to wait is offered again from this tick on.
        self.spread_waits.clear();
        let mut changed = self.take_finishes();
        changed |= self.check_caps();
        for _ in 0..MAX_ROUNDS {
            let lifted = self.lift_start_gates();
            let woken = self.wake_parked();
            let admitted = self.start_processes() | self.admit_queued();
            let stepped = self.step_runs(freeze);
            if !lifted && !woken && !admitted && !stepped {
                return changed;
            }
            changed = true;
        }
        log::error!("workflows: the run loop did not settle in {MAX_ROUNDS} rounds");
        changed
    }

    /// Halts run `id`: stops its processes within 5 s and appends `Halted`. The stopped keys stay
    /// recorded as running, so a resume reruns them ([`scheduler::resume_set`]).
    pub fn halt(&mut self, id: &str) -> Result<(), RuntimeError> {
        let index = self.live(id)?;
        self.stop_in_flight(&[index]);
        let run = &mut self.runs[index];
        if !run.state().halted {
            run.append(Event::Halted);
        }
        // A run held back at its workflow's instance limit stays held back while halted, so a
        // resume does not start it past the limit.
        let held_back = self.held_back.contains(id);
        self.hold(index);
        if held_back {
            self.held_back.insert(id.to_string());
        }
        self.notify_drained();
        Ok(())
    }

    /// Stops the try in flight of `key` of run `id` the way [`Self::halt`] stops every try, and
    /// finishes it as failed with `reason`, so the node's own `retries` follow (unless `stop`
    /// holds the retry; an uncounted stop uses none of them). `stop` is recorded on the finish.
    /// Nothing else of the run stops. Refused when `key` has no try in flight.
    pub fn stop_try(
        &mut self,
        id: &str,
        key: &NodeKey,
        reason: FailureReason,
        stop: StopOptions,
    ) -> Result<(), RuntimeError> {
        let index = self.live(id)?;
        let run = &mut self.runs[index];
        if key.is_verify() || !run.in_flight.remove(key) {
            return Err(RuntimeError::NoTryRunning(id.to_string(), key.to_string()));
        }
        let try_number = run.next_try(key).saturating_sub(1).max(1);
        self.stop_tries(vec![TryRef {
            run: id.to_string(),
            key: key.clone(),
        }]);
        self.runs[index].builtins.remove(key);
        self.append_finish_with(
            index,
            Finish {
                run: id.to_string(),
                key: key.clone(),
                try_number,
                outcome: Err(Failure::new(
                    reason,
                    Some(key.clone()),
                    format!("stopped: {}", reason.label()),
                )),
                cost_usd: 0.0,
                turns: None,
                elapsed_ms: 0,
                session_id: None,
                confinement_refusals: Vec::new(),
                agent: AgentEnd::default(),
            },
            stop,
        );
        Ok(())
    }

    /// Cancels run `id` (also closing out a Failed run): stops its processes within 5 s, tells
    /// the placement to give up what of it is placed, and appends `Cancelled`. A run whose
    /// placement gave its task back ([`Self::given_back`]) first gets a failed `Ended` whose
    /// failure and note say so, with its class and reason: its end is written before the job
    /// that cancels it releases the claim.
    pub fn cancel(&mut self, id: &str) -> Result<(), RuntimeError> {
        let index = self.live(id)?;
        self.stop_in_flight(&[index]);
        self.release_placed(id);
        self.drop_landings(index);
        self.spread_waiting.retain(|(run, _)| run != id);
        if let Some(given) = self.given_back.remove(id)
            && !self.runs[index].state().is_over()
        {
            let text = given.text();
            self.runs[index].append(Event::Ended {
                state: record::EndState::Failed,
                failure: Some(Failure::new(
                    FailureReason::InterruptedNotResumed,
                    None,
                    text.clone(),
                )),
                note: Some(text),
            });
        }
        self.runs[index].append(Event::Cancelled);
        self.hold(index);
        self.notify_drained();
        Ok(())
    }

    /// Tells the placement once to give up what of run `id` is placed.
    fn release_placed(&mut self, id: &str) {
        if let Some(placement) = self.fan_placement.as_mut()
            && self.placement_released.insert(id.to_string())
        {
            placement.cancel(id);
        }
    }

    /// Gives up what a run that ended (whichever way) had placed, once per run.
    pub(super) fn release_ended_placements(&mut self) {
        if self.fan_placement.is_none() {
            return;
        }
        let ended: Vec<String> = self
            .runs
            .iter()
            .filter(|run| {
                !self.placement_released.contains(&run.id)
                    && run
                        .events
                        .iter()
                        .any(|event| matches!(event, Event::FanPlaced { .. }))
            })
            // Over, not only with keys still placed: a join that takes its first branch ends
            // the others as failed finishes, which also takes them out of the placed set.
            .filter(|run| {
                let state = run.state();
                state.cancelled || state.ended.is_some()
            })
            .map(|run| run.id.clone())
            .collect();
        for id in ended {
            self.release_placed(&id);
        }
    }

    /// Refuses the start of run `id`: appends a failed `Ended` with `failure`, then `Cancelled`,
    /// which closes the run out so it never counts as active.
    pub fn refuse_start(&mut self, id: &str, failure: Failure) -> Result<(), RuntimeError> {
        let index = self.live(id)?;
        self.runs[index].append(Event::Ended {
            state: record::EndState::Failed,
            failure: Some(failure),
            note: None,
        });
        self.runs[index].append(Event::Cancelled);
        self.hold(index);
        self.notify_drained();
        Ok(())
    }

    /// Pauses run `id`: appends `Paused`. No new key starts; the running ones finish, and the
    /// run ends once nothing is left to do (the scheduler's paused rule).
    pub fn pause(&mut self, id: &str) -> Result<(), RuntimeError> {
        let index = self.live(id)?;
        if !self.runs[index].state().paused {
            self.runs[index].append(Event::Paused);
        }
        Ok(())
    }

    /// Resumes run `id`: appends `EnvWaitCleared` (by a person) for each environment wait, and
    /// `Resumed` when it was paused, halted or held, then starts a new
    /// try of every key a halt stopped, a quit interrupted or a hold named
    /// ([`scheduler::resume_set`] less the keys still in flight), in the same worktree. A resumed
    /// try does not count against `retries`, and completed keys are not rerun. The run then
    /// waits for a run slot. The keys started.
    pub fn resume(&mut self, id: &str) -> Result<Vec<NodeKey>, RuntimeError> {
        let index = self.live(id)?;
        if self.draining {
            return Err(RuntimeError::Draining);
        }
        let state = self.runs[index].state();
        // The cap is whatever the limits say now (`set_limits` follows the settings), never a
        // value kept from when the run halted.
        if let Some((_, cost)) = cap_crossing(&state, self.limits.run_max_cost_usd) {
            return Err(RuntimeError::OverCap {
                run: id.to_string(),
                cost,
            });
        }
        // A person's resume clears every environment wait of the run: each waiting key reruns.
        for key in state.env_waits.keys() {
            self.runs[index].append(Event::EnvWaitCleared {
                key: key.clone(),
                by: ClearedBy::Person,
                at: None,
            });
        }
        if state.paused || state.halted || !state.held.is_empty() {
            self.runs[index].append(Event::Resumed);
        }
        let keys: Vec<NodeKey> = scheduler::resume_set(&state)
            .into_iter()
            .filter(|key| {
                !self.runs[index].in_flight.contains(key)
                    && !self.runs[index].landing.contains_key(key)
            })
            .collect();
        for key in &keys {
            self.start(index, key.clone(), true);
        }
        self.requeue(index);
        Ok(keys)
    }

    /// Passes the judge's halt of run `id` for the person `by`, then resumes it
    /// ([`Self::resume`]): `Verified { Pre, PassedByPerson { by } }` is written first, so the
    /// run's success end goes on after its checks before the advance and neither they nor the
    /// judge run again, even when a crash comes before the `Resumed`. The caller decides who
    /// may pass it; refused when the run is not halted by its judge.
    pub fn pass_judge_halt(&mut self, id: &str, by: &str) -> Result<Vec<NodeKey>, RuntimeError> {
        let index = self.live(id)?;
        if self.draining {
            return Err(RuntimeError::Draining);
        }
        let state = self.runs[index].state();
        if state.judge_halt().is_none() {
            return Err(RuntimeError::Io(format!(
                "run {id} is not halted by its judge"
            )));
        }
        if let Some((_, cost)) = cap_crossing(&state, self.limits.run_max_cost_usd) {
            return Err(RuntimeError::OverCap {
                run: id.to_string(),
                cost,
            });
        }
        self.runs[index]
            .try_append(Event::Verified {
                phase: VerifyPhase::Pre,
                outcome: VerifyOutcome::PassedByPerson { by: by.to_string() },
            })
            .map_err(|error| {
                RuntimeError::Io(format!("could not record the pass of run {id}: {error}"))
            })?;
        self.resume(id)
    }

    /// Starts a new try of `key` now (a retry step) and queues the run for a slot; a built-in with
    /// a start gate opens it instead and its approval starts the try. On a failed run the start,
    /// or that gate, reopens it and gives the key its full retries again
    /// ([`RunState::retry_floors`]), whatever the earlier tries spent or a cancelled gate failed.
    pub fn rerun(&mut self, id: &str, key: NodeKey) -> Result<(), RuntimeError> {
        let index = self.live(id)?;
        if self.draining {
            return Err(RuntimeError::Draining);
        }
        if let Some((_, cost)) =
            cap_crossing(&self.runs[index].state(), self.limits.run_max_cost_usd)
        {
            return Err(RuntimeError::OverCap {
                run: id.to_string(),
                cost,
            });
        }
        // A retry step of a blocked step lets it go and reruns it from its start.
        if self.runs[index].state().blocked.contains_key(&key) {
            self.runs[index].append(Event::Unblocked {
                key: key.clone(),
                by: RETRY_STEP_BY.to_string(),
                answer: None,
                rerun: true,
            });
        }
        self.start(index, key, true);
        self.requeue(index);
        Ok(())
    }

    /// Continues run `id` on `definition`, revision `rev` of the run (`DefinitionReloaded`).
    pub fn reload_definition(
        &mut self,
        id: &str,
        definition: Definition,
        rev: u32,
    ) -> Result<(), RuntimeError> {
        let index = self.live(id)?;
        let run = &mut self.runs[index];
        run.definition = definition;
        run.append(Event::DefinitionReloaded { rev });
        Ok(())
    }

    /// Closes the open gate of `key` (`GateClosed`); the run continues at its next tick. Refused
    /// when no gate is open there (a second approval finds none), and for a built-in's start
    /// gate with an edit or a comment: its question is the exact text, so it is approved as is.
    pub fn close_gate(
        &mut self,
        id: &str,
        key: NodeKey,
        by: &str,
        edit: Option<Value>,
        comment: Option<String>,
    ) -> Result<(), RuntimeError> {
        let index = self.live(id)?;
        let state = self.runs[index].state();
        if !state.open_gates.contains_key(&key) {
            return Err(RuntimeError::NoGate(key));
        }
        if state.person_only_gates.contains(&key) && (edit.is_some() || comment.is_some()) {
            return Err(RuntimeError::StartGate(START_GATE_AS_IS.to_string()));
        }
        self.runs[index].append(Event::GateClosed {
            key,
            by: by.to_string(),
            edit,
            comment,
        });
        self.requeue(index);
        Ok(())
    }

    /// Cancels the start gate of `key`: the key fails with `GateCancelled`, which is never
    /// retried, as one try that never ran (`NodeStarted` with pid 0, then its `NodeFinished`).
    /// The start spends the gate. Refused when no start gate is open at `key`.
    pub fn cancel_gate(&mut self, id: &str, key: NodeKey) -> Result<(), RuntimeError> {
        let index = self.live(id)?;
        if !self.runs[index].state().person_only_gates.contains(&key) {
            return Err(RuntimeError::NoGate(key));
        }
        let run = &mut self.runs[index];
        let try_number = run.next_try(&key);
        let failure = Failure::new(
            FailureReason::GateCancelled,
            Some(key.clone()),
            "a person cancelled the step before it started",
        );
        run.append(Event::NodeStarted {
            key: key.clone(),
            try_number,
            pid: 0,
            pid_start_time: 0,
        });
        run.append(Event::NodeFinished {
            key,
            try_number,
            result: None,
            failure: Some(failure),
            cost_usd: 0.0,
            turns: None,
            elapsed_ms: 0,
            session_id: None,
            confinement_refusals: Vec::new(),
            tokens: None,
            stop: Default::default(),
        });
        self.requeue(index);
        Ok(())
    }

    /// Records a merge the engine made for run `id` itself, outside any join (the final merge
    /// of a definition with no merge node): `BranchMerged` with `join` and no branch. The
    /// scheduler matches merges to its joins by name, so it never counts this one.
    pub fn record_merge(&mut self, id: &str, join: &str, sha: String) -> Result<(), RuntimeError> {
        let index = self.live(id)?;
        self.runs[index].append(Event::BranchMerged {
            join: join.to_string(),
            branch: Vec::new(),
            sha,
        });
        Ok(())
    }

    /// Drops run `id` from the runtime, stopping its tries in flight first. Its log stays on
    /// disk. Whether it was loaded.
    pub fn remove(&mut self, id: &str) -> bool {
        let Some(index) = self.find(id) else {
            return false;
        };
        self.stop_in_flight(&[index]);
        self.forget(index);
        self.notify_drained();
        true
    }

    /// Drops run `index` from every list, and its binding from the runner.
    pub(super) fn forget(&mut self, index: usize) {
        // What the run asked for or holds in this process goes with it.
        self.release_run(index, true);
        let run = self.runs.remove(index);
        self.queue.retain(|queued| *queued != run.id);
        self.settling.retain(|settling| *settling != run.id);
        self.held_back.remove(&run.id);
        self.placement_released.remove(&run.id);
        self.start_gates.forget_run(&run.id);
        self.runner.unbind(&run.id);
        // A run dropped here (a restart, a handover) takes its grant with it.
        self.consents.forget(&run.id);
    }

    /// The definition run `id` runs now.
    pub fn definition(&self, id: &str) -> Option<&Definition> {
        self.find(id).map(|index| &self.runs[index].definition)
    }

    /// The keys of run `id` with a try in flight in this runtime.
    pub fn in_flight(&self, id: &str) -> Vec<NodeKey> {
        self.find(id)
            .map(|index| self.runs[index].in_flight.iter().cloned().collect())
            .unwrap_or_default()
    }

    /// Queues a held or parked run for a run slot again, after Kyle acted on it.
    pub(super) fn requeue(&mut self, index: usize) {
        let run = &mut self.runs[index];
        let state = run.state();
        if self.hold_success
            && (state.ending.is_some() || verifying_end(&state))
            && state.open_gates.is_empty()
            && !LiveRun::is_held(&state)
        {
            // A run waiting at its end while its graph edits land, or while its success end is
            // verified (a wait of its checks cleared, say), never executes again: what it waits
            // for is the engine's settlement, offered again here.
            run.status = Status::Held;
            if !self.settling.contains(&run.id) {
                self.settling.push(run.id.clone());
            }
            return;
        }
        if matches!(run.status, Status::Held | Status::Parked) {
            run.status = Status::Queued;
            let id = run.id.clone();
            if !self.queue.contains(&id) {
                self.queue.push_back(id);
            }
        }
    }

    /// Quit: stops every process of every run together (within 5 s) and appends `Interrupted`
    /// with every key in flight to each run that had one. Nothing starts afterwards.
    pub fn quit(&mut self) {
        self.quitting = true;
        self.interrupt_all();
        self.queue.clear();
    }

    /// Marks that the session of `key` in run `id` reported an outcome during its try. A second
    /// report for the key adds nothing. The try's end checks the mark when its node declares an
    /// `outcome_channel`.
    pub fn mark_reported(&mut self, id: &str, key: &NodeKey) -> Result<(), RuntimeError> {
        let index = self.live(id)?;
        self.runs[index].reported.insert(key.clone());
        Ok(())
    }

    pub(super) fn find(&self, id: &str) -> Option<usize> {
        self.runs.iter().position(|run| run.id == id)
    }

    pub(super) fn live(&self, id: &str) -> Result<usize, RuntimeError> {
        let index = self
            .find(id)
            .ok_or_else(|| RuntimeError::UnknownRun(id.to_string()))?;
        if self.runs[index].state().is_over() {
            return Err(RuntimeError::Over(id.to_string()));
        }
        Ok(index)
    }

    pub(super) fn hold(&mut self, index: usize) {
        let run = &mut self.runs[index];
        run.status = Status::Held;
        let id = run.id.clone();
        // An ended or cancelled run's grant ends with it: a retry step asks again.
        let state = run.state();
        let ended = state.cancelled || state.ended.is_some();
        if ended {
            self.consents.forget(&id);
        }
        self.queue.retain(|queued| *queued != id);
        self.held_back.remove(&id);
        // A run held for a person holds no step pools and waits for none; one that ended holds
        // nothing at all.
        self.release_run(index, ended);
    }

    /// Stops the tries in flight of the runs at `indices` with one [`Runner::stop`], so they share
    /// one grace period.
    pub(super) fn stop_in_flight(&mut self, indices: &[usize]) {
        for index in indices {
            self.stop_process(*index, false);
        }
        let mut tries = Vec::new();
        for index in indices {
            let run = &mut self.runs[*index];
            for key in std::mem::take(&mut run.in_flight) {
                tries.push(TryRef {
                    run: run.id.clone(),
                    key,
                });
            }
        }
        self.stop_tries(tries);
    }

    /// Stops the verification process of run `index`, if one runs, and appends `Interrupted`
    /// for its pseudo key, so the log no longer names it running. With `keep` (a drain) its
    /// request waits to start again; otherwise it is dropped with any request not started yet,
    /// and the check that asked is told it was stopped.
    pub(super) fn stop_process(&mut self, index: usize, keep: bool) {
        let key = NodeKey::verify_pre();
        let run = &mut self.runs[index];
        if run.in_flight.remove(&key) {
            run.append(Event::Interrupted {
                keys: vec![key.clone()],
            });
            if run.status == Status::Executing {
                run.status = Status::Held;
            }
            let running = run.process_running.take();
            if keep {
                run.process_pending = running;
            } else {
                run.process_stops += 1;
            }
            let id = run.id.clone();
            self.runner.stop(&[TryRef { run: id, key }]);
        } else if !keep && run.process_pending.take().is_some() {
            run.process_stops += 1;
        }
    }

    /// Stops `tries` (already taken out of their runs' `in_flight`): each built-in's through it,
    /// the rest with one [`Runner::stop`].
    pub(super) fn stop_tries(&mut self, tries: Vec<TryRef>) {
        for TryRef { run: id, key } in &tries {
            self.admission_finished(id, key);
        }
        let mut by_runner = Vec::new();
        let mut by_builtin: Vec<(Arc<dyn BuiltinNode>, Vec<(String, NodeKey)>)> = Vec::new();
        for TryRef { run: id, key } in tries {
            let builtin = self
                .find(&id)
                .and_then(|index| self.runs[index].builtins.remove(&key));
            match builtin {
                Some(builtin) => {
                    match by_builtin
                        .iter_mut()
                        .find(|(node, _)| Arc::ptr_eq(node, &builtin))
                    {
                        Some((_, tries)) => tries.push((id, key)),
                        None => by_builtin.push((builtin, vec![(id, key)])),
                    }
                }
                None => by_runner.push(TryRef { run: id, key }),
            }
        }
        for (builtin, tries) in by_builtin {
            builtin.stop(&tries);
        }
        if !by_runner.is_empty() {
            self.runner.stop(&by_runner);
        }
    }

    /// Tells each built-in which of its keys of `run` a crash or a quit left interrupted.
    pub(super) fn recover_builtins(&self, run: &LiveRun, state: &RunState) {
        let mut by_builtin: Vec<(Arc<dyn BuiltinNode>, Vec<NodeKey>)> = Vec::new();
        for key in state.interrupted.keys() {
            let Some(builtin) = self.builtins.for_key(&run.definition, key) else {
                continue;
            };
            match by_builtin
                .iter_mut()
                .find(|(node, _)| Arc::ptr_eq(node, &builtin))
            {
                Some((_, keys)) => keys.push(key.clone()),
                None => by_builtin.push((builtin, vec![key.clone()])),
            }
        }
        for (builtin, keys) in by_builtin {
            builtin.recover(&run.id, &keys);
        }
    }

    fn take_finishes(&mut self) -> bool {
        let mut changed = false;
        let mut finishes = self.runner.poll();
        let builtins = self.builtins.all();
        for builtin in &builtins {
            finishes.extend(builtin.poll());
        }
        // Taken after the finishes: a built-in records its events before its try's finish, so
        // every event of a finish taken here is taken too, and is appended before it.
        for builtin in &builtins {
            for (run, event) in builtin.take_events() {
                let Some(index) = self.find(&run) else {
                    log::warn!("workflows: an event of unknown run {run} was dropped: {event:?}");
                    continue;
                };
                self.runs[index].append(event);
                changed = true;
            }
        }
        for mut finish in finishes {
            let Some(index) = self.find(&finish.run) else {
                log::warn!("workflows: a try of unknown run {} finished", finish.run);
                continue;
            };
            let run = &mut self.runs[index];
            if !run.in_flight.remove(&finish.key) {
                // Stopped by a halt, a cancel or a join `any`: what it reports does not count.
                continue;
            }
            if finish.key.is_verify() {
                self.finish_process(index, finish);
                changed = true;
                continue;
            }
            run.builtins.remove(&finish.key);
            // Kept past the finish: the key may resume this session ([`RunState::resume_due`]),
            // whose agent will not report again. A fresh try clears it when it starts.
            let reported = run.reported.contains(&finish.key);
            if finish.outcome.is_ok()
                && !reported
                && run
                    .definition
                    .node(&finish.key.node)
                    .is_some_and(|node| node.outcome_channel.is_some())
            {
                finish.outcome = Err(Failure::new(
                    FailureReason::NoOutcomeReported,
                    Some(finish.key.clone()),
                    "",
                ));
            }
            if let Some(admission) = self.admission.as_mut() {
                admission.finished(&run.id, &finish.key);
            }
            self.finish_try(index, finish);
            changed = true;
        }
        changed
    }

    /// Records the end of a try of run `index` whose key is no longer in flight: a try whose
    /// result holds `graph_edits` fields is held while they land (a test-mode run refuses them,
    /// and without a sink they fail), any other is appended.
    pub(super) fn finish_try(&mut self, index: usize, mut finish: Finish) {
        let run = &self.runs[index];
        let fields = match &finish.outcome {
            Ok(value) => graph_edit_fields(&run.definition, &finish.key, value),
            Err(_) => Vec::new(),
        };
        if !fields.is_empty() {
            if self.run_test_mode(index) {
                let names: Vec<&str> = fields.iter().map(|(name, _)| name.as_str()).collect();
                let detail = format!(
                    "graph edits of {} not landed: a test-mode run lands nothing",
                    names.join(", ")
                );
                self.runs[index].append(Event::TestModeRefused {
                    key: finish.key.clone(),
                    what: test_mode::GRAPH_EDITS.to_string(),
                    detail: detail.clone(),
                });
                finish.outcome = Err(Failure::new(
                    FailureReason::GraphEditRefused,
                    Some(finish.key.clone()),
                    detail,
                ));
            } else if self.graph_edits {
                // Held before routing: the finish waits until every field landed.
                self.hold_for_graph_edits(index, finish, fields);
                return;
            } else {
                finish.outcome = Err(Failure::new(
                    FailureReason::GraphEditRefused,
                    Some(finish.key.clone()),
                    GRAPH_EDITS_OFF,
                ));
            }
        }
        self.append_finish(index, finish);
    }

    /// Halts each run whose finished tries cost at or above the cap: stops its tries, appends
    /// `CapReached` (naming the key whose finish crossed it) and then `Halted`. Runs after every
    /// finish of the tick is appended, so a run halts once however many tries ended together.
    fn check_caps(&mut self) -> bool {
        let Some(cap) = self.limits.run_max_cost_usd else {
            return false;
        };
        let mut changed = false;
        for index in 0..self.runs.len() {
            let state = self.runs[index].state();
            if state.halted || state.is_over() || state.ended.is_some() {
                continue;
            }
            let Some((key, cost)) = cap_crossing(&state, Some(cap)) else {
                continue;
            };
            self.stop_in_flight(&[index]);
            let run = &mut self.runs[index];
            run.append(Event::CapReached {
                cap_usd: cap,
                cost_usd: cost,
                key,
            });
            run.append(Event::Halted);
            self.hold(index);
            changed = true;
        }
        changed
    }

    /// Stops every process of every run together (within 5 s) and appends `Interrupted` with the
    /// keys in flight to each run that had one, which then waits for a resume. Unlike
    /// [`Runtime::quit`] later starts still work (workflows were turned off, not the app). Whether
    /// any run was interrupted.
    pub fn interrupt_all(&mut self) -> bool {
        let indices: Vec<usize> = (0..self.runs.len()).collect();
        self.interrupt_indices(indices)
    }

    /// [`Self::interrupt_all`] for the runs `ids` only: their processes stop and each with a
    /// key in flight gets `Interrupted` and is held. The others keep running.
    ///
    /// A run whose verification process this stops for good is offered for settling again (its
    /// phase runs again from its start), unless the app quits.
    pub fn interrupt_runs(&mut self, ids: &[String]) -> bool {
        let indices: Vec<usize> = ids.iter().filter_map(|id| self.find(id)).collect();
        let verifying: Vec<usize> = indices
            .iter()
            .copied()
            .filter(|index| {
                let run = &self.runs[*index];
                run.in_flight.contains(&NodeKey::verify_pre()) || run.process_pending.is_some()
            })
            .collect();
        let changed = self.interrupt_indices(indices);
        if !self.quitting {
            for index in verifying {
                if self.wants_settling(&self.runs[index].id.clone()) {
                    self.requeue(index);
                }
            }
        }
        changed
    }

    /// Whether run `id` is held at its success end for the engine's settlement: its end's
    /// landing or verification is under way, and nothing else holds it (no gate, wait, halt or
    /// end).
    pub fn wants_settling(&self, id: &str) -> bool {
        self.find(id).is_some_and(|index| {
            let state = self.runs[index].state();
            self.hold_success
                && (state.ending.is_some() || verifying_end(&state))
                && state.open_gates.is_empty()
                && !LiveRun::is_held(&state)
        })
    }

    fn interrupt_indices(&mut self, indices: Vec<usize>) -> bool {
        self.stop_in_flight(&indices);
        let mut changed = false;
        for index in indices {
            let state = self.runs[index].state();
            // A key placed elsewhere still runs there: it is not interrupted.
            let keys = local_running(&state);
            if keys.is_empty() || state.halted || state.is_over() || state.ending.is_some() {
                // Its waiting keys drop their requests; the scheduler offers them again.
                if !self.runs[index].pool_waiting.is_empty() {
                    self.release_run(index, false);
                }
                continue;
            }
            self.drop_landings(index);
            self.runs[index].append(Event::Interrupted { keys });
            self.hold(index);
            changed = true;
        }
        self.notify_drained();
        changed
    }

    /// Moves queued runs to executing, oldest first: a hand-started run while run slots are free,
    /// a lane's or a landing check's run always; a run held back waits. Appends `Queued` to each
    /// run left waiting that does not have it yet.
    fn admit_queued(&mut self) -> bool {
        let mut changed = false;
        let mut executing = self.hand_started_executing();
        let mut position = 0;
        while position < self.queue.len() {
            let id = &self.queue[position];
            let Some(index) = self.find(id) else {
                self.queue.remove(position);
                continue;
            };
            if self.held_back.contains(id) {
                position += 1;
                continue;
            }
            let counted = self.runs[index].started_by.counts_toward_run_limit();
            if counted && !self.limits.admits_run(executing) {
                position += 1;
                continue;
            }
            self.queue.remove(position);
            self.runs[index].status = Status::Executing;
            if counted {
                executing += 1;
            }
            changed = true;
        }
        for id in &self.queue {
            // A parked run queued again has already started; `Queued` marks only a run that
            // waits to begin.
            if let Some(run) = self.runs.iter_mut().find(|run| &run.id == id)
                && !run.state().queued
                && !run.has_begun()
            {
                run.append(Event::Queued);
                changed = true;
            }
        }
        changed
    }

    /// Closes every open start gate whose built-in says it no longer needs a person (a channel
    /// was allowed since it asked), so the key starts as if it had never asked. A run waiting on
    /// such a gate is parked; once the gate is closed it has work again and [`Self::wake_parked`]
    /// queues it.
    fn lift_start_gates(&mut self) -> bool {
        let mut changed = false;
        for index in 0..self.runs.len() {
            if !matches!(self.runs[index].status, Status::Executing | Status::Parked) {
                continue;
            }
            let state = self.runs[index].state();
            let run = &self.runs[index];
            // As the start gives them: the runner's mode and the run's word on going unsandboxed.
            let mode = self.runner.unsandboxed_mode(&run.id);
            let grant = self.sandbox_grant(&run.id);
            let permit = run.binding.as_ref().map_or(Permit::Refuse, |binding| {
                crate::dispatch_program::program_permit(&binding.setup.facts, mode, grant.as_ref())
            });
            let lifted: Vec<NodeKey> = state
                .person_only_gates
                .iter()
                .filter(|key| state.open_gates.contains_key(*key))
                .filter(|key| {
                    self.builtins
                        .for_key(&run.definition, key)
                        .is_some_and(|builtin| {
                            builtin.start_gate_lifted(&BuiltinStart {
                                run: &run.id,
                                definition: &run.definition,
                                state: &state,
                                key,
                                try_number: run.next_try(key),
                                binding: run.binding.as_ref(),
                                facts: run.facts(),
                                permit: permit.clone(),
                                mode,
                                unattended_approvals: self
                                    .gate_rules
                                    .as_ref()
                                    .is_some_and(|source| source.unattended(&run.id).is_some()),
                            })
                        })
                })
                .cloned()
                .collect();
            for key in lifted {
                self.runs[index].append(Event::GateClosed {
                    key,
                    by: BY_LIFTED.to_string(),
                    edit: None,
                    comment: None,
                });
                changed = true;
            }
        }
        changed
    }

    /// Queues each parked run that has work again (the scheduler gives it a command), so it waits
    /// for a run slot behind the runs already queued; drops a parked run that became held.
    fn wake_parked(&mut self) -> bool {
        let mut changed = false;
        for index in 0..self.runs.len() {
            if self.runs[index].status != Status::Parked {
                continue;
            }
            let state = self.runs[index].state();
            if self.run_held(index, &state) {
                self.hold(index);
                changed = true;
                continue;
            }
            if self.has_work(index, &state) {
                let run = &mut self.runs[index];
                run.status = Status::Queued;
                self.queue.push_back(run.id.clone());
                changed = true;
            }
        }
        changed
    }

    /// Whether parked run `index` can do something now: a command other than a start of a key
    /// still waiting for its admission, or a start that has a session slot. A key waiting for its
    /// admission is asked again here, so a grant wakes the run.
    fn has_work(&mut self, index: usize, state: &RunState) -> bool {
        // A run given back does nothing more until its cancel ends it.
        if self.given_back.contains_key(&self.runs[index].id) {
            return false;
        }
        if !self.draining {
            let forced: Vec<NodeKey> = self.runs[index]
                .pool_waiting
                .iter()
                .filter(|(_, wait)| wait.forced)
                .map(|(key, _)| key.clone())
                .collect();
            for key in forced {
                if self.gate_pending(index, &key) {
                    continue;
                }
                if !matches!(self.admit(index, &key), Admission::Wait(_)) {
                    return true;
                }
            }
        }
        let free = self.limits.free_sessions(self.sessions_in_flight());
        for command in self.commands(index, state) {
            // A spread that waits for its placement has nothing to do until the next tick.
            if let Command::Spread { fan, .. } = &command
                && self
                    .spread_waits
                    .contains(&(self.runs[index].id.clone(), fan.clone()))
            {
                continue;
            }
            let Command::Start(key) = command else {
                return true;
            };
            if holds_session(&self.runs[index].definition, &key)
                && !self.runs[index].scripts.contains_key(&key.node)
                && free == 0
            {
                continue;
            }
            // A key whose start gates have not answered yet has nothing to do until they do.
            if self.gate_pending(index, &key) {
                continue;
            }
            if !self.runs[index].pool_waiting.contains_key(&key)
                || !matches!(self.admit(index, &key), Admission::Wait(_))
            {
                return true;
            }
        }
        false
    }

    /// Drops the waits of run `index` the scheduler no longer offers (another branch failed, a
    /// join `any` took another branch, the run paused, a drain), telling the admission. A wait
    /// started by a resume or a retry step stays: the runtime asks it itself.
    fn drop_stale_waits(&mut self, index: usize, state: &RunState) {
        if self.runs[index].pool_waiting.is_empty() {
            return;
        }
        let ready: BTreeSet<NodeKey> = if self.draining || state.paused {
            BTreeSet::new()
        } else {
            let plan =
                scheduler::plan(&self.runs[index].definition, state, &self.limits_for(index));
            if plan.failure().is_some() {
                BTreeSet::new()
            } else {
                plan.ready.into_iter().collect()
            }
        };
        let stale: Vec<NodeKey> = self.runs[index]
            .pool_waiting
            .iter()
            .filter(|(key, wait)| !wait.forced && !ready.contains(*key))
            .map(|(key, _)| key.clone())
            .collect();
        for key in stale {
            self.runs[index].pool_waiting.remove(&key);
            let id = self.runs[index].id.clone();
            self.admission_finished(&id, &key);
        }
    }

    /// Asks again the keys a resume or a retry step started that wait for their admission;
    /// whether any of them started (or failed).
    fn start_forced(&mut self, index: usize) -> bool {
        if self.draining {
            return false;
        }
        let forced: Vec<NodeKey> = self.runs[index]
            .pool_waiting
            .iter()
            .filter(|(_, wait)| wait.forced)
            .map(|(key, _)| key.clone())
            .collect();
        let mut started = false;
        for key in forced {
            started |= self.start(index, key, true);
        }
        started
    }

    /// Carries out one [`scheduler::step`] for each executing run, in start order, after taking
    /// the placement's news ([`Self::take_fan_news`]). A run with nothing running and nothing to
    /// do now (its only work waits for an admission or runs elsewhere) is parked and frees its
    /// slot.
    fn step_runs(&mut self, freeze: &mut fan_placement::Freeze) -> bool {
        self.adopt_placed();
        let mut changed = self.take_fan_news();
        changed |= self.take_adopted();
        self.release_ended_placements();
        for index in 0..self.runs.len() {
            // A run executing only for a verification process of its success end gets no
            // command: what it waits for is its checks.
            if self.runs[index].status != Status::Executing
                || self.runs[index].process_running.is_some()
            {
                continue;
            }
            let state = self.runs[index].state();
            if self.run_held(index, &state) {
                self.hold(index);
                changed = true;
                continue;
            }
            self.drop_stale_waits(index, &state);
            // A run given back starts nothing and gets no command (its keys in flight still
            // finish) until its cancel ends it.
            let given_back = self.given_back.contains_key(&self.runs[index].id);
            let mut stepped = !given_back && self.start_forced(index);
            let state = if stepped {
                self.runs[index].state()
            } else {
                state
            };
            let commands = if given_back || self.run_held(index, &state) {
                Vec::new()
            } else {
                self.commands(index, &state)
            };
            // The scheduler had room for the waiting keys too; no more than the free slots start.
            let mut free = self.limits.free_sessions(self.sessions_in_flight());
            let mut held = false;
            for command in commands {
                if held {
                    // Held only on the sandbox ask, the step's other starts still go ahead, so
                    // keys that need the same answer join the one ask; anything else waits.
                    let state = self.runs[index].state();
                    if !(LiveRun::held_on_ask_only(&state) && matches!(command, Command::Start(_)))
                    {
                        break;
                    }
                }
                let session = match &command {
                    Command::Start(key) => (holds_session(&self.runs[index].definition, key)
                        && !self.runs[index].scripts.contains_key(&key.node))
                    .then(|| key.clone()),
                    _ => None,
                };
                if session.is_some() && free == 0 {
                    continue;
                }
                let (go_on, did) = self.apply(index, command, freeze);
                stepped |= did;
                if let Some(key) = session
                    && self.runs[index].in_flight.contains(&key)
                {
                    free = free.saturating_sub(1);
                }
                if !go_on {
                    // A merge failed: the rest of this step (more merges, starts) was planned
                    // before it, so it is dropped; the next round asks the scheduler again.
                    break;
                }
                held = self.run_held(index, &self.runs[index].state());
            }
            if self.run_held(index, &self.runs[index].state()) {
                self.hold(index);
                stepped = true;
            } else if !stepped && self.runs[index].idle(&self.runs[index].state()) {
                self.runs[index].status = Status::Parked;
                stepped = true;
            }
            changed |= stepped;
        }
        changed
    }
}

#[cfg(test)]
#[path = "step_tests.rs"]
mod tests;
