use super::*;

pub(super) fn verify_body(plan: &HostedPlan) -> String {
    let mut out = header("bongos verify");
    out.push_str("run-name: bongos verify ${{ inputs.nonce }}\n");
    out.push_str(
        "on:\n  workflow_dispatch:\n    inputs:\n      nonce:\n        description: The nonce of the verify run\n        required: true\n        type: string\n",
    );
    out.push_str(permissions(plan));
    out.push_str(&concurrency(VERIFY_CONCURRENCY));
    out.push_str(DEFAULTS);
    let mut env = secret_env(plan.lane_env_names());
    env.push((ENGINE_ID_ENV.into(), VERIFY_ENGINE.into()));
    env.push((RUNNER_LABEL_ENV.into(), scalar(&control_label(plan))));
    env.push((DATA_DIR_ENV.into(), DATA_DIR.into()));
    env.push((ROLE_ENV.into(), "verify".into()));
    env.extend(run_env());
    let mut steps: Vec<Step> = mask_step(plan).into_iter().collect();
    steps.push(install_step(plan, RunnerShell(control_platform(plan))));
    steps.push(clone_step(plan));
    let mut verify = Step::run(
        "Verify",
        format!(
            "{} github verify-job --project {} --nonce \"${NONCE_ENV}\"\n",
            shell(HEADLESS),
            shell(PROJECT_DIR)
        ),
    )
    .id("bongos-verify")
    .env(NONCE_ENV, "${{ inputs.nonce }}".into());
    if plan.tokens.actions_uses_job_token() {
        verify = verify.env(GITHUB_TOKEN_ENV, "${{ github.token }}".into());
    }
    // With alerts on, the alert token, on this step only: a failed verify opens its alert issue.
    for secret in plan
        .secrets
        .iter()
        .filter(|secret| secret.role == SecretRole::AlertToken)
    {
        verify = verify.env(&secret.name, format!("${{{{ secrets.{} }}}}", secret.name));
    }
    steps.push(verify);
    steps.push(upload_logs_step(
        "verify",
        "verify-${{ inputs.nonce }}",
    ));
    Job {
        name: "verify",
        condition: None,
        runs_on: control_label(plan),
        environment: None,
        timeout_minutes: Some(plan.timing.verify_minutes),
        env,
        steps,
        ..Job::default()
    }
    .render(&mut out);
    out
}
