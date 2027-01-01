use super::*;

/// The branch jobs of a fan-out spread over hosted jobs: one matrix entry per index of a round,
/// on the runner label the request names. It restores the caches of the label's profiles and
/// never saves one, has no `concurrency` group and reads only the repository contents.
pub(super) fn fan_body(plan: &HostedPlan) -> String {
    let labels = hosted_labels(plan);
    let mut out = header("bongos fan");
    out.push_str("run-name: bongos fan ${{ inputs.request }} r${{ inputs.round }}\n");
    out.push_str("on:\n  workflow_dispatch:\n    inputs:\n");
    for (input, description) in [
        ("request", "The id of the fan request"),
        ("round", "The round of the request this run runs"),
        ("indexes", "The indexes this run runs, as a JSON list"),
    ] {
        let _ = write!(
            out,
            "      {input}:\n        description: {description}\n        required: true\n        type: string\n"
        );
    }
    out.push_str(
        "      label:\n        description: The runner label of the branch jobs\n        required: true\n        type: choice\n        options:\n",
    );
    for label in &labels {
        let _ = writeln!(out, "          - {}", scalar(label));
    }
    out.push_str("permissions:\n  contents: read\n");
    out.push_str(DEFAULTS);

    // The secrets a lane job's engine holds for one task, and no more: the project token and the
    // project repository's URL (the clone and the records), the code repositories' default tokens
    // (any of them may be the task repository the branch fetches and pushes; never another named
    // token or a read token),
    // and the agent's credential as the lane job gives it. No profile secret a node variable
    // binds, no Actions credential and no wake token.
    let names = plan.fan_branch_env_names();
    let mut env = secret_env(names);
    env.push((
        ENGINE_ID_ENV.into(),
        format!("{BRANCH_ENGINE_PREFIX}-${{{{ inputs.request }}}}-${{{{ matrix.index }}}}"),
    ));
    env.push((RUNNER_LABEL_ENV.into(), "${{ inputs.label }}".into()));
    env.push((DATA_DIR_ENV.into(), DATA_DIR.into()));
    env.push((ROLE_ENV.into(), "branch".into()));
    env.extend(run_env());

    let mut steps: Vec<Step> = mask_step(plan).into_iter().collect();
    // The caches the branch restores, each with the labels whose kinds use it.
    let restored: Vec<(&PlanCache, Vec<&str>)> = if plan.fan.cache == FanCache::Restore {
        plan.caches
            .iter()
            .map(|cache| {
                let cache_labels: Vec<&str> = labels
                    .iter()
                    .copied()
                    .filter(|label| {
                        plan.kinds
                            .iter()
                            .any(|kind| kind.label == *label && cache.kinds.contains(&kind.name))
                    })
                    .collect();
                (cache, cache_labels)
            })
            .filter(|(_, cache_labels)| !cache_labels.is_empty())
            .collect()
    } else {
        Vec::new()
    };
    for (cache, cache_labels) in restored.iter().filter(|(cache, _)| cache.keyed.is_none()) {
        let prefix = cache_prefix(cache);
        steps.push(Step {
            name: format!("Restore cache {}/{}", cache.profile, cache.name),
            condition: Some(label_condition(cache_labels)),
            uses: Some(CACHE_RESTORE.uses()),
            with: vec![
                ("path".into(), cache_paths(&cache.paths)),
                ("key".into(), format!("{prefix}${{{{ github.run_id }}}}")),
                ("restore-keys".into(), format!("{prefix}\n")),
            ],
            ..Step::default()
        });
    }
    steps.push(install_step(
        plan,
        RunnerShell(
            plan.kinds
                .first()
                .map_or_else(Platform::default, |kind| kind.platform),
        ),
    ));
    steps.push(clone_step(plan));
    let keyed: Vec<(&PlanCache, Vec<&str>)> = restored
        .into_iter()
        .filter(|(cache, _)| cache.keyed.is_some() && lane_restores(plan, cache))
        .collect();
    steps.extend(keyed_cache_steps(plan, &keyed));
    steps.push(
        Step::run(
            "Run the branch",
            format!(
                "{} github branch --project {} --request \"${FAN_REQUEST_ENV}\" --round \"${FAN_ROUND_ENV}\" --index \"${FAN_INDEX_ENV}\"\n",
                shell(HEADLESS),
                shell(PROJECT_DIR)
            ),
        )
        .id(BRANCH_STEP)
        .env(FAN_REQUEST_ENV, "${{ inputs.request }}".into())
        .env(FAN_ROUND_ENV, "${{ inputs.round }}".into())
        .env(FAN_INDEX_ENV, "${{ matrix.index }}".into()),
    );

    steps.push(upload_logs_step(
        "fan",
        "fan-${{ inputs.request }}-${{ matrix.index }}",
    ));

    Job {
        name: FAN_JOB,
        title: Some("branch ${{ matrix.index }}".into()),
        runs_on: "${{ inputs.label }}".into(),
        strategy: Some(format!(
            "      fail-fast: false\n{}      matrix:\n        index: ${{{{ fromJSON(inputs.indexes) }}}}\n",
            // Under the job budget each round's matrix holds only admitted indexes.
            if plan.budget.is_some() {
                String::new()
            } else {
                format!("      max-parallel: {}\n", plan.caps.fan_out)
            }
        )),
        timeout_minutes: Some(plan.fan.job_minutes),
        env,
        steps,
        ..Job::default()
    }
    .render(&mut out);
    out
}
