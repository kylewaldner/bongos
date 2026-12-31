//! `github branch --project <checkout> --request <id> --round <round> --index <index>`: one branch
//! of a fan-out spread over hosted jobs, the step of each matrix job of the fan workflow. It runs
//! in the engine host of the checkout, a live writer or one this process starts and stops: the
//! host is prepared (`github prepare`: the clones of the code repositories and their credential
//! helpers), the runner preflight runs (`github preflight`), and then `github branch` runs the
//! branch ([`bongos_hosted::fan_branch`]). Its answer, one line naming ids and indexes only, is the
//! job's log; it exits 0 when the result was written or there was nothing to do, and non-zero when
//! no result was written (the driver's loss rule runs the index again) or the request was refused.

use bongos_hosted_model::github_request::GithubRequest;
#[cfg(test)]
pub(super) use bongos_hosted_model::github_request::{
    BRANCH_ANSWER_TIMEOUT, BRANCH_JOB_LIMIT_MINUTES,
};

use super::{Env, Outcome, ProjectRef};

/// What the word says when one of its three values is missing.
pub(super) const USAGE: &str = "github branch needs --request <id> --round <round> --index <index>";

/// Runs the branch `request` (a [`GithubRequest::Branch`]: the request's id, its round and the
/// branch's index) for `project`, after the host's prepare and preflight.
pub(super) fn run(project: &ProjectRef, request: GithubRequest, env: &dyn Env) -> Outcome {
    super::github_dispatch::in_host_steps(
        project,
        env,
        "bongos github branch",
        vec![GithubRequest::Prepare, GithubRequest::Preflight, request],
    )
}
