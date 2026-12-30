use super::*;

/// In the project repository: a push of the definitions to the default branch sends the
/// dispatcher's `repository_dispatch` to the workflow host with the wake token. It installs
/// nothing and reads no state.
pub(super) fn wake_body(plan: &HostedPlan) -> String {
    let mut out = header("bongos wake");
    out.push_str("on:\n");
    out.push_str(&render_push_trigger(&[], &[DEFINITIONS_PATHS]));
    out.push_str("permissions: {}\n");
    out.push_str(DEFAULTS);
    let host = wake_host(plan).map(|(owner, name)| format!("{owner}/{name}"));
    let script = match host {
        Some(host) => format!(
            r#"curl --fail --silent --show-error --proto '=https' --retry 3 --retry-delay 5 -X POST \
  -H "Authorization: Bearer ${WAKE_ENV}" \
  -H "Accept: application/vnd.github+json" \
  "$GITHUB_API_URL/repos/{host}/dispatches" \
  -d '{{"event_type":"{DISPATCH_EVENT}"}}'
"#
        ),
        None => "echo \"::error::the workflow host's URL names no owner and repository\"\nexit 1\n"
            .into(),
    };
    let mut step = Step::run("Wake the dispatcher", script);
    if let Some(wake) = plan.tokens.wake.as_deref() {
        step = step.env(WAKE_ENV, secret(wake));
    }
    Job {
        name: "wake",
        condition: Some(
            "github.ref == format('refs/heads/{0}', github.event.repository.default_branch)".into(),
        ),
        runs_on: CONTROL_LABEL.into(),
        environment: None,
        timeout_minutes: Some(5),
        env: Vec::new(),
        steps: vec![step],
        ..Job::default()
    }
    .render(&mut out);
    out
}
