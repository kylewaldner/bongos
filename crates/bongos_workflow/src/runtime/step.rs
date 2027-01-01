use super::*;

/// Step loop, commands and stops: one pass of the run loop, halting, pausing, resuming and
/// cancelling runs, removing them, and stopping the tries in flight.
impl<R: Runner> Runtime<R> {
    /// One pass of the run loop: appends the tries that ended, admits queued runs while run slots
    /// are free, and carries out what [`scheduler::step`] gives each executing run, until nothing
    /// changes. Whether anything changed. With no app to freeze in, a fan with a node running a
    /// detached built-in stays here ([`fan_placement::freeze_without_app`]).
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
        self.stop_tries(vec![(id.to_string(), key.clone())]);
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
                tries.push((run.id.clone(), key));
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
            self.runner.stop(&[(id, key)]);
        } else if !keep && run.process_pending.take().is_some() {
            run.process_stops += 1;
        }
    }

    /// Stops `tries` (already taken out of their runs' `in_flight`): each built-in's through it,
    /// the rest with one [`Runner::stop`].
    pub(super) fn stop_tries(&mut self, tries: Vec<(String, NodeKey)>) {
        for (id, key) in &tries {
            self.admission_finished(id, key);
        }
        let mut by_runner = Vec::new();
        let mut by_builtin: Vec<(Arc<dyn BuiltinNode>, Vec<(String, NodeKey)>)> = Vec::new();
        for (id, key) in tries {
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
                None => by_runner.push((id, key)),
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
}
