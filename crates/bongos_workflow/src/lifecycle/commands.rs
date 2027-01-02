use super::*;

impl<R: Runner> Lifecycle<R> {
    /// Quit: stops every process of every run (within 5 s) and records `Interrupted` with the
    /// keys in flight. Nothing starts afterwards.
    pub fn quit(&mut self) {
        self.runtime.quit();
        self.note_all();
    }

    /// Workflows turned off: stops every process of every run and records `Interrupted` with the
    /// keys in flight ([`Runtime::interrupt_all`]). Later starts still work. Whether any run was
    /// interrupted.
    pub fn interrupt_all(&mut self) -> bool {
        let changed = self.runtime.interrupt_all();
        if changed {
            self.note_all();
        }
        changed
    }

    /// "Interrupt them now" at a handover: the processes of `runs` stop and each run with a node
    /// in flight gets `Interrupted` with those keys, as at quit. The other runs go on. Whether
    /// any run was interrupted.
    pub fn interrupt_runs(&mut self, runs: &[RunId]) -> bool {
        let changed = self.runtime.interrupt_runs(runs);
        if changed {
            self.note_all();
        }
        changed
    }

    /// The handover of `runs` to the process `to_pid`: `HandedOver { to_pid }` to each that is
    /// not over, then each leaves this lifecycle without another event
    /// ([`Self::unload`]), so nothing here writes to them again, a later quit included.
    pub fn hand_over_runs(&mut self, to_pid: u32, runs: &[RunId]) {
        self.runtime.hand_over_runs(to_pid, runs);
        for run in runs {
            self.unload(run);
        }
    }

    /// Drops `run` from this lifecycle and its runtime without appending any event or stopping
    /// anything: it belongs to another process now. Whether it was loaded.
    pub fn unload(&mut self, run: &str) -> bool {
        let Some(index) = self.runs.iter().position(|entry| entry.id == run) else {
            return false;
        };
        self.runtime.unload(run);
        self.runs.remove(index);
        self.statuses.remove(run);
        true
    }

    /// The runs whose directory is under `dir` (a project's files), in start order.
    pub fn runs_under(&self, dir: &Path) -> Vec<RunId> {
        self.runs
            .iter()
            .filter(|entry| entry.dir.starts_with(dir))
            .map(|entry| entry.id.clone())
            .collect()
    }

    /// Pauses `run`: no new node starts, the running ones finish, then it reads Paused.
    pub fn pause(&mut self, run: &str) -> Result<(), Refusal> {
        let status = self.status_of(run)?;
        if !matches!(
            status,
            RunStatus::Queued | RunStatus::Running | RunStatus::WaitingOnYou
        ) {
            return Err(wrong_state(status, "pause"));
        }
        self.runtime.pause(run).map_err(Refusal::runtime)?;
        self.note(run);
        Ok(())
    }

    /// Halts `run`: stops every running process (within 5 s) and marks it Halted. The stopped
    /// keys rerun from their start on resume.
    pub fn halt(&mut self, run: &str) -> Result<(), Refusal> {
        let status = self.status_of(run)?;
        if !status.is_active() || matches!(status, RunStatus::Halted | RunStatus::Failed) {
            return Err(wrong_state(status, "halt"));
        }
        self.runtime.halt(run).map_err(Refusal::runtime)?;
        self.note(run);
        Ok(())
    }

    /// Stops the try of `key` of `run` and finishes it as failed with `reason` (see
    /// [`Runtime::stop_try`]); the node's own `retries` follow as `stop` says. The rest of the
    /// run goes on.
    pub fn stop_try(
        &mut self,
        run: &str,
        key: &NodeKey,
        reason: FailureReason,
        stop: StopOptions,
    ) -> Result<(), Refusal> {
        let status = self.status_of(run)?;
        if !matches!(status, RunStatus::Running) {
            return Err(wrong_state(status, "stop a try of"));
        }
        self.runtime
            .stop_try(run, key, reason, stop)
            .map_err(Refusal::runtime)?;
        self.note(run);
        Ok(())
    }

    /// The run worktree of `run` and its fan-out branch worktrees (`b-*` in the attempt's
    /// directory), for editing a halted run by hand; none for a run on a snapshot.
    pub fn halt_worktrees(&self, run: &str) -> Option<HaltWorktrees> {
        let entry = self.entry(run).ok()?;
        // A snapshot is read-only to its run: there is nothing to edit by hand.
        if entry.setup.snapshot {
            return None;
        }
        // A work directory has no branches; its run directory is the tree itself.
        if entry.setup.work_dir {
            return Some(HaltWorktrees {
                run: entry.worktree.path.clone(),
                branches: Vec::new(),
            });
        }
        let mut branches: Vec<PathBuf> = fs::read_dir(&entry.worktree.run_dir)
            .into_iter()
            .flatten()
            .flatten()
            .map(|item| item.path())
            .filter(|path| {
                path.is_dir()
                    && path
                        .file_name()
                        .is_some_and(|name| name.to_string_lossy().starts_with("b-"))
            })
            .collect();
        branches.sort();
        Some(HaltWorktrees {
            run: entry.worktree.path.clone(),
            branches,
        })
    }

    /// Resumes a paused, halted, interrupted or held run, or one waiting on the environment.
    /// Each key a halt stopped, a quit interrupted, a check without a verdict held or an
    /// environment wait parked reruns from its start in the same worktree, as a new try that does
    /// not count against `retries`; completed keys are not rerun. A resume is a person clearing
    /// every environment wait of the run. A run its judge halted is refused: only a person
    /// passes a judge's halt ([`Self::resume_as`]).
    #[cfg(any(test, feature = "test-support"))]
    pub fn resume(&mut self, run: &str) -> Result<(), Refusal> {
        self.resume_as(run, None)
    }

    /// [`Self::resume`] by `person`, a person at a window (`None` for anyone else). A run whose
    /// judge halted it is resumed only by a person: the pass is recorded as
    /// `Verified { Pre, PassedByPerson }` first ([`Runtime::pass_judge_halt`]), so its success
    /// end goes on after its checks before the advance with neither them nor the judge run again.
    pub fn resume_as(&mut self, run: &str, person: Option<&str>) -> Result<(), Refusal> {
        let state = self.entry(run).and_then(|_| self.state_of(run))?;
        self.check_test_mode_rules(run)?;
        let judge_halted = state.judge_halt().is_some();
        if judge_halted && person.is_none() {
            return Err(Refusal::new(
                RefusalKind::WrongState,
                JUDGE_HALT_NEEDS_PERSON,
                "",
            ));
        }
        let status = RunStatus::of(&state);
        let resumable = state.paused
            || state.halted
            || !state.interrupted.is_empty()
            || !state.held.is_empty()
            || !state.env_waits.is_empty();
        if !resumable || !status.is_active() {
            return Err(wrong_state(status, "resume"));
        }
        // A run that has not begun waits for its workflow's instance limit like a new start.
        if self.limited_before_begun(run) {
            self.runtime.hold_back(run);
        }
        match person.filter(|_| judge_halted) {
            Some(by) => self.runtime.pass_judge_halt(run, by),
            None => self.runtime.resume(run),
        }
        .map_err(Refusal::runtime)?;
        // A start waiting on the environment goes on at its trees.
        if state.env_waits.contains_key(&None) {
            self.resume_gate(run);
        }
        self.release_instances();
        self.note(run);
        Ok(())
    }

    /// Whether run `run` has not begun and its definition limits its `instances`.
    pub(super) fn limited_before_begun(&self, run: &str) -> bool {
        self.runtime
            .definition(run)
            .is_some_and(|definition| definition.instances.is_some())
            && !self.runtime.has_begun(run)
    }

    /// Cancels `run`: stops every process within 5 s and marks it Cancelled. On a Failed run it
    /// closes it out.
    pub fn cancel(&mut self, run: &str) -> Result<(), Refusal> {
        let status = self.status_of(run)?;
        if !status.is_active() {
            return Err(wrong_state(status, "cancel"));
        }
        self.runtime.cancel(run).map_err(Refusal::runtime)?;
        // Its start preflight, if it still runs, no longer makes trees or lets it start.
        self.gated.remove(run);
        self.note(run);
        Ok(())
    }

    /// Reruns the failed key of a failed run, reusing every other result. `node` picks one when
    /// several failed; with none and several failed it is refused, listing them. With
    /// `fresh_definition` the latest definition is first copied to a new `definition/<rev>/` and
    /// the run continues on it, refused when it would lose a completed result. `commit` is the
    /// commit the project layer of `dirs` was read from; a fresh retry records it on the
    /// attempt, a retry without it keeps the attempt's own.
    pub fn retry(
        &mut self,
        run: &str,
        node: Option<NodeKey>,
        fresh_definition: bool,
        dirs: &LayerDirs,
        commit: Option<String>,
    ) -> Result<(), Refusal> {
        let state = self.entry(run).and_then(|_| self.state_of(run))?;
        self.check_test_mode_rules(run)?;
        let status = RunStatus::of(&state);
        // A blocked step is retried from its start, in a new session.
        if !state.blocked.is_empty() && !state.is_over() {
            let blocked: Vec<NodeKey> = state.blocked.keys().cloned().collect();
            let key = match node {
                Some(key) if blocked.contains(&key) => key,
                Some(key) => {
                    return Err(Refusal::new(
                        RefusalKind::WrongState,
                        format!("The step {key} is not blocked."),
                        format!("Retry one of: {}.", key_list(&blocked)),
                    ));
                }
                None => match blocked.as_slice() {
                    [only] => only.clone(),
                    several => {
                        return Err(Refusal::new(
                            RefusalKind::SeveralFailed,
                            format!("Several steps are blocked: {}.", key_list(several)),
                            "Pick the one to retry.",
                        ));
                    }
                },
            };
            self.runtime.rerun(run, key).map_err(Refusal::runtime)?;
            self.note(run);
            return Ok(());
        }
        if status != RunStatus::Failed {
            return Err(wrong_state(status, "retry a step of"));
        }
        let definition = self
            .runtime
            .definition(run)
            .cloned()
            .ok_or_else(|| unknown_run(run))?;
        let failed = retry_set(&definition, &state, &self.runtime.run_limits(run));
        let key = match node {
            Some(key) if failed.contains(&key) => key,
            Some(key) => {
                return Err(Refusal::new(
                    RefusalKind::WrongState,
                    format!("The step {key} did not fail."),
                    format!("Retry one of: {}.", key_list(&failed)),
                ));
            }
            None => match failed.as_slice() {
                [] => {
                    return Err(Refusal::new(
                        RefusalKind::WrongState,
                        "No step of this run can be retried.",
                        "Restart it instead (workflow: restart).",
                    ));
                }
                [only] => only.clone(),
                several => {
                    return Err(Refusal::new(
                        RefusalKind::SeveralFailed,
                        format!("Several steps failed: {}.", key_list(several)),
                        "Pick the one to retry.",
                    ));
                }
            },
        };
        if fresh_definition {
            self.reload_definition(run, &definition, &state, dirs, commit)?;
        }
        self.runtime.rerun(run, key).map_err(Refusal::runtime)?;
        self.note(run);
        Ok(())
    }

    /// Reruns the failed `key` of `run` on the definition read fresh from `dirs`, whose project
    /// layer was read at `commit`: a [`Self::retry`] with `fresh_definition` and an explicit
    /// commit, which the attempt records as its `definition_commit`. Every other result is kept.
    /// Only a run that is still Failed is rerun; one whose new graph drops a completed node is
    /// refused with the reason and the restart offer (`workflow: restart`).
    pub fn retry_fresh_at(
        &mut self,
        run: &str,
        key: NodeKey,
        dirs: &LayerDirs,
        commit: Option<String>,
    ) -> Result<(), Refusal> {
        let status = self.status_of(run)?;
        if status != RunStatus::Failed {
            return Err(wrong_state(status, "rerun a step of"));
        }
        self.retry(run, Some(key), true, dirs, commit)
    }

    /// Starts `run` over as a new attempt: the latest definition, a fresh run worktree and
    /// branch, the same todo and inputs, and no earlier results. An attempt still active is
    /// cancelled first; earlier attempts stay on disk. The run keeps its id and its one record.
    /// `commit` is the commit the project layer of `dirs` was read from; the new attempt records
    /// it when the definition comes from that layer.
    pub fn restart(
        &mut self,
        run: &str,
        dirs: &LayerDirs,
        commit: Option<String>,
    ) -> Result<RunId, Refusal> {
        let index = self.index(run)?;
        self.refuse_moving(&self.runs[index].dir)?;
        self.check_test_mode_rules(run)?;
        let status = self.status_of(run)?;
        if status == RunStatus::Succeeded {
            return Err(wrong_state(status, "restart"));
        }
        if !status.is_active() {
            let task = self.runs[index].task_id.clone();
            // A run with no task holds no task, so no other run refuses it.
            if !task.is_empty() && self.active_run_id(&task).is_some() {
                if let Some(refusal) = self.active_refusal(&task, None) {
                    return Err(refusal);
                }
            }
        }
        let name = self.runs[index].record.workflow.clone();
        let validation = self.settings.validation_context();
        let (resolved, definition) = load_definition(dirs, &name, validation, None)?;
        let attempt = self.runs[index].attempt() + 1;
        let checkout = self.runs[index].task.clone();
        // A snapshot is read, never made, and a work directory is the run's own: the new attempt
        // runs in the same one.
        let worktree = if self.runs[index].setup.branchless() {
            self.runs[index].worktree.clone()
        } else if let Some((repo, group_branch)) = group_run_of(&self.runs[index].record) {
            // A group run's new attempt is cut from the group branch as the remote has it now.
            let slug = checkout.slug.clone();
            self.worktrees
                .group_run(&repo, &slug, &group_branch, run, attempt, &self.settings)
                .map_err(|error| group_tree_refusal(&group_branch, error))?
        } else {
            check_repo_sources(&self.runs[index].record.repos)?;
            self.create_worktree(&checkout, run, attempt)?
        };
        // The further repositories get fresh run worktrees too, from the task's own trees the
        // first attempt recorded; the primary keeps its name.
        let primary_repo = self.runs[index]
            .setup
            .trees
            .first()
            .map(|tree| tree.repo.clone())
            .unwrap_or_default();
        let repos = self.runs[index].record.repos.clone();
        let trees = if self.runs[index].setup.branchless() {
            Vec::new()
        } else {
            self.fresh_repo_trees(&checkout, run, attempt, &primary_repo, &worktree, &repos)?
        };
        let old_definition = self.runtime.definition(run).cloned();
        let old_loop_bound = self.runtime.run_limits(run).loop_bound;
        let old_attempt_dir = self.runs[index].attempt_dir();
        if status.is_active() {
            self.runtime.cancel(run).map_err(Refusal::runtime)?;
        }
        // A restarted run is no longer waiting for its start check.
        self.gated.remove(run);
        self.runtime.remove(run);
        let mut entry = self.runs.remove(index);
        let (old_record, old_worktree, old_rev, old_trees) = (
            entry.record.clone(),
            entry.worktree.clone(),
            entry.rev,
            entry.setup.trees.clone(),
        );
        entry.worktree = worktree;
        entry.setup.trees = trees;
        entry.record.layer = resolved.layer.label().to_string();
        // A rebalancer reads the master its start pinned whatever layer defines it.
        let commit =
            commit.filter(|_| resolved.layer == Layer::Project || is_rebalancer(&definition));
        let result = self.begin_attempt(
            &mut entry,
            attempt,
            &resolved.dir,
            definition,
            now().to_string(),
            commit,
        );
        if result.is_err() {
            // Put the old attempt back so the run does not drop out.
            entry.record = old_record;
            entry.worktree = old_worktree;
            entry.rev = old_rev;
            entry.setup.trees = old_trees;
            self.runtime.remove(run);
            if let Some(definition) = old_definition {
                self.runtime
                    .add(RunSpec {
                        id: run.to_string(),
                        definition,
                        attempt_dir: old_attempt_dir,
                        loop_bound: old_loop_bound,
                    })
                    .ok();
                self.runtime.set_started_by(run, entry.record.started_by);
                self.runtime.set_unattended(
                    run,
                    entry.record.unattended.is_some_and(|choice| choice.value),
                );
                self.runtime.bind(run, entry.binding());
            }
        }
        self.runs.insert(index, entry);
        result?;
        self.note(run);
        Ok(run.to_string())
    }

    /// Approves the open gate of `key`. `edit` sets one output field of the held result first,
    /// checked against the node's output schema.
    pub fn approve(
        &mut self,
        run: &str,
        key: &NodeKey,
        edit: Option<(String, Value)>,
    ) -> Result<(), Refusal> {
        let state = self.open_gate(run, key)?;
        if edit.is_some() && state.person_only_gates.contains(key) {
            return Err(start_gate_as_is());
        }
        let edit = match edit {
            Some((field, value)) => Some(self.checked_edit(run, key, &state, field, value)?),
            None => None,
        };
        self.runtime
            .close_gate(run, key.clone(), BY_PERSON, edit, None)
            .map_err(Refusal::runtime)?;
        self.note(run);
        Ok(())
    }

    /// Sends the open gate of `key` back: the node reruns with `comment` appended to its prompt
    /// under "Revision requested:" with its previous result ([`Lifecycle::prompt_for`]).
    pub fn revise(&mut self, run: &str, key: &NodeKey, comment: String) -> Result<(), Refusal> {
        if self.open_gate(run, key)?.person_only_gates.contains(key) {
            return Err(start_gate_as_is());
        }
        let comment = comment.trim().to_string();
        if comment.is_empty() {
            return Err(Refusal::new(
                RefusalKind::WrongState,
                "A revision needs a comment.",
                "Say what to change.",
            ));
        }
        self.runtime
            .close_gate(run, key.clone(), BY_PERSON, None, Some(comment))
            .map_err(Refusal::runtime)?;
        self.note(run);
        Ok(())
    }

    /// Cancels the start gate of a built-in's `key`: the key fails with `GateCancelled`, never
    /// retried ([`Runtime::cancel_gate`]).
    pub fn cancel_gate(&mut self, run: &str, key: &NodeKey) -> Result<(), Refusal> {
        self.open_gate(run, key)?;
        self.runtime
            .cancel_gate(run, key.clone())
            .map_err(Refusal::runtime)?;
        self.note(run);
        Ok(())
    }

    /// Refuses closing the gate of `key` for a peer that cannot attest a person (`attested`
    /// false) when the gate is a built-in's start gate: only a person at a window approves it.
    pub fn refuse_unattested(
        &self,
        run: &str,
        key: &NodeKey,
        attested: bool,
    ) -> Result<(), Refusal> {
        refuse_unattested(&self.state_of(run)?, key, attested)
    }

    /// The prompt the next try of `key` gets from `base`: when the last decision on its gate was
    /// a revision, the comment and the previous result follow under "Revision requested:".
    #[cfg(any(test, feature = "test-support"))]
    pub fn prompt_for(&self, run: &str, key: &NodeKey, base: &str) -> String {
        match self.state(run) {
            Some(state) => prompt_with_revision(&state, key, base),
            None => base.to_string(),
        }
    }

    /// The shell command that resumes the agent session of `key` (or of the last node with a
    /// session) in its worktree: `claude --resume <id>`.
    pub fn resume_command(&self, run: &str, key: Option<&NodeKey>) -> Result<String, Refusal> {
        let entry = self.entry(run)?;
        let state = self.state_of(run)?;
        let definition = self
            .runtime
            .definition(run)
            .ok_or_else(|| unknown_run(run))?;
        let finished = state
            .finished
            .iter()
            .rev()
            .filter(|finished| key.is_none_or(|key| &finished.key == key))
            .find(|finished| finished.session_id.is_some())
            .ok_or_else(|| {
                Refusal::new(
                    RefusalKind::NoSession,
                    "No agent session of this run has been recorded yet.",
                    "Wait for an agent node to finish a try.",
                )
            })?;
        let session = finished.session_id.as_deref().unwrap_or_default();
        let kind = definition
            .node(&finished.key.node)
            .map(|node| agent_of(definition, node))
            .unwrap_or(AgentKind::Claude);
        // Every key of a run on a snapshot or in a work directory ran in that one tree.
        let directory = match finished.key.branch.last() {
            Some((fan, index)) if !entry.setup.branchless() => {
                branch_worktree_path(&entry.worktree.run_dir, fan, *index)
            }
            _ => entry.worktree.path.clone(),
        };
        let resume = match kind {
            AgentKind::Claude => format!("claude --resume {}", shell_quote(session)),
        };
        Ok(format!(
            "cd {} && {resume}",
            shell_quote(&directory.to_string_lossy())
        ))
    }
}

#[cfg(test)]
#[path = "commands_tests.rs"]
mod commands_tests;
