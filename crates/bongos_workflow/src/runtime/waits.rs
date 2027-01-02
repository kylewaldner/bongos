use super::*;

/// Environment waits (feature 53, D3): while on, a node whose try fails with an environment
/// failure is not retried, not counted against `retries` and does not fail its branch. The run is
/// held from that finish (no command, no run slot, no session slot); its other branches finish
/// their running keys and start nothing new. [`Runtime::record_env_waits`] appends the wait,
/// and [`Runtime::clear_wait`] ends it, after which the waiting key reruns from its start.
impl<R: Runner> Runtime<R> {
    /// Turns environment waits on or off (`unattended_runs.enabled`). Off, an environment
    /// failure is handled as any failure: retried, then the run fails.
    pub fn set_env_waits(&mut self, on: bool) {
        self.env_waits = on;
    }

    pub fn env_waits_on(&self) -> bool {
        self.env_waits
    }

    /// Sets the `unattended.*` values the engine acts on (policy, the bounds, the stop list).
    pub fn set_unattended_rules(&mut self, rules: UnattendedRules) {
        self.rules = rules;
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn unattended_rules(&self) -> &UnattendedRules {
        &self.rules
    }

    /// Records whether run `id` is unattended, over what its binding says. Its built-ins are told
    /// ([`BuiltinStart::facts`]).
    pub fn set_unattended(&mut self, id: &str, unattended: bool) {
        if let Some(index) = self.find(id) {
            self.runs[index].unattended = Some(unattended);
        }
    }

    /// Whether run `index` is unattended: what [`Runtime::set_unattended`] said, else its
    /// binding's facts; an unbound run is attended.
    pub(super) fn run_unattended(&self, index: usize) -> bool {
        let run = &self.runs[index];
        run.unattended.unwrap_or_else(|| {
            run.binding
                .as_ref()
                .is_some_and(|binding| binding.setup.facts.unattended)
        })
    }

    /// Answers the question held at `key` of run `id` with `answer`, as `by`: appends
    /// `QuestionAnswered`, after which the key resumes its session told "Answer: <answer>" (or
    /// reruns with the question and answer under "Answered:" when it cannot), and queues the run.
    /// Refused when no question is held there.
    pub fn answer(
        &mut self,
        id: &str,
        key: &NodeKey,
        answer: &str,
        by: &str,
    ) -> Result<(), RuntimeError> {
        let index = self.live(id)?;
        let state = self.runs[index].state();
        if !state.questions.contains_key(key) {
            return Err(RuntimeError::NoQuestion(id.to_string(), key.to_string()));
        }
        // A yes to the question an `ask_once` refusal asked allows its rule for the rest of the
        // run; the consent is written first, so the next try carries it.
        if bongos_unattended_model::enforcement::consents(answer) {
            let asked = state.policy_asked.get(key).cloned().unwrap_or_default();
            for rule in asked {
                if state.policy_consents.contains(&rule) {
                    continue;
                }
                self.runs[index]
                    .try_append(Event::PolicyConsented {
                        key: key.clone(),
                        rule,
                        by: by.to_string(),
                    })
                    .map_err(|error| {
                        RuntimeError::Io(format!(
                            "could not record the consent for run {id}: {error}"
                        ))
                    })?;
            }
        }
        self.runs[index]
            .try_append(Event::QuestionAnswered {
                key: key.clone(),
                answer: answer.to_string(),
                by: by.to_string(),
            })
            .map_err(|error| {
                RuntimeError::Io(format!("could not record the answer for run {id}: {error}"))
            })?;
        self.requeue(index);
        Ok(())
    }

    /// Lets the blocked step `key` of run `id` go on, as `by`: with an `answer` it resumes as an
    /// answered question does; without one it goes on from where it stopped (a failed try
    /// reruns). Queues the run. Refused when the step is not blocked.
    pub fn unblock(
        &mut self,
        id: &str,
        key: &NodeKey,
        by: &str,
        answer: Option<&str>,
    ) -> Result<(), RuntimeError> {
        let index = self.live(id)?;
        if !self.runs[index].state().blocked.contains_key(key) {
            return Err(RuntimeError::NotBlocked(id.to_string(), key.to_string()));
        }
        self.runs[index]
            .try_append(Event::Unblocked {
                key: key.clone(),
                by: by.to_string(),
                answer: answer.map(str::to_string),
                rerun: false,
            })
            .map_err(|error| {
                RuntimeError::Io(format!(
                    "could not record the unblock for run {id}: {error}"
                ))
            })?;
        self.requeue(index);
        Ok(())
    }

    /// Whether a start asks the start gates first (some gate is registered). Only while
    /// environment waits are on.
    pub fn set_start_gates(&mut self, on: bool) {
        self.gated = on;
    }

    /// The start gates' questions and answers, for the engine to ask the gates and answer.
    pub fn start_gates_mut(&mut self) -> &mut StartGateQueue {
        &mut self.start_gates
    }

    /// Whether the start gates were asked about `key` of run `index` and have not answered.
    pub(super) fn gate_pending(&self, index: usize, key: &NodeKey) -> bool {
        self.env_waits && self.gated && self.start_gates.is_pending(&self.runs[index].id, key)
    }

    /// [`LiveRun::held`], and while environment waits are on, a run whose log calls for a wait
    /// not appended yet (a finish, a held check or a start gate's answer since the last
    /// [`Runtime::record_env_waits`], or a crash between the two).
    pub(super) fn run_held(&self, index: usize, state: &RunState) -> bool {
        let run = &self.runs[index];
        run.held(state)
            || (self.env_waits
                && (!run.gate_waits.is_empty()
                    || !state.env_waits_due().is_empty()
                    || !state.prereqs_due().is_empty()))
    }

    /// Appends the prerequisite wait each run's log calls for ([`RunState::prereqs_due`]), made
    /// by `wait_for` from the run, the key and its report; each such run stays held (no command,
    /// no run slot, no session slot). The ids of the runs that got a wait. Nothing while
    /// unattended runs are off.
    pub fn record_prereq_waits(
        &mut self,
        wait_for: &dyn Fn(&str, &NodeKey, &PrereqReport) -> PrereqWait,
    ) -> Vec<String> {
        let mut changed = Vec::new();
        if !self.env_waits {
            return changed;
        }
        for index in 0..self.runs.len() {
            let due = self.runs[index].state().prereqs_due();
            if due.is_empty() {
                continue;
            }
            let id = self.runs[index].id.clone();
            for (key, report) in due {
                let wait = wait_for(&id, &key, &report);
                log::info!(
                    "workflows: run {id} parks {key} on its prerequisite {}",
                    wait.target_ref()
                );
                self.runs[index].append(Event::PrereqWaitStarted { key, wait });
            }
            self.hold(index);
            changed.push(id);
        }
        changed
    }

    /// Ends the prerequisite wait of run `id` at `key` because its target arrived: appends
    /// `PrereqWaitCleared` with `text`, after which the key resumes its session told `text` (or
    /// reruns with it under "Prerequisite reached:"), and queues the run. Refused when there is
    /// no such wait, so a second clear never reruns the key twice.
    #[cfg(any(test, feature = "test-support"))]
    pub fn clear_prereq_wait(
        &mut self,
        id: &str,
        key: &NodeKey,
        text: &str,
    ) -> Result<(), RuntimeError> {
        self.clear_prereq_wait_by(id, key, PrereqCleared::Reached, text)
    }

    /// Records that the prerequisite run `id` waits on at `key` cannot arrive, for `why`:
    /// appends `PrereqCannotArrive` unless the log's last one for this wait says the same.
    /// Whether it appended. The run stays parked. Refused when there is no such wait.
    pub fn record_prereq_cannot_arrive(
        &mut self,
        id: &str,
        key: &NodeKey,
        why: &CannotArrive,
    ) -> Result<bool, RuntimeError> {
        let index = self.live(id)?;
        let state = self.runs[index].state();
        if !state.prereq_waits.contains_key(key) {
            return Err(RuntimeError::NotWaiting(
                id.to_string(),
                format!("at {key}"),
            ));
        }
        if state.prereq_cannot_arrive.get(key) == Some(why) {
            return Ok(false);
        }
        self.runs[index]
            .try_append(Event::PrereqCannotArrive {
                key: key.clone(),
                why: why.clone(),
            })
            .map_err(|error| {
                RuntimeError::Io(format!(
                    "could not record that the prerequisite of run {id} cannot arrive: {error}"
                ))
            })?;
        Ok(true)
    }

    /// Ends the prerequisite wait of run `id` at `key`, `by` its target arriving or a person:
    /// appends `PrereqWaitCleared` with `text`, after which the key resumes its session told
    /// `text`, and queues the run. Refused when there is no such wait.
    pub fn clear_prereq_wait_by(
        &mut self,
        id: &str,
        key: &NodeKey,
        by: PrereqCleared,
        text: &str,
    ) -> Result<(), RuntimeError> {
        let index = self.live(id)?;
        if !self.runs[index].state().prereq_waits.contains_key(key) {
            return Err(RuntimeError::NotWaiting(
                id.to_string(),
                format!("at {key}"),
            ));
        }
        self.runs[index]
            .try_append(Event::PrereqWaitCleared {
                key: key.clone(),
                by,
                text: text.to_string(),
            })
            .map_err(|error| {
                RuntimeError::Io(format!("could not record the clear for run {id}: {error}"))
            })?;
        self.requeue(index);
        Ok(())
    }

    /// The environment waits run `id` calls for and does not have yet ([`RunState::env_waits_due`],
    /// and the keys a start gate made wait); empty while environment waits are off.
    pub fn env_waits_due(&self, id: &str) -> Vec<(NodeKey, Failure)> {
        let Some(index) = self.find(id) else {
            return Vec::new();
        };
        if !self.env_waits {
            return Vec::new();
        }
        let run = &self.runs[index];
        let mut due = run.state().env_waits_due();
        for (key, failure) in &run.gate_waits {
            if !due.iter().any(|(due, _)| due == key) {
                due.push((key.clone(), failure.clone()));
            }
        }
        due
    }

    /// Appends the environment wait each run calls for ([`Runtime::env_waits_due`]): action
    /// `Ask` for a check held with no verdict, else the wait `wait_for` makes of it, since `now`.
    /// Each such run stays held. The ids of the runs that got a wait. Nothing while environment
    /// waits are off.
    pub fn record_env_waits(
        &mut self,
        wait_for: &dyn Fn(&WaitDue<'_>) -> EnvWait,
        now: &str,
    ) -> Vec<String> {
        let mut changed = Vec::new();
        if !self.env_waits {
            return changed;
        }
        for index in 0..self.runs.len() {
            let state = self.runs[index].state();
            // A failed run still records a start gate's wait for a retry step's key: the wait
            // reopens it as that key's start would have ([`bongos_workflow_model::replay`]).
            if state.cancelled
                || state.is_over()
                || (state.ended.is_some() && self.runs[index].gate_waits.is_empty())
            {
                self.runs[index].gate_waits.clear();
                continue;
            }
            let id = self.runs[index].id.clone();
            let due = self.env_waits_due(&id);
            self.runs[index].gate_waits.clear();
            if due.is_empty() {
                continue;
            }
            for (key, failure) in due {
                let wait = if failure.reason == FailureReason::CheckNoVerdict {
                    EnvWait::for_failure(&failure, WaitAction::Ask, now)
                } else {
                    let declared = if failure.reason == FailureReason::ProgramDeclared {
                        self.definition(&id).and_then(|definition| {
                            definition
                                .failure_reasons
                                .iter()
                                .find(|decl| decl.name == failure.detail)
                                .and_then(|decl| decl.wait)
                        })
                    } else {
                        None
                    };
                    wait_for(&WaitDue {
                        run: &id,
                        state: &state,
                        key: &key,
                        failure: &failure,
                        declared,
                        now,
                    })
                };
                log::info!(
                    "workflows: run {id} waits on the environment at {key}: {}",
                    failure
                );
                self.runs[index].append(Event::EnvWaitStarted {
                    key: Some(key),
                    wait,
                });
            }
            self.hold(index);
            changed.push(id);
        }
        changed
    }

    /// The wait of run `id` at `key`, with how many waits that key started (what tells this wait
    /// from a later one of the same key); `None` when it has none.
    #[cfg(any(test, feature = "test-support"))]
    pub fn env_wait(&self, id: &str, key: &WaitKey) -> Option<(EnvWait, u32)> {
        let state = self.state(id)?;
        let wait = state.env_waits.get(key)?.clone();
        Some((wait, state.env_wait_count.get(key).copied().unwrap_or(0)))
    }

    /// Ends the environment wait of run `id` at `key`: appends `EnvWaitCleared`, then for a check
    /// held with no verdict 47's `Resumed`, and queues the run. The waiting key then reruns from
    /// its start as a new try that does not count against `retries`; completed keys keep their
    /// results. With `count`, only the wait that was the key's `count`-th (a recheck of an
    /// earlier wait clears nothing). Refused when there is no such wait, so a second clear of one
    /// wait never reruns the key twice.
    #[cfg(any(test, feature = "test-support"))]
    pub fn clear_wait(
        &mut self,
        id: &str,
        key: &WaitKey,
        by: ClearedBy,
        count: Option<u32>,
    ) -> Result<(), RuntimeError> {
        self.clear_wait_at(id, key, by, count, None)
    }

    /// [`Self::clear_wait`], recording that it cleared `at` (RFC 3339), from which replay counts
    /// how long a usage wait lasted.
    pub fn clear_wait_at(
        &mut self,
        id: &str,
        key: &WaitKey,
        by: ClearedBy,
        count: Option<u32>,
        at: Option<String>,
    ) -> Result<(), RuntimeError> {
        let index = self.live(id)?;
        let not_waiting = || {
            RuntimeError::NotWaiting(
                id.to_string(),
                key.as_ref()
                    .map_or("of the run".to_string(), |key| format!("at {key}")),
            )
        };
        let state = self.runs[index].state();
        let wait = state.env_waits.get(key).ok_or_else(not_waiting)?;
        if count.is_some_and(|count| state.env_wait_count.get(key).copied() != Some(count)) {
            return Err(not_waiting());
        }
        let check_held = wait.reason == FailureReason::CheckNoVerdict
            && key.as_ref().is_some_and(|key| state.held.contains_key(key));
        self.runs[index]
            .try_append(Event::EnvWaitCleared {
                key: key.clone(),
                by,
                at,
            })
            .map_err(|error| {
                RuntimeError::Io(format!("could not record the clear for run {id}: {error}"))
            })?;
        if check_held {
            // 47's rerun path: the held check reruns from its kept parts, with no fix round.
            self.runs[index].append(Event::Resumed);
        }
        self.requeue(index);
        Ok(())
    }

    /// Run `id`, which has not begun, waits on the environment as a whole instead of ending after
    /// its start preflight refused it: appends `StartDeferred` with the trees its start left,
    /// then the run's own `EnvWaitStarted`, and holds it (no command, no run slot, no session
    /// slot) until [`Runtime::clear_wait`] of the `None` key. Refused when either cannot be
    /// written; a crash between the two leaves a run with no wait, which a reload closes out.
    pub fn wait_start(
        &mut self,
        id: &str,
        trees: DeferredStart,
        wait: EnvWait,
    ) -> Result<(), RuntimeError> {
        let index = self.live(id)?;
        let io = |error: std::io::Error| {
            RuntimeError::Io(format!("could not record the wait of run {id}: {error}"))
        };
        self.runs[index]
            .try_append(Event::StartDeferred { trees })
            .map_err(io)?;
        self.runs[index]
            .try_append(Event::EnvWaitStarted { key: None, wait })
            .map_err(io)?;
        self.hold(index);
        Ok(())
    }

    /// Makes run `id`'s wait at `key` one only a person clears: appends a new `EnvWaitStarted` of
    /// the same wait with action `Ask`, saying why in `waits_for`. A recheck of the wait before
    /// it then clears nothing. Refused when the run has no such wait.
    pub fn ask_wait(
        &mut self,
        id: &str,
        key: &WaitKey,
        waits_for: String,
    ) -> Result<(), RuntimeError> {
        let index = self.live(id)?;
        let state = self.runs[index].state();
        let Some(wait) = state.env_waits.get(key) else {
            return Err(RuntimeError::NotWaiting(
                id.to_string(),
                key.as_ref()
                    .map_or("of the run".to_string(), |key| format!("at {key}")),
            ));
        };
        let mut wait = wait.clone();
        wait.action = WaitAction::Ask;
        wait.waits_for = waits_for;
        wait.next_check = None;
        wait.reading = None;
        self.runs[index].append(Event::EnvWaitStarted {
            key: key.clone(),
            wait,
        });
        Ok(())
    }

    /// Records a probe of whether a usage limit reset (`UsageProbe`) in run `id`'s log.
    pub fn record_usage_probe(
        &mut self,
        id: &str,
        ok: bool,
        cost_usd: f64,
    ) -> Result<(), RuntimeError> {
        let index = self.live(id)?;
        self.runs[index].append(Event::UsageProbe { ok, cost_usd });
        Ok(())
    }

    /// Records a cleanup run for run `id`'s wait at `key` (`EnvCleanupRan`), its `try_n`-th, with
    /// what came of it. Refused when the run has no such wait.
    pub fn record_cleanup(
        &mut self,
        id: &str,
        key: &WaitKey,
        try_n: u32,
        outcome: String,
    ) -> Result<(), RuntimeError> {
        let index = self.live(id)?;
        if !self.runs[index].state().env_waits.contains_key(key) {
            return Err(RuntimeError::NotWaiting(
                id.to_string(),
                key.as_ref()
                    .map_or("of the run".to_string(), |key| format!("at {key}")),
            ));
        }
        self.runs[index].append(Event::EnvCleanupRan {
            key: key.clone(),
            try_n,
            outcome,
        });
        Ok(())
    }

    /// Records a recheck of run `id`'s wait at `key`, the key's `count`-th: `EnvRechecked`, which
    /// keeps the wait with what it read. Refused when that wait is no longer open.
    pub fn record_recheck(
        &mut self,
        id: &str,
        key: &WaitKey,
        count: u32,
        ok: bool,
        reading: String,
    ) -> Result<(), RuntimeError> {
        let index = self.live(id)?;
        let state = self.runs[index].state();
        if !state.env_waits.contains_key(key)
            || state.env_wait_count.get(key).copied() != Some(count)
        {
            return Err(RuntimeError::NotWaiting(
                id.to_string(),
                key.as_ref()
                    .map_or("of the run".to_string(), |key| format!("at {key}")),
            ));
        }
        self.runs[index].append(Event::EnvRechecked {
            key: key.clone(),
            ok,
            reading,
        });
        Ok(())
    }
}

#[cfg(test)]
#[path = "waits_tests.rs"]
mod tests;
