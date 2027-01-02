use super::*;

pub(super) fn dispatch_body(plan: &HostedPlan) -> String {
    let mut out = header("bongos dispatch");
    out.push_str("on:\n  workflow_dispatch:\n  repository_dispatch:\n    types:\n");
    let _ = writeln!(out, "      - {DISPATCH_EVENT}");
    let _ = write!(out, "  schedule:\n    - cron: {}\n", quoted(REVIVER_CRON));
    let pushes = !plan.host.is_separate();
    if pushes {
        out.push_str(&render_push_trigger(&[], &[DEFINITIONS_PATHS]));
    } else {
        // A `push` trigger of the repository that hosts the workflows: a push to its branch wakes
        // the dispatcher, whose sweep asks the remote for the tip.
        let watched = plan.host_push_branches();
        if !watched.is_empty() {
            out.push_str(&render_push_trigger(&watched, &[]));
        }
    }
    out.push_str(permissions(plan));
    out.push_str(&concurrency(DISPATCH_EVENT));
    out.push_str(DEFAULTS);

    // One key per name: the project and Actions tokens may share a secret. With the fan file, the
    // code repositories' default tokens too (never another named token): the pass deletes the
    // refs of finished fans. With alerts on, the alert token: the pass opens and updates the
    // alert issues.
    let fans = plan.caps.fan_out > 0;
    // With a warm run, the tokens of the warm repositories too: the dispatcher reads their trees.
    let warm_tokens: BTreeSet<&str> = plan
        .warm
        .iter()
        .filter_map(|warm| {
            plan.repositories
                .iter()
                .find(|repository| repository.name == warm.repository)
        })
        .map(|repository| repository.token.as_str())
        .collect();
    let names: BTreeSet<&str> = plan
        .secrets
        .iter()
        .filter(|secret| {
            matches!(
                secret.role,
                SecretRole::ProjectToken
                    | SecretRole::ProjectRepository
                    | SecretRole::Actions
                    | SecretRole::AlertToken
            ) || (secret.role == SecretRole::RepositoryToken
                && !plan.is_scoped_token(secret)
                && (fans || warm_tokens.contains(secret.name.as_str())))
        })
        .map(|secret| secret.name.as_str())
        .collect();
    let mut env = secret_env(names);
    env.push((ENGINE_ID_ENV.into(), DISPATCHER_ENGINE.into()));
    env.push((DATA_DIR_ENV.into(), DATA_DIR.into()));
    env.push((ROLE_ENV.into(), "dispatcher".into()));
    env.extend(run_env());

    let mut steps: Vec<Step> = mask_step(plan).into_iter().collect();
    // A hung install or clone must not hold the job to its limit: each gets a few minutes, never
    // more than the job.
    let setup_minutes = plan.timing.dispatch_job_minutes.min(5);
    let mut install = install_step(plan, RunnerShell(control_platform(plan)));
    install.timeout_minutes = Some(setup_minutes);
    steps.push(install);
    let mut clone = clone_step(plan);
    clone.timeout_minutes = Some(setup_minutes);
    steps.push(clone);
    let mut dispatch = Step::run(
        "Dispatch",
        format!(
            "{} github dispatch --project {}\n",
            shell(HEADLESS),
            shell(PROJECT_DIR)
        ),
    )
    .id("bongos-dispatch");
    if plan.tokens.actions_uses_job_token() {
        dispatch = dispatch.env(GITHUB_TOKEN_ENV, "${{ github.token }}".into());
    }
    steps.push(dispatch);
    steps.push(rearm_step(plan));

    Job {
        name: "dispatch",
        // A push wakes the dispatcher only on the default branch.
        condition: pushes.then(|| {
            "github.event_name != 'push' || github.ref == format('refs/heads/{0}', github.event.repository.default_branch)".into()
        }),
        runs_on: control_label(plan),
        environment: None,
        timeout_minutes: Some(plan.timing.dispatch_job_minutes),
        env,
        steps,
        ..Job::default()
    }
    .render(&mut out);
    out
}

/// The last step of the dispatch job: a pass that failed before arming the next timer (state read,
/// install, clone, rate limit, timeout) would stall the pipeline until the hourly schedule, so
/// this step starts the timer workflow. It never arms twice, and never arms after three failed
/// passes in a row. Its own failure must not hide the pass's failure.
fn rearm_step(plan: &HostedPlan) -> Step {
    let timer_name = TIMER_FILE.rsplit('/').next().unwrap_or(TIMER_FILE);
    let dispatch_name = DISPATCH_FILE.rsplit('/').next().unwrap_or(DISPATCH_FILE);
    let script = format!(
        r#"echo "::error::Dispatch pass failed; re-arming the timer"
api="$GITHUB_API_URL/repos/$GITHUB_REPOSITORY/actions/workflows"
get() {{
  curl --fail --silent --show-error --proto '=https' --retry 3 --retry-delay 5     -H "Authorization: Bearer ${ACTIONS_API_ENV}"     -H "Accept: application/vnd.github+json" "$1"
}}
for status in queued waiting pending requested; do
  if ! pending=$(get "$api/{timer_name}/runs?status=$status&per_page=1"); then
    echo "could not read the timer runs; not arming"
    exit 0
  fi
  if ! echo "$pending" | grep -Eq '"total_count":[[:space:]]*0[,}}[:space:]]'; then
    echo 'the timer is already armed'
    exit 0
  fi
done
if ! recent=$(get "$api/{dispatch_name}/runs?status=completed&per_page=3"); then
  echo "could not read the dispatch runs; not arming"
  exit 0
fi
if [ "$(echo "$recent" | grep -Eo '"conclusion":[[:space:]]*"failure"' | wc -l)" -ge 3 ]; then
  echo '::error::The last 3 dispatch passes failed; not re-arming the timer, the hourly schedule revives it'
  exit 0
fi
curl --fail --silent --show-error --proto '=https' --retry 3 --retry-delay 5 -X POST   -H "Authorization: Bearer ${ACTIONS_API_ENV}"   -H "Accept: application/vnd.github+json"   "$api/{timer_name}/dispatches"   -d "{{\"ref\":\"${DEFAULT_BRANCH_ENV}\"}}" || echo "could not arm the timer"
"#
    );
    let mut step = Step::run("Re-arm the timer after a failed pass", script).condition("failure()");
    if let Some(credential) = actions_credential(plan) {
        step = step.env(ACTIONS_API_ENV, credential);
    }
    step.env(
        DEFAULT_BRANCH_ENV,
        "${{ github.event.repository.default_branch }}".into(),
    )
}
