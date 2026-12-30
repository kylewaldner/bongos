use super::*;

pub(super) fn timer_body(plan: &HostedPlan) -> String {
    let mut out = header("bongos timer");
    out.push_str("on:\n  workflow_dispatch:\n");
    out.push_str(permissions(plan));
    out.push_str(&concurrency(TIMER_ENVIRONMENT));
    out.push_str(DEFAULTS);
    let _ = writeln!(
        out,
        "# The wait timer of environment {TIMER_ENVIRONMENT} ({} minutes) spaces the ticks; after it, \
         this job starts the dispatcher and does nothing else.",
        plan.timing.timer_minutes
    );
    let dispatch_name = DISPATCH_FILE.rsplit('/').next().unwrap_or(DISPATCH_FILE);
    let script = format!(
        r#"curl --fail --silent --show-error --proto '=https' --retry 3 --retry-delay 5 -X POST \
  -H "Authorization: Bearer ${ACTIONS_API_ENV}" \
  -H "Accept: application/vnd.github+json" \
  "$GITHUB_API_URL/repos/$GITHUB_REPOSITORY/actions/workflows/{dispatch_name}/dispatches" \
  -d "{{\"ref\":\"${DEFAULT_BRANCH_ENV}\"}}"
"#
    );
    let mut step = Step::run("Start the dispatcher", script);
    if let Some(credential) = actions_credential(plan) {
        step = step.env(ACTIONS_API_ENV, credential);
    }
    step = step.env(
        DEFAULT_BRANCH_ENV,
        "${{ github.event.repository.default_branch }}".into(),
    );
    Job {
        name: "timer",
        condition: None,
        runs_on: control_label(plan),
        environment: Some(TIMER_ENVIRONMENT),
        timeout_minutes: Some(5),
        env: Vec::new(),
        steps: vec![step],
        ..Job::default()
    }
    .render(&mut out);
    out
}
