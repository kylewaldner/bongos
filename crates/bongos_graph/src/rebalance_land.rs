//! The landing of a full rebalancer run, from `before_end` (a run with a `rebalance-verify` node
//! that no landing started, [`bongos_graph_model::lands_at_end`]). The run's verified proposal is
//! applied to master's definitions within [`Bound::Full`] in a working copy made as the workflow:
//! the ops, the pins and exemptions in `definitions/lanes/lanes.toml`, and the stamp of the
//! result. The change is recorded as submitted by the run (so the declared scope approves its
//! tasks; the lane table is outside every scope and waits for `project: approve`), the report is
//! stored as `graph/rebalance/<digest>` with `agent = true` (so the amending check that runs on
//! the change starts no second run) and the change lands with the report as its body.
//!
//! Idempotent by run, like the per-run landing of [`crate::edits`]: a change an `Ending` named
//! that landed is never made again, one whose landing was asked for is awaited again, and any
//! other open one is abandoned and built anew. A graph that needs no change lands nothing
//! ([`BALANCED`]) and the working copy is abandoned.

use anyhow::{Context as _, Result};
use bongos_graph_model::rebalance::{
    Analysis, Bound, Proposal, ProposalApplied, ProposalCtx, analyze, apply_proposal, report,
};
use bongos_lanes_model::parse as parse_lane_table;
use bongos_project_repo::{ChangeState, ProjectRepo};
use bongos_project_repo_model::ChangeMeta;
use bongos_project_repo_model::layout::DEFINITIONS_DIR;
use bongos_work_model::new_id;
use bongos_workflow::graph_edits::{RUN_END_STOPPED, RunEndRequest};
use chrono::{DateTime, Utc};
use gpui::AsyncApp;

use crate::edits::{
    OpenProject, PendingLandings, SubmittedRow, abandon, await_run_end, end_step, find_change,
    run_repo, workflow_author, working_copy, write_submitted_row,
};
use crate::lane_rules::with_rules;
use crate::ops_writer::write_ops;
use crate::rebalance_check::{
    lanes_path, recorded_stamp, stamp_of, tree_at, write_row, write_stamp,
};
use crate::rebalance_nodes::{Job, Loaded, parse_proposal};

/// What a rebalance that finds nothing to change says.
pub const BALANCED: &str = "graph is balanced; nothing to land";

/// The verified proposal in the `rebalance-verify` result of the run.
fn verified_proposal(result: &serde_json::Value) -> Result<Proposal, String> {
    let text = result
        .get("proposal")
        .and_then(serde_json::Value::as_str)
        .filter(|_| result.get("result").and_then(serde_json::Value::as_str) == Some("ok"))
        .ok_or("the rebalancer run has no verified proposal")?;
    parse_proposal(text).map_err(|problem| format!("the verified proposal: {problem}"))
}

/// The first line of a refusal, for the run's failure.
fn first_line(text: &str) -> &str {
    text.lines().next().unwrap_or(text)
}

/// What a rebalance changes in master: the applied proposal and the analysis before it.
struct Plan {
    loaded: Loaded,
    applied: ProposalApplied,
    before: Analysis,
    proposal: Proposal,
}

impl Plan {
    fn subject(&self) -> String {
        subject(&self.applied)
    }
}

/// "graph: rebalance (<n> edges, <m> tags, <k> splits)".
fn subject(applied: &ProposalApplied) -> String {
    format!(
        "graph: rebalance ({} edges, {} tags, {} splits)",
        applied.edges.len(),
        applied.tags.len(),
        applied.splits.len()
    )
}

/// Reads master's definitions and applies `proposal` to them within [`Bound::Full`].
async fn plan(target: &OpenProject, proposal: &Proposal) -> Result<Plan, String> {
    let repo = &target.repo;
    let commit = repo
        .shown_commit()
        .await
        .map_err(|error| format!("reading master of {}: {error:#}", target.title))?;
    let loaded = Job::full_at(repo.clone(), commit)
        .load_async()
        .await
        .map_err(|error| format!("reading the definitions of {}: {error:#}", target.title))?;
    let new_task_id = || new_id();
    let ctx = ProposalCtx {
        bound: Bound::Full,
        change: &loaded.summary,
        live: &loaded.facts,
        new_id: &new_task_id,
        edge_scope: crate::edge_scope::edge_scope(),
    };
    let applied = apply_proposal(&loaded.definitions, proposal, &ctx).map_err(|refusal| {
        format!(
            "the rebalancer's proposal no longer applies to master: {}",
            first_line(&refusal.to_string())
        )
    })?;
    let before = analyze(
        &loaded.change,
        &loaded.master,
        &loaded.summary,
        loaded.table.as_ref(),
        &loaded.settings,
        &loaded.facts,
    );
    Ok(Plan {
        loaded,
        applied,
        before,
        proposal: proposal.clone(),
    })
}

/// The landing of `request`'s rebalancer run; see the module documentation.
pub(crate) async fn run(
    mut request: RunEndRequest,
    projects: &[OpenProject],
    pending: &PendingLandings,
    now: DateTime<Utc>,
    cx: &mut AsyncApp,
) -> Result<(), String> {
    // Landed once: never made again.
    let landed = request.earlier_changes.iter().any(|id| {
        find_change(projects, id).is_some_and(|(_, row)| row.state == ChangeState::Landed)
    });
    if landed {
        return Ok(());
    }
    let result = request.verified.clone().unwrap_or_default();
    let proposal = verified_proposal(&result)?;
    let target = request
        .run_project
        .as_deref()
        .and_then(|id| projects.iter().find(|project| project.id() == id))
        .cloned()
        .ok_or("the rebalancer's project is not open")?;
    let step = end_step(&request);
    let author = workflow_author(&request.workflow, &request.run_id, &step);
    let id = request
        .change_id
        .clone()
        .or_else(|| request.earlier_changes.last().cloned());
    let found = id.as_deref().map(|id| (id, find_change(projects, id)));
    if let Some((id, None)) = &found {
        return Err(format!(
            "the change {id} of the rebalance is in a project that is not open"
        ));
    }
    // A change whose landing was asked for is awaited again.
    if let Some((id, Some((project, row)))) = found {
        let id = id.to_string();
        match row.state {
            ChangeState::Requested => {
                // The report was recorded with the change's first landing; master has not moved
                // past it, so the subject is made anew.
                let meta = match plan(&target, &proposal).await {
                    Ok(plan) => ChangeMeta::new(plan.subject(), author),
                    Err(_) => ChangeMeta::new("graph: rebalance", author),
                };
                return await_run_end(&request, &project, &id, meta, pending, cx).await;
            }
            // Made but never asked to land: built anew below.
            ChangeState::Open => abandon(&project.repo, &id, cx).await,
            ChangeState::Abandoned | ChangeState::Landed => {}
        }
    }

    let plan = plan(&target, &proposal).await?;
    let repo = target.repo.clone();
    let copy = working_copy(&repo, &request.run_id, &step, &author, now)
        .await
        .map_err(|error| format!("making the working copy: {error:#}"))?;
    let built = build(
        &plan,
        &copy.path,
        &repo,
        &request,
        &step,
        &copy.change_id,
        projects,
    );
    let (digest, report) = match built {
        Ok(Built::Balanced) => {
            abandon(&repo, &copy.change_id, cx).await;
            log::info!("rebalance of {}: {BALANCED}", target.title);
            return Ok(());
        }
        Ok(Built::Change { digest, report }) => (digest, report),
        Err(error) => {
            abandon(&repo, &copy.change_id, cx).await;
            return Err(format!("{error:#}"));
        }
    };
    // Recorded before its landing is asked for, so a restart finds the change again; never for
    // an attempt that stopped while the change was built.
    let record = std::mem::replace(&mut request.record_change, Box::new(|_, _| Ok(())));
    let recorded = cx.update(|cx| {
        if (request.current)(cx) {
            record(&copy.change_id, cx)
        } else {
            Err(RUN_END_STOPPED.to_string())
        }
    });
    if let Err(cause) = recorded {
        abandon(&repo, &copy.change_id, cx).await;
        return Err(cause);
    }
    if let Some(digest) = digest
        && let Err(error) = write_row(&repo, &digest, true, report.clone())
    {
        abandon(&repo, &copy.change_id, cx).await;
        return Err(format!("recording the rebalance of {digest}: {error:#}"));
    }
    let meta = ChangeMeta {
        body: report,
        ..ChangeMeta::new(plan.subject(), author)
    };
    await_run_end(&request, &target, &copy.change_id, meta, pending, cx).await
}

/// What writing the plan into the working copy left.
enum Built {
    /// Nothing differs from master and the stamp already matches.
    Balanced,
    /// A change to land; the digest of the stamp it lands, when the project has a lane table.
    Change {
        digest: Option<String>,
        report: String,
    },
}

/// Writes the plan into the working copy at `root`: the ops, the lane rules, the stamp, and the
/// row of the change as submitted by the run.
fn build(
    plan: &Plan,
    root: &std::path::Path,
    repo: &ProjectRepo,
    request: &RunEndRequest,
    step: &str,
    change_id: &str,
    projects: &[OpenProject],
) -> Result<Built> {
    let applied = &plan.applied;
    write_ops(root, &applied.ops)?;
    let table_file = root.join(DEFINITIONS_DIR).join(lanes_path());
    let rules = applied
        .lane_rules
        .as_ref()
        .filter(|rules| !rules.pins.is_empty() || !rules.exempt.is_empty());
    if let Some(rules) = rules {
        let text = std::fs::read_to_string(&table_file)
            .context("the project has no lane table to write the pins and exemptions into")?;
        let text = with_rules(&text, rules)?;
        std::fs::write(&table_file, text)
            .with_context(|| format!("writing {}", table_file.display()))?;
    }
    // The stamp is of the structure and the lane table the change lands.
    let table = match std::fs::read_to_string(&table_file) {
        Ok(text) => Some(parse_lane_table(&text).map_err(|error| {
            anyhow::anyhow!("the lane table: line {}: {}", error.line, error.message)
        })?),
        Err(_) => None,
    };
    let amended = tree_at(root, plan.loaded.facts.live.states())
        .context("the rebalanced definitions do not parse")?;
    let mut digest = None;
    let mut stamp_written = false;
    if let Some(table) = &table {
        let current =
            stamp_of(&amended, table).context("the rebalanced tree has no project to stamp")?;
        if recorded_stamp(root).as_ref() != Some(&current) {
            write_stamp(root, &current)?;
            stamp_written = true;
        }
        digest = Some(current.digest);
    }
    if applied.ops.is_empty() && rules.is_none() && !stamp_written {
        return Ok(Built::Balanced);
    }
    let run_repo = run_repo(request.run_project.as_deref(), projects, repo);
    let row = SubmittedRow {
        run_id: &request.run_id,
        node: step,
        decl: request.decl.as_ref(),
        definition_hash: &request.definition_hash,
        layer: &request.layer,
        submission: None,
    };
    write_submitted_row(&run_repo, change_id, row, repo.location().id.as_str())?;
    let after = analyze(
        &amended,
        &plan.loaded.master,
        &plan.loaded.summary,
        table.as_ref(),
        &plan.loaded.settings,
        &plan.loaded.facts,
    );
    let report = report(&plan.before, &after, &plan.proposal);
    Ok(Built::Change { digest, report })
}
