use super::*;

/// Fans and placement: applying a scheduler command, choosing a fan width, spreading the
/// branches, and adopting or finishing the placed ones.
impl<R: Runner> Runtime<R> {
    /// Carries out one command; whether the rest of the step may still be carried out, and
    /// whether it changed anything (a start that waits for its admission changes nothing).
    pub(super) fn apply(
        &mut self,
        index: usize,
        command: Command,
        freeze: &mut fan_placement::Freeze,
    ) -> (bool, bool) {
        match command {
            Command::Start(key) => return (true, self.start(index, key, false)),
            Command::OpenGate(key) => {
                // The gate surfaces (toast, card, needs-you count) come with the gates step; the
                // event alone sets the branch waiting on Kyle.
                let question = self.runs[index]
                    .definition
                    .node(&key.node)
                    .and_then(|node| node.gate.as_ref())
                    .map(|gate| gate.question.clone())
                    .unwrap_or_default();
                let opened = Event::GateOpened {
                    key: key.clone(),
                    question: question.clone(),
                    person_only: false,
                };
                match self.gate_policy(index, &key) {
                    // A close by policy: the gate opens and closes in one write, so a log that
                    // ends after the open alone replays as an open gate that asks. An unattended
                    // close also records the decision, for a person to review later.
                    Some(close) => {
                        self.runs[index].append_all(policy_close(opened, key, question, close))
                    }
                    None => self.runs[index].append(opened),
                }
            }
            Command::MergeBranch { join, branch, key } => {
                let run = &mut self.runs[index];
                match self.runner.merge_branch(&run.id, &join, &branch) {
                    Ok(sha) => run.append(Event::BranchMerged { join, branch, sha }),
                    Err(failure) => {
                        // The branches stay as they are. The conflict is a failed try of the
                        // join's key (scheduler.rs, `Command::MergeBranch`): the scheduler fails
                        // the branch, lets running keys finish and ends the run Failed once
                        // nothing runs. The conflict is terminal for the run: a retry step does
                        // not offer the join (`retry_set`), so only a fresh run recovers.
                        let failure = Failure::new(
                            FailureReason::MergeConflict,
                            Some(key.clone()),
                            failure.detail,
                        );
                        let try_number = run.next_try(&key);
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
                        return (false, true);
                    }
                }
            }
            Command::CancelBranch { branch, .. } => self.cancel_branch(index, &branch),
            Command::Hold { key, failure } => {
                self.runs[index].append(Event::Held { key, failure });
            }
            Command::End {
                state: record::EndState::Succeeded,
                ..
            } if self.hold_success => {
                let id = self.runs[index].id.clone();
                if !self.settling.contains(&id) {
                    self.settling.push(id);
                }
                self.hold(index);
                return (false, true);
            }
            Command::End { state, failure } => {
                self.runs[index].append(Event::Ended {
                    state,
                    failure,
                    note: None,
                });
            }
            Command::Spread { fan, keys } => {
                return (true, self.spread(index, fan, keys, freeze));
            }
            Command::ChooseWidth {
                fan,
                min,
                max,
                local,
                spread,
                work,
                over,
                sides,
            } => self.choose_width(index, fan, (min, max, local), spread, work, (over, sides)),
        }
        (true, true)
    }

    /// Chooses the width of the auto fan `fan` of run `index` once and records it
    /// (`FanWidthChosen`): the placement's answer when the fan spreads and a placement is set,
    /// else `local` (`min(max_width, workflows.fan_out_width)`). `bounds` is `(min, max, local)`.
    fn choose_width(
        &mut self,
        index: usize,
        fan: NodeKey,
        bounds: (u32, u32, u32),
        spread: bool,
        work: Option<Work>,
        over: (String, u32),
    ) {
        let (min, max, local) = bounds;
        let (over, sides) = over;
        let asked = if spread && !self.draining && self.fan_placement.is_some() {
            let run = &self.runs[index];
            let id = run.id.clone();
            // A run whose repository does not resolve keeps its fan here at the local width.
            let repository = match run.binding.as_ref() {
                Some(binding) => fan_placement::repository_of(binding).ok(),
                None => Some(String::new()),
            };
            repository.and_then(|repository| {
                self.fan_placement.as_mut().and_then(|placement| {
                    // A placement that fails leaves the fan at its local width.
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        placement.auto_width(&id, &repository, min, max)
                    }))
                    .ok()
                    .flatten()
                })
            })
        } else {
            None
        };
        let budget = match asked {
            // The sides start beside the items, so the width is chosen from what they leave free.
            Some(free) => Budget::Free(free.saturating_sub(sides)),
            None => Budget::Local(local),
        };
        let width = fan_width(min, max, budget, work);
        self.runs[index].append(Event::FanWidthChosen {
            fan,
            width,
            over: Some(over),
        });
    }

    /// Offers the spread `fan` of run `index` (branch keys `keys`) to the placement: placed, its
    /// `FanPlaced` is one write once the request exists; kept (a drain, no placement, what its
    /// node reads, its width, or a placement that refused or failed), its `FanKept` names why and
    /// the next step starts its keys here. A placement that could not place it now follows the
    /// placement's answer instead: [`Placed::Wait`] records nothing and offers the spread again at
    /// the next tick, [`Placed::GiveBack`] records the run's give-back ([`Self::given_back`]) and
    /// offers the spread no more. A run given back offers no spread. Whether anything changed.
    fn spread(
        &mut self,
        index: usize,
        fan: NodeKey,
        keys: Vec<NodeKey>,
        freeze: &mut fan_placement::Freeze,
    ) -> bool {
        let id = self.runs[index].id.clone();
        if self.given_back.contains_key(&id)
            || self.spread_waits.contains(&(id.clone(), fan.clone()))
        {
            return false;
        }
        let placed = self.place_spread(index, &fan, &keys, freeze);
        let waiting = (id.clone(), fan.clone());
        if !matches!(placed, Err(Placed::Wait(_))) {
            self.spread_waiting.remove(&waiting);
        }
        match placed {
            Ok(request) => {
                // A run a retry reopened can place again: that placement is to be released too.
                self.placement_released.remove(&id);
                self.runs[index].append_all(vec![Event::FanPlaced { fan, request, keys }]);
                true
            }
            Err(Placed::Wait(reason)) => {
                // Logged on the change into waiting; the placement says when it tries again.
                if self.spread_waiting.insert(waiting.clone()) {
                    log::info!("workflows: run {id} waits to place the spread {fan}: {reason}");
                    #[cfg(test)]
                    {
                        self.waits_logged += 1;
                    }
                }
                self.spread_waits.insert(waiting);
                false
            }
            Err(Placed::GiveBack { class, reason }) => {
                self.give_back(&id, class, reason);
                false
            }
            Err(Placed::Kept(reason) | Placed::Request(reason)) => {
                log::info!("workflows: run {id} keeps the spread {fan} here: {reason}");
                self.runs[index].append(Event::FanKept { fan, reason });
                true
            }
        }
    }

    /// Records the give-back of run `id` (the first one stands).
    fn give_back(&mut self, id: &str, class: String, reason: String) {
        log::warn!("workflows: run {id} gives its task back ({class}): {reason}");
        self.given_back
            .entry(id.to_string())
            .or_insert(GivenBack { class, reason });
    }

    /// The request the placement placed the spread `fan` under, or the placement's other answer
    /// ([`Placed::Kept`] for each reason the runtime keeps it here itself).
    fn place_spread(
        &mut self,
        index: usize,
        fan: &NodeKey,
        keys: &[NodeKey],
        freeze: &mut fan_placement::Freeze,
    ) -> Result<String, Placed> {
        if self.draining {
            return Err(Placed::Kept("workflows are draining".to_string()));
        }
        if self.fan_placement.is_none() {
            return Err(Placed::Kept(NO_PLACEMENT_SEAM.to_string()));
        }
        let mut spec = self.fan_spec(index, fan, keys).map_err(Placed::Kept)?;
        // A spread wider than the limit is kept only when it asks for `inside`; `over_limit`
        // `refuse` is the definition validator's, and the runtime keeps such a fan here as well.
        fan_placement::size_check(keys.len(), fan_placement::spread_limit().as_ref())
            .map_err(Placed::Kept)?;
        spec.frozen = fan_placement::frozen_of(&self.runs[index].definition, &spec, freeze)
            .map_err(Placed::Kept)?;
        let placement = self
            .fan_placement
            .as_mut()
            .ok_or_else(|| Placed::Kept(NO_PLACEMENT_SEAM.to_string()))?;
        // A placement that fails keeps the fan here rather than taking the run down with it.
        let placed =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| placement.place(spec)));
        match placed {
            Ok(Placed::Request(request)) => Ok(request),
            Ok(other) => Err(other),
            Err(_) => Err(Placed::Kept("the placement failed".to_string())),
        }
    }

    /// What the placement is handed for the spread `fan` of run `index`, or why it stays here
    /// ([`fan_placement::spec_for`]).
    fn fan_spec(&self, index: usize, fan: &NodeKey, keys: &[NodeKey]) -> Result<FanSpec, String> {
        let run = &self.runs[index];
        fan_placement::spec_for(
            &run.id,
            &run.definition,
            run.binding.as_ref(),
            &run.state(),
            fan,
            keys,
            self.fan_out_checks,
        )
    }

    /// Offers the placement the fans each run loaded from disk still has placed, once per run
    /// ([`FanPlacement::adopt`]); with no placement set they wait for one.
    pub(super) fn adopt_placed(&mut self) {
        if self.fan_placement.is_none() || self.to_adopt.is_empty() {
            return;
        }
        for id in std::mem::take(&mut self.to_adopt) {
            let Some(index) = self.find(&id) else {
                continue;
            };
            let run = &self.runs[index];
            let fans =
                fan_placement::adoptions(&id, &run.events, run.binding.as_ref(), &run.state());
            let Some(placement) = self.fan_placement.as_mut() else {
                return;
            };
            for fan in fans {
                let adopted =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| placement.adopt(fan)));
                if adopted.is_err() {
                    log::warn!("workflows: run {id}: the placement failed to adopt a fan");
                }
            }
        }
    }

    /// Takes what the placement heard of the keys it placed, on the runtime's thread: a finish
    /// of a placed key is appended as a local try's would be, a returned key gets only its
    /// `FanReturned` (the scheduler starts it again here, as a first try), a fan still waiting
    /// is logged. News of a key no run has placed changes nothing. Whether anything changed.
    pub(super) fn take_fan_news(&mut self) -> bool {
        let Some(placement) = self.fan_placement.as_mut() else {
            return false;
        };
        let mut changed = false;
        for news in placement.news() {
            changed |= self.apply_fan_news(news);
        }
        changed
    }

    fn apply_fan_news(&mut self, news: FanNews) -> bool {
        let (run, key) = match &news {
            FanNews::Finished { run, key, .. } | FanNews::Returned { run, key, .. } => (run, key),
            FanNews::Waited { run, fan, minutes } => {
                log::info!(
                    "workflows: the spread {fan} of run {run} has waited {minutes} minutes for its branches"
                );
                return false;
            }
            FanNews::WaitedLong {
                run,
                request,
                minutes,
                policy,
            } => {
                log::info!(
                    "workflows: request {request} of run {run} has waited {minutes} minutes for a hosted job and still waits (wait policy {policy})"
                );
                return false;
            }
            FanNews::GiveBack {
                run,
                request,
                class,
                reason,
            } => {
                let live = self
                    .find(run)
                    .is_some_and(|index| !self.runs[index].state().is_over());
                if !live {
                    log::warn!(
                        "workflows: the give-back of request {request} of run {run}, which is not live, was dropped"
                    );
                    return false;
                }
                let (run, class, reason) = (run.clone(), class.clone(), reason.clone());
                self.give_back(&run, class, format!("request {request}: {reason}"));
                return false;
            }
        };
        let placed = self.find(run).filter(|index| {
            let state = self.runs[*index].state();
            !state.is_over() && state.placed.contains_key(key)
        });
        let Some(index) = placed else {
            log::warn!("workflows: news of {key} of run {run}, which is not placed, was dropped");
            return false;
        };
        match news {
            FanNews::Finished {
                run,
                key,
                outcome: Ok(_),
                cost_usd,
                elapsed_ms,
                bundle: Some(bundle),
                files,
            } => {
                // Its finish waits for the adoption; news told again meanwhile adopts nothing more.
                let slot = (run, key);
                if self.adopting.contains_key(&slot) {
                    return false;
                }
                let program = self.runs[index]
                    .definition
                    .node(&slot.1.node)
                    .and_then(|node| node.program())
                    .map(str::to_string);
                let id = self.next_adoption;
                self.next_adoption += 1;
                self.adopting.insert(
                    slot,
                    PendingAdoption {
                        id,
                        program,
                        bundle,
                        cost_usd,
                        elapsed_ms,
                        files,
                        handed: false,
                    },
                );
                return false;
            }
            FanNews::Finished {
                run,
                key,
                outcome,
                cost_usd,
                elapsed_ms,
                bundle: _,
                files,
            } => self.finish_placed(index, run, key, outcome, (cost_usd, elapsed_ms), files),
            FanNews::Returned {
                run,
                key,
                reason,
                lost,
                ..
            } => {
                // An adoption of the returned try no longer counts: the key runs again, and its
                // next finish is adopted afresh.
                let slot = (run, key);
                self.adopting.remove(&slot);
                self.runs[index].append(Event::FanReturned {
                    key: slot.1,
                    reason,
                    lost,
                });
            }
            FanNews::Waited { .. } | FanNews::WaitedLong { .. } | FanNews::GiveBack { .. } => {
                return false;
            }
        }
        true
    }

    /// Appends the finish of the placed `key` of run `index`, as a local try's would be, with
    /// its `cost_usd` and `elapsed_ms`. The `files` its branch reported land just before it
    /// ([`Self::append_finish_with`]); no worktree of it is read here.
    pub(super) fn finish_placed(
        &mut self,
        index: usize,
        run: String,
        key: NodeKey,
        outcome: Result<Value, Failure>,
        (cost_usd, elapsed_ms): (f64, u64),
        files: Vec<FinishedFile>,
    ) {
        let try_number = self.runs[index]
            .state()
            .running
            .get(&key)
            .map_or(1, |running| running.try_number);
        self.placed_files.insert((run.clone(), key.clone()), files);
        let finish = Finish {
            run,
            key,
            try_number,
            outcome,
            cost_usd,
            turns: None,
            elapsed_ms,
            session_id: None,
            confinement_refusals: Vec::new(),
            agent: AgentEnd::default(),
        };
        self.finish_try(index, finish);
    }
}
