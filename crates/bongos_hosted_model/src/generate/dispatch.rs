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
