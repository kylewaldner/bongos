//! The start preflight of the tokens a workflow names: while `workflows.scoped_tokens` is on, a
//! run is refused at its start when a `token` of its definition (the workflow's or a node's) is
//! not declared by a repository of the run that has a `tokens` table. Whether a declared token is
//! held is decided when a node starts ([`crate::token_policy::node_edits`]), not here.
//!
//! The problems are one per name per node, worded to read after
//! [`crate::start_preflight::REFUSAL`]. A repository without a `tokens` table is not checked, and
//! a run another source starts is not preflighted at all ([`crate::start_preflight`]).

use std::sync::Arc;

use bongos_workflow_model::Definition;
use bongos_workflow_model::record::RunToml;
use gpui::{App, Task};
use settings::Settings as _;

use crate::WorkflowsSettings;
use crate::engine::WorkflowEngine;
use crate::start_preflight::{ProjectId, StartPreflight, StartPreflights};
use crate::token_policy::{DeclaredRepository, TokenGrants};

/// Registers the check with the start preflights, over `engine`'s runs.
pub(crate) fn register(engine: &WorkflowEngine, cx: &mut App) {
    StartPreflights::register(
        Arc::new(TokenPreflight {
            engine: engine.clone(),
        }),
        cx,
    );
}

struct TokenPreflight {
    engine: WorkflowEngine,
}

impl StartPreflight for TokenPreflight {
    fn check(&self, _project: &ProjectId, run: &RunToml, cx: &mut App) -> Task<Result<(), String>> {
        if !WorkflowsSettings::get_global(cx).scoped_tokens {
            return Task::ready(Ok(()));
        }
        let problems = {
            let lifecycle = self.engine.lifecycle();
            let runtime = lifecycle.runtime();
            match (
                runtime.token_grants_for(&run.id),
                runtime.definition(&run.id),
                lifecycle.binding(&run.id),
            ) {
                (TokenGrants::Read { repositories, .. }, Some(definition), Some(binding)) => {
                    let mut names = binding.setup.repositories.clone();
                    if names.is_empty()
                        && let Some(Ok(name)) = &binding.setup.project_repository
                    {
                        names.push(name.clone());
                    }
                    problems(definition, &repositories, &names)
                }
                // Off, unread or unknown: nothing is refused here; node start decides.
                _ => Vec::new(),
            }
        };
        Task::ready(if problems.is_empty() {
            Ok(())
        } else {
            Err(problems.join("\n"))
        })
    }
}

/// The problem lines of `definition` against the repositories of `names` among `repositories`
/// that declare a `tokens` table: one per undeclared name per node, and per repository.
pub(crate) fn problems(
    definition: &Definition,
    repositories: &[DeclaredRepository],
    names: &[String],
) -> Vec<String> {
    let workflow = &definition.name;
    let mut problems = Vec::new();
    for repository in repositories
        .iter()
        .filter(|repository| names.contains(&repository.name))
        .filter(|repository| !repository.named_tokens.is_empty())
    {
        let declared = repository.tokens();
        let undeclared = |token: &str| !declared.iter().any(|declared| declared.name == token);
        let line = |token: &str, whose: String| {
            format!(
                "token {token} of {} is not declared ({whose}workflow {workflow})",
                repository.name
            )
        };
        if let Some(token) = &definition.token
            && undeclared(&token.value)
        {
            problems.push(line(&token.value, String::new()));
        }
        for node in &definition.nodes {
            if let Some(token) = &node.token
                && undeclared(&token.value)
            {
                problems.push(line(&token.value, format!("node {}, ", node.name)));
            }
        }
    }
    problems
}
