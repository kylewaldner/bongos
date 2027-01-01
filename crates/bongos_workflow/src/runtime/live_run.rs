use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Status {
    /// Waiting for a run slot.
    Queued,
    /// Holding a run slot: the scheduler is asked what it does next.
    Executing,
    /// Holding no slot: nothing runs and the scheduler had nothing to do (the run waits on gates
    /// or sleeping polls). Checked each tick; once it has work it is queued for a slot again.
    Parked,
    /// Waiting for Kyle or done: halted, interrupted, ended or cancelled. Gets no command.
    Held,
}

pub(super) struct LiveRun {
    pub(super) id: String,
    pub(super) definition: Definition,
    pub(super) log: File,
    pub(super) events: Vec<Event>,
    pub(super) status: Status,
    /// Tries this runtime started whose finish it has not seen.
    pub(super) in_flight: BTreeSet<NodeKey>,
    /// The keys of `in_flight` a built-in runs, with that built-in.
    pub(super) builtins: BTreeMap<NodeKey, Arc<dyn BuiltinNode>>,
    /// The run's context, once bound ([`Runtime::bind`]).
    pub(super) binding: Option<RunBinding>,
    /// The attempt's loop bound; a later settings change reaches only new attempts.
    pub(super) loop_bound: u32,
    /// Who started the run ([`Runtime::set_started_by`]); a person until told otherwise.
    pub(super) started_by: StartedBy,
    /// The keys whose try finished with graph edits still landing: the try stays running, holds
    /// no session slot, and its finish is appended once every field's landing ended.
    pub(super) landing: BTreeMap<NodeKey, Landing>,
    /// Keys whose start the admission answered `Wait`: nothing was appended for them and they hold
    /// no session slot.
    pub(super) pool_waiting: BTreeMap<NodeKey, PoolWait>,
    /// The keys whose session reported an outcome ([`Runtime::mark_reported`]) during the try now
    /// running or the session it resumes; a key leaves it when a try of it starts in a new
    /// session, so a retry try needs its own report, while a resumed try (after a usage limit or
    /// a reply) keeps the report its session already made.
    pub(super) reported: BTreeSet<NodeKey>,
    /// Keys a start gate answered `Wait` for, with why, until their environment wait is
    /// appended ([`Runtime::record_env_waits`]). In memory only: after a crash the key is simply
    /// asked again.
    pub(super) gate_waits: BTreeMap<NodeKey, Failure>,
    /// Whether the run is unattended when [`Runtime::set_unattended`] said so; else its binding's
    /// facts say.
    pub(super) unattended: Option<bool>,
    /// A verification process asked for and not started yet (no run slot was free, or a drain
    /// is in force).
    pub(super) process_pending: Option<PendingProcess>,
    /// The verification process running now under [`NodeKey::verify_pre`]: its request, kept so
    /// a drain can start it again afterwards, and where its output goes.
    pub(super) process_running: Option<PendingProcess>,
    /// Counted up each time a verification process of the run is stopped for good (a halt, a
    /// cancel, a quit): a check that ran one before then is not taken as the run's verdict.
    pub(super) process_stops: u32,
    /// Whether the run is a test-mode run when [`Runtime::set_test_mode`] said so; else its
    /// binding's facts say.
    pub(super) test_mode: Option<bool>,
    /// The scripted results of agent nodes, by node name, in the order their tries take them
    /// ([`Runtime::set_script`]): such a node's tries finish with them and run no process.
    pub(super) scripts: BTreeMap<String, VecDeque<Value>>,
}

/// A verification process asked for by a check, with where its output is answered.
pub(super) struct PendingProcess {
    pub(super) request: ProcessRequest,
    pub(super) reply: oneshot::Sender<Result<ProcessOutput, Failure>>,
}

/// A try held while its graph edits land, one field at a time.
pub(super) struct Landing {
    /// The try's finish, appended once every field landed.
    pub(super) finish: Finish,
    /// The fields still to submit, in order, after the one landing now.
    pub(super) rest: VecDeque<(String, Value)>,
    /// The changes of earlier fields whose landing ended: a late word of one is not recorded.
    pub(super) ended: BTreeSet<String>,
    /// A run that lands at its end: the earlier fields of the try already staged, with the ids
    /// their creates got.
    pub(super) staged: Vec<Value>,
    pub(super) staged_created: BTreeMap<String, String>,
    /// The batch of the field landing or staging now.
    pub(super) current: Option<Value>,
}

/// A key waiting for its admission.
pub(super) struct PoolWait {
    pub(super) wait: NodeWait,
    /// Started by a resume or a retry step, which the scheduler does not offer again: the runtime
    /// asks it again each round itself.
    pub(super) forced: bool,
}

impl LiveRun {
    pub(super) fn state(&self) -> RunState {
        replay(&self.events)
    }

    /// Appends `event` to the log (one line, then `sync_data`) and to the events in memory. A
    /// failed write is logged; the event is still applied, since what it records already
    /// happened.
    pub(super) fn append(&mut self, event: Event) {
        if let Err(error) = record::append(&mut self.log, &event) {
            log::error!(
                "workflows: could not append to the log of run {}: {error}",
                self.id
            );
        }
        self.events.push(event);
    }

    /// Appends `events` to the log in one write (their lines together, then `sync_data`) and to
    /// the events in memory. A failed write is logged as [`Self::append`]'s is.
    pub(super) fn append_all(&mut self, events: Vec<Event>) {
        let lines: String = events.iter().map(Event::to_line).collect();
        let written = std::io::Write::write_all(&mut self.log, lines.as_bytes())
            .and_then(|()| self.log.sync_data());
        if let Err(error) = written {
            log::error!(
                "workflows: could not append to the log of run {}: {error}",
                self.id
            );
        }
        self.events.extend(events);
    }

    /// What a built-in started for this run is told of it: its binding's facts, unattended as
    /// [`Runtime::set_unattended`] said and started by whom [`Runtime::set_started_by`] said when
    /// either was said. A run that was told neither and has no binding is a person's.
    pub(super) fn facts(&self) -> RunFacts {
        let bound = self
            .binding
            .as_ref()
            .map(|binding| binding.setup.facts)
            .unwrap_or_default();
        let started_by = if self.started_by != StartedBy::Person {
            Some(self.started_by)
        } else {
            bound.started_by.or(Some(StartedBy::Person))
        };
        RunFacts {
            unattended: self.unattended.unwrap_or(bound.unattended),
            started_by,
            test_mode: bound.test_mode,
        }
    }

    /// Appends `event` only when the write succeeds: on a failed write the event is neither in
    /// memory nor taken as done, so the caller can refuse what it records.
    pub(super) fn try_append(&mut self, event: Event) -> std::io::Result<()> {
        record::append(&mut self.log, &event)?;
        self.events.push(event);
        Ok(())
    }

    /// The number of the next try of `key` ([`record::next_try`]).
    pub(super) fn next_try(&self, key: &NodeKey) -> u32 {
        record::next_try(&self.events, key)
    }

    /// The tries in flight that hold a session slot: every one but a checks node's and the
    /// verification process's, unless that process is an agent's (the judge).
    pub(super) fn sessions(&self) -> usize {
        let judging = self.in_flight.contains(&NodeKey::verify_pre())
            && self
                .process_running
                .as_ref()
                .is_some_and(|running| running.request.session);
        self.in_flight
            .iter()
            .filter(|key| holds_session(&self.definition, key))
            .count()
            + usize::from(judging)
    }

    /// Whether the run has started anything: a try or a gate.
    pub(super) fn has_begun(&self) -> bool {
        self.events.iter().any(|event| {
            matches!(
                event,
                Event::NodeStarted { .. } | Event::GateOpened { .. } | Event::BranchMerged { .. }
            )
        })
    }

    /// Whether `key` waits for its admission after a resume or a retry step.
    pub(super) fn forced(&self, key: &NodeKey) -> bool {
        self.pool_waiting.get(key).is_some_and(|wait| wait.forced)
    }

    /// [`LiveRun::is_held`], less a run whose resume or retry step only waits for its keys'
    /// admission: what holds it (interrupted keys, a failed end) goes once those keys start.
    pub(super) fn held(&self, state: &RunState) -> bool {
        if !Self::is_held(state) {
            return false;
        }
        if !self.pool_waiting.values().any(|wait| wait.forced)
            || state.cancelled
            || state.halted
            || !state.held.is_empty()
            || !state.env_waits.is_empty()
            || !state.questions.is_empty()
            || !state.blocked.is_empty()
            || !state.prereq_waits.is_empty()
            || state.is_over()
        {
            return true;
        }
        !state.interrupted.keys().all(|key| self.forced(key))
    }

    /// Whether nothing of the run runs: no try in flight, and no key recorded running but the
    /// ones a resume is still waiting to start, the ones landing and the ones placed elsewhere.
    pub(super) fn idle(&self, state: &RunState) -> bool {
        self.in_flight.is_empty()
            && state.running.keys().all(|key| {
                self.forced(key) || self.landing.contains_key(key) || state.placed.contains_key(key)
            })
    }

    /// Whether the run waits for Kyle or the environment, or is done, so it gets no command and
    /// holds no run slot or session slot: also a run with a held question, a blocked step or a
    /// step parked on a prerequisite.
    pub(super) fn is_held(state: &RunState) -> bool {
        state.cancelled
            || state.ended.is_some()
            || state.halted
            || !state.interrupted.is_empty()
            || !state.held.is_empty()
            || !state.env_waits.is_empty()
            || !state.questions.is_empty()
            || !state.blocked.is_empty()
            || !state.prereq_waits.is_empty()
    }

    /// Whether the run is held only on its ask to run without the OS sandbox: every held key is
    /// held on the ask, and nothing else holds the run. The other starts of the same step still
    /// go ahead then, so keys that need the same answer join the one ask.
    pub(super) fn held_on_ask_only(state: &RunState) -> bool {
        !state.cancelled
            && state.ended.is_none()
            && !state.halted
            && state.interrupted.is_empty()
            && state.consent_pending.is_some()
            && state
                .held
                .values()
                .all(|failure| failure.reason == FailureReason::SandboxRequired)
    }
}
