use super::*;
use crate::actions::is_pinned;
use crate::plan::fixtures::{Fixture, host_is_project, private_with_host};

const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";
const SOLO_URL: &str = "https://example.com/solo-org/solo-definitions.git";
const PRIVATE_URL: &str = "https://example.com/private-org/private-definitions.git";

fn options() -> GenerateOptions {
    GenerateOptions {
        definitions_commit: COMMIT.into(),
    }
}

/// A fixture's plan with `caps.fan_out` set, and its files.
fn with_fan_out(fixture: Fixture, fan_out: u32) -> (HostedPlan, Vec<GeneratedFile>) {
    let mut fixture = fixture;
    fixture.hosted.caps.fan_out = fan_out;
    let plan = fixture.build().unwrap();
    let files = generate(&plan, &options());
    (plan, files)
}

/// The fixtures with no fan file (`caps.fan_out = 0`): the plain golden files.
fn solo() -> (HostedPlan, Vec<GeneratedFile>) {
    with_fan_out(host_is_project(), 0)
}

fn private() -> (HostedPlan, Vec<GeneratedFile>) {
    with_fan_out(private_with_host(), 0)
}

fn both() -> Vec<(HostedPlan, Vec<GeneratedFile>)> {
    vec![solo(), private()]
}

/// The fixtures with a fan cap, so the fan file is generated.
fn solo_fan() -> (HostedPlan, Vec<GeneratedFile>) {
    with_fan_out(host_is_project(), 3)
}

fn private_fan() -> (HostedPlan, Vec<GeneratedFile>) {
    with_fan_out(private_with_host(), 5)
}

fn both_fan() -> Vec<(HostedPlan, Vec<GeneratedFile>)> {
    vec![solo_fan(), private_fan()]
}

fn get<'a>(files: &'a [GeneratedFile], path: &str) -> &'a GeneratedFile {
    files
        .iter()
        .find(|file| file.path == path)
        .unwrap_or_else(|| panic!("no file {path}"))
}

const GOLDEN_SOLO: &[(&str, &str)] = &[
    (
        DISPATCH_FILE,
        include_str!("golden/host_is_project/bongos-dispatch.yml"),
    ),
    (
        TIMER_FILE,
        include_str!("golden/host_is_project/bongos-timer.yml"),
    ),
    (
        VERIFY_FILE,
        include_str!("golden/host_is_project/bongos-verify.yml"),
    ),
    (
        ".github/workflows/bongos-lane-implement.yml",
        include_str!("golden/host_is_project/bongos-lane-implement.yml"),
    ),
];

const GOLDEN_PRIVATE: &[(&str, &str)] = &[
    (
        DISPATCH_FILE,
        include_str!("golden/private_with_host/bongos-dispatch.yml"),
    ),
    (
        TIMER_FILE,
        include_str!("golden/private_with_host/bongos-timer.yml"),
    ),
    (
        VERIFY_FILE,
        include_str!("golden/private_with_host/bongos-verify.yml"),
    ),
    (
        ".github/workflows/bongos-lane-implement.yml",
        include_str!("golden/private_with_host/bongos-lane-implement.yml"),
    ),
    (
        ".github/workflows/bongos-lane-finish.yml",
        include_str!("golden/private_with_host/bongos-lane-finish.yml"),
    ),
    (
        WAKE_FILE,
        include_str!("golden/private_with_host/bongos-wake.yml"),
    ),
];

fn assert_golden(files: &[GeneratedFile], golden: &[(&str, &str)]) {
    let paths: Vec<&str> = files.iter().map(|file| file.path.as_str()).collect();
    let expected: Vec<&str> = golden.iter().map(|(path, _)| *path).collect();
    assert_eq!(paths, expected);
    for (file, (path, content)) in files.iter().zip(golden) {
        assert_eq!(
            file.content, *content,
            "{path} differs from its golden file"
        );
    }
}

#[test]
fn generate_golden_files_of_a_project_that_hosts_its_workflows() {
    let (_, files) = solo();
    assert_golden(&files, GOLDEN_SOLO);
    assert!(
        files
            .iter()
            .all(|file| file.target == FileTarget::WorkflowHost)
    );
}

#[test]
fn generate_golden_files_of_a_private_project_with_a_declared_host() {
    let (_, files) = private();
    assert_golden(&files, GOLDEN_PRIVATE);
    let wake = get(&files, WAKE_FILE);
    assert_eq!(wake.target, FileTarget::ProjectRepository);
    assert!(
        wake.content
            .contains("/repos/owner/actions-host/dispatches")
    );
    assert!(wake.content.contains("${{ secrets.WAKE_TOKEN }}"));
    assert!(wake.content.contains(DEFINITIONS_PATHS));
    // It installs nothing and reads no state.
    assert!(!wake.content.contains("bongos-headless"));
    assert!(!wake.content.contains(HOSTED_ROOT));
}

#[test]
fn generate_a_plan_with_no_hosted_kind_gives_only_dispatch_timer_and_verify() {
    let files = generate(&HostedPlan::default(), &options());
    let paths: Vec<&str> = files.iter().map(|file| file.path.as_str()).collect();
    assert_eq!(paths, [DISPATCH_FILE, TIMER_FILE, VERIFY_FILE]);
    // Even with a separate host, no kind means no lane and no wake file.
    let plan = HostedPlan {
        host: WorkflowHost::Repository("actions-host".into()),
        ..HostedPlan::default()
    };
    assert_eq!(generate(&plan, &options()).len(), 3);
}

/// The keys of the lane job's `env`.
fn job_env(content: &str) -> Vec<String> {
    let mut lines = content.lines().skip_while(|line| *line != "    env:");
    lines.next().expect("the job has env");
    lines
        .take_while(|line| line.starts_with("      ") && !line.starts_with("       "))
        .map(|line| line.trim().split(':').next().unwrap().to_string())
        .collect()
}

#[test]
fn generate_lane_env_is_exactly_the_declared_secrets_and_seven_bongos_names() {
    for (plan, files) in both() {
        for kind in &plan.kinds {
            let lane = get(&files, &lane_file(&kind.name));
            let mut expected: Vec<String> = plan
                .lane_env_names_of(&kind.name)
                .into_iter()
                .map(String::from)
                .collect();
            expected.extend(HOSTED_ENV_NAMES.iter().map(|name| name.to_string()));
            assert_eq!(job_env(&lane.content), expected, "{}", lane.path);
            for name in plan.lane_env_names_of(&kind.name) {
                assert!(
                    lane.content
                        .contains(&format!("      {name}: ${{{{ secrets.{name} }}}}\n"))
                );
            }
            assert!(lane.content.contains(&format!(
                "      BONGOS_ENGINE_ID: hosted-{}-${{{{ inputs.slot }}}}\n",
                kind.name
            )));
        }
    }
    let bongos: Vec<&str> = HOSTED_ENV_NAMES
        .iter()
        .copied()
        .filter(|name| name.starts_with("BONGOS_"))
        .collect();
    assert_eq!(bongos.len(), 7);
}

/// Lines with a URL whose authority carries a credential or an expression.
fn credential_urls(content: &str) -> Vec<&str> {
    content
        .lines()
        .filter(|line| {
            line.contains("x-access-token")
                || line.match_indices("://").any(|(index, _)| {
                    let authority: String = line[index + 3..]
                        .chars()
                        .take_while(|c| !matches!(c, '/' | ' ' | '"' | '\''))
                        .collect();
                    authority.contains('@') || authority.contains('$')
                })
        })
        .collect()
}

#[test]
fn generate_no_url_carries_a_credential() {
    for (_, files) in both() {
        for file in &files {
            assert_eq!(
                credential_urls(&file.content),
                Vec::<&str>::new(),
                "{}",
                file.path
            );
        }
    }
    // The check itself finds one.
    assert_eq!(
        credential_urls("git clone https://x-access-token:${{ secrets.T }}@github.com/o/r").len(),
        1
    );
    assert_eq!(credential_urls("https://${TOKEN}@example.com/o/r").len(), 1);
}

fn top_level_permissions(content: &str) -> String {
    let mut lines = content
        .lines()
        .skip_while(|line| !line.starts_with("permissions:"));
    let first = lines.next().expect("permissions are set");
    let mut out = vec![first.to_string()];
    out.extend(
        lines
            .take_while(|line| line.starts_with(' '))
            .map(String::from),
    );
    out.join("\n")
}

#[test]
fn generate_permissions_hold_only_what_the_actions_token_needs() {
    // The job's own token: actions write and nothing else.
    let (_, files) = solo();
    for file in &files {
        assert_eq!(
            top_level_permissions(&file.content),
            "permissions:\n  actions: write",
            "{}",
            file.path
        );
    }
    // An Actions secret: the job's token needs nothing.
    let (_, files) = private();
    for file in &files {
        assert_eq!(
            top_level_permissions(&file.content),
            "permissions: {}",
            "{}",
            file.path
        );
        assert!(!file.content.contains("github.token"));
    }
}

#[test]
fn generate_no_artifact_upload_and_no_pull_request_or_workflow_run_trigger() {
    for (_, files) in both() {
        for file in &files {
            for banned in ["pull_request", "pull_request_target", "workflow_run"] {
                assert!(!file.content.contains(banned), "{} has {banned}", file.path);
            }
            // The only artifact upload is the failure-only log upload.
            assert_eq!(
                file.content.matches("upload-artifact").count(),
                file.content.matches("Upload logs").count(),
                "{}",
                file.path
            );
            assert_eq!(
                file.content.matches("upload-artifact").count(),
                file.content.matches("if: failure() || cancelled()").count(),
                "{}",
                file.path
            );
        }
    }
}

/// Asserts the last step of the job section `job` is the failure-only log upload, named `artifact`.
fn assert_last_step_uploads_logs(job: &str, artifact: &str, what: &str) {
    let last = job
        .rsplit("\n      - name: ")
        .next()
        .unwrap_or_else(|| panic!("{what}: no steps"));
    assert!(last.starts_with("'Upload logs"), "{what}: last step {last}");
    assert!(
        last.contains("        if: failure() || cancelled()\n"),
        "{what}"
    );
    assert!(
        last.contains("        uses: actions/upload-artifact@"),
        "{what}"
    );
    assert!(last.contains("          retention-days: 3\n"), "{what}");
    assert!(
        last.contains("          if-no-files-found: ignore\n"),
        "{what}"
    );
    assert!(
        last.contains(&format!("          name: {artifact}")),
        "{what}"
    );
    assert!(last.contains("github.run_attempt"), "{what}");
    // Only named log folders, never the whole temp dir or a bare root.
    assert!(
        last.contains("            /tmp/bongos-hosted/data/logs/engine-host-*.log\n"),
        "{what}"
    );
    assert!(
        last.contains("            ~/.local/state/bongos/warm/*-build.log\n"),
        "{what}"
    );
    assert!(!last.contains("path: /tmp/bongos-hosted\n"), "{what}");
    assert!(!last.contains("            /tmp/bongos-hosted\n"), "{what}");
    assert!(!last.contains("            /tmp\n"), "{what}");
}

#[test]
fn generate_failed_lane_verify_fan_and_warm_jobs_upload_their_logs_last() {
    for (plan, files) in both() {
        for kind in &plan.kinds {
            let lane = &get(&files, &lane_file(&kind.name)).content;
            assert_last_step_uploads_logs(
                lane,
                &format!(
                    "bongos-logs-lane-{}-${{{{ inputs.slot }}}}-${{{{ github.run_attempt }}}}",
                    kind.name
                ),
                &kind.name,
            );
        }
        let verify = &get(&files, VERIFY_FILE).content;
        assert_last_step_uploads_logs(
            verify,
            "bongos-logs-verify-${{ inputs.nonce }}-${{ github.run_attempt }}",
            "verify",
        );
    }
    for (_, files) in both_fan() {
        let fan = &get(&files, FAN_PATH).content;
        assert_last_step_uploads_logs(
            fan,
            "bongos-logs-fan-${{ inputs.request }}-${{ matrix.index }}-${{ github.run_attempt }}",
            "fan",
        );
    }
    let (plan, files) = keyed();
    let warm = &get(&files, WARM_FILE).content;
    let jobs: Vec<&str> = warm.split("\n  warm-").skip(1).collect();
    assert_eq!(jobs.len(), plan.warm.len());
    for (job, warm_plan) in jobs.iter().zip(&plan.warm) {
        assert_last_step_uploads_logs(
            job,
            &format!(
                "bongos-logs-warm-{}-${{{{ github.run_attempt }}}}",
                warm_plan.profile
            ),
            &warm_plan.profile,
        );
    }
}

#[test]
fn generate_every_uses_is_pinned_to_a_commit() {
    let mut seen = 0;
    for (_, files) in both() {
        for file in &files {
            for line in file.content.lines() {
                let line = line.trim_start().trim_start_matches("- ");
                if let Some(uses) = line.strip_prefix("uses:") {
                    seen += 1;
                    assert!(is_pinned(uses.trim()), "{}: {line}", file.path);
                    let (action, _) = uses.trim().split_once('@').unwrap();
                    assert!(crate::actions::ALL.iter().any(|a| a.action == action));
                }
            }
        }
    }
    assert!(seen > 0);
}

#[test]
fn generate_run_name_carries_the_kind_and_the_slot() {
    for (plan, files) in both() {
        for kind in &plan.kinds {
            let lane = get(&files, &lane_file(&kind.name));
            assert!(lane.content.contains(&format!(
                "\nrun-name: bongos {}-${{{{ inputs.slot }}}}\n",
                kind.name
            )));
            assert!(lane.content.contains(&format!(
                "  group: bongos-lane-{}-${{{{ inputs.slot }}}}\n  cancel-in-progress: false\n",
                kind.name
            )));
            assert!(
                lane.content
                    .contains(&format!("    runs-on: {}\n", kind.label))
            );
            let trigger = plan.trigger_kind.as_deref() == Some(kind.name.as_str());
            assert_eq!(lane.content.contains("      firing:\n"), trigger);
        }
    }
}

#[test]
fn generate_lane_steps_come_in_order() {
    let (_, files) = solo();
    let lane = &get(&files, &lane_file("implement")).content;
    let order = [
        "Mask the project repository",
        "Restore cache ci/cargo",
        "Install bongos-headless",
        "Clone the project repository",
        "id: bongos-job",
        "id: bongos-finish",
        "Save cache ci/cargo",
        "Upload logs lane implement",
    ];
    let positions: Vec<usize> = order
        .iter()
        .map(|needle| lane.find(needle).unwrap_or_else(|| panic!("no {needle}")))
        .collect();
    assert!(
        positions.windows(2).all(|pair| pair[0] < pair[1]),
        "{positions:?}"
    );
    assert!(lane.contains("        id: bongos-finish\n        if: always()\n"));
    assert!(lane.contains("--git-credential PROJECT_TOKEN"));
    // The helper options come after `clone`, so git stores them in the checkout's config.
    assert!(lane.contains("git clone -c credential.helper= -c \"credential.helper=!"));
    assert!(!lane.contains("git -c credential.helper="));
    assert!(lane.contains("github job --project '/tmp/bongos-hosted/project' --kind 'implement'"));
    // A cache that is never saved has no save step.
    let (_, files) = private();
    let lane = &get(&files, &lane_file("finish")).content;
    assert!(lane.contains("Restore cache ci/npm"));
    assert!(!lane.contains("Save cache"));
}

#[test]
fn generate_install_checks_the_sum_of_the_pinned_or_newest_release() {
    let (_, files) = solo();
    let lane = &get(&files, &lane_file("implement")).content;
    assert!(lane.contains("version='0.4.7'\n"));
    assert!(lane.contains("base='https://example.com/owner/repo/releases/download/v0.4.7'\n"));
    let check = lane.find("sha256sum --check --strict").unwrap();
    let unpack = lane.find("tar -xzf").unwrap();
    assert!(check < unpack);
    assert!(lane.contains("archive=\"bongos-headless-$version-linux-x86_64.tar.gz\""));
    let (_, files) = private();
    let lane = &get(&files, &lane_file("implement")).content;
    assert!(lane.contains("version=\"${tag#v}\"\n"));
    assert!(lane.contains("tag=\"${url##*/}\""));
}

/// The install step of the lane of `kind` in `plan`.
fn install_script(plan: &HostedPlan) -> String {
    let files = generate(plan, &options());
    let lane = &get(&files, &lane_file("implement")).content;
    let start = lane.find("Install bongos-headless").expect("install step");
    let end = lane[start..].find("\n      - name:").expect("end") + start;
    lane[start..end].to_string()
}

#[test]
fn release_address_generate_install_downloads_a_pinned_release_from_its_tag() {
    let (plan, _) = solo();
    let script = install_script(&plan);
    assert!(
        script.contains("base='https://example.com/owner/repo/releases/download/v0.4.7'\n"),
        "{script}"
    );
    assert!(script.contains("\"$base/$1\""), "{script}");
    assert!(!script.contains("source="), "{script}");
    assert!(!script.contains("/latest"), "{script}");
    assert!(
        script.contains("--retry 3 --retry-delay 5 --max-time 300"),
        "{script}"
    );
}

#[test]
fn release_address_generate_install_resolves_the_newest_release_once_and_downloads_from_its_tag() {
    let (plan, _) = private();
    let script = install_script(&plan);
    assert!(
        script.contains("'https://example.com/owner/repo/releases/latest'"),
        "{script}"
    );
    assert!(
        script.contains("--write-out '%{url_effective}'"),
        "{script}"
    );
    assert!(script.contains("tag=\"${url##*/}\""), "{script}");
    assert!(
        script.contains("base='https://example.com/owner/repo/releases/download'\"/$tag\""),
        "{script}"
    );
    assert!(script.contains("\"$base/$1\""), "{script}");
    assert!(!script.contains("sort -V"), "{script}");
    assert_eq!(script.matches("--max-time 300").count(), 2, "{script}");
    let check = script.find("sha256sum --check --strict").unwrap();
    assert!(script.find("fetch SHA256SUMS").unwrap() < check);
}

#[test]
fn release_address_generate_install_of_an_unaddressable_pin_fails_with_its_reason() {
    let (mut plan, _) = solo();
    plan.release_source = Some("https://example.com/files/bongos".into());
    let script = install_script(&plan);
    assert!(
        script.contains("::error::release pin 0.4.7 cannot be downloaded"),
        "{script}"
    );
    assert!(!script.contains("curl"), "{script}");
}

#[test]
fn generate_dispatch_triggers() {
    let (_, files) = solo();
    let dispatch = &get(&files, DISPATCH_FILE).content;
    for needle in [
        "  workflow_dispatch:\n",
        "  repository_dispatch:\n    types:\n      - bongos-dispatch\n",
        "  schedule:\n    - cron: '23 * * * *'\n",
        "  push:\n    paths:\n      - 'definitions/**'\n",
        "github dispatch --project",
    ] {
        assert!(dispatch.contains(needle), "{needle}");
    }
    // With a separate host, the wake file carries the push instead.
    let (_, files) = private();
    let dispatch = &get(&files, DISPATCH_FILE).content;
    assert!(!dispatch.contains("  push:"));
    assert!(dispatch.contains("  repository_dispatch:"));
}

fn watching(repository: &str, branch: &str) -> crate::plan::PushBranch {
    crate::plan::PushBranch {
        repository: repository.into(),
        branch: branch.into(),
    }
}

#[test]
fn generate_dispatch_wakes_on_a_push_to_the_watched_branch_of_the_host() {
    let plan = private_with_host().build().unwrap();
    let plain = generate(&plan, &options());
    let plan = plan.with_push_branches([
        watching("actions-host", "release/1"),
        watching("actions-host", "main"),
        watching("actions-host", "main"),
        // Another repository's branch is not the host's: a push there wakes nothing.
        watching("app", "trunk"),
    ]);
    let files = generate(&plan, &options());
    let dispatch = &get(&files, DISPATCH_FILE).content;
    let event = "  push:\n    branches:\n      - 'main'\n      - 'release/1'\n";
    assert!(dispatch.contains(event), "{dispatch}");
    assert!(!dispatch.contains("trunk"));
    assert!(!dispatch.contains("definitions/**"));
    // Only the dispatch file differs.
    for file in &files {
        if file.path != DISPATCH_FILE {
            assert_eq!(
                file.content,
                get(&plain, &file.path).content,
                "{}",
                file.path
            );
        }
    }
    // The dispatch file is the plain one with the push event added after the schedule.
    let before = &get(&plain, DISPATCH_FILE).content;
    assert!(!before.contains("  push:"));
    assert_eq!(
        dispatch.replacen(event, "", 1).lines().count(),
        before.lines().count()
    );
}

#[test]
fn generate_dispatch_ignores_push_branches_when_the_project_repository_hosts() {
    let plan = solo().0.with_push_branches([watching("app", "main")]);
    let files = generate(&plan, &options());
    let (_, plain) = solo();
    assert_eq!(
        get(&files, DISPATCH_FILE).content,
        get(&plain, DISPATCH_FILE).content
    );
    assert!(plan.host_push_branches().is_empty());
}

#[test]
fn generate_refuses_a_push_branch_that_holds_an_expression() {
    let plan = private_with_host()
        .build()
        .unwrap()
        .with_push_branches([watching("actions-host", "${{ secrets.X }}")]);
    assert!(matches!(
        generate_checked(&plan, &options()),
        Err(GenerateError::Expression(_))
    ));
}

#[test]
fn generate_timer_waits_in_its_environment_and_only_starts_the_dispatcher() {
    for (_, files) in both() {
        let timer = &get(&files, TIMER_FILE).content;
        assert!(timer.contains("    environment: bongos-timer\n"));
        assert!(timer.contains("/actions/workflows/bongos-dispatch.yml/dispatches"));
        assert_eq!(timer.matches("      - name:").count(), 1);
        assert!(!timer.contains("bongos-headless"));
    }
}

#[test]
fn generate_verify_takes_a_nonce() {
    let (_, files) = solo();
    let verify = &get(&files, VERIFY_FILE).content;
    assert!(verify.contains("      nonce:\n"));
    assert!(
        verify.contains(
            "github verify-job --project '/tmp/bongos-hosted/project' --nonce \"$NONCE\""
        )
    );
    assert!(verify.contains("NONCE: ${{ inputs.nonce }}"));
}

#[test]
fn generate_verify_sets_the_runner_label_it_runs_on() {
    for (plan, files) in both() {
        let verify = &get(&files, VERIFY_FILE).content;
        let label = control_label(&plan);
        assert!(verify.contains(&format!("    runs-on: {label}\n")));
        assert!(
            verify.contains(&format!("      {RUNNER_LABEL_ENV}: {label}\n")),
            "verify must set the runner label: {verify}"
        );
    }
}

#[test]
fn generate_push_trigger_helper() {
    assert_eq!(
        render_push_trigger(&["trunk", "release/1"], &["definitions/**"]),
        "  push:\n    branches:\n      - 'trunk'\n      - 'release/1'\n    paths:\n      - 'definitions/**'\n"
    );
    assert_eq!(render_push_trigger(&[], &[]), "  push:\n");
    assert_eq!(
        render_push_trigger(&["it's"], &[]),
        "  push:\n    branches:\n      - 'it''s'\n"
    );
}

#[test]
fn generate_sha256_matches_known_vectors() {
    assert_eq!(
        sha256_hex(""),
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
    assert_eq!(
        sha256_hex("abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
}

#[test]
fn generate_header_names_the_version_commit_and_hash() {
    for (_, files) in both() {
        for file in &files {
            let mut lines = file.content.lines();
            let first = lines.next().unwrap();
            assert!(first.contains(&format!("workflow generator {GENERATOR_VERSION}")));
            assert!(first.contains(COMMIT));
            let hash = header_hash(&file.content).unwrap();
            assert_eq!(hash.len(), 64);
            assert!(!is_edited(&file.content), "{}", file.path);
        }
    }
}

#[test]
fn generate_an_edited_body_is_detected() {
    let (_, files) = solo();
    let content = &get(&files, &lane_file("implement")).content;
    assert!(!is_edited(content));
    let edited = content.replace("cancel-in-progress: false", "cancel-in-progress: true");
    assert!(is_edited(&edited));
    // An appended line is an edit too.
    assert!(is_edited(&format!("{content}# more\n")));
    // A file without the header is not a generated one.
    assert!(is_edited("name: x\n"));
    assert_eq!(header_hash("name: x\n"), None);
    // A header with a short hash is no header.
    assert_eq!(header_hash(&format!("{HASH_MARKER}abc\nname: x\n")), None);
    // Changing only the commit line keeps the body's hash.
    let other = content.replacen(COMMIT, "fedcba", 1);
    assert!(!is_edited(&other));
}

#[test]
fn generate_a_lane_without_its_finish_step_is_detected() {
    for (plan, files) in both() {
        for kind in &plan.kinds {
            let lane = &get(&files, &lane_file(&kind.name)).content;
            assert!(safety_steps(lane).is_empty());
            let removed = lane.replace("id: bongos-finish", "id: something-else");
            assert_eq!(safety_steps(&removed), [FINISH_STEP]);
            let commented = lane.replace("        id: bongos-job", "#        id: bongos-job");
            assert_eq!(safety_steps(&commented), [JOB_STEP]);
        }
    }
    assert_eq!(safety_steps(""), SAFETY_STEPS);
    let minimal = "jobs:\n  lane:\n    steps:\n      - name: a\n        id: \"bongos-job\"\n      - id: 'bongos-finish'\n        if: always()\n";
    assert!(safety_steps(minimal).is_empty());
}

#[test]
fn generate_safety_steps_read_step_keys_not_script_lines() {
    // An `id:` line inside a run script is not a step's id.
    let in_script = "jobs:\n  lane:\n    steps:\n      - name: a\n        run: |\n          id: bongos-job\n          - id: bongos-finish\n";
    assert_eq!(safety_steps(in_script), SAFETY_STEPS);
    // Nor is one in a nested mapping.
    let nested = "jobs:\n  lane:\n    steps:\n      - name: a\n        with:\n          id: bongos-job\n      - name: b\n        id: bongos-finish\n        if: always()\n";
    assert_eq!(safety_steps(nested), [JOB_STEP]);
    // A key after a block scalar in the same step still counts.
    let after_block = "jobs:\n  lane:\n    steps:\n      - run: |\n          echo\n        id: bongos-job\n      - id: bongos-finish\n        if: always()\n";
    assert!(safety_steps(after_block).is_empty());
}

#[test]
fn generate_safety_steps_ignore_fake_steps_in_a_block_scalar() {
    let steps =
        "    steps:\n      - id: bongos-job\n      - id: bongos-finish\n        if: always()\n";
    // A whole fake step list inside a block scalar, at a job's key or deeper.
    for (key, indent) in [
        ("    run: |", "      "),
        ("    note: >-", "      "),
        ("    text: |2 # c", "    "),
    ] {
        let fake: String = steps
            .lines()
            .map(|line| format!("{indent}{line}\n"))
            .collect();
        let content = format!("jobs:\n  lane:\n{key}\n{fake}    runs-on: x\n");
        assert_eq!(safety_steps(&content), SAFETY_STEPS, "{content}");
    }
    // At the top level too: a block scalar before `jobs:` hides nothing real.
    let top =
        format!("description: |\n  jobs:\n    lane:\n{steps}jobs:\n  lane:\n    runs-on: x\n");
    assert_eq!(safety_steps(&top), SAFETY_STEPS);
    // A `steps:` that is not directly beneath the job does not count.
    let deeper = format!(
        "jobs:\n  lane:\n    with:\n  {}",
        steps.replace('\n', "\n  ")
    );
    assert_eq!(safety_steps(&deeper), SAFETY_STEPS);
}

#[test]
fn generate_safety_steps_count_only_the_lane_job() {
    let steps =
        "    steps:\n      - id: bongos-job\n      - id: bongos-finish\n        if: always()\n";
    let other = format!("jobs:\n  other:\n    runs-on: x\n{steps}  lane:\n    runs-on: x\n");
    assert_eq!(safety_steps(&other), SAFETY_STEPS);
    // Split between the lane and a second job, the second job's step does not count.
    let split = "jobs:\n  lane:\n    steps:\n      - id: bongos-job\n  other:\n    steps:\n      - id: bongos-finish\n        if: always()\n";
    assert_eq!(safety_steps(split), [FINISH_STEP]);
    let lane = format!("jobs:\n  lane:\n    runs-on: x\n{steps}  other:\n    runs-on: x\n");
    assert!(safety_steps(&lane).is_empty());
}

#[test]
fn generate_a_finish_step_that_may_be_skipped_is_reported() {
    for (_, files) in both() {
        for file in files.iter().filter(|f| f.path.contains("bongos-lane-")) {
            let lane = &file.content;
            assert!(lane.contains("        if: always()\n"));
            let disabled = lane.replacen("        if: always()\n", "        if: false\n", 1);
            assert_eq!(safety_steps(&disabled), [FINISH_STEP]);
            let removed = lane.replacen("        if: always()\n", "", 1);
            assert_eq!(safety_steps(&removed), [FINISH_STEP]);
        }
    }
}

#[test]
fn generate_private_names_are_absent_and_found_when_inserted() {
    for ((plan, mut files), url) in both().into_iter().zip([SOLO_URL, PRIVATE_URL]) {
        let project = ProjectIdentity::from_url(url).unwrap();
        assert_eq!(private_names(&files, &plan, &project), []);

        let lane = files
            .iter_mut()
            .find(|f| f.path.contains("bongos-lane-"))
            .unwrap();
        let path = lane.path.clone();
        lane.content
            .push_str(&format!("# {url}\n# {}\n", project.name.to_uppercase()));
        let lines = lane.content.lines().count();
        let found = private_names(&files, &plan, &project);
        assert_eq!(
            found,
            [
                PrivateName {
                    path: path.clone(),
                    line: lines - 1,
                    part: RepositoryPart::Url,
                },
                PrivateName {
                    path: path.clone(),
                    line: lines - 1,
                    part: RepositoryPart::Name,
                },
                PrivateName {
                    path,
                    line: lines,
                    part: RepositoryPart::Name,
                },
            ]
        );
    }
}

#[test]
fn generate_private_names_match_whole_words_only() {
    let (plan, files) = solo();
    // `app` and `implement` are common words; they appear only inside longer words or not at all.
    let project = ProjectIdentity::from_url("git@example.com:lane/app.git").unwrap();
    assert_eq!(project.owner, "lane");
    assert_eq!(project.name, "app");
    let found = private_names(&files, &plan, &project);
    // `lane` is a word of the lane file (the job's name), but an owner alone is not reported.
    assert_eq!(found, []);
    let project = ProjectIdentity::from_url("https://example.com/someone/app").unwrap();
    assert_eq!(private_names(&files, &plan, &project), []);
    assert!(contains_word("x app y", "app"));
    assert!(contains_word("owner/app.git", "app"));
    assert!(!contains_word("apply application", "app"));
    assert!(!contains_word("my-app", "app"));
    // Overlapping occurrences: the second one is a whole word.
    assert!(contains_word("aaa aa", "aa"));
    assert!(contains_word("xaa aa", "aa"));
    assert!(!contains_word("aaa", "aa"));
    assert!(contains_word("é aa", "aa"));
    // The release source's owner is the fixtures' `owner`: a sibling repository under it is not
    // named (the slug and the bare name are covered by the shared-owner test).
    let project = ProjectIdentity::from_url("https://example.com/owner/defs.git").unwrap();
    assert_eq!(private_names(&files, &plan, &project), []);
}

#[test]
fn generate_private_names_do_not_report_a_shared_owner_alone() {
    // The release source lives under the fixtures' `owner`, which a sibling repository shares.
    let project = ProjectIdentity::from_url("https://example.com/owner/defs.git").unwrap();
    for (plan, mut files) in both() {
        assert_eq!(private_names(&files, &plan, &project), []);
        let lane = files
            .iter_mut()
            .find(|f| f.path.contains("bongos-lane-"))
            .unwrap();
        let path = lane.path.clone();
        lane.content.push_str("# see Owner/Defs here\n");
        let line = lane.content.lines().count();
        let slug = PrivateName {
            path: path.clone(),
            line,
            part: RepositoryPart::Url,
        };
        // The slug line also holds the name as a whole word.
        let name_on_slug_line = PrivateName {
            path: path.clone(),
            line,
            part: RepositoryPart::Name,
        };
        assert_eq!(
            private_names(&files, &plan, &project),
            [slug, name_on_slug_line]
        );

        let lane = files.iter_mut().find(|f| f.path == path).unwrap();
        lane.content.push_str("# the DEFS repository\n");
        let name = PrivateName {
            path,
            line: line + 1,
            part: RepositoryPart::Name,
        };
        assert_eq!(private_names(&files, &plan, &project).last(), Some(&name));
    }
}

#[test]
fn generate_private_names_skip_the_wake_file_in_the_project_repository() {
    let (plan, files) = private();
    // The host shares the owner of the wake file's target, which lives in the project repository.
    let project = ProjectIdentity::from_url("https://example.com/x/actions-host.git").unwrap();
    assert_eq!(private_names(&files, &plan, &project), []);
}

#[test]
fn generate_identity_from_urls() {
    assert_eq!(ProjectIdentity::from_url("app"), None);
    let id = ProjectIdentity::from_url("https://example.com/o/r/").unwrap();
    assert_eq!((id.owner.as_str(), id.name.as_str()), ("o", "r"));
}

#[test]
fn generate_private_names_find_a_url_with_a_trailing_slash() {
    let (plan, mut files) = solo();
    let project = ProjectIdentity::from_url("https://example.com/zed-org/zed-defs.git/").unwrap();
    let lane = files
        .iter_mut()
        .find(|f| f.path.contains("bongos-lane-"))
        .unwrap();
    lane.content
        .push_str("# https://example.com/zed-org/zed-defs\n");
    let found = private_names(&files, &plan, &project);
    assert!(
        found.iter().any(|f| f.part == RepositoryPart::Url),
        "{found:?}"
    );
}

/// Every `env:` block of a file has each key once.
fn assert_env_keys_unique(file: &GeneratedFile) {
    let lines: Vec<&str> = file.content.lines().collect();
    for (index, line) in lines.iter().enumerate() {
        if line.trim() != "env:" {
            continue;
        }
        let indent = line.len() - line.trim_start().len();
        let mut keys = Vec::new();
        for next in &lines[index + 1..] {
            let next_indent = next.len() - next.trim_start().len();
            if next_indent != indent + 2 {
                if next_indent > indent + 2 || next.is_empty() {
                    continue;
                }
                break;
            }
            keys.push(next.trim().split(':').next().unwrap());
        }
        let mut sorted = keys.clone();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(sorted.len(), keys.len(), "{}: {keys:?}", file.path);
    }
}

#[test]
fn generate_a_secret_shared_by_project_and_actions_tokens_appears_once() {
    let mut fixture = host_is_project();
    fixture.hosted.tokens.project = Some("SHARED_TOKEN".into());
    fixture.hosted.tokens.actions = Some("SHARED_TOKEN".into());
    let plan = fixture.build().unwrap();
    let files = generate_checked(&plan, &options()).unwrap();
    for file in &files {
        assert_env_keys_unique(file);
    }
    let dispatch = get(&files, DISPATCH_FILE);
    assert_eq!(
        dispatch.content.matches("      SHARED_TOKEN: ").count(),
        1,
        "{}",
        dispatch.content
    );
}

#[test]
fn generate_refuses_names_that_are_not_safe_to_write() {
    let (plan, _) = solo();
    assert!(generate_checked(&plan, &options()).is_ok());
    for bad in [
        "A\"B", "A$(id)", "A B", "A}}", "1A", "", "A-B", "A\nB", "A'B",
    ] {
        let mut changed = plan.clone();
        changed.tokens.project = Some(bad.into());
        assert_eq!(
            generate_checked(&changed, &options()),
            Err(GenerateError::InvalidSecretName(bad.into())),
            "{bad:?}"
        );
        assert_eq!(generate(&changed, &options()), []);

        let mut changed = plan.clone();
        changed.secrets[0].name = bad.into();
        assert!(generate_checked(&changed, &options()).is_err(), "{bad:?}");
    }
    let mut changed = plan;
    changed.tokens.wake = Some("WAKE}}".into());
    assert!(generate_checked(&changed, &options()).is_err());

    // The workflow host's owner and name reach a URL.
    let (mut plan, _) = private();
    for url in [
        "https://example.com/own er/host.git",
        "https://example.com/owner/ho$(id).git",
        "https://example.com/owner/ho\"st.git",
    ] {
        for repository in &mut plan.repositories {
            if repository.name == "actions-host" {
                repository.url = url.into();
            }
        }
        assert!(
            matches!(
                generate_checked(&plan, &options()),
                Err(GenerateError::InvalidName(_))
            ),
            "{url}"
        );
    }
}

#[test]
fn generate_refuses_a_definitions_commit_that_is_not_40_hex() {
    let (plan, _) = solo();
    for bad in ["", "abc", &"g".repeat(40), &format!("{COMMIT}0"), "x\ny"] {
        let options = GenerateOptions {
            definitions_commit: bad.into(),
        };
        assert_eq!(
            generate_checked(&plan, &options),
            Err(GenerateError::InvalidDefinitionsCommit(bad.into()))
        );
        assert_eq!(generate(&plan, &options), []);
    }
}

#[test]
fn generate_refuses_a_cache_profile_or_name_that_is_not_plain() {
    let (plan, _) = solo();
    assert!(!plan.caches.is_empty());
    for bad in ["a b", "a:b", "a'b", "a\nb", "", "a}"] {
        let mut changed = plan.clone();
        changed.caches[0].profile = bad.into();
        assert_eq!(
            generate_checked(&changed, &options()),
            Err(GenerateError::InvalidName(bad.into())),
            "{bad:?}"
        );
        let mut changed = plan.clone();
        changed.caches[0].name = bad.into();
        assert_eq!(
            generate_checked(&changed, &options()),
            Err(GenerateError::InvalidName(bad.into())),
            "{bad:?}"
        );
    }
    let mut changed = plan;
    changed.caches[0].key_env = vec!["A$(id)".into()];
    assert!(generate_checked(&changed, &options()).is_err());
}

#[test]
fn generate_refuses_a_secret_named_like_a_generated_variable() {
    let (plan, _) = solo();
    for name in HOSTED_ENV_NAMES.iter().chain(&STEP_ENV_NAMES) {
        let mut changed = plan.clone();
        changed.secrets[0].name = (*name).into();
        assert_eq!(
            generate_checked(&changed, &options()),
            Err(GenerateError::ReservedSecretName((*name).into())),
            "{name}"
        );
        let mut changed = plan.clone();
        changed.tokens.wake = Some((*name).into());
        assert_eq!(
            generate_checked(&changed, &options()),
            Err(GenerateError::ReservedSecretName((*name).into())),
            "{name}"
        );
    }
    // Every step-level variable the files set is in the list.
    for (_, files) in both() {
        for file in &files {
            let mut in_step_env = false;
            for line in file.content.lines() {
                if line == "        env:" {
                    in_step_env = true;
                    continue;
                }
                if in_step_env && line.starts_with("          ") && !line.starts_with("           ")
                {
                    let name = line.trim().split(':').next().unwrap();
                    assert!(STEP_ENV_NAMES.contains(&name), "{}: {name}", file.path);
                } else {
                    in_step_env = false;
                }
            }
        }
    }
}

#[test]
fn generate_refuses_an_expression_in_any_written_string() {
    let (plan, _) = solo();
    let bad = "x${{ github.token }}";
    let edits: Vec<Box<dyn Fn(&mut HostedPlan)>> = vec![
        Box::new(|p| p.release_source = Some(bad.into())),
        Box::new(|p| p.release_pin = Some(bad.into())),
        Box::new(|p| p.kinds[0].label = bad.into()),
        Box::new(|p| p.kinds[0].name = bad.into()),
        Box::new(|p| p.caches[0].profile = bad.into()),
        Box::new(|p| p.caches[0].name = bad.into()),
        Box::new(|p| p.caches[0].paths.push(bad.into())),
        Box::new(|p| p.caches[0].key_files.push(bad.into())),
        Box::new(|p| p.caches[0].key_env.push(bad.into())),
    ];
    for (index, edit) in edits.iter().enumerate() {
        let mut changed = plan.clone();
        edit(&mut changed);
        assert_eq!(
            generate_checked(&changed, &options()),
            Err(GenerateError::Expression(bad.into())),
            "edit {index}"
        );
        assert_eq!(generate(&changed, &options()), []);
    }
    let (mut plan, _) = private();
    for repository in &mut plan.repositories {
        repository.url = format!("https://example.com/o/{bad}");
    }
    assert_eq!(
        generate_checked(&plan, &options()),
        Err(GenerateError::Expression(format!(
            "https://example.com/o/{bad}"
        )))
    );
}

// ---- the fan file ----

const FAN_PATH: &str = ".github/workflows/bongos-fan.yml";

const GOLDEN_SOLO_FAN: &[(&str, &str)] = &[
    (
        DISPATCH_FILE,
        include_str!("golden/host_is_project_fan/bongos-dispatch.yml"),
    ),
    (
        FAN_PATH,
        include_str!("golden/host_is_project_fan/bongos-fan.yml"),
    ),
];

const GOLDEN_PRIVATE_FAN: &[(&str, &str)] = &[
    (
        DISPATCH_FILE,
        include_str!("golden/private_with_host_fan/bongos-dispatch.yml"),
    ),
    (
        FAN_PATH,
        include_str!("golden/private_with_host_fan/bongos-fan.yml"),
    ),
];

/// The files with a fan cap are the plain ones with the fan file after the lane files, and only
/// the dispatcher and the fan file differ from the plain golden files.
fn assert_fan_golden(files: &[GeneratedFile], plain: &[(&str, &str)], golden: &[(&str, &str)]) {
    let paths: Vec<&str> = files.iter().map(|file| file.path.as_str()).collect();
    let mut expected: Vec<&str> = plain
        .iter()
        .map(|(path, _)| *path)
        .filter(|path| *path != WAKE_FILE && *path != WARM_FILE)
        .collect();
    expected.push(FAN_PATH);
    if plain.iter().any(|(path, _)| *path == WARM_FILE) {
        expected.push(WARM_FILE);
    }
    if plain.iter().any(|(path, _)| *path == WAKE_FILE) {
        expected.push(WAKE_FILE);
    }
    assert_eq!(paths, expected);
    for file in files {
        let content = golden
            .iter()
            .chain(plain)
            .find(|(path, _)| *path == file.path)
            .map(|(_, content)| *content)
            .unwrap();
        assert_eq!(
            file.content, content,
            "{} differs from its golden file",
            file.path
        );
    }
}

#[test]
fn generate_fan_golden_files_of_a_project_that_hosts_its_workflows() {
    assert_eq!(fan_file(), FAN_PATH);
    let (_, files) = solo_fan();
    assert_fan_golden(&files, GOLDEN_SOLO, GOLDEN_SOLO_FAN);
    assert_eq!(get(&files, FAN_PATH).target, FileTarget::WorkflowHost);
}

#[test]
fn generate_fan_golden_files_of_a_private_project_with_a_declared_host() {
    let (_, files) = private_fan();
    assert_fan_golden(&files, GOLDEN_PRIVATE, GOLDEN_PRIVATE_FAN);
    assert_eq!(get(&files, FAN_PATH).target, FileTarget::WorkflowHost);
}

#[test]
fn generate_no_fan_file_without_a_fan_cap_or_a_hosted_kind() {
    for (plan, files) in both() {
        assert!(!plan.has_fan_file());
        assert!(files.iter().all(|file| file.path != FAN_PATH));
    }
    // The default cap with no hosted kind: still no fan file.
    let plan = HostedPlan::default();
    assert!(plan.caps.fan_out > 0);
    assert!(!plan.has_fan_file());
    assert!(
        generate(&plan, &options())
            .iter()
            .all(|file| file.path != FAN_PATH)
    );
    for (plan, files) in both_fan() {
        assert!(plan.has_fan_file());
        assert_eq!(files.iter().filter(|f| f.path == FAN_PATH).count(), 1);
    }
}

#[test]
fn generate_fan_env_is_exactly_the_branch_secrets_and_no_node_variable() {
    let expected: [&[&str]; 2] = [
        &[
            "AGENT_TOKEN",
            "APP_TOKEN",
            "PROJECT_REPOSITORY",
            "PROJECT_TOKEN",
        ],
        &[
            "APP_TOKEN",
            "HOST_TOKEN",
            "PROJECT_REPOSITORY",
            "PROJECT_TOKEN",
        ],
    ];
    for ((_, files), secrets) in both_fan().into_iter().zip(expected) {
        let fan = &get(&files, FAN_PATH).content;
        let mut names: Vec<String> = secrets.iter().map(|name| name.to_string()).collect();
        names.extend(HOSTED_ENV_NAMES.iter().map(|name| name.to_string()));
        assert_eq!(job_env(fan), names);
        for name in secrets {
            assert!(fan.contains(&format!("      {name}: ${{{{ secrets.{name} }}}}\n")));
        }
        // No node variable, Actions credential, read token or wake token.
        for absent in [
            "GH_TOKEN",
            "DEPLOY_KEY",
            "DEPLOY_TOKEN",
            "ACTIONS_TOKEN",
            "APP_READ_TOKEN",
            "WAKE_TOKEN",
            "github.token",
            ACTIONS_API_ENV,
            GITHUB_TOKEN_ENV,
        ] {
            assert!(!fan.contains(absent), "{absent}");
        }
        assert!(fan.contains(
            "      BONGOS_ENGINE_ID: hosted-branch-${{ inputs.request }}-${{ matrix.index }}\n"
        ));
        assert!(fan.contains("      BONGOS_HOSTED_ROLE: branch\n"));
        assert_env_keys_unique(get(&files, FAN_PATH));
    }
}

/// A branch job's engine holds what a lane job's engine holds for the same fixture, and no more:
/// the fan job's `env` is each lane job's `env` less exactly its Actions credential, read tokens
/// and profile secrets (which only the lane's own credentials and nodes use). Every code
/// repository's token and the agent credential stay, as the lane job gives them, and nothing is
/// added.
#[test]
fn generate_fan_env_is_the_lane_env_less_its_lane_only_credentials() {
    // The names each fixture's lane job holds and its fan job does not.
    let lane_only: [&[&str]; 2] = [&[], &["ACTIONS_TOKEN", "APP_READ_TOKEN", "DEPLOY_TOKEN"]];
    for ((plan, files), lane_only) in both_fan().into_iter().zip(lane_only) {
        let fan: BTreeSet<String> = job_env(&get(&files, FAN_PATH).content)
            .into_iter()
            .collect();
        let by_role: BTreeSet<String> = plan
            .secrets
            .iter()
            .filter(|secret| secret.in_lane_env)
            .filter(|secret| {
                matches!(
                    secret.role,
                    SecretRole::Actions
                        | SecretRole::Wake
                        | SecretRole::RepositoryReadToken
                        | SecretRole::Profile
                )
            })
            .map(|secret| secret.name.clone())
            .collect();
        let lane_only: BTreeSet<String> = lane_only.iter().map(|name| name.to_string()).collect();
        assert_eq!(by_role, lane_only);
        for kind in &plan.kinds {
            let lane: BTreeSet<String> = job_env(&get(&files, &lane_file(&kind.name)).content)
                .into_iter()
                .collect();
            let declared: BTreeSet<String> = plan
                .lane_env_names()
                .into_iter()
                .chain(HOSTED_ENV_NAMES.iter().copied())
                .map(String::from)
                .collect();
            assert_eq!(lane, declared, "{}", kind.name);
            assert_eq!(
                fan.difference(&lane).collect::<Vec<_>>(),
                Vec::<&String>::new(),
                "{}",
                kind.name
            );
            assert_eq!(
                lane.difference(&fan).cloned().collect::<BTreeSet<_>>(),
                lane_only,
                "{}",
                kind.name
            );
        }
    }
}

#[test]
fn generate_fan_label_is_a_choice_of_the_hosted_labels() {
    let expected: [&[&str]; 2] = [&["ubuntu-24.04"], &["ubuntu-24.04", "ubuntu-latest"]];
    for ((plan, files), labels) in both_fan().into_iter().zip(expected) {
        let fan = &get(&files, FAN_PATH).content;
        let options: String = labels
            .iter()
            .map(|label| format!("          - {label}\n"))
            .collect();
        assert!(fan.contains(&format!(
            "      label:\n        description: The runner label of the branch jobs\n        required: true\n        type: choice\n        options:\n{options}permissions:\n"
        )));
        let lane_labels: BTreeSet<&str> = plan.kinds.iter().map(|k| k.label.as_str()).collect();
        assert_eq!(lane_labels, labels.iter().copied().collect());
        assert!(fan.contains("    runs-on: '${{ inputs.label }}'\n"));
    }
    // Two kinds on one label list it once.
    let (mut plan, _) = private_fan();
    plan.kinds[1].label = plan.kinds[0].label.clone();
    assert_eq!(hosted_labels(&plan), ["ubuntu-24.04"]);
}

#[test]
fn generate_fan_inputs_and_run_name_carry_only_ids() {
    for (_, files) in both_fan() {
        let fan = &get(&files, FAN_PATH).content;
        assert!(
            fan.contains("\nrun-name: bongos fan ${{ inputs.request }} r${{ inputs.round }}\n")
        );
        // Every input is an id, a number or a label; none is task or node text.
        let inputs: BTreeSet<&str> = fan
            .lines()
            .skip_while(|line| *line != "    inputs:")
            .skip(1)
            .take_while(|line| line.starts_with("      "))
            .filter(|line| !line.starts_with("       "))
            .map(|line| line.trim().trim_end_matches(':'))
            .collect();
        assert_eq!(
            inputs,
            ["indexes", "label", "request", "round"]
                .into_iter()
                .collect()
        );
        for (index, _) in fan.match_indices("${{ inputs.") {
            let rest = &fan[index + "${{ inputs.".len()..];
            let name = rest.split(' ').next().unwrap();
            assert!(
                ["request", "round", "indexes", "label"].contains(&name),
                "{name}"
            );
        }
        // Inputs reach the script through env, never interpolated.
        let run = fan.find("        run: |\n          '/tmp/bongos-hosted/headless/bin/bongos-headless' github branch").unwrap();
        let script_line = fan[run..].lines().nth(1).unwrap();
        assert!(!script_line.contains("${{"), "{script_line}");
        assert!(script_line.contains(
            "github branch --project '/tmp/bongos-hosted/project' --request \"$FAN_REQUEST\" --round \"$FAN_ROUND\" --index \"$FAN_INDEX\""
        ));
    }
}

#[test]
fn generate_fan_job_has_no_concurrency_and_reads_only_contents() {
    for (plan, files) in both_fan() {
        let fan = &get(&files, FAN_PATH).content;
        assert!(!fan.contains("concurrency"));
        assert_eq!(top_level_permissions(fan), "permissions:\n  contents: read");
        assert!(fan.contains(&format!(
            "  branch:\n    name: 'branch ${{{{ matrix.index }}}}'\n    runs-on: '${{{{ inputs.label }}}}'\n    strategy:\n      fail-fast: false\n      max-parallel: {}\n      matrix:\n        index: ${{{{ fromJSON(inputs.indexes) }}}}\n    timeout-minutes: {}\n",
            plan.caps.fan_out, plan.fan.job_minutes
        )));
        assert_eq!(fan.matches("  branch:\n").count(), 1);
    }
}

#[test]
fn generate_fan_steps_come_in_order_and_never_save_a_cache() {
    for (_, files) in both_fan() {
        let fan = &get(&files, FAN_PATH).content;
        let order = [
            "Mask the project repository",
            "Restore cache ci/",
            "Install bongos-headless",
            "Clone the project repository",
            "id: bongos-branch",
        ];
        let positions: Vec<usize> = order
            .iter()
            .map(|needle| fan.find(needle).unwrap_or_else(|| panic!("no {needle}")))
            .collect();
        assert!(
            positions.windows(2).all(|pair| pair[0] < pair[1]),
            "{positions:?}"
        );
        assert!(!fan.contains("Save cache"));
        assert!(!fan.contains(CACHE_SAVE.action));
        assert!(fan.contains(&CACHE_RESTORE.uses()));
        assert!(!fan.contains("Cache key"));
    }
    // A cache restores only on a label whose kinds use it.
    let (_, files) = private_fan();
    let fan = &get(&files, FAN_PATH).content;
    assert!(fan.contains(
        "        if: inputs.label == 'ubuntu-24.04' || inputs.label == 'ubuntu-latest'\n"
    ));
}

#[test]
fn generate_fan_cache_none_restores_nothing() {
    for fixture in [host_is_project(), private_with_host()] {
        let mut fixture = fixture;
        fixture.hosted.fan.cache = crate::FanCache::None;
        let (plan, files) = with_fan_out(fixture, 2);
        assert!(!plan.caches.is_empty());
        let fan = &get(&files, FAN_PATH).content;
        assert!(!fan.contains("Restore cache"));
        assert!(!fan.contains("actions/cache"));
        // The only action left is the failure-only log upload.
        assert_eq!(
            fan.matches("uses:").count(),
            fan.matches("uses: actions/upload-artifact@").count()
        );
        assert!(fan.contains("id: bongos-branch"));
    }
}

#[test]
fn generate_fan_every_uses_is_pinned_and_the_file_is_clean() {
    let mut seen = 0;
    for (_, files) in both_fan() {
        for file in &files {
            assert!(!is_edited(&file.content), "{}", file.path);
            assert_eq!(credential_urls(&file.content), Vec::<&str>::new());
            assert_env_keys_unique(file);
            for banned in ["pull_request", "workflow_run"] {
                assert!(!file.content.contains(banned), "{} has {banned}", file.path);
            }
            // The only artifact upload is the failure-only log upload.
            assert_eq!(
                file.content.matches("upload-artifact").count(),
                file.content.matches("if: failure() || cancelled()").count(),
                "{}",
                file.path
            );
        }
        let fan = &get(&files, FAN_PATH).content;
        for line in fan.lines() {
            if let Some(uses) = line.trim_start().strip_prefix("uses:") {
                seen += 1;
                assert!(is_pinned(uses.trim()), "{line}");
            }
        }
        // Every step-level variable is one the generator reserves.
        let mut in_step_env = false;
        for line in fan.lines() {
            if line == "        env:" {
                in_step_env = true;
                continue;
            }
            if in_step_env && line.starts_with("          ") && !line.starts_with("           ") {
                let name = line.trim().split(':').next().unwrap();
                assert!(STEP_ENV_NAMES.contains(&name), "{name}");
            } else {
                in_step_env = false;
            }
        }
    }
    assert!(seen > 0);
}

#[test]
fn generate_fan_without_its_branch_step_is_detected() {
    for (_, files) in both_fan() {
        let fan = &get(&files, FAN_PATH).content;
        assert!(fan_safety_steps(fan).is_empty());
        let removed = fan.replace("id: bongos-branch", "id: something-else");
        assert_eq!(fan_safety_steps(&removed), [BRANCH_STEP]);
        let commented = fan.replace("        id: bongos-branch", "#        id: bongos-branch");
        assert_eq!(fan_safety_steps(&commented), [BRANCH_STEP]);
        // The lane rule does not take the fan file for a lane file, nor the reverse.
        assert_eq!(safety_steps(fan), SAFETY_STEPS);
    }
    assert_eq!(fan_safety_steps(""), FAN_SAFETY_STEPS);
    let (_, files) = solo_fan();
    assert_eq!(
        fan_safety_steps(&get(&files, &lane_file("implement")).content),
        FAN_SAFETY_STEPS
    );
    // A step in another job does not count.
    let other = "jobs:\n  other:\n    steps:\n      - id: bongos-branch\n  branch:\n    steps:\n      - id: x\n";
    assert_eq!(fan_safety_steps(other), FAN_SAFETY_STEPS);
}

#[test]
fn generate_fan_private_names_are_absent_and_found_when_inserted() {
    for ((plan, mut files), url) in both_fan().into_iter().zip([SOLO_URL, PRIVATE_URL]) {
        let project = ProjectIdentity::from_url(url).unwrap();
        assert_eq!(private_names(&files, &plan, &project), []);
        let fan = files.iter_mut().find(|f| f.path == FAN_PATH).unwrap();
        fan.content.push_str(&format!("# {}\n", project.name));
        let lines = fan.content.lines().count();
        assert_eq!(
            private_names(&files, &plan, &project),
            [PrivateName {
                path: FAN_PATH.into(),
                line: lines,
                part: RepositoryPart::Name,
            }]
        );
    }
}

/// The keys of the dispatch job's `env`.
fn dispatch_env(files: &[GeneratedFile]) -> Vec<String> {
    job_env(&get(files, DISPATCH_FILE).content)
}

#[test]
fn generate_dispatcher_env_gains_the_code_repository_tokens_only_with_a_fan_cap() {
    let gained: [&[&str]; 2] = [&["APP_TOKEN"], &["APP_TOKEN", "HOST_TOKEN"]];
    for (((_, plain), (_, fan)), gained) in both().into_iter().zip(both_fan()).zip(gained) {
        let before = dispatch_env(&plain);
        let after = dispatch_env(&fan);
        for name in gained {
            assert!(!before.iter().any(|n| n == name), "{name}");
            assert!(after.iter().any(|n| n == name), "{name}");
        }
        let mut added: Vec<&str> = after
            .iter()
            .filter(|name| !before.contains(name))
            .map(String::as_str)
            .collect();
        added.sort_unstable();
        assert_eq!(added, gained);
        // Read tokens, profile secrets and the wake token never.
        for absent in [
            "APP_READ_TOKEN",
            "DEPLOY_TOKEN",
            "WAKE_TOKEN",
            "AGENT_TOKEN",
        ] {
            assert!(!after.iter().any(|n| n == absent), "{absent}");
        }
    }
}

/// `host_is_project` with its one token declared as the default of a `tokens` table.
fn solo_with_a_default_named_token(fan_out: u32) -> (HostedPlan, Vec<GeneratedFile>) {
    let mut fixture = host_is_project();
    let app = fixture
        .project
        .extra
        .get_mut("code_repository")
        .and_then(|value| value.as_table_mut())
        .and_then(|tables| tables.get_mut("app"))
        .and_then(|value| value.as_table_mut())
        .unwrap();
    app.remove("token");
    let tokens: toml::Table =
        toml::from_str("[work]\nsecret = \"APP_TOKEN\"\npurpose = \"all\"\ndefault = true\n")
            .unwrap();
    app.insert("tokens".into(), toml::Value::Table(tokens));
    with_fan_out(fixture, fan_out)
}

#[test]
fn generate_a_default_named_token_writes_the_golden_files() {
    let (plan, files) = solo_with_a_default_named_token(0);
    assert_eq!(plan.repositories[0].tokens.len(), 1);
    assert_golden(&files, GOLDEN_SOLO);
    let (_, files) = solo_with_a_default_named_token(3);
    assert_fan_golden(&files, GOLDEN_SOLO, GOLDEN_SOLO_FAN);
}

/// The named tokens fixture's plan with `caps.fan_out` set and the ship variable's scope, and
/// its files.
fn named(fan_out: u32, ship_scope: &str) -> (HostedPlan, Vec<GeneratedFile>) {
    let mut fixture = crate::plan::fixtures::named_tokens();
    fixture.profiles[0].variable[1].scope = ship_scope.into();
    with_fan_out(fixture, fan_out)
}

#[test]
fn generate_named_ship_is_mapped_only_into_the_lane_file_of_the_kind_that_binds_it() {
    let (plan, files) = named(3, "kind:finish");
    let finish = lane_file("finish");
    let mut seen_finish = false;
    for file in &files {
        if file.path == finish {
            seen_finish = true;
            let env = job_env(&file.content);
            assert!(env.iter().any(|name| name == "APP_SHIP_TOKEN"), "{env:?}");
            assert!(
                file.content
                    .contains("      APP_SHIP_TOKEN: ${{ secrets.APP_SHIP_TOKEN }}\n")
            );
            let mut expected: Vec<String> = plan
                .lane_env_names_of("finish")
                .into_iter()
                .map(String::from)
                .collect();
            expected.extend(HOSTED_ENV_NAMES.iter().map(|name| name.to_string()));
            assert_eq!(env, expected);
        } else {
            assert!(
                !file.content.contains("APP_SHIP_TOKEN"),
                "{} maps ship",
                file.path
            );
        }
    }
    assert!(seen_finish);
    // Every lane file maps work.
    for kind in &plan.kinds {
        let lane = get(&files, &lane_file(&kind.name));
        assert!(
            job_env(&lane.content)
                .iter()
                .any(|name| name == "APP_WORK_TOKEN"),
            "{}",
            lane.path
        );
    }
    // The fan, dispatcher and verify files exist, so the check above covered them.
    for path in [FAN_PATH, DISPATCH_FILE, VERIFY_FILE, TIMER_FILE] {
        get(&files, path);
    }
}

#[test]
fn generate_named_ship_is_kept_out_of_fan_and_dispatcher_even_when_every_kind_binds_it() {
    let (plan, files) = named(3, "all");
    for kind in &plan.kinds {
        let env = job_env(&get(&files, &lane_file(&kind.name)).content);
        assert!(
            env.iter().any(|name| name == "APP_SHIP_TOKEN"),
            "{}",
            kind.name
        );
    }
    for path in [FAN_PATH, DISPATCH_FILE, VERIFY_FILE] {
        let content = &get(&files, path).content;
        let env = job_env(content);
        assert!(!content.contains("APP_SHIP_TOKEN"), "{path}");
        if path != VERIFY_FILE {
            assert!(
                env.iter().any(|name| name == "APP_WORK_TOKEN"),
                "{path}: {env:?}"
            );
        }
    }
}

/// The lines of a file without its header's hash, which follows the body.
fn body_lines(content: &str) -> Vec<&str> {
    content
        .lines()
        .filter(|line| !line.starts_with("# bongos-generated: sha256="))
        .collect()
}

#[test]
fn generate_alerts_on_adds_one_alert_token_line_to_the_dispatcher_and_verify_files() {
    for (fixture, fan_out) in [
        (host_is_project(), 0),
        (private_with_host(), 0),
        (host_is_project(), 3),
        (private_with_host(), 5),
    ] {
        let (_, off) = with_fan_out(fixture.clone(), fan_out);
        let mut on = fixture;
        on.hosted.alerts = crate::Alerts::on_for_tests("owner/alerts");
        let (plan, on) = with_fan_out(on, fan_out);
        assert!(validate(&plan, &options()).is_ok());

        let paths = |files: &[GeneratedFile]| {
            files
                .iter()
                .map(|file| file.path.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(paths(&on), paths(&off));
        for (on, off) in on.iter().zip(&off) {
            if on.path == VERIFY_FILE {
                // The Verify step gains the token on its own env; the job env does not.
                assert!(!job_env(&on.content).contains(&"ALERTS_TOKEN".to_string()));
                assert_eq!(on.content.matches("ALERTS_TOKEN").count(), 2);
                let at = on.content.find("ALERTS_TOKEN").unwrap();
                let step = on.content[..at].rfind("      - name:").unwrap();
                assert!(on.content[step..].starts_with("      - name: Verify\n"));
                let without: Vec<&str> = on
                    .content
                    .lines()
                    .filter(|line| !line.contains("ALERTS_TOKEN") && !line.contains("sha256="))
                    .collect();
                assert_eq!(
                    on.content
                        .lines()
                        .filter(|line| line.contains("ALERTS_TOKEN"))
                        .count(),
                    1
                );
                // The header's body hash differs by design; every other line is the same.
                let off_lines: Vec<&str> = off
                    .content
                    .lines()
                    .filter(|line| !line.contains("sha256="))
                    .collect();
                assert_eq!(without, off_lines);
                continue;
            }
            if on.path != DISPATCH_FILE {
                assert_eq!(on, off, "{} changed with alerts on", on.path);
                assert!(!on.content.contains("ALERTS_TOKEN"), "{}", on.path);
                continue;
            }
            // The dispatcher gains exactly the env line, and nothing else of its body moves.
            let (on_lines, off_lines) = (body_lines(&on.content), body_lines(&off.content));
            assert_eq!(on_lines.len(), off_lines.len() + 1);
            let at = on_lines
                .iter()
                .position(|line| line.contains("ALERTS_TOKEN"))
                .expect("the alert token is in the dispatcher env");
            assert_eq!(
                on_lines[at],
                "      ALERTS_TOKEN: ${{ secrets.ALERTS_TOKEN }}"
            );
            let mut without = on_lines.clone();
            without.remove(at);
            assert_eq!(without, off_lines);
            assert!(job_env(&on.content).contains(&"ALERTS_TOKEN".to_string()));
            assert_eq!(on.content.matches("ALERTS_TOKEN").count(), 2);
        }
    }
}

/// A group branch, the workflows of its design and finish jobs and a child goal: values that
/// live in the project's private settings and never reach a generated file.
const GROUP_BRANCH: &str = "group/zebra-harbor-migration";
const GROUP_WORKFLOWS: [&str; 2] = ["zebra-design-flow", "zebra-finish-flow"];
const CHILD_GOAL: &str = "Port the harbor ledger to the new schema";

#[test]
fn generate_files_are_the_same_with_and_without_group_branches() {
    // A project with branch groups plans exactly as one without: the plan has no field for them,
    // so the lane workflows are the ones every project gets, byte for byte, with the dispatch
    // inputs carrying only a slot.
    for (fixture, fan_out) in [(host_is_project(), 3), (private_with_host(), 5)] {
        let (_, plain) = with_fan_out(fixture.clone(), fan_out);
        let (_, again) = with_fan_out(fixture, fan_out);
        assert_eq!(plain, again);
        for file in &plain {
            for text in [
                GROUP_BRANCH,
                CHILD_GOAL,
                GROUP_WORKFLOWS[0],
                GROUP_WORKFLOWS[1],
            ] {
                assert!(!file.content.contains(text), "{} names {text}", file.path);
            }
        }
    }
}

#[test]
fn generate_private_names_find_a_group_branch_project_name_only_when_inserted() {
    for ((plan, mut files), url) in both().into_iter().zip([SOLO_URL, PRIVATE_URL]) {
        let project = ProjectIdentity::from_url(url).unwrap();
        // A repository named like the group branch is not in any generated file.
        let named = ProjectIdentity {
            url: url.to_string(),
            owner: project.owner.clone(),
            name: "zebra-harbor-migration".to_string(),
        };
        assert_eq!(private_names(&files, &plan, &named), []);
        let lane = files
            .iter_mut()
            .find(|f| f.path.contains("bongos-lane-"))
            .unwrap();
        let path = lane.path.clone();
        lane.content.push_str(&format!("# {GROUP_BRANCH}\n"));
        let lines = lane.content.lines().count();
        assert_eq!(
            private_names(&files, &plan, &named),
            [PrivateName {
                path,
                line: lines,
                part: RepositoryPart::Name,
            }]
        );
    }
}

const BUDGET_HOSTED: &str = r#"
schema = 1
release_source = "https://example.com/owner/repo/releases"
trigger_kind = "implement"
[switches]
dispatch = true
[caps]
hosted_jobs = HOSTED_JOBS
[tokens]
project = "PROJECT_TOKEN"
project_repository = "PROJECT_REPOSITORY"
actions = "job"
agent = "AGENT_TOKEN"
"#;

fn budget_fixture(hosted_jobs: u32) -> Fixture {
    host_is_project().with_hosted(&BUDGET_HOSTED.replace("HOSTED_JOBS", &hosted_jobs.to_string()))
}

#[test]
fn generate_job_budget_off_keeps_max_parallel() {
    let (plan, files) = solo_fan();
    assert!(plan.budget.is_none());
    assert!(
        get(&files, FAN_PATH)
            .content
            .contains("      max-parallel: 3\n")
    );
}

#[test]
fn generate_job_budget_on_drops_max_parallel_and_writes_the_fan_file_from_the_derived_fan_out() {
    let plan = budget_fixture(20).build_with_budget().unwrap();
    let derived = plan.budget.as_ref().unwrap();
    assert_eq!(derived.fan_out.number, 8);
    assert_eq!(plan.caps.fan_out, 8);
    assert!(plan.has_fan_file());
    let files = generate(&plan, &options());
    let fan = get(&files, FAN_PATH);
    assert!(!fan.content.contains("max-parallel"));
    assert!(fan.content.contains("fail-fast: false"));
    assert!(
        fan.content
            .contains("index: ${{ fromJSON(inputs.indexes) }}")
    );
}

#[test]
fn generate_job_budget_raising_hosted_jobs_changes_no_generated_file() {
    let small = budget_fixture(20).build_with_budget().unwrap();
    let large = budget_fixture(40).build_with_budget().unwrap();
    assert_ne!(small.caps.fan_out, large.caps.fan_out);
    assert_eq!(generate(&small, &options()), generate(&large, &options()));
}

#[test]
fn generate_job_budget_fan_file_decision_matches_the_derived_fan_out() {
    for hosted_jobs in [1, 2, 3, 20, 40] {
        let fixture = budget_fixture(hosted_jobs);
        let plan = fixture.build_with_budget().unwrap();
        let names: Vec<String> = plan.kinds.iter().map(|k| k.name.clone()).collect();
        let derived = crate::budget::derive(&fixture.hosted, &names);
        assert_eq!(
            plan.has_fan_file(),
            derived.fan_out.number > 0,
            "hosted_jobs {hosted_jobs}"
        );
        let files = generate(&plan, &options());
        assert_eq!(
            files.iter().any(|f| f.path == FAN_PATH),
            derived.fan_out.number > 0
        );
    }
}

// ---- keyed caches ----

/// A keyed cache (saved by `implement`, which a lane file ignores), a plain one, and a keyed one
/// in the warm repository's clone, which only the warm file restores.
const KEYED_PROFILE: &str = r#"
schema = 1
name = "ci"
[runner]
labels = ["ubuntu-24.04"]
[[cache]]
name = "cargo"
paths = ["{home}/.cargo/registry", "/opt/cargo-bin"]
key_files = ["Cargo.lock"]
key_files_in = ["crates"]
restore_prefixes = ["{cache}", "bongos.ci.old."]
writer = "implement"
save = ["implement"]
[[cache]]
name = "npm"
paths = ["{home}/.npm"]
key_files = ["package-lock.json"]
save = ["implement"]
[[cache]]
name = "target"
paths = ["{home}/.cargo/git", "target"]
key_files = ["Cargo.lock"]
key_files_in = ["crates"]
writer = "warm"
[warm]
run = "cargo build"
repository = "app"
every_hours = 6
"#;

/// A second profile on the same label, with a keyed cache of its own.
const KEYED_PROFILE_TWO: &str = r#"
schema = 1
name = "web"
[runner]
labels = ["ubuntu-24.04"]
[[cache]]
name = "node"
paths = ["{home}/.node"]
key_files_in = ["web"]
writer = "warm"
"#;

/// `host_is_project` with the keyed profile, the switch on and `app` on github.com.
fn keyed_fixture() -> Fixture {
    let mut fixture = host_is_project();
    fixture.profiles =
        vec![bongos_project_profile_model::parse_profile("profile.toml", KEYED_PROFILE).unwrap()];
    fixture.hosted.cache.keyed = true;
    fixture.project = toml::from_str(
        "title = \"Solo\"\nrepositories = [\"app\"]\n[release]\nversion = \"0.4.7\"\n[code_repository.app]\nurl = \"https://github.com/owner/app.git\"\ntoken = \"APP_TOKEN\"\n",
    )
    .unwrap();
    fixture
}

fn keyed() -> (HostedPlan, Vec<GeneratedFile>) {
    with_fan_out(keyed_fixture(), 0)
}

fn keyed_fan() -> (HostedPlan, Vec<GeneratedFile>) {
    with_fan_out(keyed_fixture(), 3)
}

const GOLDEN_KEYED: &[(&str, &str)] = &[
    (
        DISPATCH_FILE,
        include_str!("golden/host_is_project_keyed/bongos-dispatch.yml"),
    ),
    (
        TIMER_FILE,
        include_str!("golden/host_is_project_keyed/bongos-timer.yml"),
    ),
    (
        VERIFY_FILE,
        include_str!("golden/host_is_project_keyed/bongos-verify.yml"),
    ),
    (
        ".github/workflows/bongos-lane-implement.yml",
        include_str!("golden/host_is_project_keyed/bongos-lane-implement.yml"),
    ),
    (
        WARM_FILE,
        include_str!("golden/host_is_project_keyed/bongos-warm.yml"),
    ),
];

const GOLDEN_KEYED_FAN: &[(&str, &str)] = &[
    (
        DISPATCH_FILE,
        include_str!("golden/host_is_project_keyed_fan/bongos-dispatch.yml"),
    ),
    (
        FAN_PATH,
        include_str!("golden/host_is_project_keyed_fan/bongos-fan.yml"),
    ),
];

/// The steps of a file, each as its lines.
fn step_blocks(content: &str) -> Vec<String> {
    let mut blocks: Vec<String> = Vec::new();
    let mut in_steps = false;
    for line in content.lines() {
        if line == "    steps:" {
            in_steps = true;
            continue;
        }
        if !in_steps {
            continue;
        }
        if line.starts_with("      - ") {
            blocks.push(String::new());
        }
        if let Some(block) = blocks.last_mut() {
            block.push_str(line);
            block.push('\n');
        }
    }
    blocks
}

/// The lane and fan files of a set of files.
fn lane_and_fan(files: &[GeneratedFile]) -> Vec<&GeneratedFile> {
    files
        .iter()
        .filter(|file| file.path.contains("bongos-lane-") || file.path == FAN_PATH)
        .collect()
}

#[test]
fn generate_golden_files_of_a_project_with_a_keyed_cache() {
    let (plan, files) = keyed();
    assert!(plan.caches[0].keyed.is_some() && plan.caches[1].keyed.is_none());
    assert_golden(&files, GOLDEN_KEYED);
    let (_, files) = keyed_fan();
    assert_fan_golden(&files, GOLDEN_KEYED, GOLDEN_KEYED_FAN);
}

#[test]
fn generate_keyed_cache_steps_come_after_the_clone_and_plain_ones_before_the_install() {
    for (_, files) in [keyed(), keyed_fan()] {
        for file in lane_and_fan(&files) {
            let content = &file.content;
            let order = [
                "Restore cache ci/npm",
                "Install bongos-headless",
                "Clone the project repository",
                "id: bongos-cache-keys\n",
                "Restore cache ci/cargo",
                "Clean cache ci/cargo",
                "Cache ci/cargo miss",
            ];
            let positions: Vec<usize> = order
                .iter()
                .map(|needle| {
                    content
                        .find(needle)
                        .unwrap_or_else(|| panic!("{}: no {needle}", file.path))
                })
                .collect();
            assert!(
                positions.windows(2).all(|pair| pair[0] < pair[1]),
                "{}: {positions:?}",
                file.path
            );
            assert!(content.contains(
                "'/tmp/bongos-hosted/headless/bin/bongos-headless' github cache-key --project '/tmp/bongos-hosted/project' --profile 'ci'\n"
            ));
            assert_env_keys_unique(file);
        }
    }
}

#[test]
fn generate_keyed_cache_is_never_saved_from_a_lane_or_fan_file() {
    for (plan, files) in [keyed(), keyed_fan()] {
        assert!(plan.caches[0].saved_by.contains(&"implement".to_string()));
        for file in lane_and_fan(&files) {
            for block in step_blocks(&file.content) {
                if block.contains(CACHE_SAVE.action) {
                    // Only the plain cache is saved.
                    assert!(
                        block.contains("Save cache ci/npm"),
                        "{}: {block}",
                        file.path
                    );
                }
            }
            assert!(
                !file.content.contains("Save cache ci/cargo"),
                "{}",
                file.path
            );
            assert!(
                !file.content.contains("Cache key ci/cargo"),
                "{}",
                file.path
            );
            assert!(!file.content.contains("bongos-ci-cargo-"), "{}", file.path);
        }
    }
}

#[test]
fn generate_verify_workflow_has_a_concurrency_group_in_every_variant() {
    for golden in [GOLDEN_SOLO, GOLDEN_PRIVATE, GOLDEN_KEYED] {
        let (_, content) = golden
            .iter()
            .find(|(path, _)| *path == VERIFY_FILE)
            .expect("a verify golden");
        assert!(
            content.contains("concurrency:\n  group: bongos-verify\n  cancel-in-progress: false\n"),
            "{content}"
        );
    }
}

#[test]
fn generate_verify_job_times_out_after_verify_minutes() {
    for (minutes, expected) in [(None, 60), (Some(90), 90)] {
        let mut fixture = host_is_project();
        if let Some(minutes) = minutes {
            fixture.hosted.timing.verify_minutes = minutes;
        }
        let (_, files) = with_fan_out(fixture, 0);
        let content = &get(&files, VERIFY_FILE).content;
        assert!(
            content.contains(&format!("    timeout-minutes: {expected}\n")),
            "{content}"
        );
    }
}

#[test]
fn generate_dispatch_job_times_out_after_dispatch_job_minutes() {
    for (minutes, expected_job, expected_step) in
        [(None, 15, 5), (Some(3), 3, 3), (Some(40), 40, 5)]
    {
        let mut fixture = host_is_project();
        if let Some(minutes) = minutes {
            fixture.hosted.timing.dispatch_job_minutes = minutes;
        }
        let (_, files) = with_fan_out(fixture, 0);
        let content = &get(&files, DISPATCH_FILE).content;
        assert!(
            content.contains(&format!("    timeout-minutes: {expected_job}\n")),
            "{content}"
        );
        assert!(!content.contains("    timeout-minutes: 360\n"), "{content}");
        for block in step_blocks(content) {
            if block.contains("Install bongos-headless")
                || block.contains("Clone the project repository")
            {
                assert!(
                    block.contains(&format!("        timeout-minutes: {expected_step}\n")),
                    "{block}"
                );
            }
        }
        let lane = &get(&files, &lane_file("implement")).content;
        assert!(lane.contains("    timeout-minutes: 360\n"), "{lane}");
        for block in step_blocks(lane) {
            if block.contains("Install bongos-headless")
                || block.contains("Clone the project repository")
            {
                assert!(!block.contains("timeout-minutes"), "{block}");
            }
        }
    }
}

#[test]
fn generate_keyed_restore_steps_may_fail_and_time_out_after_restore_minutes() {
    for minutes in [5, 7] {
        let mut fixture = keyed_fixture();
        fixture.hosted.cache.restore_minutes = minutes;
        let (_, files) = with_fan_out(fixture, 2);
        let mut seen = 0;
        for file in lane_and_fan(&files) {
            for block in step_blocks(&file.content) {
                if !block.contains("outputs.key-") || !block.contains(CACHE_RESTORE.action) {
                    continue;
                }
                seen += 1;
                assert!(
                    block.contains("        continue-on-error: true\n"),
                    "{block}"
                );
                assert!(
                    block.contains(&format!("        timeout-minutes: {minutes}\n")),
                    "{block}"
                );
                assert!(
                    block.contains(&format!(
                        "          SEGMENT_DOWNLOAD_TIMEOUT_MINS: {minutes}\n"
                    )),
                    "{block}"
                );
                assert!(block.contains(
                    "          key: ${{ steps.bongos-cache-keys.outputs.key-0 }}\n          restore-keys: ${{ steps.bongos-cache-keys.outputs.restore-0 }}\n"
                ));
            }
        }
        // The lane file and the fan file.
        assert_eq!(seen, 2);
    }
}

#[test]
fn generate_cache_key_step_holds_only_the_warm_repository_token() {
    for (_, files) in [keyed(), keyed_fan()] {
        for file in lane_and_fan(&files) {
            let block = step_blocks(&file.content)
                .into_iter()
                .find(|block| block.contains("id: bongos-cache-keys\n"))
                .unwrap();
            assert!(block.contains(
                "        continue-on-error: true\n        env:\n          APP_TOKEN: ${{ secrets.APP_TOKEN }}\n        run: |\n"
            ), "{block}");
        }
    }
}

#[test]
fn generate_keyed_caches_of_two_profiles_get_a_key_step_each() {
    let mut fixture = keyed_fixture();
    fixture.profiles.push(
        bongos_project_profile_model::parse_profile("profile.toml", KEYED_PROFILE_TWO).unwrap(),
    );
    let (_, files) = with_fan_out(fixture, 2);
    for file in lane_and_fan(&files) {
        let content = &file.content;
        assert!(content.contains("id: bongos-cache-keys\n"), "{}", file.path);
        assert!(
            content.contains("id: bongos-cache-keys-2\n"),
            "{}",
            file.path
        );
        assert!(content.contains("--profile 'web'\n"));
        // Each profile's caches count from 0 in its own step's outputs.
        assert!(content.contains("key: ${{ steps.bongos-cache-keys.outputs.key-0 }}\n"));
        assert!(content.contains("key: ${{ steps.bongos-cache-keys-2.outputs.key-0 }}\n"));
        assert!(content.contains("id: bongos-cache-restore-2\n"));
        assert_env_keys_unique(file);
    }
}

#[test]
fn generate_keyed_cache_clean_step_quotes_its_paths_and_refuses_the_home_directory() {
    assert_eq!(
        shell_path("{home}/.cargo/registry").as_deref(),
        Some("\"$HOME\"'/.cargo/registry'")
    );
    assert_eq!(shell_path("~/.npm").as_deref(), Some("\"$HOME\"'/.npm'"));
    assert_eq!(shell_path("target").as_deref(), Some("'target'"));
    assert_eq!(shell_path("it's").as_deref(), Some(r"'it'\''s'"));
    for refused in ["", "  ", "/", "{home}", "{home}/", "~", "~/"] {
        assert_eq!(shell_path(refused), None, "{refused:?}");
    }
    let (_, files) = keyed();
    let lane = &get(&files, &lane_file("implement")).content;
    assert!(lane.contains(
        "        if: steps.bongos-cache-restore-1.outcome == 'failure'\n        run: |\n"
    ));
    assert!(lane.contains(
        "          rm -rf -- \"$HOME\"'/.cargo/registry'\n          rm -rf -- '/opt/cargo-bin'\n"
    ));
    let warm = &get(&files, WARM_FILE).content;
    assert!(warm.contains(
        "          rm -rf -- \"$HOME\"'/.cargo/git'\n          rm -rf -- \"$HOME\"'/.local/state/bongos/repositories/app/target'\n"
    ));
    assert!(lane.contains("          echo 'cache `cargo`: cache miss, building cold'\n"));
}

#[test]
fn generate_keyed_cache_relative_paths_are_under_the_warm_clone_in_every_file() {
    let root = "{home}/.local/state/bongos/repositories/app";
    assert_eq!(in_clone(root, "target"), format!("{root}/target"));
    assert_eq!(in_clone(root, "./out/bin"), format!("{root}/out/bin"));
    assert_eq!(in_clone(root, "!target/tmp"), format!("!{root}/target/tmp"));
    for kept in ["/opt/cache", "~/.npm", "{home}/.cargo", "!~/.npm/x", ""] {
        assert_eq!(in_clone(root, kept), kept, "{kept:?}");
    }
    // The warm job restores and saves a cache in its clone under the clone's paths.
    let paths = "          path: |\n            ~/.cargo/git\n            ~/.local/state/bongos/repositories/app/target\n";
    let (plan, files) = keyed();
    let warm = &get(&files, WARM_FILE).content;
    assert_eq!(warm.matches(paths).count(), 2, "{warm}");
    assert!(warm.contains("Restore cache ci/target"));
    assert!(warm.contains("Save cache ci/target"));
    assert!(!lane_restores(&plan, &plan.caches[2]));
    assert!(lane_restores(&plan, &plan.caches[0]));
    // A lane or fan file prepares the clone itself, which removes what a restore put there, so
    // it restores only the caches outside the clone, under the same paths as the warm job.
    for (_, files) in [keyed(), keyed_fan()] {
        let warm = &get(&files, WARM_FILE).content;
        let cargo =
            "          path: |\n            ~/.cargo/registry\n            /opt/cargo-bin\n";
        assert_eq!(warm.matches(cargo).count(), 2, "{warm}");
        for file in lane_and_fan(&files) {
            let content = &file.content;
            assert_eq!(content.matches(cargo).count(), 1, "{}", file.path);
            assert!(!content.contains("ci/target"), "{}", file.path);
            // Except the log upload's globs, no path of the warm clone.
            assert!(
                !content
                    .replace("~/.local/state/bongos/engine-checkouts/*/state/", "")
                    .replace("~/.local/state/bongos/warm/*-build.log", "")
                    .contains(".local/state"),
                "{}",
                file.path
            );
            assert!(!content.contains("key-1"), "{}", file.path);
        }
    }
}

#[test]
fn generate_keyed_fan_steps_hold_only_on_the_labels_of_the_cache() {
    let (_, files) = keyed_fan();
    let fan = &get(&files, FAN_PATH).content;
    assert!(
        fan.contains("        id: bongos-cache-keys\n        if: inputs.label == 'ubuntu-24.04'\n")
    );
    assert!(fan.contains(
        "        if: (inputs.label == 'ubuntu-24.04') && (steps.bongos-cache-keys.outputs.key-0 != '')\n"
    ));
    assert!(fan.contains(
        "        if: (inputs.label == 'ubuntu-24.04') && (steps.bongos-cache-restore-1.outcome == 'failure')\n"
    ));
    // With `fan.cache = none` the fan file restores no keyed cache either.
    let mut fixture = keyed_fixture();
    fixture.hosted.fan.cache = crate::FanCache::None;
    let (_, files) = with_fan_out(fixture, 2);
    let fan = &get(&files, FAN_PATH).content;
    assert!(!fan.contains("cache-key"));
    assert!(!fan.contains(CACHE_RESTORE.action));
}

#[test]
fn generate_unkeyed_caches_are_unchanged_with_keyed_caches_on() {
    for (fixture, plain) in [
        (host_is_project(), GOLDEN_SOLO),
        (private_with_host(), GOLDEN_PRIVATE),
    ] {
        let mut on = fixture;
        on.hosted.cache.keyed = true;
        on.hosted.cache.restore_minutes = 7;
        let (_, files) = with_fan_out(on, 0);
        assert_golden(&files, plain);
    }
}

// ---- the warm file ----

/// Two keyed caches outside the warm clone, both saved by the warm run only.
const KEYED_TWO_PROFILE: &str = r#"
schema = 1
name = "ci"
[runner]
labels = ["ubuntu-24.04"]
[[cache]]
name = "cargo"
paths = ["{home}/.cargo/registry"]
key_files = ["Cargo.lock"]
key_files_in = ["crates"]
writer = "warm"
[[cache]]
name = "npm"
paths = ["{home}/.npm"]
key_files = ["package-lock.json"]
key_files_in = ["web"]
writer = "warm"
[warm]
run = "cargo build"
repository = "app"
every_hours = 6
minutes = 45
"#;

fn keyed_two_fixture() -> Fixture {
    let mut fixture = keyed_fixture();
    fixture.profiles = vec![
        bongos_project_profile_model::parse_profile("profile.toml", KEYED_TWO_PROFILE).unwrap(),
    ];
    fixture
}

fn keyed_two() -> (HostedPlan, Vec<GeneratedFile>) {
    with_fan_out(keyed_two_fixture(), 0)
}

#[test]
fn generate_warm_file_only_with_a_warm_profile() {
    let (plan, files) = keyed();
    assert_eq!(plan.warm.len(), 1);
    assert!(files.iter().any(|file| file.path == WARM_FILE));
    for (_, files) in [solo(), private(), solo_fan(), private_fan()] {
        assert!(files.iter().all(|file| file.path != WARM_FILE));
    }
    let mut fixture = keyed_fixture();
    fixture.profiles[0].warm = None;
    let (plan, files) = with_fan_out(fixture, 0);
    assert!(plan.warm.is_empty());
    assert!(files.iter().all(|file| file.path != WARM_FILE));
}

#[test]
fn generate_warm_job_host_calling_steps_hold_the_project_token() {
    let (limited_plan, _) = keyed();
    let limited = generate(&limited_plan.clone().with_cache_limits(true), &options());
    for (plan, files, places) in [
        {
            let (plan, files) = keyed();
            (plan, files, false)
        },
        {
            let (plan, files) = keyed_two();
            (plan, files, false)
        },
        (limited_plan, limited, true),
    ] {
        let project = plan.tokens.project.clone().unwrap();
        let warm = &get(&files, WARM_FILE).content;
        assert!(!job_env(warm).contains(&project), "{warm}");
        let line = format!("{project}: ${{{{ secrets.{project} }}}}");
        let mut seen = 0;
        let mut placed = 0;
        for block in step_blocks(warm) {
            if [
                "github warm",
                "github cache-place",
                "github cache-fit",
                "github cache-budget",
                "github cache-prune",
            ]
            .iter()
            .any(|word| block.contains(word))
            {
                seen += 1;
                placed += usize::from(block.contains("github cache-place"));
                assert!(block.contains(&line), "{block}");
            }
        }
        assert!(seen >= 4, "{seen}");
        assert!(!places || placed >= 1, "{placed}");
    }
}

#[test]
fn generate_warm_job_has_no_secret_in_its_env_and_none_on_the_build_step() {
    for (plan, files) in [keyed(), keyed_two()] {
        let warm = &get(&files, WARM_FILE).content;
        let env = job_env(warm);
        assert!(!env.is_empty());
        for name in &env {
            assert!(!is_secret_name_of(warm, name), "{name}");
        }
        assert!(!warm.contains("    env:\n      APP_TOKEN"));
        let blocks = step_blocks(warm);
        let build = blocks
            .iter()
            .find(|block| block.contains("id: bongos-warm-build\n"))
            .unwrap();
        let project = plan.tokens.project.clone().unwrap();
        assert!(build.contains(&format!("secrets.{project}")), "{build}");
        assert_eq!(build.matches("secrets.").count(), 1, "{build}");
        // Only the steps that read a secret hold one.
        for block in &blocks {
            if block.contains("secrets.") {
                assert!(
                    block.contains("Mask the project")
                        || block.contains("Clone the project")
                        || block.contains("Warm checkout")
                        || block.contains("Warm install")
                        || block.contains("Warm build")
                        || block.contains("Cache fit")
                        || block.contains("Cache budget")
                        || block.contains("Prune caches"),
                    "{block}"
                );
            }
        }
        assert_env_keys_unique(get(&files, WARM_FILE));
    }
}

#[test]
fn generate_warm_install_step_is_absent_when_the_flag_is_off_and_the_file_is_unchanged() {
    for (plan, files) in [keyed(), keyed_two()] {
        assert!(!plan.warm_setup);
        let off = get(&files, WARM_FILE).content.clone();
        assert!(!off.contains("bongos-warm-install"), "{off}");
        assert!(!off.contains("--phase install"));
        // Generating again, and with the flag set back to off, gives the same bytes.
        let again = generate(
            &plan.clone().with_warm_setup(true).with_warm_setup(false),
            &options(),
        );
        assert_eq!(get(&again, WARM_FILE).content, off);
        // The on file is the off file with the one install step added before the build step.
        let on_plan = plan.with_warm_setup(true);
        let on = generate(&on_plan, &options());
        let on = &get(&on, WARM_FILE).content;
        assert_ne!(on, &off);
        let blocks = step_blocks(on);
        let install = blocks
            .iter()
            .position(|block| block.contains("id: bongos-warm-install\n"))
            .unwrap();
        assert!(blocks[install + 1].contains("id: bongos-warm-build\n"));
        // The header's hash covers the body, so the comparison starts below it.
        let body = |text: &str| -> String {
            text.lines()
                .filter(|line| !line.starts_with("# bongos-generated:"))
                .map(|line| format!("{line}\n"))
                .collect()
        };
        let removed = on.replacen(&blocks[install], "", 1);
        assert_eq!(body(&removed), body(&off));
    }
    // The golden warm file of the keyed fixture is the flag-off file.
    let (_, files) = keyed();
    let golden = GOLDEN_KEYED
        .iter()
        .find(|(path, _)| *path == WARM_FILE)
        .unwrap();
    assert_eq!(get(&files, WARM_FILE).content, golden.1);
}

#[test]
fn generate_warm_install_step_carries_only_the_project_token_env() {
    for (plan, _) in [keyed(), keyed_two()] {
        let project = plan.tokens.project.clone().unwrap();
        let files = generate(&plan.with_warm_setup(true), &options());
        let warm = &get(&files, WARM_FILE).content;
        let blocks = step_blocks(warm);
        let install = blocks
            .iter()
            .find(|block| block.contains("id: bongos-warm-install\n"))
            .unwrap();
        assert!(install.contains("Warm install ci"), "{install}");
        assert!(install.contains("--phase install"), "{install}");
        // Only the project token, for the host the step starts.
        assert_eq!(install.matches("secrets.").count(), 1, "{install}");
        assert!(install.contains(&format!("secrets.{project}")), "{install}");
        assert_eq!(install.matches("TOKEN").count(), 2, "{install}");
        assert!(install.contains("PROJECT_DIR:"), "{install}");
        assert_env_keys_unique(get(&files, WARM_FILE));
    }
}

/// Whether the job-level `env` of `content` maps `name` to a secret.
fn is_secret_name_of(content: &str, name: &str) -> bool {
    content.contains(&format!("      {name}: ${{{{ secrets."))
}

#[test]
fn generate_warm_job_header_inputs_and_concurrency() {
    let (_, files) = keyed_two();
    let warm = &get(&files, WARM_FILE).content;
    assert!(warm.contains("run-name: bongos warm ${{ inputs.profile }} ${{ inputs.key }}\n"));
    assert!(warm.contains("        type: choice\n        options:\n          - ci\n      key:\n"));
    assert!(warm.contains("      key:\n"));
    assert!(
        warm.contains("  warm-ci:\n    if: inputs.profile == 'ci'\n    runs-on: ubuntu-24.04\n")
    );
    assert!(warm.contains(
        "    concurrency:\n      group: bongos-warm-ci\n      cancel-in-progress: false\n    timeout-minutes: 45\n"
    ));
    assert!(warm.contains("permissions:\n  actions: write\n"));
    // `[warm] minutes` unset: 120 minutes, within the provider's job limit.
    let (plan, files) = keyed();
    assert!(plan.timing.provider_job_limit_minutes >= DEFAULT_WARM_MINUTES);
    let warm = &get(&files, WARM_FILE).content;
    assert!(warm.contains("    cancel-in-progress: false\n    timeout-minutes: 120\n"));
    assert_eq!(DEFAULT_WARM_MINUTES, 120);
}

#[test]
fn generate_warm_steps_come_in_order_and_save_by_budget() {
    let (_, files) = keyed_two();
    let warm = &get(&files, WARM_FILE).content;
    let order = [
        "Mask the project repository",
        "Install bongos-headless",
        "Clone the project repository",
        "id: bongos-cache-keys\n",
        "id: bongos-cache-restore-1\n",
        "id: bongos-cache-restore-2\n",
        "id: bongos-warm-build\n",
        "id: bongos-cache-budget\n",
        "Save cache ci/cargo",
        "Save cache ci/npm",
        "id: bongos-cache-prune\n",
    ];
    let positions: Vec<usize> = order
        .iter()
        .map(|needle| warm.find(needle).unwrap_or_else(|| panic!("no {needle}")))
        .collect();
    assert!(
        positions.windows(2).all(|pair| pair[0] < pair[1]),
        "{positions:?}"
    );
    assert!(warm.contains("--profile 'ci' --phase checkout\n"));
    assert!(warm.contains("--profile 'ci' --phase build\n"));
    // The build runs when some restore did not hit its exact key.
    assert!(warm.contains(
        "        id: bongos-warm-build\n        if: steps.bongos-cache-restore-1.outputs.cache-hit != 'true' || steps.bongos-cache-restore-2.outputs.cache-hit != 'true'\n"
    ));
    // The second cache reads its own outputs.
    assert!(warm.contains("key: ${{ steps.bongos-cache-keys.outputs.key-1 }}\n"));
    assert!(warm.contains(
        "if: steps.bongos-warm-build.outcome == 'success' && steps.bongos-cache-budget.outputs.save-1 == 'true' && steps.bongos-cache-restore-2.outputs.cache-hit != 'true'\n"
    ));
    for block in step_blocks(warm) {
        if block.contains(CACHE_SAVE.action) {
            assert!(
                block.contains("        continue-on-error: true\n"),
                "{block}"
            );
        }
    }
    let budget = step_blocks(warm)
        .into_iter()
        .find(|block| block.contains("id: bongos-cache-budget\n"))
        .unwrap();
    assert!(budget.contains("GITHUB_REPOSITORY: ${{ github.repository }}"));
    assert!(budget.contains("GITHUB_TOKEN: ${{ github.token }}"));
    assert!(
        budget
            .contains("github cache-budget --project '/tmp/bongos-hosted/project' --profile 'ci'")
    );
}

/// The warm file of `keyed_two` with the cache limits on.
fn cache_limits_warm() -> String {
    let (plan, _) = keyed_two();
    let files = generate(&plan.with_cache_limits(true), &options());
    get(&files, WARM_FILE).content.clone()
}

#[test]
fn generate_cache_fit_warm_file_orders_fit_before_budget_skips_a_hit_and_gates_on_both() {
    let warm = cache_limits_warm();
    let order = [
        "id: bongos-cache-restore-1\n",
        "id: bongos-cache-restore-2\n",
        "id: bongos-warm-build\n",
        "id: bongos-cache-fit-1\n",
        "id: bongos-cache-fit-2\n",
        "id: bongos-cache-budget\n",
        "Save cache ci/cargo",
        "Save cache ci/npm",
        "id: bongos-cache-prune\n",
    ];
    let positions: Vec<usize> = order
        .iter()
        .map(|needle| warm.find(needle).unwrap_or_else(|| panic!("no {needle}")))
        .collect();
    assert!(
        positions.windows(2).all(|pair| pair[0] < pair[1]),
        "{positions:?}"
    );
    let blocks = step_blocks(&warm);
    let fit = blocks
        .iter()
        .find(|block| block.contains("id: bongos-cache-fit-2\n"))
        .unwrap();
    // The fit runs only on a miss of its own restore, after a good build.
    assert!(fit.contains(
        "        if: steps.bongos-warm-build.outcome == 'success' && steps.bongos-cache-restore-2.outputs.cache-hit != 'true'\n"
    ), "{fit}");
    assert!(
        fit.contains(
            "github cache-fit --project '/tmp/bongos-hosted/project' --profile 'ci' --index 1\n"
        ),
        "{fit}"
    );
    assert!(
        fit.contains("GITHUB_REPOSITORY: ${{ github.repository }}"),
        "{fit}"
    );
    assert!(fit.contains("GITHUB_TOKEN: ${{ github.token }}"), "{fit}");
    assert!(fit.contains("APP_TOKEN: ${{ secrets.APP_TOKEN }}"), "{fit}");
    // Each save needs both its budget and its fit.
    assert!(warm.contains(
        "if: steps.bongos-warm-build.outcome == 'success' && steps.bongos-cache-budget.outputs.save-1 == 'true' && steps.bongos-cache-fit-2.outputs.fit-1 != 'false' && steps.bongos-cache-restore-2.outputs.cache-hit != 'true'\n"
    ), "{warm}");
    assert!(warm.contains(
        "if: steps.bongos-warm-build.outcome == 'success' && steps.bongos-cache-budget.outputs.save-0 == 'true' && steps.bongos-cache-fit-1.outputs.fit-0 != 'false' && steps.bongos-cache-restore-1.outputs.cache-hit != 'true'\n"
    ), "{warm}");
}

#[test]
fn generate_cache_fit_step_that_errors_leaves_fit_unset_and_the_save_still_runs() {
    let warm = cache_limits_warm();
    for block in step_blocks(&warm) {
        if block.contains("id: bongos-cache-fit-") {
            assert!(
                block.contains("        continue-on-error: true\n"),
                "{block}"
            );
        }
        if block.contains(CACHE_SAVE.action) {
            // An unset output is not 'false': an errored fit saves.
            assert!(block.contains("outputs.fit-"), "{block}");
            assert!(!block.contains("outputs.fit-0 == 'true'"), "{block}");
            assert!(!block.contains("outputs.fit-1 == 'true'"), "{block}");
            assert!(block.contains(" != 'false'"), "{block}");
        }
    }
}

#[test]
fn generate_cache_fit_a_failed_fit_or_save_leaves_the_verdict_unchanged() {
    // PRD 24: every fit, budget and save step may fail without failing the warm job.
    let warm = cache_limits_warm();
    let blocks = step_blocks(&warm);
    let mut seen = 0;
    for block in &blocks {
        if block.contains("id: bongos-cache-fit-")
            || block.contains("id: bongos-cache-budget\n")
            || block.contains(CACHE_SAVE.action)
        {
            seen += 1;
            assert!(
                block.contains("        continue-on-error: true\n"),
                "{block}"
            );
        }
    }
    assert_eq!(seen, 5, "{warm}");
}

#[test]
fn generate_cache_fit_off_files_are_byte_identical_and_have_no_fit_step() {
    for (plan, files) in [keyed(), keyed_two(), keyed_fan()] {
        assert!(!plan.cache_limits);
        for file in &files {
            assert!(!file.content.contains("cache-fit"), "{}", file.path);
        }
        let again = generate(
            &plan
                .clone()
                .with_cache_limits(true)
                .with_cache_limits(false),
            &options(),
        );
        for file in &files {
            assert_eq!(
                get(&again, &file.path).content,
                file.content,
                "{}",
                file.path
            );
        }
    }
    // The flag-off warm file is still the golden one.
    let (_, files) = keyed();
    let golden = GOLDEN_KEYED
        .iter()
        .find(|(path, _)| *path == WARM_FILE)
        .unwrap();
    assert_eq!(get(&files, WARM_FILE).content, golden.1);
    // The lane files never save a keyed cache, so they have no fit step with the flag on either.
    let (plan, _) = keyed_two();
    for file in generate(&plan.with_cache_limits(true), &options()) {
        if file.path != WARM_FILE {
            assert!(!file.content.contains("cache-fit"), "{}", file.path);
        }
    }
}

#[test]
fn generate_warm_prune_step_carries_the_warm_repository_token() {
    let (_, files) = keyed();
    let warm = &get(&files, WARM_FILE).content;
    let prune = step_blocks(warm)
        .into_iter()
        .find(|block| block.contains("id: bongos-cache-prune\n"))
        .unwrap();
    assert!(prune.contains("if: always() && steps.bongos-cache-keys.outcome == 'success'\n"));
    assert!(prune.contains("APP_TOKEN: ${{ secrets.APP_TOKEN }}"));
    assert!(prune.contains("GITHUB_REPOSITORY: ${{ github.repository }}"));
    assert!(prune.contains("GITHUB_TOKEN: ${{ github.token }}"));
    let checkout = step_blocks(warm)
        .into_iter()
        .find(|block| block.contains("id: bongos-cache-keys\n"))
        .unwrap();
    assert!(checkout.contains("APP_TOKEN: ${{ secrets.APP_TOKEN }}"));
    assert!(!checkout.contains("continue-on-error"));
}

#[test]
fn generate_only_the_warm_file_saves_a_cache_when_every_cache_is_keyed() {
    for (_, files) in [keyed_two(), with_fan_out(keyed_two_fixture(), 3)] {
        for file in &files {
            let saves = file.content.contains(CACHE_SAVE.action);
            assert_eq!(saves, file.path == WARM_FILE, "{}", file.path);
        }
    }
}

#[test]
fn generate_dispatcher_env_names_the_warm_repository_token_without_a_fan_cap() {
    let (plan, files) = keyed();
    assert_eq!(plan.caps.fan_out, 0);
    assert!(dispatch_env(&files).iter().any(|name| name == "APP_TOKEN"));
    // A plan with no warm profile renders the same dispatcher as before.
    let mut fixture = keyed_fixture();
    fixture.profiles[0].warm = None;
    let (_, files) = with_fan_out(fixture, 0);
    assert!(!dispatch_env(&files).iter().any(|name| name == "APP_TOKEN"));
}

#[test]
fn generate_warm_file_names_no_private_name_and_is_found_when_inserted() {
    let (plan, mut files) = keyed();
    let project = ProjectIdentity::from_url(SOLO_URL).unwrap();
    assert_eq!(private_names(&files, &plan, &project), []);
    let warm = files.iter_mut().find(|f| f.path == WARM_FILE).unwrap();
    warm.content.push_str(&format!("# {}\n", project.name));
    let lines = warm.content.lines().count();
    assert_eq!(
        private_names(&files, &plan, &project),
        [PrivateName {
            path: WARM_FILE.into(),
            line: lines,
            part: RepositoryPart::Name,
        }]
    );
}

#[test]
fn generate_warm_safety_steps_are_read_from_each_warm_job() {
    let (_, files) = keyed();
    let warm = &get(&files, WARM_FILE).content;
    assert_eq!(warm_safety_steps(warm, &["ci"]), Vec::<&str>::new());
    assert_eq!(
        warm_safety_steps(&warm.replace("bongos-warm-build", "other"), &["ci"]),
        [WARM_BUILD_STEP]
    );
    assert_eq!(warm_safety_steps(warm, &["web"]), WARM_SAFETY_STEPS);
}

#[test]
fn generate_keyed_second_cache_reads_its_own_outputs() {
    let (plan, files) = keyed_two();
    assert_eq!(keyed_index(&plan, &plan.caches[0]), 0);
    assert_eq!(keyed_index(&plan, &plan.caches[1]), 1);
    let lane = &get(&files, &lane_file("implement")).content;
    assert!(lane.contains(
        "          key: ${{ steps.bongos-cache-keys.outputs.key-0 }}\n          restore-keys: ${{ steps.bongos-cache-keys.outputs.restore-0 }}\n"
    ));
    assert!(lane.contains(
        "          key: ${{ steps.bongos-cache-keys.outputs.key-1 }}\n          restore-keys: ${{ steps.bongos-cache-keys.outputs.restore-1 }}\n"
    ));
    assert!(lane.contains("id: bongos-cache-restore-2\n"));
    // A lane that restores only the second cache still reads index 1.
    let mut plan = plan;
    plan.caches[0].kinds.clear();
    let files = generate(&plan, &options());
    let lane = &get(&files, &lane_file("implement")).content;
    assert!(!lane.contains("Restore cache ci/cargo"));
    assert!(lane.contains("id: bongos-cache-restore-1\n"));
    assert!(lane.contains(
        "          key: ${{ steps.bongos-cache-keys.outputs.key-1 }}\n          restore-keys: ${{ steps.bongos-cache-keys.outputs.restore-1 }}\n"
    ));
    assert!(lane.contains("steps.bongos-cache-keys.outputs.key-1 != ''"));
}

#[test]
fn generate_keyed_clean_step_refuses_globs_exclusions_and_parent_folders() {
    for refused in [
        "target/**",
        "a/*.o",
        "!target",
        "../x",
        "a/../b",
        "{home}/..",
        "a?b",
        "[a]",
    ] {
        assert_eq!(shell_path(refused), None, "{refused:?}");
    }
    assert_eq!(shell_path("a..b").as_deref(), Some("'a..b'"));
}

#[test]
fn generate_keyed_cold_line_also_logs_a_failed_restore() {
    let (_, files) = keyed();
    let lane = &get(&files, &lane_file("implement")).content;
    assert!(lane.contains(
        "if: steps.bongos-cache-keys.outputs.key-0 == '' || steps.bongos-cache-restore-1.outcome == 'failure' || (steps.bongos-cache-restore-1.outcome == 'success'"
    ));
}

#[test]
fn generate_warm_setup_lane_and_fan_restore_a_clone_relative_cache_after_a_place_step() {
    for (plan, _) in [keyed(), keyed_fan()] {
        let target = plan.caches[2].clone();
        assert!(clone_relative(&plan, &target));
        let n = keyed_index(&plan, &target);
        let on_plan = plan.with_warm_setup(true);
        assert!(lane_restores(&on_plan, &target));
        let files = generate(&on_plan, &options());
        for file in lane_and_fan(&files) {
            let blocks = step_blocks(&file.content);
            let place = blocks
                .iter()
                .position(|block| block.contains("name: 'Place cache ci/target'\n"))
                .unwrap_or_else(|| panic!("{}: {}", file.path, file.content));
            let word = format!(
                "github cache-place --project '{PROJECT_DIR}' --profile 'ci' --index {n}\n"
            );
            assert!(blocks[place].contains(&word), "{}", blocks[place]);
            assert!(blocks[place].contains("continue-on-error: true\n"));
            let id = blocks[place]
                .lines()
                .find_map(|line| line.trim().strip_prefix("id: "))
                .unwrap()
                .to_string();
            assert!(id.starts_with("bongos-cache-place-"), "{id}");
            let restore = &blocks[place + 1];
            assert!(
                restore.contains("name: 'Restore cache ci/target'\n"),
                "{restore}"
            );
            assert!(
                restore.contains(&format!("steps.{id}.outputs.placed == 'true'")),
                "{restore}"
            );
            assert!(restore.contains(&format!("outputs.key-{n}")), "{restore}");
            assert!(
                restore.contains(".local/state/bongos/repositories/app/target"),
                "{restore}"
            );
            // The cache outside the clone has no place step and no placed condition.
            let cargo = blocks
                .iter()
                .find(|block| block.contains("name: 'Restore cache ci/cargo'\n"))
                .unwrap();
            assert!(!cargo.contains("placed"), "{cargo}");
            assert!(!file.content.contains("Place cache ci/cargo"));
            assert_env_keys_unique(file);
        }
    }
}

#[test]
fn generate_warm_setup_off_lane_and_fan_files_are_byte_identical_to_the_golden_files() {
    for (golden, (_, files)) in [(GOLDEN_KEYED, keyed()), (GOLDEN_KEYED_FAN, keyed_fan())] {
        for file in &files {
            assert!(!file.content.contains("cache-place"), "{}", file.path);
            assert!(
                !file.content.contains("bongos-cache-place"),
                "{}",
                file.path
            );
        }
        for (path, content) in golden {
            assert_eq!(&get(&files, path).content, content, "{path}");
        }
    }
    // Setting the flag on and off again changes nothing.
    let (plan, files) = keyed_fan();
    let again = generate(
        &plan.with_warm_setup(true).with_warm_setup(false),
        &options(),
    );
    for file in &files {
        assert_eq!(
            get(&again, &file.path).content,
            file.content,
            "{}",
            file.path
        );
    }
}

#[test]
fn clone_keep_gives_the_clone_relative_paths_the_flag_on_file_restores_per_repository() {
    let (plan, _) = keyed();
    let files = generate(&plan.clone().with_warm_setup(true), &options());
    let lane = &get(&files, &lane_file("implement")).content;
    let block = step_blocks(lane)
        .into_iter()
        .find(|block| block.contains("name: 'Restore cache ci/target'\n"))
        .unwrap();
    let clone = "~/.local/state/bongos/repositories/app/";
    let restored: Vec<String> = block
        .lines()
        .filter_map(|line| line.trim().strip_prefix(clone))
        .map(str::to_string)
        .collect();
    assert_eq!(restored, ["target"]);
    assert_eq!(crate::cache_paths::clone_keep(&plan, "app"), restored);
    assert!(crate::cache_paths::clone_keep(&plan, "lib").is_empty());

    // A second repository with the warm run of a second profile keeps its own paths only.
    let mut two = plan;
    let mut lib = two.repositories[0].clone();
    lib.name = "lib".into();
    lib.is_host = false;
    two.repositories.push(lib);
    let mut warm = two.warm[0].clone();
    warm.profile = "web".into();
    warm.repository = "lib".into();
    two.warm.push(warm);
    let mut out = two.caches[2].clone();
    out.profile = "web".into();
    out.name = "out".into();
    out.paths = vec![
        "dist".into(),
        "./build/./x".into(),
        "!dist/tmp".into(),
        "/opt/x".into(),
        "{home}/.y".into(),
        "a/../b".into(),
    ];
    two.caches.push(out);
    assert_eq!(crate::cache_paths::clone_keep(&two, "app"), ["target"]);
    assert_eq!(
        crate::cache_paths::clone_keep(&two, "lib"),
        ["dist", "build/x"]
    );
    let (kept, refused) = crate::cache_paths::clone_keep_report(&two, "lib");
    assert_eq!(kept, ["dist", "build/x"]);
    assert_eq!(
        refused,
        [(
            "a/../b".to_string(),
            crate::cache_paths::Refusal::ParentComponent
        )]
    );
}

#[test]
fn clone_keep_drops_a_path_under_another_kept_path_in_either_order() {
    for paths in [
        ["target/debug/deps", "target"],
        ["target", "target/debug/deps"],
    ] {
        let (mut plan, _) = keyed();
        plan.caches[2].paths = paths.iter().map(|path| path.to_string()).collect();
        assert_eq!(crate::cache_paths::clone_keep(&plan, "app"), ["target"]);
    }
    let (mut plan, _) = keyed();
    plan.caches[2].paths = vec!["target-x".into(), "target".into(), "./target".into()];
    assert_eq!(
        crate::cache_paths::clone_keep(&plan, "app"),
        ["target-x", "target"]
    );
}

#[test]
fn generate_cache_limits_clean_script_removes_only_a_marked_path() {
    let (plan, _) = keyed();
    let on = plan.with_cache_limits(true);
    let files = generate(&on, &options());
    let marked = "if bongos_under_home '/opt/cargo-bin' || [ -e '/opt/cargo-bin'/.bongos-cache ]; then rm -rf -- '/opt/cargo-bin'; fi\n";
    for file in lane_and_fan(&files)
        .into_iter()
        .chain(std::iter::once(get(&files, WARM_FILE)))
    {
        let blocks = step_blocks(&file.content);
        let clean = blocks
            .iter()
            .find(|block| block.contains("name: 'Clean cache ci/cargo'\n"))
            .unwrap_or_else(|| panic!("{}: {}", file.path, file.content));
        // The absolute path is removed only with its marker; the home path as before.
        assert!(clean.contains(marked), "{clean}");
        assert!(
            !clean.contains("\n          rm -rf -- '/opt/cargo-bin'\n"),
            "{clean}"
        );
        assert!(
            clean.contains("rm -rf -- \"$HOME\"'/.cargo/registry'\n"),
            "{clean}"
        );
    }
    // A lane and the warm job place the absolute path first, and restore only when it was placed.
    for file in lane_and_fan(&files)
        .into_iter()
        .chain(std::iter::once(get(&files, WARM_FILE)))
    {
        let blocks = step_blocks(&file.content);
        let place = blocks
            .iter()
            .position(|block| block.contains("name: 'Place cache ci/cargo'\n"))
            .unwrap_or_else(|| panic!("{}: {}", file.path, file.content));
        let restore = &blocks[place + 1];
        assert!(
            restore.contains("name: 'Restore cache ci/cargo'\n"),
            "{restore}"
        );
        assert!(restore.contains("outputs.placed == 'true'"), "{restore}");
        let miss = blocks
            .iter()
            .find(|block| block.contains("name: 'Cache ci/cargo miss'\n"))
            .unwrap();
        assert!(miss.contains("outputs.placed != 'true'"), "{miss}");
        assert_env_keys_unique(file);
    }
    // Paths quoted with spaces and quotes stay one shell word.
    let word = shell_path("/mnt/a b/it's").unwrap();
    assert_eq!(word, "'/mnt/a b/it'\\''s'");
}

#[test]
fn generate_cache_limits_off_files_are_byte_identical_to_the_golden_files() {
    for (golden, (plan, files)) in [(GOLDEN_KEYED, keyed()), (GOLDEN_KEYED_FAN, keyed_fan())] {
        assert!(!plan.cache_limits);
        for (path, content) in golden {
            assert_eq!(&get(&files, path).content, content, "{path}");
        }
        let again = generate(
            &plan.with_cache_limits(true).with_cache_limits(false),
            &options(),
        );
        for file in &files {
            assert!(!file.content.contains("/.bongos-cache ]"), "{}", file.path);
            assert!(!file.content.contains("bongos_under_home"), "{}", file.path);
            assert_eq!(
                get(&again, &file.path).content,
                file.content,
                "{}",
                file.path
            );
        }
    }
}

#[test]
fn generate_cache_limits_warm_job_places_an_absolute_path_before_its_restore() {
    let (plan, _) = keyed();
    let files = generate(&plan.with_cache_limits(true), &options());
    let warm = get(&files, WARM_FILE);
    let blocks = step_blocks(&warm.content);
    let at = |name: &str| {
        blocks
            .iter()
            .position(|block| block.contains(&format!("name: '{name}'\n")))
    };
    let checkout = at("Warm checkout ci").unwrap_or_else(|| panic!("{}", warm.content));
    let place = at("Place cache ci/cargo").unwrap_or_else(|| panic!("{}", warm.content));
    let restore = at("Restore cache ci/cargo").unwrap();
    // After the clone and the checkout, right before the restore it gates.
    assert!(checkout < place && place + 1 == restore, "{}", warm.content);
    assert!(
        blocks[place].contains("github cache-place"),
        "{}",
        blocks[place]
    );
    assert!(
        blocks[place].contains("continue-on-error: true"),
        "{}",
        blocks[place]
    );
    let id = blocks[place]
        .lines()
        .find_map(|line| line.trim().strip_prefix("id: "))
        .unwrap()
        .trim_matches('\'')
        .to_string();
    assert!(
        blocks[restore].contains(&format!("steps.{id}.outputs.placed == 'true'")),
        "{}",
        blocks[restore]
    );
    let miss = &blocks[at("Cache ci/cargo miss").unwrap()];
    assert!(
        miss.contains(&format!("steps.{id}.outputs.placed != 'true'")),
        "{miss}"
    );
    // A cache with no absolute path is restored without a place step, as before.
    assert!(at("Restore cache ci/target").is_some(), "{}", warm.content);
    assert_eq!(at("Place cache ci/target"), None, "{}", warm.content);
    assert_env_keys_unique(warm);
}

/// A folder of its own under the temporary folder, removed when dropped.
struct ScratchDir(std::path::PathBuf);

impl ScratchDir {
    fn new(job: &str) -> ScratchDir {
        let dir = std::env::temp_dir().join(format!("{job}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        ScratchDir(dir)
    }

    fn text(&self, relative: &str) -> String {
        self.0.join(relative).display().to_string()
    }

    /// Makes the folder `relative` with a file in it, and the marker when `marked`.
    fn filled(&self, relative: &str, marked: bool) -> String {
        let dir = self.0.join(relative);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("partial"), "x").unwrap();
        if marked {
            std::fs::write(dir.join(crate::cache_paths::CACHE_MARKER), "").unwrap();
        }
        self.text(relative)
    }
}

impl Drop for ScratchDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

// A real `git clone` shows whether the generated helper options land in the checkout's config.
#[allow(clippy::disallowed_methods)]
#[test]
fn generate_clone_step_stores_the_credential_helper_in_the_checkout_config() {
    let (_, files) = private();
    let lane = &get(&files, &lane_file("implement")).content;
    let line = lane
        .lines()
        .find(|line| line.trim_start().starts_with("git clone "))
        .unwrap_or_else(|| panic!("no clone line in {lane}"))
        .trim();
    let options = line
        .strip_prefix("git clone")
        .and_then(|rest| rest.split(" --quiet").next())
        .unwrap();
    let scratch = ScratchDir::new("bongos-clone-helper-test");
    let source = scratch.text("source.git");
    let checkout = scratch.text("checkout");
    let git = |script: String| {
        let output = std::process::Command::new("sh")
            .arg("-c")
            .arg(&script)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_SYSTEM", "/dev/null")
            .env("GIT_TERMINAL_PROMPT", "0")
            .output()
            .unwrap();
        assert!(output.status.success(), "{script}\n{output:?}");
        String::from_utf8(output.stdout).unwrap()
    };
    git(format!("git init --quiet --bare '{source}'"));
    git(format!(
        "git clone{options} --quiet -- '{source}' '{checkout}'"
    ));
    let helpers = git(format!(
        "git -C '{checkout}' config --local --get-all credential.helper"
    ));
    let helpers: Vec<&str> = helpers.lines().collect();
    assert_eq!(helpers.len(), 2, "{helpers:?}");
    assert_eq!(helpers[0], "");
    assert!(
        helpers[1].starts_with('!') && helpers[1].ends_with("--git-credential PROJECT_TOKEN"),
        "{helpers:?}"
    );
}

// The clean script runs in a real `sh`, which only a spawned process gives.
#[allow(clippy::disallowed_methods)]
#[test]
fn generate_cache_limits_clean_script_still_removes_an_absolute_path_under_the_home() {
    let (plan, _) = keyed();
    let cache = plan
        .caches
        .iter()
        .find(|cache| cache.name == "cargo")
        .unwrap();
    let scratch = ScratchDir::new("bongos-clean-script-test");
    // The runner's layout: the temporary folder is under the workspace's parent, in the home.
    for folder in ["home/work/app", "home/work/_temp", "mnt"] {
        std::fs::create_dir_all(scratch.0.join(folder)).unwrap();
    }
    let run = |env: &[(&str, String)], paths: &[String]| {
        let steps = keyed_restore_steps(cache, paths, 0, 5, "keys", "restore", None, None, true);
        let script = steps[1].run.clone().unwrap();
        let mut command = std::process::Command::new("sh");
        command
            .arg("-c")
            .arg(&script)
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default());
        for (key, value) in env {
            command.env(key, value);
        }
        let output = command.output().unwrap();
        assert!(output.status.success(), "{script}\n{output:?}");
    };
    let env = [
        ("HOME", scratch.text("home")),
        ("RUNNER_WORKSPACE", scratch.text("home/work/app")),
        ("RUNNER_TEMP", scratch.text("home/work/_temp")),
    ];
    let home = scratch.filled("home/.cargo/bin", false);
    let work = scratch.filled("home/work/app/out", false);
    let temp_bare = scratch.filled("home/work/_temp/bare", false);
    let temp_marked = scratch.filled("home/work/_temp/marked", true);
    let outside_bare = scratch.filled("mnt/bare", false);
    let outside_marked = scratch.filled("mnt/marked", true);
    run(
        &env,
        &[
            home.clone(),
            work.clone(),
            temp_bare.clone(),
            temp_marked.clone(),
            outside_bare.clone(),
            outside_marked.clone(),
        ],
    );
    let exists = |path: &str| std::path::Path::new(path).exists();
    // Under the home or the workspace: removed without a marker, as before the limits.
    assert!(!exists(&home) && !exists(&work));
    // Under the temporary folder or elsewhere: removed only with the marker.
    assert!(exists(&temp_bare) && !exists(&temp_marked));
    assert!(exists(&outside_bare) && !exists(&outside_marked));

    // An empty, `/` or relative root matches nothing, so nothing unmarked is removed.
    for value in ["", "/", "home"] {
        let bare = scratch.filled("mnt/bare", false);
        let home = scratch.filled("home/.cargo/bin", false);
        let env = [
            ("HOME", value.to_string()),
            ("RUNNER_WORKSPACE", value.to_string()),
            ("RUNNER_TEMP", value.to_string()),
        ];
        run(&env, &[bare.clone(), home.clone()]);
        assert!(exists(&bare) && exists(&home), "{value:?}");
    }
    let bare = scratch.filled("mnt/bare", false);
    run(&[], std::slice::from_ref(&bare));
    assert!(exists(&bare));
}

#[test]
fn generate_cache_limits_clean_script_normalizes_an_absolute_path_and_matches_strictly_below() {
    let (plan, _) = keyed();
    let cache = plan
        .caches
        .iter()
        .find(|cache| cache.name == "cargo")
        .unwrap();
    for path in [
        "/home/runner/",
        "/home/runner/./",
        "/home/runner/.",
        "/home//runner//",
    ] {
        let paths = [path.to_string()];
        let steps = keyed_restore_steps(cache, &paths, 0, 5, "keys", "restore", None, None, true);
        let script = steps[1].run.clone().unwrap();
        assert!(
            script.contains("rm -rf -- '/home/runner'; fi\n"),
            "{path}: {script}"
        );
        assert!(
            script.contains("bongos_under_home '/home/runner' ||"),
            "{path}: {script}"
        );
        assert!(!script.contains("runner/'"), "{path}: {script}");
        assert!(!script.contains("runner//"), "{path}: {script}");
    }
    // The root itself is never removed.
    let paths = ["/".to_string(), "/./".to_string()];
    let steps = keyed_restore_steps(cache, &paths, 0, 5, "keys", "restore", None, None, true);
    assert!(!steps[1].run.clone().unwrap().contains("rm -rf"));
    assert!(UNDER_HOME_FUNCTION.contains("\"$bongos_root\"/?*"));
    assert!(UNDER_HOME_FUNCTION.contains("${bongos_root%/}"));
}

// The clean script runs in a real `sh`, which only a spawned process gives.
#[allow(clippy::disallowed_methods)]
#[test]
fn generate_cache_limits_clean_script_never_removes_the_home_through_a_trailing_slash() {
    let (plan, _) = keyed();
    let cache = plan
        .caches
        .iter()
        .find(|cache| cache.name == "cargo")
        .unwrap();
    let scratch = ScratchDir::new("bongos-clean-trailing-slash-test");
    let home = scratch.filled("home", false);
    // A function applied to the raw words, as an older script would have, must not match either.
    for (path, root) in [
        (format!("{home}/"), home.clone()),
        (format!("{home}/./"), format!("{home}/")),
        (format!("{home}/."), home.clone()),
    ] {
        let paths = [path.clone()];
        let steps = keyed_restore_steps(cache, &paths, 0, 5, "keys", "restore", None, None, true);
        let script = steps[1].run.clone().unwrap();
        let raw = format!(
            "{UNDER_HOME_FUNCTION}if bongos_under_home '{path}'; then rm -rf -- '{path}'; fi\n"
        );
        let scripts = if path.ends_with('/') && !path.ends_with("./") {
            vec![script, raw]
        } else {
            vec![script]
        };
        for script in scripts {
            let output = std::process::Command::new("sh")
                .arg("-c")
                .arg(&script)
                .env_clear()
                .env("PATH", std::env::var_os("PATH").unwrap_or_default())
                .env("HOME", &root)
                .output()
                .unwrap();
            assert!(output.status.success(), "{script}\n{output:?}");
            assert!(std::path::Path::new(&home).exists(), "{path}: {script}");
        }
    }
}

#[test]
fn generate_bodies_match_ignores_only_the_first_header_line() {
    let (_, files) = solo();
    let content = &get(&files, &lane_file("implement")).content;
    assert!(bodies_match(content, content));
    // Another definitions commit leaves the body, so the files match.
    let other = content.replacen(COMMIT, "fedcba", 1);
    assert_ne!(&other, content);
    assert!(bodies_match(&other, content));
    // A changed body does not.
    let edited = content.replace("cancel-in-progress: false", "cancel-in-progress: true");
    assert!(!bodies_match(&edited, content));
    assert!(!bodies_match(content, &edited));
    // A tampered hash line does not, even with the body as it was.
    let hash = header_hash(content).unwrap();
    let tampered = content.replacen(hash, &"0".repeat(64), 1);
    assert!(!bodies_match(&tampered, content));
    // A file without a header matches nothing.
    assert!(!bodies_match("name: x\n", "name: x\n"));
    assert!(!bodies_match("name: x\n", content));
    assert!(!bodies_match(content, "name: x\n"));
}

#[test]
fn generate_every_curl_retries_a_transient_failure() {
    let mut seen = std::collections::BTreeSet::new();
    for (_, files) in both().into_iter().chain(both_fan()) {
        for file in &files {
            let joined = file.content.replace("\\\n", " ");
            for line in joined.lines().filter(|l| l.contains("curl --fail")) {
                assert!(
                    line.contains("--retry 3 --retry-delay 5"),
                    "{}: {line}",
                    file.path
                );
                assert!(line.contains("--proto '=https'"), "{}: {line}", file.path);
                seen.insert(file.path.clone());
            }
        }
    }
    // The install fetch, the timer's dispatch and the wake's dispatch.
    for path in ["bongos-dispatch.yml", "bongos-timer.yml", "bongos-wake.yml"] {
        assert!(
            seen.iter().any(|seen| seen.ends_with(path)),
            "no curl in {path}: {seen:?}"
        );
    }
}

fn dispatch_last_step(files: &[GeneratedFile]) -> String {
    let file = files
        .iter()
        .find(|file| file.path.ends_with("bongos-dispatch.yml"))
        .unwrap();
    let last = file.content.rsplit("\n      - name:").next().unwrap();
    last.to_string()
}

#[test]
fn dispatch_job_ends_with_a_failure_step_that_arms_the_timer() {
    for (_, files) in [solo(), private(), private_fan()] {
        let last = dispatch_last_step(&files);
        assert!(last.contains("if: failure()"), "{last}");
        assert!(last.contains("/bongos-timer.yml/dispatches"), "{last}");
        assert!(
            last.contains("/bongos-timer.yml/runs?status=$status&per_page=1"),
            "{last}"
        );
        assert!(last.contains("the timer is already armed"), "{last}");
        assert!(
            last.contains("/bongos-dispatch.yml/runs?status=completed&per_page=3"),
            "{last}"
        );
        assert!(last.contains("::error::Dispatch pass failed; re-arming the timer"));
        assert!(last.contains("the hourly schedule revives it"), "{last}");
    }
}

#[test]
fn dispatch_failure_step_curl_retries_over_https_only() {
    let (_, files) = solo();
    let last = dispatch_last_step(&files);
    assert!(
        last.contains(
            "curl --fail --silent --show-error --proto '=https' --retry 3 --retry-delay 5"
        )
    );
}

#[test]
fn private_dispatch_failure_step_keeps_empty_permissions() {
    let (_, files) = private();
    let file = files
        .iter()
        .find(|file| file.path.ends_with("bongos-dispatch.yml"))
        .unwrap();
    assert_eq!(top_level_permissions(&file.content), "permissions: {}");
    assert!(!file.content.contains("github.token"));
    assert!(dispatch_last_step(&files).contains("if: failure()"));
}

/// The generator version and the hash of every generated file's body hash.
/// A change to any generated body must bump `GENERATOR_VERSION` (so committed
/// workflow files are seen as stale) and update this pin.
const PINNED: (u32, &str) = (
    4,
    "7dbb6f307881f0737195cd817e2b94cf7663fdcf4c4958400b0aaa7d4582a312",
);

#[test]
fn generated_bodies_are_pinned_to_the_generator_version() {
    let mut joined = String::new();
    for (_, files) in [
        solo(),
        solo_fan(),
        keyed(),
        keyed_fan(),
        private(),
        private_fan(),
    ] {
        for file in &files {
            joined.push_str(&file.path);
            joined.push(' ');
            joined.push_str(header_hash(&file.content).unwrap());
            joined.push('\n');
        }
    }
    let hash = sha256_hex(&joined);
    assert_eq!(
        (GENERATOR_VERSION, hash.as_str()),
        PINNED,
        "generated bodies changed: bump GENERATOR_VERSION and update the pin"
    );
}
