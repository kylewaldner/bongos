use super::*;

/// The key of the job that warms `profile` in the warm file.
pub fn warm_job_key(profile: &str) -> String {
    format!("warm-{}", profile.replace('.', "_"))
}

/// The credential of the Actions API as a step's `env` entry: the job's own token or the declared
/// secret, under the name the cache words read.
pub(super) fn actions_env(plan: &HostedPlan) -> Option<(String, String)> {
    if plan.tokens.actions_uses_job_token() {
        Some((GITHUB_TOKEN_ENV.into(), "${{ github.token }}".into()))
    } else {
        plan.tokens
            .actions
            .as_deref()
            .map(|name| (ACTIONS_API_ENV.into(), secret(name)))
    }
}

/// A step of the warm file with the secrets it reads in its own `env`: the warm file's jobs hold
/// no secret in their job-level `env`.
pub(super) fn with_project_secrets(names: &[&Option<String>], mut step: Step) -> Step {
    for name in names.iter().copied().flatten() {
        if !step.env.iter().any(|(existing, _)| existing == name) {
            step = step.env(name, secret(name));
        }
    }
    step
}

/// The warm file: one job per profile with a `[warm]` table, run by `workflow_dispatch` with the
/// profile and its key set. A job restores the profile's keyed caches under the keys of the warm
/// repository's tree, builds when one of them missed, saves the caches the budget allows and
/// prunes the entries no longer wanted. The job's `env` holds no secret: each secret is on the
/// step that reads it. Each step that runs the headless binary holds the project token for the
/// host it starts; the build command inside the build step does not get it.
pub(super) fn warm_body(plan: &HostedPlan) -> String {
    let mut out = header("bongos warm");
    out.push_str("run-name: bongos warm ${{ inputs.profile }} ${{ inputs.key }}\n");
    out.push_str(
        "on:\n  workflow_dispatch:\n    inputs:\n      profile:\n        description: The profile whose caches this run warms\n        required: true\n        type: choice\n        options:\n",
    );
    for warm in &plan.warm {
        let _ = writeln!(out, "          - {}", scalar(&warm.profile));
    }
    out.push_str(
        "      key:\n        description: The key set of the profile this run warms\n        required: false\n        type: string\n        default: ''\n",
    );
    out.push_str(permissions(plan));
    out.push_str(DEFAULTS);
    out.push_str("jobs:\n");
    for warm in &plan.warm {
        warm_job(plan, warm).render_job(&mut out);
    }
    out
}

/// The id of the warm job's fit step of its `index`-th keyed cache (from 0), numbered like the
/// restore ids.
pub(super) fn cache_fit_id(index: usize) -> String {
    format!("bongos-cache-fit-{}", index + 1)
}

pub(super) fn warm_job(plan: &HostedPlan, warm: &PlanWarm) -> Job {
    let profile = warm.profile.as_str();
    let keys = cache_keys_id(0);
    let caches: Vec<&PlanCache> = plan
        .caches
        .iter()
        .filter(|cache| cache.profile == profile && cache.keyed.is_some())
        .collect();
    let run_word = |phase_word: &str| {
        format!(
            "{} github {phase_word} --project {} --profile {}",
            shell(HEADLESS),
            shell(PROJECT_DIR),
            shell(profile)
        )
    };
    let token = warm_token(plan, profile);
    // Every step that runs the headless binary starts an engine host, which needs the project
    // token to reach the bongos refs; the job's env holds none.
    let host_step = |step: Step| with_project_secrets(&[&plan.tokens.project], step);

    let mut env = vec![
        (ENGINE_ID_ENV.to_string(), format!("hosted-warm-{profile}")),
        (DATA_DIR_ENV.into(), DATA_DIR.into()),
        (ROLE_ENV.into(), "warm".into()),
    ];
    env.extend(run_env());

    let mut steps: Vec<Step> = mask_step(plan)
        .into_iter()
        .map(|step| with_project_secrets(&[&plan.tokens.project_repository], step))
        .collect();
    steps.push(install_step(
        plan,
        RunnerShell(Platform::from_label(
            warm.label.as_deref().unwrap_or(CONTROL_LABEL),
        )),
    ));
    steps.push(with_project_secrets(
        &[&plan.tokens.project_repository, &plan.tokens.project],
        clone_step(plan),
    ));

    let mut checkout = Step::run(
        &format!("Warm checkout {profile}"),
        format!("{} --phase checkout\n", run_word("warm")),
    )
    .id(&keys);
    if let Some(token) = token {
        checkout = checkout.env(token, secret(token));
    }
    steps.push(host_step(checkout));

    let mut restore_ids = Vec::new();
    for (index, cache) in caches.iter().enumerate() {
        let restore_id = format!("bongos-cache-restore-{}", index + 1);
        // With the cache limits on, an absolute path is claimed before the restore, as in a lane.
        let place_id = format!("bongos-cache-place-{}", index + 1);
        let places = claims_paths(plan, cache);
        if places {
            steps.push(host_step(cache_place_step(
                cache,
                keyed_index(plan, cache),
                &place_id,
                None,
            )));
        }
        steps.extend(keyed_restore_steps(
            cache,
            &keyed_paths(plan, cache),
            keyed_index(plan, cache),
            plan.cache.restore_minutes,
            &keys,
            &restore_id,
            None,
            places.then_some(place_id.as_str()),
            plan.cache_limits,
        ));
        restore_ids.push(restore_id);
    }

    // The build runs when some restore did not find its exact key.
    let mut build = Step::run(
        &format!("Warm build {profile}"),
        format!("{} --phase build\n", run_word("warm")),
    )
    .id(WARM_BUILD_STEP);
    if !restore_ids.is_empty() {
        let missed: Vec<String> = restore_ids
            .iter()
            .map(|id| format!("steps.{id}.outputs.cache-hit != 'true'"))
            .collect();
        build.condition = Some(condition_scalar(&missed.join(" || ")));
    }
    // The install steps of the profile run before the build when the setup is kept warm, under
    // the build's own condition, with only the host's project token in the step's environment.
    if plan.warm_setup {
        let mut install = Step::run(
            &format!("Warm install {profile}"),
            format!("{} --phase install\n", run_word("warm")),
        )
        .id(WARM_INSTALL_STEP)
        .env("PROJECT_DIR", PROJECT_DIR.into());
        install.condition = build.condition.clone();
        steps.push(host_step(install));
    }
    steps.push(host_step(build));

    let built = format!("steps.{WARM_BUILD_STEP}.outcome == 'success'");
    if !caches.is_empty() {
        // Under the cache limits, a fit step per missed cache measures it against its cap and
        // evicts the oldest entries before the budget step reads the usage.
        if plan.cache_limits {
            for (index, (cache, restore_id)) in caches.iter().zip(&restore_ids).enumerate() {
                let n = keyed_index(plan, cache);
                let mut fit = Step::run(
                    &format!("Cache fit {}/{}", cache.profile, cache.name),
                    format!("{} --index {n}\n", run_word("cache-fit")),
                )
                .id(&cache_fit_id(index))
                .condition(&condition_scalar(&format!(
                    "{built} && steps.{restore_id}.outputs.cache-hit != 'true'"
                )))
                .env("GITHUB_REPOSITORY", "${{ github.repository }}".into());
                fit.continue_on_error = true;
                if let Some(token) = token {
                    fit = fit.env(token, secret(token));
                }
                if let Some((name, value)) = actions_env(plan) {
                    fit = fit.env(&name, value);
                }
                steps.push(host_step(fit));
            }
        }
        let mut budget = Step::run(
            &format!("Cache budget {profile}"),
            format!("{}\n", run_word("cache-budget")),
        )
        .id("bongos-cache-budget")
        .condition(&condition_scalar(&built))
        .env("GITHUB_REPOSITORY", "${{ github.repository }}".into());
        budget.continue_on_error = true;
        if let Some((name, value)) = actions_env(plan) {
            budget = budget.env(&name, value);
        }
        steps.push(host_step(budget));
        for (index, (cache, restore_id)) in caches.iter().zip(&restore_ids).enumerate() {
            let n = keyed_index(plan, cache);
            // An unset `fit-<n>`, from a fit step that errored, counts as fit.
            let fits = if plan.cache_limits {
                format!(
                    " && steps.{}.outputs.fit-{n} != 'false'",
                    cache_fit_id(index)
                )
            } else {
                String::new()
            };
            steps.push(Step {
                name: format!("Save cache {}/{}", cache.profile, cache.name),
                condition: Some(condition_scalar(&format!(
                    "{built} && steps.bongos-cache-budget.outputs.save-{n} == 'true'{fits} && steps.{restore_id}.outputs.cache-hit != 'true'"
                ))),
                continue_on_error: true,
                uses: Some(CACHE_SAVE.uses()),
                with: vec![
                    ("path".into(), cache_paths(&keyed_paths(plan, cache))),
                    ("key".into(), format!("${{{{ steps.{keys}.outputs.key-{n} }}}}")),
                ],
                ..Step::default()
            });
        }
    }

    let mut prune = Step::run(
        &format!("Prune caches {profile}"),
        format!("{}\n", run_word("cache-prune")),
    )
    .id(WARM_PRUNE_STEP)
    .condition(&condition_scalar(&format!(
        "always() && steps.{keys}.outcome == 'success'"
    )))
    .env("GITHUB_REPOSITORY", "${{ github.repository }}".into());
    if let Some(token) = token {
        prune = prune.env(token, secret(token));
    }
    if let Some((name, value)) = actions_env(plan) {
        prune = prune.env(&name, value);
    }
    steps.push(host_step(prune));
    steps.push(upload_logs_step(
        &format!("warm {profile}"),
        &format!("warm-{profile}"),
    ));

    Job {
        name: "warm",
        key: Some(warm_job_key(profile)),
        condition: Some(condition_scalar(&format!("inputs.profile == '{profile}'"))),
        runs_on: warm
            .label
            .clone()
            .unwrap_or_else(|| CONTROL_LABEL.to_string()),
        concurrency: Some(format!(
            "      group: bongos-warm-{profile}\n      cancel-in-progress: false\n"
        )),
        timeout_minutes: Some(
            warm.minutes
                .unwrap_or(DEFAULT_WARM_MINUTES.min(plan.timing.provider_job_limit_minutes)),
        ),
        env,
        steps,
        ..Job::default()
    }
}
