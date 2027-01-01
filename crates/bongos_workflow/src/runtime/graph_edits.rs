use super::*;

/// Graph edits (feature 52, D4): a try that returns `graph_edits` fields is held at its end while
/// the engine lands each field through the sink, then finished or failed by the receipt.
impl<R: Runner> Runtime<R> {
    /// Whether a graph edit sink is set: without one a try returning a `graph_edits` field fails
    /// [`GRAPH_EDITS_OFF`]. The engine sets it before every tick.
    pub fn set_graph_edits(&mut self, on: bool) {
        self.graph_edits = on;
    }

    /// The graph edit fields of held tries since the last call, in order: one per held key at a
    /// time, the next once the one before it landed.
    pub fn take_graph_edit_submissions(&mut self) -> Vec<GraphEditSubmission> {
        std::mem::take(&mut self.graph_submissions)
    }

    /// The keys of run `id` whose graph edits are landing.
    pub fn landing_graph_edits(&self, id: &str) -> Vec<NodeKey> {
        self.find(id)
            .map(|index| self.runs[index].landing.keys().cloned().collect())
            .unwrap_or_default()
    }

    /// Records that the change of a field of held key `key` is made, before its landing is asked
    /// for (`GraphEditsSubmitted`). `Ok(true)` when recorded now, `Ok(false)` when the record had
    /// it already; `Err` with the cause for a key no longer held (or a change whose landing ended)
    /// and for a write that failed, so the sink does not land a change the record does not name.
    pub fn graph_edits_submitted(
        &mut self,
        id: &str,
        key: &NodeKey,
        project: &str,
        change_id: &str,
    ) -> Result<bool, String> {
        let not_held = || format!("{key} no longer lands graph edits");
        let index = self.find(id).ok_or_else(not_held)?;
        let held = self.runs[index]
            .landing
            .get(key)
            .is_some_and(|landing| !landing.ended.contains(change_id));
        if !held {
            return Err(not_held());
        }
        let change = (project.to_string(), change_id.to_string());
        if self.submitted_since_finish(index, key, &change) {
            return Ok(false);
        }
        self.runs[index]
            .try_append(Event::GraphEditsSubmitted {
                key: key.clone(),
                project: change.0,
                change_id: change.1,
            })
            .map_err(|error| format!("recording the submission of change {change_id}: {error}"))?;
        Ok(true)
    }

    /// Whether the record of run `index` names `change` as submitted for `key` since its last
    /// finish.
    fn submitted_since_finish(
        &self,
        index: usize,
        key: &NodeKey,
        change: &(String, String),
    ) -> bool {
        self.runs[index]
            .state()
            .graph_edits_since_finish
            .get(key)
            .is_some_and(|submitted| submitted.contains(change))
    }

    /// Ends the landing of the current field of held key `key` with `receipt`. Landed: appends
    /// `GraphEditsLanded`, then submits the next field, or appends the try's finish once none is
    /// left. Refused: the try fails `GraphEditRefused` with the cause, and the fields after it are
    /// not submitted. Either way the run is queued to go on. Whether the key was held.
    pub fn graph_edits_ended(
        &mut self,
        id: &str,
        key: &NodeKey,
        receipt: GraphEditReceipt,
    ) -> bool {
        let Some(index) = self.find(id) else {
            return false;
        };
        let Some(mut landing) = self.runs[index].landing.remove(key) else {
            return false;
        };
        match receipt {
            GraphEditReceipt::Landed {
                project,
                change_id,
                commit,
                created,
            } => {
                self.graph_edits_submitted_for(index, key, &project, &change_id);
                landing.ended.insert(change_id.clone());
                self.runs[index].append(Event::GraphEditsLanded {
                    key: key.clone(),
                    project,
                    change_id,
                    commit,
                    created,
                });
                if let Some((field, batch)) = landing.rest.pop_front() {
                    let submission = self.submission(index, key, field, batch, &landing);
                    landing.current = Some(submission.batch.clone());
                    self.graph_submissions.push(submission);
                    self.runs[index].landing.insert(key.clone(), landing);
                    return true;
                }
                self.append_finish(index, landing.finish);
            }
            GraphEditReceipt::Staged {
                project: _,
                created,
            } => {
                self.runs[index].append(Event::GraphEditsStaged {
                    key: key.clone(),
                    try_number: landing.finish.try_number,
                    created: created.clone(),
                });
                if let Some((field, batch)) = landing.rest.pop_front() {
                    // The field just staged comes before the next one.
                    if let Some(done) = landing.current.take() {
                        landing.staged.push(done);
                    }
                    landing.staged_created.extend(created);
                    let submission = self.submission(index, key, field, batch, &landing);
                    landing.current = Some(submission.batch.clone());
                    self.graph_submissions.push(submission);
                    self.runs[index].landing.insert(key.clone(), landing);
                    return true;
                }
                self.append_finish(index, landing.finish);
            }
            GraphEditReceipt::Refused { change, cause } => {
                if let Some(change) = change {
                    self.graph_edits_submitted_for(index, key, &change.project, &change.change_id);
                }
                let failure = Failure::new(
                    FailureReason::GraphEditRefused,
                    Some(key.clone()),
                    refused_detail(&cause),
                );
                let finish = Finish {
                    outcome: Err(failure),
                    ..landing.finish
                };
                self.append_finish(index, finish);
            }
        }
        if !self.runs[index].state().is_over() {
            self.requeue(index);
        }
        true
    }

    /// `GraphEditsSubmitted` for a change the receipt names, when it was not recorded yet.
    fn graph_edits_submitted_for(
        &mut self,
        index: usize,
        key: &NodeKey,
        project: &str,
        change_id: &str,
    ) {
        let change = (project.to_string(), change_id.to_string());
        if !self.submitted_since_finish(index, key, &change) {
            self.runs[index].append(Event::GraphEditsSubmitted {
                key: key.clone(),
                project: change.0,
                change_id: change.1,
            });
        }
    }

    /// Holds the try `finish` of run `index` while `fields` land, and submits the first.
    pub(super) fn hold_for_graph_edits(
        &mut self,
        index: usize,
        finish: Finish,
        fields: Vec<(String, Value)>,
    ) {
        let mut rest: VecDeque<(String, Value)> = fields.into();
        let Some((field, batch)) = rest.pop_front() else {
            return;
        };
        let key = finish.key.clone();
        let mut landing = Landing {
            finish,
            rest,
            ended: BTreeSet::new(),
            staged: Vec::new(),
            staged_created: BTreeMap::new(),
            current: None,
        };
        let submission = self.submission(index, &key, field, batch, &landing);
        landing.current = Some(submission.batch.clone());
        self.graph_submissions.push(submission);
        self.runs[index].landing.insert(key, landing);
    }

    /// The submission of `field` of held key `key`: the refs of the run's other nodes, and the
    /// batches staged before it for the run's end (the other keys' latest tries, then the earlier
    /// fields of this try) with the ids those fields' creates got. Whether a run stages is the
    /// engine's word (`lands_at_end` of its definition and record), told by the receipts: a run
    /// that lands per step stages nothing, so it gets no earlier batch.
    fn submission(
        &self,
        index: usize,
        key: &NodeKey,
        field: String,
        batch: Value,
        landing: &Landing,
    ) -> GraphEditSubmission {
        let run = &self.runs[index];
        let state = run.state();
        let mut refs = refs_of_others(&state, &key.node);
        let (mut earlier, mut earlier_nodes): (Vec<Value>, Vec<String>) =
            run_end_batches(&run.definition, &state)
                .into_iter()
                .filter(|staged| staged.key != *key)
                .map(|staged| (staged.batch, staged.key.node))
                .unzip();
        earlier.extend(landing.staged.iter().cloned());
        earlier_nodes.extend(landing.staged.iter().map(|_| key.node.clone()));
        refs.extend(landing.staged_created.clone());
        GraphEditSubmission {
            run: run.id.clone(),
            key: key.clone(),
            field,
            batch,
            refs,
            earlier,
            earlier_nodes,
        }
    }

    /// Appends `NodeFinished` for `finish` of run `index`; then, for a try that stopped at its
    /// runner's usage limit, `UsageLimited` with the session it stopped in, and for a try whose
    /// resumed session was lost, `SessionLost`.
    pub(super) fn append_finish(&mut self, index: usize, finish: Finish) {
        self.append_finish_with(index, finish, StopOptions::default());
    }

    /// [`Self::append_finish`] for a try stopped from outside: `stop` is recorded on its
    /// `NodeFinished`.
    pub(super) fn append_finish_with(
        &mut self,
        index: usize,
        mut finish: Finish,
        stop: StopOptions,
    ) {
        let id = self.runs[index].id.clone();
        // Only an agent step runs under the tool-call policy (a program's try directory has a
        // `policy.json` of its own, the sandbox's). A try placed elsewhere ran under that
        // place's policy: nothing of it is here to read.
        // The placement side owns policy enforcement for a placed branch (see `FanNews`).
        let placed = self.runs[index].state().placed.contains_key(&finish.key);
        let is_agent = self.runs[index]
            .definition
            .node(&finish.key.node)
            .is_some_and(|node| {
                node.kind.value == bongos_workflow_model::definition::NodeKind::Agent
            });
        let proof = if is_agent && !placed {
            self.runner.policy_proof(
                &id,
                &finish.key,
                finish.try_number,
                finish.agent.policy.as_ref(),
            )
        } else {
            None
        };
        if let Some(detail) = proof.as_ref().and_then(Proof::unenforced_detail) {
            // In enforce mode a call ran without the hook: the try fails whatever it produced,
            // a usage limit among them (the resumed session's proof reads only its own stream,
            // so the call would be lost behind the limit's wait). A policy stop does not hide it
            // either: its count comes from the agent-writable log, so a forged stop line must not
            // hide a call that ran without the hook (the stop list's `secret` item still blocks
            // the try, failed or not).
            if proof
                .as_ref()
                .is_some_and(|proof| proof.mode == PolicyMode::Enforce)
            {
                finish.outcome = Err(Failure::new(
                    FailureReason::PolicyUnenforced,
                    Some(finish.key.clone()),
                    detail,
                ));
            } else {
                log::warn!(
                    "workflows: run {id} step {} (audit mode): {detail}",
                    finish.key
                );
            }
        }
        let (result, failure) = match finish.outcome {
            // A prerequisite reported beside a stop or a question is a definition failure.
            Ok(value)
                if self.env_waits
                    && bongos_workflow_model::prereq::more_than_one_report(&value) =>
            {
                (
                    None,
                    Some(Failure::new(
                        FailureReason::NodeOutputInvalid,
                        Some(finish.key.clone()),
                        bongos_workflow_model::prereq::MORE_THAN_ONE_REPORT,
                    )),
                )
            }
            Ok(value) => (Some(value), None),
            Err(failure) => (None, Some(failure)),
        };
        // The files a try that ran here declares land before its finish; a placed key's come
        // from where it ran, as its branch reported them, and its worktree is never read.
        let mut landed = None;
        let hosted = if placed {
            self.placed_files.remove(&(id.clone(), finish.key.clone()))
        } else {
            None
        };
        let landing = if failure.is_some() {
            None
        } else if placed {
            self.land_placed_files(
                index,
                &finish.key,
                finish.try_number,
                &hosted.unwrap_or_default(),
            )
        } else {
            self.land_files(index, &finish.key, finish.try_number)
        };
        let (result, failure) = match landing {
            Some(Ok(event)) => {
                landed = Some(event);
                (result, failure)
            }
            Some(Err(detail)) => (
                None,
                Some(Failure::new(
                    FailureReason::OutputFileInvalid,
                    Some(finish.key.clone()),
                    detail,
                )),
            ),
            None => (result, failure),
        };
        let limited = failure
            .as_ref()
            .is_some_and(|failure| failure.reason == FailureReason::UsageLimit);
        let network_denial = if is_agent {
            None
        } else {
            failure.as_ref().and_then(test_mode::network_denial)
        };
        let key = finish.key;
        let session_id = finish.session_id;
        let AgentEnd {
            tokens,
            limit,
            session_lost,
            policy: _,
        } = finish.agent;
        let run = &mut self.runs[index];
        let finished = Event::NodeFinished {
            key: key.clone(),
            try_number: finish.try_number,
            result,
            failure,
            cost_usd: finish.cost_usd,
            turns: finish.turns,
            elapsed_ms: finish.elapsed_ms,
            session_id: session_id.clone(),
            confinement_refusals: finish.confinement_refusals,
            tokens,
            stop,
        };
        // A landing and its finish are written together, so no log holds one without the other.
        match landed {
            Some(event) => run.append_all(vec![event, finished]),
            None => run.append(finished),
        }
        if limited {
            let limit = limit.unwrap_or_default();
            run.append(Event::UsageLimited {
                key: key.clone(),
                runner: limit.runner,
                resets_at: limit.resets_at,
                session_id,
            });
        }
        if let Some(why) = session_lost {
            run.append(Event::SessionLost {
                key: key.clone(),
                why,
            });
        }
        let refusals = if self.run_test_mode(index) {
            test_mode::finish_refusals(
                &key,
                network_denial.as_ref(),
                proof.as_ref().map(|proof| &proof.tally),
                &self.test_mode_rules,
            )
        } else {
            Vec::new()
        };
        let run = &mut self.runs[index];
        if let Some(proof) = proof {
            run.append(Event::PolicyTally {
                key: key.clone(),
                refused: proof.tally.refused,
                counted: proof.tally.counted,
                stopped: proof.tally.stopped,
                asked: proof.tally.asked,
            });
        }
        for event in refusals {
            run.append(event);
        }
        if self.env_waits {
            self.append_reports(index, &key);
        }
    }

    /// Lands the files try `try_number` of `key` of run `index` declares
    /// ([`crate::branch_files::land_key`]); `None` for a run with no binding or a key with nothing
    /// to land.
    fn land_files(
        &self,
        index: usize,
        key: &NodeKey,
        try_number: u32,
    ) -> Option<Result<Event, String>> {
        let run = &self.runs[index];
        let binding = run.binding.as_ref()?;
        // Checked here too so a finish of a node with no files does not replay the log.
        if run
            .definition
            .node(&key.node)
            .is_none_or(|node| node.files.is_empty())
        {
            return None;
        }
        crate::branch_files::land_key(&run.definition, &run.state(), binding, key, try_number)
    }

    /// Why `key` of run `index` cannot start: it reads landed files (a program node given
    /// `BONGOS_FILES`, or a node whose prompt or `with` names `files.*`) and a present file of
    /// the latest round is gone or changed in the attempt's files folder. Built from the log at
    /// each start; `None` when the node reads none or every file is in place.
    pub(super) fn files_gap(&self, index: usize, key: &NodeKey, builtin: bool) -> Option<Failure> {
        let run = &self.runs[index];
        let binding = run.binding.as_ref()?;
        if !bongos_workflow_model::branch_files::declares_files(&run.definition) {
            return None;
        }
        let state = run.state();
        if state.files_landed.is_empty() {
            return None;
        }
        let node = run.definition.node(&key.node)?;
        let given_folder = !builtin
            && crate::dispatch_program::program_files_dir(&run.definition, binding).is_some();
        // A prompt that cannot be read names nothing here; its start fails on it anyway.
        let prompt = node
            .prompt
            .as_ref()
            .filter(|_| node.kind.value == bongos_workflow_model::definition::NodeKind::Agent)
            .and_then(|file| {
                let dir = crate::lifecycle::definition_copy_dir(
                    &binding.attempt_dir,
                    state.definition_rev.unwrap_or(0),
                );
                std::fs::read_to_string(dir.join(&file.value)).ok()
            });
        let nodes = crate::branch_files::readers_nodes(
            &run.definition,
            &key.node,
            prompt.as_deref(),
            given_folder,
        )?;
        let files_dir = crate::branch_files::files_dir(&binding.attempt_dir);
        crate::branch_files::check_landed(&state, &files_dir, &nodes)
            .err()
            .map(|detail| Failure::new(FailureReason::OutputFileInvalid, Some(key.clone()), detail))
    }

    /// [`Self::land_files`] for the placed `key`: the `files` its hosted branch reported land
    /// ([`crate::branch_files::land_hosted`]), checked again as the local collection would.
    fn land_placed_files(
        &self,
        index: usize,
        key: &NodeKey,
        try_number: u32,
        files: &[FinishedFile],
    ) -> Option<Result<Event, String>> {
        let run = &self.runs[index];
        let binding = run.binding.as_ref()?;
        if run
            .definition
            .node(&key.node)
            .is_none_or(|node| node.files.is_empty())
        {
            return None;
        }
        crate::branch_files::land_hosted(
            &run.definition,
            &run.state(),
            binding,
            key,
            try_number,
            files,
        )
    }

    /// Appends what the engine-owned fields of `key`'s last finish and the stop list call for
    /// ([`reports::finish_events`]): a held question, decisions, or a stop.
    fn append_reports(&mut self, index: usize, key: &NodeKey) {
        let unattended = self.run_unattended(index);
        let state = self.runs[index].state();
        let Some(finished) = state.last_finish(key).cloned() else {
            return;
        };
        let is_agent = self.runs[index]
            .definition
            .node(&key.node)
            .is_some_and(|node| {
                node.kind.value == bongos_workflow_model::definition::NodeKind::Agent
            });
        let deletions = if unattended && is_agent && finished.succeeded() {
            let id = self.runs[index].id.clone();
            self.runner.deletions(&id, key)
        } else {
            None
        };
        let policy_stop = if is_agent {
            let id = self.runs[index].id.clone();
            self.runner.policy_stop(&id, key, finished.try_number)
        } else {
            None
        };
        let run = &self.runs[index];
        let events = reports::finish_events(
            &reports::FinishFacts {
                definition: &run.definition,
                state: &state,
                unattended,
                rules: &self.rules,
                deletions,
                policy_stop,
            },
            &finished,
            &mut || bongos_work_model::new_id(),
        );
        let id = run.id.clone();
        for event in events {
            if let Event::Blocked { stop, .. } = &event {
                log::info!("workflows: run {id} stops at {key}: {}", stop.label());
            }
            self.runs[index].append(event);
        }
    }

    /// Forgets the held keys of run `index` (a cancel, an interruption): a receipt that comes
    /// later is ignored, and their submissions not yet taken are dropped.
    pub(super) fn drop_landings(&mut self, index: usize) {
        let run = &mut self.runs[index];
        if run.landing.is_empty() {
            return;
        }
        log::warn!(
            "workflows: run {} stopped while the graph edits of {} landed",
            run.id,
            run.landing
                .keys()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", ")
        );
        run.landing.clear();
        let id = run.id.clone();
        self.graph_submissions
            .retain(|submission| submission.run != id);
    }

    /// Run `id`, held at its succeeded end ([`Runtime::take_settling`]), lands its staged graph
    /// edits before it ends: appends `Ending { change_id: None }` unless it is ending already, and
    /// keeps it held (no run slot, no command) until [`Runtime::settle`]. Refused when the run is
    /// over or the event cannot be written.
    pub fn begin_ending(&mut self, id: &str) -> Result<(), RuntimeError> {
        let index = self.live(id)?;
        if self.runs[index].state().ending.is_none() {
            self.runs[index]
                .try_append(Event::Ending { change_id: None })
                .map_err(|error| {
                    RuntimeError::Io(format!("could not record the end of run {id}: {error}"))
                })?;
        }
        self.hold(index);
        Ok(())
    }

    /// Records the change the staged graph edits of ending run `id` were made into (`Ending {
    /// change_id: Some(..) }`), before its landing is asked for. Refused when the run is not
    /// ending or the event cannot be written.
    pub fn record_ending(&mut self, id: &str, change_id: &str) -> Result<(), RuntimeError> {
        let index = self.live(id)?;
        if self.runs[index].state().ending.is_none() {
            return Err(RuntimeError::Io(format!("run {id} is not at its end")));
        }
        self.runs[index]
            .try_append(Event::Ending {
                change_id: Some(change_id.to_string()),
            })
            .map_err(|error| {
                RuntimeError::Io(format!(
                    "could not record change {change_id} of run {id}: {error}"
                ))
            })
    }
}
