use super::*;

impl WorkflowEngine {
    /// Hands the graph edit fields of held tries to the sink, each in the background: its
    /// submission is recorded once the change is made, and its receipt ends the hold. With no
    /// sink set (turned off since the try was held) the field is refused at once.
    pub(super) fn submit_graph_edits(&self, cx: &mut App) {
        let submissions = self.lifecycle().runtime_mut().take_graph_edit_submissions();
        for submission in submissions {
            let run = submission.run.clone();
            let key = submission.key.clone();
            let refuse = |engine: &Self, cause: String, cx: &mut App| {
                let receipt = GraphEditReceipt::Refused {
                    change: None,
                    cause,
                };
                engine
                    .lifecycle()
                    .graph_edits_ended(&run, &key, receipt, &mut app_freeze(cx));
                engine.publish(cx);
            };
            let Some(sink) = GraphEditSinks::get(cx) else {
                refuse(self, GRAPH_EDITS_OFF.to_string(), cx);
                continue;
            };
            let Some(mut request) = self.graph_edit_request(submission) else {
                refuse(self, "the run's record is not loaded".to_string(), cx);
                continue;
            };
            let (submitted, told) = futures::channel::oneshot::channel();
            request.submitted = Some(submitted);
            let receipt = sink.submit(request, cx);
            let engine = self.clone();
            let (told_run, told_key) = (run.clone(), key.clone());
            cx.spawn(async move |cx| {
                if let Ok(note) = told.await {
                    let change = note.change;
                    let recorded = cx.update(|cx| {
                        let recorded = engine.lifecycle().runtime_mut().graph_edits_submitted(
                            &told_run,
                            &told_key,
                            &change.project,
                            &change.change_id,
                        );
                        if recorded == Ok(true) {
                            crate::node_status::NodeStatusSources::changed(cx);
                        }
                        recorded
                    });
                    // The sink lands the change only once the record names it.
                    note.recorded.send(recorded.map(|_| ())).ok();
                }
            })
            .detach();
            let engine = self.clone();
            cx.spawn(async move |cx| {
                let receipt = receipt.await;
                cx.update(|cx| {
                    let held = engine.lifecycle().graph_edits_ended(
                        &run,
                        &key,
                        receipt,
                        &mut app_freeze(cx),
                    );
                    if !held {
                        log::warn!(
                            "workflows: run {run}, {key}: graph edits ended after the key was let go"
                        );
                    }
                    engine.publish(cx);
                    crate::node_status::NodeStatusSources::changed(cx);
                });
            })
            .detach();
        }
    }

    /// What the sink needs about the run of `submission`, read from its record and definition.
    pub(super) fn graph_edit_request(
        &self,
        submission: GraphEditSubmission,
    ) -> Option<GraphEditRequest> {
        let run_project = self
            .projects
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&submission.run)
            .map(|repo| repo.location().id.clone());
        let lifecycle = self.lifecycle();
        let record = lifecycle.record(&submission.run)?;
        let attempt = record.attempts.last()?;
        let definition = lifecycle.runtime().definition(&submission.run)?;
        let decl = definition.graph_edits.clone();
        // Staged for the run's end exactly when its end lands them (a rebalancer's verify run
        // does even with no `land_at`).
        let land_at = if bongos_graph_model::lands_at_end(definition, record) {
            bongos_workflow_model::definition::LandAt::RunEnd
        } else {
            bongos_workflow_model::definition::LandAt::Step
        };
        let submitted_since_finish = lifecycle
            .runtime()
            .state(&submission.run)
            .and_then(|state| state.graph_edits_since_finish.get(&submission.key).cloned())
            .unwrap_or_default()
            .into_iter()
            .map(|(_, change_id)| change_id)
            .collect();
        Some(GraphEditRequest {
            run_id: submission.run.clone(),
            attempt: attempt.n,
            node: submission.key,
            field: submission.field,
            workflow: record.workflow.clone(),
            run_project,
            run_task: record.task_id.clone(),
            decl,
            definition_hash: attempt.definition_hash.clone(),
            layer: record.layer.clone(),
            batch: submission.batch,
            land_at,
            refs: submission.refs,
            earlier: submission.earlier,
            earlier_nodes: submission.earlier_nodes,
            submitted_since_finish,
            submitted: None,
        })
    }
}

/// A run a landing check asks for.
pub(crate) struct LandingRequest {
    pub(crate) workflow: String,
    pub(crate) target: LandingTarget,
    pub(crate) reply: LandingReply,
}

/// What a landing check's run is on.
pub(crate) enum LandingTarget {
    /// A task, by id.
    Task(String),
    /// The change itself, as a project run in its snapshot.
    Change(ChangeRun),
}

/// The text of `field` in the result of the node that routed to the failure end `failure` names,
/// trimmed; `None` when the run failed some other way or the field holds no text.
pub(super) fn failure_text(state: &RunState, failure: &Failure, field: &str) -> Option<String> {
    if failure.reason != FailureReason::FailureEndReached {
        return None;
    }
    let key = failure.node.as_ref()?;
    let result = state
        .finished
        .iter()
        .rev()
        .find(|finished| &finished.key == key)?
        .result
        .as_ref()?;
    let text = result.get(field)?.as_str()?.trim();
    (!text.is_empty()).then(|| text.to_string())
}

/// Hands the runs of landing checks to the engine's main-thread loop.
pub(super) struct EngineLandingRuns {
    pub(super) requests: futures::channel::mpsc::UnboundedSender<LandingRequest>,
}

impl LandingRuns for EngineLandingRuns {
    fn run(
        &self,
        workflow: &str,
        task_id: &str,
    ) -> futures::future::BoxFuture<'static, LandingRunEnd> {
        self.send(workflow, LandingTarget::Task(task_id.to_string()))
    }

    fn run_on_change(
        &self,
        workflow: &str,
        change: ChangeRun,
    ) -> futures::future::BoxFuture<'static, LandingRunEnd> {
        self.send(workflow, LandingTarget::Change(change))
    }

    fn run_on_change_report(
        &self,
        workflow: &str,
        change: ChangeRun,
    ) -> futures::future::BoxFuture<'static, LandingRunReport> {
        let (reply, report) = futures::channel::oneshot::channel();
        let request = LandingRequest {
            workflow: workflow.to_string(),
            target: LandingTarget::Change(change),
            reply: LandingReply::Report(reply),
        };
        let stopped = || {
            LandingRunReport::of_end(LandingRunEnd::NotStarted(
                "the workflow engine stopped".to_string(),
            ))
        };
        if self.requests.unbounded_send(request).is_err() {
            return Box::pin(std::future::ready(stopped()));
        }
        Box::pin(async move { report.await.unwrap_or_else(|_| stopped()) })
    }
}

impl EngineLandingRuns {
    fn send(
        &self,
        workflow: &str,
        target: LandingTarget,
    ) -> futures::future::BoxFuture<'static, LandingRunEnd> {
        let (reply, end) = futures::channel::oneshot::channel();
        let request = LandingRequest {
            workflow: workflow.to_string(),
            target,
            reply: LandingReply::End(reply),
        };
        if self.requests.unbounded_send(request).is_err() {
            return Box::pin(std::future::ready(LandingRunEnd::NotStarted(
                "the workflow engine stopped".to_string(),
            )));
        }
        Box::pin(async move {
            end.await.unwrap_or_else(|_| {
                LandingRunEnd::NotStarted("the workflow engine stopped".to_string())
            })
        })
    }
}

/// What settling a run reads, taken before any await.
#[derive(Clone)]
pub(super) struct SettleContext {
    pub(super) run: RunId,
    pub(super) workflow: String,
    pub(super) task_id: String,
    /// `None` for a group run, which completes no todo.
    pub(super) todo: Option<TodoRef>,
    pub(super) task: Option<Task>,
    pub(super) definition: Definition,
    pub(super) state: RunState,
    pub(super) checkout: TaskCheckout,
    pub(super) worktree: RunWorktree,
    pub(super) attempt_dir: PathBuf,
    pub(super) merge_is_ship: bool,
}
