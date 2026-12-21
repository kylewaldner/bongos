//! `github branch --project <checkout> --request <id> --round <round> --index <index>`: one branch
//! of a fan-out spread over hosted jobs, the step of each matrix job of the fan workflow. It runs
//! in the engine host of the checkout, a live writer or one this process starts and stops: the
//! host is prepared (`github prepare`: the clones of the code repositories and their credential
//! helpers), the runner preflight runs (`github preflight`), and then `github branch` runs the
//! branch ([`bongos_hosted::fan_branch`]). Its answer, one line naming ids and indexes only, is the
//! job's log; it exits 0 when the result was written or there was nothing to do, and non-zero when
//! no result was written (the driver's loss rule runs the index again) or the request was refused.

use serde_json::json;

use super::{Env, Outcome, ProjectRef};

/// What the word says when one of its three values is missing.
pub(super) const USAGE: &str =
    "github branch needs --request <id> --round <round> --index <index>";

/// How long the host's answer to `github branch` is waited for: the node may run for an hour
/// (the detached node's default deadline), and the fetch, push and write come around it.
pub(super) const ANSWER_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2 * 60 * 60);

/// Runs the branch `index` of `round` of the request `request` for `project`.
pub(super) fn run(
    project: &ProjectRef,
    request: &str,
    round: u32,
    index: u32,
    env: &dyn Env,
) -> Outcome {
    super::github_dispatch::in_host_steps(
        project,
        env,
        "bongos github branch",
        vec![
            ("prepare", json!({})),
            ("preflight", json!({})),
            (
                "branch",
                json!({ "request": request, "round": round, "index": index }),
            ),
        ],
    )
}
