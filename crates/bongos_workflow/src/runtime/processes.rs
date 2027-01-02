use super::*;

/// Verification of a success end (feature 53, D11): the engine's checks of a run held at its
/// succeeded end record their markers here (`Verifying`, `Verified`, `Advancing`), and a check
/// runs its processes through the runner under [`NodeKey::verify_pre`]. While such a process
/// runs, the run is `Executing` and counts against `max_concurrent_runs` (it holds no session
/// slot, unless it is the judge's agent, and gets no command); a drain stops it and starts it
/// again afterwards, a halt, cancel or
/// quit stops it for good, and a crash leaves it to the orphan kill at the next load. A run that
/// waits on its checks with no process holds no slot.
impl<R: Runner> Runtime<R> {
    /// Asks for `request` to run as run `id`'s verification process; it starts at the next tick
    /// once a run slot is free and no drain is in force. The receiver answers how it ended, or
    /// is dropped when the process was stopped for good (see [`Self::process_stops`]). Refused
    /// when the run is over or already has a process asked for or running.
    pub fn request_process(
        &mut self,
        id: &str,
        request: ProcessRequest,
    ) -> Result<oneshot::Receiver<Result<ProcessOutput, Failure>>, RuntimeError> {
        let index = self.live(id)?;
        if self.quitting {
            return Err(RuntimeError::Io("the app is quitting".to_string()));
        }
        let run = &mut self.runs[index];
        if run.process_pending.is_some() || run.process_running.is_some() {
            return Err(RuntimeError::Io(format!(
                "run {id} runs a verification process already"
            )));
        }
        let (reply, receiver) = oneshot::channel();
        run.process_pending = Some(PendingProcess { request, reply });
        Ok(receiver)
    }

    /// How many times a verification process of run `id` was stopped for good: a check that
    /// began before the last stop has no verdict to give. 0 for a run not loaded.
    pub fn process_stops(&self, id: &str) -> u32 {
        self.find(id)
            .map_or(0, |index| self.runs[index].process_stops)
    }

    /// Whether [`Runtime::quit`] ran: nothing of a run is settled after it.
    pub fn is_quitting(&self) -> bool {
        self.quitting
    }

    /// Starts the verification processes asked for, oldest run first, while run slots are free
    /// (a run that does not count toward the limit starts at once). None while draining.
    pub(super) fn start_processes(&mut self) -> bool {
        if self.quitting || self.draining {
            return false;
        }
        let mut executing = self.hand_started_executing();
        let mut changed = false;
        for index in 0..self.runs.len() {
            let Some(session) = self.runs[index]
                .process_pending
                .as_ref()
                .map(|pending| pending.request.session)
            else {
                continue;
            };
            let counted = self.runs[index].started_by.counts_toward_run_limit();
            if counted && !self.limits.admits_run(executing) {
                continue;
            }
            // An agent's process (the judge) takes a session slot like an agent node's try.
            if session && self.limits.free_sessions(self.sessions_in_flight()) == 0 {
                continue;
            }
            let Some(pending) = self.runs[index].process_pending.take() else {
                continue;
            };
            let key = NodeKey::verify_pre();
            let try_number = self.runs[index].next_try(&key);
            let id = self.runs[index].id.clone();
            changed = true;
            match self
                .runner
                .start_process(&id, &key, try_number, &pending.request)
            {
                Ok(record) => {
                    let run = &mut self.runs[index];
                    run.append(Event::NodeStarted {
                        key: key.clone(),
                        try_number,
                        pid: record.pid,
                        pid_start_time: record.start_time,
                    });
                    run.in_flight.insert(key);
                    run.process_running = Some(pending);
                    run.status = Status::Executing;
                    if counted {
                        executing += 1;
                    }
                }
                Err(failure) => {
                    pending.reply.send(Err(failure)).ok();
                }
            }
        }
        changed
    }

    /// Appends the finish of run `index`'s verification process and answers the check that
    /// asked for it. The run gives its slot back.
    pub(super) fn finish_process(&mut self, index: usize, finish: Finish) {
        let run = &mut self.runs[index];
        let (result, failure) = match &finish.outcome {
            Ok(value) => (Some(value.clone()), None),
            Err(failure) => (None, Some(failure.clone())),
        };
        run.append(Event::NodeFinished {
            key: finish.key.clone(),
            try_number: finish.try_number,
            result,
            failure,
            cost_usd: finish.cost_usd,
            turns: None,
            elapsed_ms: finish.elapsed_ms,
            session_id: None,
            confinement_refusals: Vec::new(),
            tokens: None,
            stop: Default::default(),
        });
        if run.status == Status::Executing {
            run.status = Status::Held;
        }
        if let Some(pending) = run.process_running.take() {
            let key = finish.key;
            let answer = finish.outcome.and_then(|value| {
                serde_json::from_value::<ProcessOutput>(value).map_err(|error| {
                    Failure::new(
                        FailureReason::ProgramResultInvalid,
                        Some(key),
                        error.to_string(),
                    )
                })
            });
            pending.reply.send(answer).ok();
        }
    }

    /// Appends one marker of the verification of run `id`'s success end: `Verifying`,
    /// `Verified` or `Advancing`. Refused for any other event, when the run is over or held (a
    /// halt, a wait, an end), and when the event cannot be written, so a marker the caller acts
    /// on is on disk first.
    pub fn record_end_marker(&mut self, id: &str, event: Event) -> Result<(), RuntimeError> {
        if !matches!(
            event,
            Event::Verifying { .. } | Event::Verified { .. } | Event::Advancing { .. }
        ) {
            return Err(RuntimeError::Io(format!(
                "not a marker of a success end: {event:?}"
            )));
        }
        let index = self.live(id)?;
        let state = self.runs[index].state();
        if LiveRun::is_held(&state) {
            return Err(RuntimeError::Io(format!(
                "run {id} is not waiting at its success end"
            )));
        }
        self.runs[index].try_append(event).map_err(|error| {
            RuntimeError::Io(format!("could not record the end of run {id}: {error}"))
        })
    }

    /// Appends what the judge of run `id`'s success end said (`Judged`), refused like
    /// [`Self::record_end_marker`]. A `halt` halts the run: it is held for a person, and the
    /// event alone keeps it halted at a reload, so nothing of its end runs again.
    pub fn record_judged(
        &mut self,
        id: &str,
        verdict: JudgeVerdict,
        why: String,
    ) -> Result<(), RuntimeError> {
        let index = self.live(id)?;
        let state = self.runs[index].state();
        if LiveRun::is_held(&state) {
            return Err(RuntimeError::Io(format!(
                "run {id} is not waiting at its success end"
            )));
        }
        self.runs[index]
            .try_append(Event::Judged { verdict, why })
            .map_err(|error| {
                RuntimeError::Io(format!("could not record the judge of run {id}: {error}"))
            })?;
        if verdict == JudgeVerdict::Halt {
            self.stop_in_flight(&[index]);
            self.hold(index);
            self.notify_drained();
        }
        Ok(())
    }

    /// Appends `StartFingerprint { digest }` to run `id`, once per attempt: what its success end
    /// is compared with. Whether it was written now (not when the attempt has one already).
    pub fn record_start_fingerprint(
        &mut self,
        id: &str,
        digest: String,
    ) -> Result<bool, RuntimeError> {
        let index = self.live(id)?;
        if self.runs[index].state().start_fingerprint.is_some() {
            return Ok(false);
        }
        self.runs[index]
            .try_append(Event::StartFingerprint { digest })
            .map_err(|error| {
                RuntimeError::Io(format!("could not record the start of run {id}: {error}"))
            })?;
        Ok(true)
    }
}

impl<R: Runner> Runtime<R> {
    /// Loads a run after a relaunch; [`Runtime::load_all`] with one run.
    #[cfg(any(test, feature = "test-support"))]
    pub fn load(&mut self, spec: RunSpec) -> Result<Vec<(NodeKey, OrphanOutcome)>, RuntimeError> {
        self.load_all(vec![spec])?
            .pop()
            .unwrap_or_else(|| Ok(Vec::new()))
    }

    /// Loads runs after a relaunch. First every process the logs record as running (or
    /// interrupted with a process) is stopped when its pid is alive with the recorded start time,
    /// all runs' processes together in one shared grace period; a pid with another start time is
    /// a different process and is left alone. Then a run with a started key and no finish is
    /// marked interrupted with every such key. An interrupted, halted, ended or cancelled run gets
    /// no command until Kyle acts; any other run (queued, at a gate, with a sleeping poll) waits
    /// for a run slot like a new one. Nothing starts here. A duplicate id loads none of them. A log
    /// that cannot be opened is logged and skips only that run. Returns one entry per spec, in
    /// `specs` order: the run's orphan outcomes, or the error that kept it from loading.
    pub fn load_all(
        &mut self,
        specs: Vec<RunSpec>,
    ) -> Result<Vec<Result<Vec<(NodeKey, OrphanOutcome)>, RuntimeError>>, RuntimeError> {
        let mut runs: Vec<LiveRun> = Vec::with_capacity(specs.len());
        // Per spec: the failed open's error, or `None` for a run that opened (in `runs` order).
        let mut failures: Vec<Option<RuntimeError>> = Vec::with_capacity(specs.len());
        for spec in specs {
            if self.find(&spec.id).is_some() || runs.iter().any(|run| run.id == spec.id) {
                return Err(RuntimeError::Duplicate(spec.id));
            }
            let id = spec.id.clone();
            match open_run(spec) {
                Ok(run) => {
                    runs.push(run);
                    failures.push(None);
                }
                Err(error) => {
                    log::error!("workflows: run {id} not loaded: {error}");
                    failures.push(Some(error));
                }
            }
        }
        let mut keys: Vec<Vec<NodeKey>> = Vec::with_capacity(runs.len());
        let mut records: Vec<ProcessRecord> = Vec::new();
        for run in &runs {
            let state = run.state();
            let (run_keys, run_records): (Vec<NodeKey>, Vec<ProcessRecord>) =
                state
                    .running
                    .iter()
                    // A key placed elsewhere has no process here.
                    .filter(|(key, _)| !state.placed.contains_key(*key))
                    .chain(state.interrupted.iter().filter_map(|(key, running)| {
                        running.as_ref().map(|running| (key, running))
                    }))
                    .map(|(key, running)| (key.clone(), process_record(running)))
                    // A verification process a crash left behind is killed like a node's.
                    .chain(
                        state
                            .verify_running
                            .as_ref()
                            .map(|running| (NodeKey::verify_pre(), process_record(running))),
                    )
                    .unzip();
            keys.push(run_keys);
            records.extend(run_records);
        }
        let mut outcomes = kill_orphans(&records).into_iter();
        let mut orphans = Vec::with_capacity(runs.len());
        for (mut run, run_keys) in runs.into_iter().zip(keys) {
            orphans.push(
                run_keys
                    .into_iter()
                    .zip(outcomes.by_ref())
                    .collect::<Vec<_>>(),
            );
            let state = run.state();
            // A key placed elsewhere still runs there: it is not interrupted.
            let interrupted = local_running(&state);
            if !interrupted.is_empty() && !state.halted && !state.is_over() {
                run.append(Event::Interrupted { keys: interrupted });
            }
            if state.verify_running.is_some() && !state.is_over() {
                // Its phase runs again from its start; the process itself was stopped above.
                run.append(Event::Interrupted {
                    keys: vec![NodeKey::verify_pre()],
                });
            }
            let state = run.state();
            if state.post_passed && state.ended.is_none() && !state.cancelled {
                // Every check passed and only the end was missing: it ends succeeded, and
                // nothing of its settlement runs again.
                run.append(Event::Ended {
                    state: record::EndState::Succeeded,
                    failure: None,
                    note: None,
                });
            }
            let state = run.state();
            // Replay never grants: a run loaded from disk starts with no grant, so a key its
            // log released from an ask asks again.
            self.consents.forget(&run.id);
            self.recover_builtins(&run, &state);
            if LiveRun::is_held(&state) {
                // An uncleared wait of the whole run raised by its checks wins over their
                // markers: the phase runs again only once the wait clears ([`Self::requeue`]).
                run.status = Status::Held;
            } else if self.hold_success
                && (state.ending.is_some() || verifying_end(&state))
                && state.open_gates.is_empty()
            {
                // Waiting at its success end while its graph edits land or its checks run: never
                // queued, so it never executes again; the engine re-enters the landing or the
                // phase its markers name as it settles the run.
                run.status = Status::Held;
                if !self.settling.contains(&run.id) {
                    self.settling.push(run.id.clone());
                }
            } else {
                run.status = Status::Queued;
                self.queue.push_back(run.id.clone());
            }
            if !state.placed.is_empty() {
                self.to_adopt.push(run.id.clone());
            }
            self.runs.push(run);
        }
        let mut orphans = orphans.into_iter();
        Ok(failures
            .into_iter()
            .map(|failure| match failure {
                Some(error) => Err(error),
                None => Ok(orphans.next().unwrap_or_default()),
            })
            .collect())
    }
}

#[cfg(test)]
#[path = "processes_tests.rs"]
mod tests;
