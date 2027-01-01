use super::*;

impl WorkflowEngine {
    /// The routing table landed for the project of each run, read at every refresh through the
    /// app's [`crate::model_routing::RoutingSeam`]; empty while none is set.
    pub(super) fn routing_of_runs(
        &self,
        cx: &App,
    ) -> BTreeMap<RunId, crate::model_routing::LandedRouting> {
        if !cx.has_global::<crate::model_routing::RoutingSeam>() {
            return BTreeMap::new();
        }
        let projects = self
            .projects
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        projects
            .into_iter()
            .filter_map(|(run, repo)| {
                crate::model_routing::RoutingSeam::read(&repo, cx).map(|landed| (run, landed))
            })
            .collect()
    }

    /// The runs whose project's `runs.unsandboxed` refuses unsandboxed starts, read at every
    /// refresh ([`sandbox_switch::refusing_runs`]). The loaded runs whose project is not known
    /// yet are placed again first; those still unplaced refuse too (fail closed).
    pub(super) fn refusing_runs(&self, cx: &App) -> BTreeSet<RunId> {
        self.place_unplaced(cx);
        let projects = self
            .projects
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let values = projects
            .into_iter()
            .map(|(run, repo)| {
                let value = (self.lookup.switch_of)(&repo);
                (run, value)
            })
            .collect::<Vec<_>>();
        let mut misread = self.misread.lock().unwrap_or_else(PoisonError::into_inner);
        let mut refusing = sandbox_switch::refusing_runs(values, &misread);
        *misread = refusing.misread;
        drop(misread);
        for warning in refusing.warnings {
            log::warn!("workflows: {warning}");
        }
        refusing.runs.extend(
            self.unplaced
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .iter()
                .cloned(),
        );
        refusing.runs
    }

    /// [`Self::place_runs`] of the loaded runs whose project is not known yet, when there are any
    /// and the work tree is loaded.
    pub(super) fn place_unplaced(&self, cx: &App) {
        let unplaced = self
            .unplaced
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        if unplaced.is_empty() {
            return;
        }
        if let Some(tree) = self.writes.tree(cx) {
            self.place_runs(unplaced, &tree, cx);
        }
    }

    /// Records the project repository of each of `runs` (loaded from disk, so the start never
    /// recorded it) for [`Self::refusing_runs`] and the restore holds. A run whose subject is not
    /// in `tree`, or whose new-format project's repository is not open yet, stays unplaced: it
    /// refuses unsandboxed starts and is placed again at every refresh. A run of an old-format
    /// project has no project repository and nothing to place.
    pub(super) fn place_runs(
        &self,
        runs: impl IntoIterator<Item = RunId>,
        tree: &WorkTree,
        cx: &App,
    ) {
        let subjects: Vec<(RunId, Option<RunSubject>)> = {
            let lifecycle = self.lifecycle();
            runs.into_iter()
                .map(|run| {
                    let subject = lifecycle.record(&run).map(|record| record.subject.clone());
                    (run, subject)
                })
                .collect()
        };
        let mut placed = Vec::new();
        let mut unplaced = Vec::new();
        let mut done = Vec::new();
        for (run, subject) in subjects {
            let task = match &subject {
                // A run no longer loaded has nothing to place.
                None => None,
                Some(RunSubject::Task { id }) => tree.task_by_id(id),
                Some(RunSubject::Project { id }) => tree
                    .projects
                    .iter()
                    .map(|project| &project.task)
                    .find(|task| task.id() == Some(id.as_str())),
            };
            match (subject.is_some(), task) {
                (false, _) => done.push(run),
                (true, None) => unplaced.push(run),
                (true, Some(task)) => match (self.lookup.repo_of)(task, cx) {
                    Some(repo) => placed.push((run, repo)),
                    None if task.definition.is_some() => unplaced.push(run),
                    None => done.push(run),
                },
            }
        }
        {
            let mut projects = self.projects.lock().unwrap_or_else(PoisonError::into_inner);
            for (run, repo) in &placed {
                projects.insert(run.clone(), repo.clone());
            }
        }
        let mut waiting = self.unplaced.lock().unwrap_or_else(PoisonError::into_inner);
        for run in placed.iter().map(|(run, _)| run).chain(&done) {
            waiting.remove(run);
        }
        for run in unplaced {
            if waiting.insert(run.clone()) {
                log::warn!(
                    "workflows: run {run}: its project is not open yet, so it starts nothing unsandboxed until it is"
                );
            }
        }
    }

    /// Reads again, from their records, the runs of the projects another process writes (a
    /// window that is a client of an engine host), so the Runs panel, the status item, the
    /// needs-you list and the run view show them ([`Lifecycle::observe_runs`]). Only the runs whose
    /// files changed are read again; nothing is written, no lock is taken and nothing drives them
    /// here. A change tells the views, never the engine's observers: those act on runs this
    /// process drives.
    pub fn refresh_observed_runs(&self, cx: &mut App) {
        let held = files_held_elsewhere(cx);
        let changed = if held.is_empty() {
            self.lifecycle().observe_runs(&WorkTree::default(), &[])
        } else {
            let Some(tree) = self.writes.tree(cx) else {
                return;
            };
            self.lifecycle().observe_runs(&tree, &held)
        };
        if changed {
            NeedsYouRegistry::changed(cx);
            crate::status_item::changed(cx);
            crate::run_view::refresh_views(cx);
        }
    }
}
