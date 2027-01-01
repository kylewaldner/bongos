use super::*;

pub(super) fn lane_body(plan: &HostedPlan, kind: &PlanKind) -> String {
    let name = &kind.name;
    let is_trigger = plan
        .firing_kinds()
        .iter()
        .any(|firing| firing.name == *name);
    let runner = RunnerShell(kind.platform);
    let mut out = header(&format!("bongos lane {name}"));
    let _ = writeln!(out, "run-name: bongos {name}-${{{{ inputs.slot }}}}");
    out.push_str(
        "on:\n  workflow_dispatch:\n    inputs:\n      slot:\n        description: The lane slot this job fills\n        required: true\n        type: string\n",
    );
    if is_trigger {
        out.push_str(
            "      firing:\n        description: The trigger firing this job runs, if any\n        required: false\n        type: string\n        default: ''\n",
        );
    }
    out.push_str(permissions(plan));
    out.push_str(&concurrency(&format!(
        "bongos-lane-{name}-${{{{ inputs.slot }}}}"
    )));
    out.push_str(DEFAULTS);

    let mut env = secret_env(plan.lane_env_names_of(name));
    env.push((
        ENGINE_ID_ENV.into(),
        format!("hosted-{name}-${{{{ inputs.slot }}}}"),
    ));
    env.push((RUNNER_LABEL_ENV.into(), scalar(&kind.label)));
    env.push((DATA_DIR_ENV.into(), DATA_DIR.into()));
    env.push((ROLE_ENV.into(), "lane".into()));
    env.extend(run_env());

    let caches: Vec<(usize, &PlanCache)> = plan
        .caches
        .iter()
        .filter(|cache| cache.kinds.contains(name))
        .enumerate()
        .collect();

    let mut steps: Vec<Step> = mask_step(plan).into_iter().collect();
    for (_, cache) in caches.iter().filter(|(_, cache)| cache.keyed.is_none()) {
        let prefix = cache_prefix(cache);
        steps.push(Step {
            name: format!("Restore cache {}/{}", cache.profile, cache.name),
            uses: Some(CACHE_RESTORE.uses()),
            with: vec![
                ("path".into(), cache_paths(&cache.paths)),
                ("key".into(), format!("{prefix}${{{{ github.run_id }}}}")),
                ("restore-keys".into(), format!("{prefix}\n")),
            ],
            ..Step::default()
        });
    }
    steps.push(install_step(plan, runner));
    steps.push(clone_step(plan));
    let keyed: Vec<(&PlanCache, Vec<&str>)> = caches
        .iter()
        .filter(|(_, cache)| cache.keyed.is_some() && lane_restores(plan, cache))
        .map(|(_, cache)| (*cache, Vec::new()))
        .collect();
    steps.extend(keyed_cache_steps(plan, &keyed));

    let mut job_script = format!(
        "set -- github job --project {} --kind {}\n",
        shell(PROJECT_DIR),
        shell(name)
    );
    if is_trigger {
        let _ = write!(
            job_script,
            "if [ -n \"${{{FIRING_ENV}:-}}\" ]; then\n  set -- \"$@\" --firing \"${FIRING_ENV}\"\nfi\n",
        );
    }
    let _ = writeln!(job_script, "{} \"$@\"", shell(HEADLESS));
    let mut job = Step::run("Run the lane", job_script).id(JOB_STEP);
    let mut finish = Step::run("Finish", format!("{} github finish\n", shell(HEADLESS)))
        .id(FINISH_STEP)
        .condition("always()");
    if plan.tokens.actions_uses_job_token() {
        job = job.env(GITHUB_TOKEN_ENV, "${{ github.token }}".into());
        finish = finish.env(GITHUB_TOKEN_ENV, "${{ github.token }}".into());
    }
    if is_trigger {
        job = job.env(FIRING_ENV, "${{ inputs.firing }}".into());
    }
    steps.push(job);
    steps.push(finish);

    for (index, cache) in caches
        .iter()
        // A keyed cache is never saved here, whatever its `saved_by`.
        .filter(|(_, cache)| cache.keyed.is_none() && cache.saved_by.contains(name))
    {
        let key_id = format!("bongos-cache-key-{}", index + 1);
        let mut script = format!("cd {}\nkey=\"$(\n  {{\n", shell(PROJECT_DIR));
        for file in &cache.key_files {
            let file = shell(file);
            let sum = runner.sha256_file(&file);
            let _ = writeln!(
                script,
                "    if [ -f {file} ]; then {sum}; else echo \"absent \"{file}; fi"
            );
        }
        for variable in &cache.key_env {
            let _ = writeln!(
                script,
                "    printf '%s=%s\\n' {variable} \"${{{variable}:-}}\""
            );
        }
        if cache.key_files.is_empty() && cache.key_env.is_empty() {
            // Nothing keys the cache, so each run saves a new one.
            script.push_str("    echo \"$GITHUB_RUN_ID\"\n");
        }
        let _ = write!(
            script,
            "  }} | {} | cut -c1-32\n)\"\necho \"key=$key\" >> \"$GITHUB_OUTPUT\"\n",
            runner.sha256_of_stdin()
        );
        let condition = format!("always() && steps.{JOB_STEP}.outcome != 'skipped'");
        steps.push(
            Step::run(
                &format!("Cache key {}/{}", cache.profile, cache.name),
                script,
            )
            .id(&key_id)
            .condition(&condition),
        );
        steps.push(Step {
            name: format!("Save cache {}/{}", cache.profile, cache.name),
            condition: Some(condition),
            uses: Some(CACHE_SAVE.uses()),
            with: vec![
                ("path".into(), cache_paths(&cache.paths)),
                (
                    "key".into(),
                    format!(
                        "{}${{{{ steps.{key_id}.outputs.key }}}}",
                        cache_prefix(cache)
                    ),
                ),
            ],
            ..Step::default()
        });
    }

    steps.push(upload_logs_step(
        &format!("lane {name}"),
        &format!("lane-{name}-${{{{ inputs.slot }}}}"),
    ));

    Job {
        name: LANE_JOB,
        condition: None,
        runs_on: kind.label.clone(),
        environment: None,
        timeout_minutes: Some(plan.timing.provider_job_limit_minutes),
        env,
        steps,
        ..Job::default()
    }
    .render(&mut out);
    out
}

/// The hosted kinds' runner labels, in kind order, each once.
pub(super) fn hosted_labels(plan: &HostedPlan) -> Vec<&str> {
    let mut out: Vec<&str> = Vec::new();
    for kind in &plan.kinds {
        if !out.contains(&kind.label.as_str()) {
            out.push(&kind.label);
        }
    }
    out
}

/// An `if:` that holds when the `label` input is one of `labels`. A label is a single-quoted
/// string of the expression; the whole is single-quoted for YAML unless it is plain.
pub(super) fn label_condition(labels: &[&str]) -> String {
    let expression = label_expression(labels);
    let plain = expression
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b" ._-'=|/".contains(&b));
    if plain {
        expression
    } else {
        quoted(&expression)
    }
}

/// The expression of [`label_condition`], not yet a YAML scalar.
pub(super) fn label_expression(labels: &[&str]) -> String {
    labels
        .iter()
        .map(|label| format!("inputs.label == {}", quoted(label)))
        .collect::<Vec<_>>()
        .join(" || ")
}
