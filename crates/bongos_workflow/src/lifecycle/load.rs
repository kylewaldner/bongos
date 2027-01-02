use super::*;

/// A run another process drives, as its records on disk say.
pub(crate) struct ObservedRun {
    pub(super) entry: RunEntry,
    pub(super) definition: Definition,
    /// The replayed log of the current attempt.
    pub(super) state: RunState,
    /// The branches of the run's placed fans, from the same log.
    pub(super) branches: Vec<bongos_workflow_model::branch_jobs::BranchJob>,
    /// What `run.toml`, the current attempt's log and the `cleared` marker looked like when they
    /// were read: the run is read again once one differs.
    pub(super) stamps: [FileStamp; 3],
}

/// What reading a run's current log gave: its replay, the bytes read and its placed branches.
pub(super) struct ReadLog {
    pub(super) state: RunState,
    pub(super) len: u64,
    pub(super) branches: Vec<bongos_workflow_model::branch_jobs::BranchJob>,
}

/// The modification time and length of a file, `None` when it cannot be read.
pub(super) type FileStamp = Option<(std::time::SystemTime, u64)>;

pub(super) fn file_stamp(path: &Path) -> FileStamp {
    let metadata = fs::metadata(path).ok()?;
    Some((metadata.modified().ok()?, metadata.len()))
}

/// The stamps of the files of run directory `dir` whose current attempt's log is `events`.
pub(super) fn run_stamps(dir: &Path, events: &Path) -> [FileStamp; 3] {
    [
        file_stamp(&dir.join(RUN_FILE)),
        file_stamp(events),
        file_stamp(&dir.join(CLEARED_FILE)),
    ]
}

impl<R: Runner> Lifecycle<R> {
    /// Loads the runs a relaunch finds: `runs/<id>/run.toml` under every task directory of `tree`.
    /// A run whose directory holds the `cleared` marker, whose `run.toml` does not parse, that has
    /// no `events.jsonl` (or one that cannot be read or parsed), whose id repeats one already
    /// read in this batch, or whose task directory or record cannot be read is logged and skipped;
    /// the others still load. The definition revision comes from the log's last `DefinitionReloaded`. All loaded runs go to [`Runtime::load_all`] in one call, so orphan
    /// processes die in one grace period and a run with a started key and no finish comes back
    /// interrupted; each is bound to its attempt's worktree. Nothing resumes by itself. With no
    /// `runs/` directory this loads nothing and writes nothing. Takes no lock. A run already
    /// loaded is [`RuntimeError::Duplicate`] and none of these load; a log that cannot be opened
    /// skips only its run.
    #[cfg(any(test, feature = "test-support"))]
    pub fn load_runs(&mut self, tree: &WorkTree) -> Result<LoadReport, RuntimeError> {
        self.load_runs_where(tree, None, &[])
    }

    /// [`Self::load_runs`] of every task outside `skip_under` (the files folders of projects whose
    /// writer another process holds: their runs are that process's, and loading them here would
    /// stop its running nodes and write to its logs).
    pub fn load_runs_except(
        &mut self,
        tree: &WorkTree,
        skip_under: &[PathBuf],
    ) -> Result<LoadReport, RuntimeError> {
        self.load_runs_where(tree, None, skip_under)
    }

    /// [`Self::load_runs`] of only `runs`, those of them not loaded yet: what a take-back after a
    /// failed handover loads again (the runs that handover moved), beside the runs that never
    /// left. Runs another handover moved to another process stay there.
    pub fn load_new_runs(
        &mut self,
        tree: &WorkTree,
        runs: &[RunId],
    ) -> Result<LoadReport, RuntimeError> {
        self.load_runs_where(tree, Some(runs), &[])
    }

    fn load_runs_where(
        &mut self,
        tree: &WorkTree,
        only: Option<&[RunId]>,
        skip_under: &[PathBuf],
    ) -> Result<LoadReport, RuntimeError> {
        let skip_loaded = only.is_some();
        let mut report = LoadReport::default();
        let mut entries: Vec<RunEntry> = Vec::new();
        let mut specs: Vec<RunSpec> = Vec::new();
        let mut seen: std::collections::BTreeSet<RunId> = std::collections::BTreeSet::new();
        for task in tree.tasks() {
            if skip_under.iter().any(|files| task.dir.starts_with(files)) {
                continue;
            }
            let runs = bongos_work_model::layout::runs_dir(&task.dir);
            let listing = match fs::read_dir(&runs) {
                Ok(listing) => listing,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => {
                    skip(
                        &mut report,
                        &runs,
                        format!("cannot read the runs directory: {error}"),
                    );
                    continue;
                }
            };
            let mut dirs: Vec<PathBuf> = Vec::new();
            for entry in listing {
                match entry {
                    Ok(entry) if entry.path().is_dir() => dirs.push(entry.path()),
                    Ok(_) => {}
                    Err(error) => {
                        skip(&mut report, &runs, format!("cannot read an entry: {error}"))
                    }
                }
            }
            dirs.sort();
            let project = task.id().and_then(|id| project_of(tree, id));
            for dir in dirs {
                match self.read_run(tree, task, project.clone(), &dir) {
                    Ok(Some((entry, _))) if only.is_some_and(|only| !only.contains(&entry.id)) => {}
                    Ok(Some((entry, _)))
                        if skip_loaded && self.runs.iter().any(|run| run.id == entry.id) => {}
                    Ok(Some((entry, _))) if seen.contains(&entry.id) => skip(
                        &mut report,
                        &dir,
                        format!(
                            "run {} is already loaded from another task directory",
                            entry.id
                        ),
                    ),
                    Ok(Some((entry, spec))) => {
                        seen.insert(entry.id.clone());
                        entries.push(entry);
                        specs.push(spec);
                    }
                    Ok(None) => {}
                    Err(reason) => skip(&mut report, &dir, reason),
                }
            }
        }
        let orphans = self.runtime.load_all(specs)?;
        for (entry, orphans) in entries.into_iter().zip(orphans) {
            let orphans = match orphans {
                Ok(orphans) => orphans,
                Err(error) => {
                    skip(&mut report, &entry.dir, error.to_string());
                    continue;
                }
            };
            self.runtime
                .set_started_by(&entry.id, entry.record.started_by);
            self.runtime.set_unattended(
                &entry.id,
                entry.record.unattended.is_some_and(|choice| choice.value),
            );
            self.runtime.bind(&entry.id, entry.binding());
            report.loaded.push(entry.id.clone());
            report.orphans.push((entry.id.clone(), orphans));
            self.runs.push(entry);
        }
        // A run this process drives now is no longer shown from its records.
        self.observed
            .retain(|observed| !report.loaded.contains(&observed.entry.id));
        self.rebuild_start_waits(&report.loaded);
        // A run the app quit with while its start preflight ran has no tree: it never starts in
        // an empty one, but ends failed and cancelled so it holds nothing.
        let unmade: Vec<RunId> = self
            .runs
            .iter()
            .filter(|entry| {
                report.loaded.contains(&entry.id)
                    && !self.gated.contains_key(&entry.id)
                    && entry.worktree.path.as_os_str().is_empty()
                    && !self.runtime.has_begun(&entry.id)
                    && self.status(&entry.id).is_some_and(RunStatus::is_active)
            })
            .map(|entry| entry.id.clone())
            .collect();
        for id in unmade {
            // A crash between the two appends of a refusal left the run ended: only cancel it.
            if self.state(&id).is_some_and(|state| state.ended.is_some()) {
                if let Err(error) = self.runtime.cancel(&id) {
                    log::warn!("workflows: could not close out the unstarted run {id}: {error}");
                }
                continue;
            }
            let failure = bongos_workflow_model::Failure::new(
                bongos_workflow_model::FailureReason::WorktreeUnavailable,
                None,
                "The app quit before the start check of this run answered, so its worktree was \
                 never made. Start it again."
                    .to_string(),
            );
            if let Err(error) = self.runtime.refuse_start(&id, failure) {
                log::warn!("workflows: could not close out the unstarted run {id}: {error}");
            }
        }
        // A run queued at its workflow's instance limit waits again: every active loaded run that
        // has not begun (queued, or halted before it began) is held back, then the queued ones
        // are let start while their workflow has room, oldest first.
        for id in &report.loaded {
            if self.limited_before_begun(id) && self.status(id).is_some_and(RunStatus::is_active) {
                self.runtime.hold_back(id);
            }
        }
        self.release_instances();
        self.note_all();
        Ok(report)
    }

    /// Holds again each of `loaded` whose start waits on the environment: its log has the trees
    /// its start left (`StartDeferred`) and no node started. One whose wait of the whole run is
    /// open waits again, held with nothing made, for [`Self::clear_wait`]; one whose wait cleared
    /// before its trees were made (a crash between the two) has them made now. One whose wait was
    /// never written (a crash between the deferral and its wait) is left for the closeout of an
    /// unmade run. The preflight is not asked again either way.
    fn rebuild_start_waits(&mut self, loaded: &[RunId]) {
        for id in loaded {
            let Some(state) = self.state(id) else {
                continue;
            };
            let Some(deferred) = state.deferred_start.as_ref() else {
                continue;
            };
            if self.runtime.has_begun(id) || !self.status(id).is_some_and(RunStatus::is_active) {
                continue;
            }
            let waiting = state.env_waits.contains_key(&None);
            let unmade = self
                .entry(id)
                .is_ok_and(|entry| entry.worktree.path.as_os_str().is_empty());
            // Without a wait of the whole run ever written, the crash came between the two appends
            // of the deferral: the preflight refused the start, so the run is closed out as unmade.
            let waited = state.env_wait_count.contains_key(&None);
            if !waiting && (!unmade || !waited) {
                continue;
            }
            let trees = DeferredTrees::from_record(deferred);
            let held_back = self.limited_before_begun(id);
            self.gated.insert(id.clone(), Gated { held_back, trees });
            if waiting {
                log::info!("workflows: run {id} waits on the environment at its start again");
            } else {
                self.resume_gate(id);
            }
        }
    }

    /// One run directory: `Ok(None)` for a cleared run.
    fn read_run(
        &self,
        tree: &WorkTree,
        task: &Task,
        project: Option<String>,
        dir: &Path,
    ) -> Result<Option<(RunEntry, RunSpec)>, String> {
        Ok(self
            .read_run_state(tree, task, project, dir)?
            .map(|(entry, spec, _)| (entry, spec)))
    }

    /// [`Self::read_run`] with the replayed log of the current attempt and the number of bytes
    /// of the log that were read. Only reads.
    pub(super) fn read_run_state(
        &self,
        tree: &WorkTree,
        task: &Task,
        project: Option<String>,
        dir: &Path,
    ) -> Result<Option<(RunEntry, RunSpec, ReadLog)>, String> {
        if dir.join(CLEARED_FILE).exists() {
            return Ok(None);
        }
        let file = dir.join(RUN_FILE);
        let text = fs::read_to_string(&file).map_err(|error| format!("{RUN_FILE}: {error}"))?;
        let record = RunToml::parse(&text).map_err(|error| error.to_string())?;
        if dir
            .file_name()
            .is_none_or(|name| name.to_string_lossy() != record.id)
        {
            return Err(format!(
                "{RUN_FILE} names run {}, not this directory",
                record.id
            ));
        }
        let attempt = record
            .current_attempt()
            .ok_or_else(|| format!("{RUN_FILE} has no attempt"))?;
        let attempt_dir = attempt_dir(dir, attempt.n);
        if !attempt_dir.join(crate::runtime::EVENTS_FILE).is_file() {
            return Err(format!(
                "no {} in attempt {}",
                crate::runtime::EVENTS_FILE,
                attempt.n
            ));
        }
        // The log is authoritative for the revision: a `definition/<n>` directory with no
        // `DefinitionReloaded` is a reload that did not finish. This parse only reads; the
        // runtime's own open repairs a cut tail later.
        let events_path = attempt_dir.join(crate::runtime::EVENTS_FILE);
        let bytes = fs::read(&events_path)
            .map_err(|error| format!("{}: {error}", crate::runtime::EVENTS_FILE))?;
        let parsed =
            bongos_workflow_model::record::parse_log(&bytes).map_err(|error| error.to_string())?;
        let state = bongos_workflow_model::record::replay(&parsed.events);
        let rev = state.definition_rev.unwrap_or(0);
        let mut definition = read_definition(&definition_copy_dir(&attempt_dir, rev))?;
        self.reapply_start_overrides(&mut definition, &record);
        let checkout = match (&record.tree, &task.file) {
            (Some(RunTreeRecord::Repository { repo, base, .. }), _) => TaskCheckout {
                slug: task.slug.clone(),
                worktree: Some(repo.clone()),
                branch: Some(base.clone()),
            },
            (
                Some(
                    RunTreeRecord::Snapshot { .. }
                    | RunTreeRecord::Work
                    | RunTreeRecord::Existing { .. },
                ),
                _,
            )
            | (None | Some(RunTreeRecord::Lane { .. }), None) => TaskCheckout {
                slug: task.slug.clone(),
                worktree: None,
                branch: None,
            },
            (None | Some(RunTreeRecord::Lane { .. }), Some(file)) => {
                TaskCheckout::from_task(task.slug.clone(), file)
            }
        };
        let worktree = match &record.tree {
            Some(RunTreeRecord::Snapshot { .. }) => RunWorktree {
                // The snapshot is no run directory: the run's own directory is its work directory.
                // It is no repository of the run's, so no git directory is recorded or looked up.
                run_dir: project_work_dir(&task.dir, &record.id),
                path: PathBuf::from(&attempt.worktree),
                branch: attempt.branch.clone(),
                git_dir: PathBuf::new(),
            },
            Some(RunTreeRecord::Existing { path }) => RunWorktree {
                // The directory is the caller's, and no repository of the run's.
                run_dir: project_work_dir(&task.dir, &record.id),
                path: path.clone(),
                branch: String::new(),
                git_dir: PathBuf::new(),
            },
            Some(RunTreeRecord::Work) => {
                // The work directory is where the project folder has it, whatever the record says.
                let work = project_work_dir(&task.dir, &record.id);
                RunWorktree {
                    run_dir: work.clone(),
                    path: work,
                    branch: String::new(),
                    git_dir: PathBuf::new(),
                }
            }
            _ => {
                let mut worktree = attempt_worktree(attempt, &checkout)?;
                // The attempt that ran in the lane's tree keeps its own run directory beside it.
                if let Some(RunTreeRecord::Lane { path, run_dir }) = &record.tree
                    && *path == worktree.path
                {
                    worktree.run_dir = run_dir.clone();
                }
                worktree
            }
        };
        let setup = setup_of(&record, tree, &task.dir, &self.checkouts);
        let task_id = record.task_id.clone();
        let spec = RunSpec {
            id: record.id.clone(),
            definition,
            attempt_dir,
            loop_bound: attempt
                .loop_bound
                .unwrap_or(self.settings.limits.loop_bound),
        };
        let entry = RunEntry {
            id: record.id.clone(),
            task_id,
            project,
            task: checkout,
            dir: dir.to_path_buf(),
            record,
            worktree,
            rev,
            setup,
        };
        let branches =
            bongos_workflow_model::branch_jobs::branch_jobs(&parsed.events, &|_, _| None);
        Ok(Some((
            entry,
            spec,
            ReadLog {
                state,
                len: bytes.len() as u64,
                branches,
            },
        )))
    }

    /// `workflow: clear finished`, the first half: every run that ended succeeded or was
    /// cancelled leaves the lifecycle. A run with no repository has its work directory removed
    /// first ([`remove_project_work_dir`], nothing outside it). Its `cleared` marker is written
    /// (and synced), then the run is dropped from the runtime; a run whose work directory or
    /// marker cannot be written stays listed and is reported in [`ClearOutcome::failed`]. A failed run counts as active and stays, and so does
    /// every other active run: the status is read again here, so a run that became active again
    /// is never cleared. A second call finds nothing to do. The caller holds the lifecycle lock,
    /// which serializes this against a tick or a command. Nothing is written when no run is
    /// finished.
    pub fn clear_finished(&mut self) -> ClearOutcome {
        let finished: Vec<RunId> = self
            .runs
            .iter()
            .filter(|entry| {
                self.status(&entry.id)
                    .is_some_and(|status| !status.is_active())
            })
            .map(|entry| entry.id.clone())
            .collect();
        let mut outcome = ClearOutcome::default();
        for id in finished {
            let Some(index) = self.runs.iter().position(|entry| entry.id == id) else {
                continue;
            };
            if self.status(&id).is_none_or(RunStatus::is_active) {
                continue;
            }
            // A run with no repository takes its work directory with it, before its marker, so
            // a directory that cannot be removed leaves the run listed to clear again.
            if self.runs[index].setup.work_dir {
                let entry = &self.runs[index];
                let removed = entry
                    .dir
                    .parent()
                    .filter(|runs| runs.file_name().is_some_and(|name| name == RUNS_DIR))
                    .and_then(Path::parent)
                    .ok_or_else(|| {
                        std::io::Error::new(
                            std::io::ErrorKind::InvalidInput,
                            format!("{} is not in a runs directory", entry.dir.display()),
                        )
                    })
                    .and_then(|project_dir| remove_project_work_dir(project_dir, &entry.id));
                if let Err(error) = removed {
                    log::error!(
                        "workflows: could not remove the work directory of run {id}: {error}"
                    );
                    outcome.failed.push((id, error.to_string()));
                    continue;
                }
            }
            let marker = self.runs[index].dir.join(CLEARED_FILE);
            if let Err(error) = fs::File::create(&marker).and_then(|file| file.sync_all()) {
                log::error!(
                    "workflows: could not mark run {id} cleared ({}): {error}",
                    marker.display()
                );
                outcome.failed.push((id, error.to_string()));
                continue;
            }
            self.runtime.remove(&id);
            self.runs.remove(index);
            self.statuses.remove(&id);
            outcome.cleared.push(id);
        }
        outcome
    }

    /// The output fields of the held result of `key`, for `workflow: approve` with an edit: the
    /// fields its node declares that the result has, in declaration order. Empty when the node or
    /// its result is not there.
    pub fn gate_fields(&self, run: &str, key: &NodeKey) -> Vec<GateField> {
        let Some(state) = self.state(run) else {
            return Vec::new();
        };
        let Some(node) = self
            .runtime
            .definition(run)
            .and_then(|definition| definition.node(&key.node))
        else {
            return Vec::new();
        };
        let Some(Value::Object(result)) = state
            .last_finish(key)
            .and_then(|finished| finished.result.clone())
        else {
            return Vec::new();
        };
        node.output
            .iter()
            .filter_map(|field| {
                Some(GateField {
                    name: field.name.clone(),
                    field_type: field.field_type.clone(),
                    value: result.get(&field.name)?.clone(),
                })
            })
            .collect()
    }

    /// The text of `workflow: dump engine`: every loaded run with its id, status, keys in flight,
    /// queue position and cost against the cap, then the tries in flight per kind of node.
    pub fn dump_text(&self) -> String {
        use std::fmt::Write as _;
        let cap = self.runtime.limits().run_max_cost_usd;
        let mut text = String::from("workflow engine\n");
        let _ = writeln!(text, "runs: {}", self.runs.len());
        let mut kinds: BTreeMap<String, usize> = BTreeMap::new();
        for entry in &self.runs {
            let state = self.state(&entry.id);
            let status = state
                .as_ref()
                .map_or("unknown", |state| RunStatus::of(state).label());
            let cost = state.as_ref().map_or(0.0, |state| state.cost_usd);
            let queue = match self.runtime.queue_position(&entry.id) {
                Some(position) => format!("queue position {position}"),
                None => "not queued".to_string(),
            };
            let cap_text = match cap {
                Some(cap) => format!("cap ${cap:.2}"),
                None => "no cap".to_string(),
            };
            let in_flight = self.runtime.in_flight(&entry.id);
            let keys = if in_flight.is_empty() {
                "none".to_string()
            } else {
                in_flight
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            let _ = writeln!(
                text,
                "run {} task {} workflow {}: {status}; in flight: {keys}; {queue}; cost ${cost:.2}, {cap_text}",
                entry.id, entry.task_id, entry.record.workflow
            );
            let definition = self.runtime.definition(&entry.id);
            for key in &in_flight {
                let kind = definition
                    .and_then(|definition| {
                        definition.node(&key.node).map(|node| (definition, node))
                    })
                    .map_or_else(
                        || "unknown".to_string(),
                        |(definition, node)| match node.kind.value {
                            NodeKind::Agent => {
                                format!("agent ({:?})", agent_of(definition, node)).to_lowercase()
                            }
                            NodeKind::Program => match &node.use_node {
                                Some(name) => format!("built-in {}", name.value),
                                None => "program".to_string(),
                            },
                        },
                    );
                *kinds.entry(kind).or_default() += 1;
            }
        }
        if kinds.is_empty() {
            text.push_str("tries in flight: none\n");
        } else {
            text.push_str("tries in flight by kind:\n");
            for (kind, count) in &kinds {
                let _ = writeln!(text, "  {kind}: {count}");
            }
        }
        text
    }
}

#[cfg(test)]
#[path = "load_tests.rs"]
mod load_tests;
