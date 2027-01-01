use std::path::Path;
use std::sync::Arc;

use bongos_lanes_model::EnvEdit;
use bongos_pools::PoolsProfileSource as _;
use bongos_project_profile_model::confirmation::sha256_hex;
use bongos_project_profile_model::manifest::TimerRecord;
use bongos_project_profile_model::scheduler::{parse_adapter, shipped};
use gpui::TestAppContext;

use super::*;
use crate::cli_path::CANNOT_FIND;
use crate::engine_only::EngineOnlySecrets;
use crate::lane_source_tests::{Harness, desk, files as master_files, lane, set};
use crate::pool_source::ProfilePools;
use crate::test_support::{FakeScheduler, fake_adapter};
use crate::timers::{TimerSetup, check, env_edits};

/// The setup of a machine rooted at `root`: the fake adapter, a bongos command that exists, and
/// a fake scheduler.
pub(super) fn setup(root: &Path) -> (TimerSetup, Arc<FakeScheduler>) {
    let cli = root.join("bongos-cli");
    std::fs::write(&cli, "#!/bin/sh\n").unwrap();
    let scheduler = Arc::new(FakeScheduler::default());
    let home = root.join("home").to_string_lossy().into_owned();
    let setup = TimerSetup {
        runner: scheduler.clone(),
        shipped: vec![fake_adapter()],
        cli: Arc::new(move || Ok(cli.clone())),
        xdg_config_home: format!("{home}/.config"),
        home,
        user: "tester".to_string(),
        uid: 1000,
    };
    (setup, scheduler)
}

const TIMER_PROFILE: &str = r#"schema = 1
name = "Desk"

[secrets.API_TOKEN]
from = ["file:@/secret"]

[timers.nightly]
at = ["02:30"]
logged_out = true

[[variable]]
scope = "timer:nightly"
name = "NIGHTLY"
value = "yes"

[[variable]]
scope = "timer:nightly"
name = "TOKEN"
secret = "API_TOKEN"

[[install]]
id = "env"
set_variable = "timer:nightly"

[[install]]
id = "timer"
install_timer = "nightly"
"#;

fn record(machine: &Machine) -> TimerRecord {
    machine
        .manifest()
        .unwrap()
        .entry("timer")
        .unwrap()
        .timer
        .clone()
        .unwrap()
}

fn unit(machine: &Machine) -> std::path::PathBuf {
    machine.path("home/units/fake-nightly.timer")
}

#[test]
fn install_timer_writes_the_files_runs_activate_and_records_the_entry() {
    let machine = Machine::new(TIMER_PROFILE);
    machine.scheduler.answer("query", true, "Linger=no\n");
    let outcome = machine.install(&Choices::default());
    assert!(outcome.succeeded(), "{}", outcome.report());

    let cli = machine.text("bongos-cli");
    let text = std::fs::read_to_string(unit(&machine)).unwrap();
    assert_eq!(
        text,
        format!(
            "at 02:30\nCatchUp=false\nExec=\"{cli}\" \"trigger\" \"fire\" \"nightly\" \"--scheduled\" \
             \"--project\" \"p1\"\n"
        )
    );
    let file = unit(&machine).to_string_lossy().into_owned();
    assert_eq!(
        machine.scheduler.calls(),
        [
            format!("activate fake-nightly {file}"),
            "query tester".to_string(),
            "enable tester".to_string(),
        ]
    );

    // The entry holds what verify and uninstall need, with the repository gone.
    let record = record(&machine);
    assert_eq!(record.timer, "nightly");
    assert_eq!(record.adapter, "fake");
    assert_eq!(record.unit, "fake-nightly");
    assert_eq!(record.schedule, "at 02:30");
    assert!(record.logged_out && record.logged_out_enabled_by_us);
    assert_eq!(record.bongos_cli, cli);
    assert_eq!(machine.manifest().unwrap().bongos_cli, Some(cli));
    assert_eq!(record.status, ["status", "fake-nightly"]);
    assert_eq!(record.files.len(), 1);
    assert_eq!(record.files[0].path, file);
    assert_eq!(record.files[0].sha256, sha256_hex(text.as_bytes()));
    let copy = record.files[0].copy.clone().unwrap();
    assert!(copy.contains("/scheduler/"), "{copy}");
    assert_eq!(std::fs::read_to_string(copy).unwrap(), text);
    let adapter_copy = std::fs::read_to_string(record.adapter_copy.unwrap()).unwrap();
    assert_eq!(
        parse_adapter("copy", &adapter_copy).unwrap(),
        fake_adapter()
    );
}

#[test]
fn logged_out_running_is_enabled_only_when_the_query_does_not_match() {
    let machine = Machine::new(TIMER_PROFILE);
    machine.scheduler.answer("query", true, "Linger=yes\n");
    assert!(machine.install(&Choices::default()).succeeded());
    let calls = machine.scheduler.calls();
    assert!(calls.contains(&"query tester".to_string()), "{calls:?}");
    assert!(!calls.contains(&"enable tester".to_string()), "{calls:?}");
    assert!(!record(&machine).logged_out_enabled_by_us);
}

#[test]
fn the_logged_out_right_can_be_left_out() {
    let machine = Machine::new(TIMER_PROFILE);
    let choices = Choices {
        skip_logged_out: ["timer".to_string()].into(),
        ..Choices::default()
    };
    assert!(machine.install(&choices).succeeded());
    let calls = machine.scheduler.calls();
    assert!(
        calls
            .iter()
            .all(|call| !call.starts_with("query") && !call.starts_with("enable")),
        "{calls:?}"
    );
    assert!(!record(&machine).logged_out_enabled_by_us);
}

#[test]
fn a_reinstall_keeps_what_this_install_enabled_for_logged_out_running() {
    let machine = Machine::new(TIMER_PROFILE);
    machine.scheduler.answer("query", true, "Linger=no\n");
    assert!(machine.install(&Choices::default()).succeeded());
    // Now it is on, because this install turned it on.
    machine.scheduler.answer("query", true, "Linger=yes\n");
    assert!(machine.install(&Choices::default()).succeeded());
    assert!(record(&machine).logged_out_enabled_by_us);
}

#[test]
fn no_adapter_detected_refuses_before_anything_runs() {
    let machine = Machine::new(TIMER_PROFILE);
    machine.scheduler.answer("detect", false, "");
    let outcome = machine.install(&Choices::default());
    assert_eq!(outcome.done, 0);
    assert_eq!(outcome.failed.len(), 1);
    assert_eq!(outcome.failed[0].step, 2);
    assert!(
        outcome.failed[0]
            .message
            .contains("no scheduler adapter is available on this machine"),
        "{}",
        outcome.report()
    );
    assert!(machine.scheduler.calls().is_empty());
    // Not even the line before it ran.
    assert!(machine.manifest().is_none());
    assert!(!machine.path("home/units").exists());
}

#[test]
fn no_bongos_command_refuses_before_anything_runs() {
    let mut machine = Machine::new(TIMER_PROFILE);
    machine.timers.cli = Arc::new(|| Err(CANNOT_FIND.to_string()));
    let outcome = machine.install(&Choices::default());
    assert_eq!(outcome.done, 0);
    assert!(
        outcome.failed[0]
            .message
            .contains("cannot find the bongos command next to this app"),
        "{}",
        outcome.report()
    );
    assert!(machine.scheduler.calls().is_empty());
    assert!(machine.manifest().is_none());
}

#[test]
fn a_different_file_at_the_unit_path_is_never_overwritten_without_the_replace_choice() {
    let machine = Machine::new(TIMER_PROFILE);
    std::fs::create_dir_all(machine.path("home/units")).unwrap();
    std::fs::write(unit(&machine), "mine").unwrap();
    let outcome = machine.install(&Choices::default());
    assert_eq!(outcome.failed[0].step, 2, "{}", outcome.report());
    assert!(outcome.failed[0].message.contains("exists and differs"));
    assert_eq!(std::fs::read_to_string(unit(&machine)).unwrap(), "mine");
    assert!(machine.scheduler.calls().is_empty());

    assert!(machine.install(&replace(&["timer"])).succeeded());
    let record = record(&machine);
    let original = record.files[0].original.clone().unwrap();
    assert_eq!(std::fs::read_to_string(original).unwrap(), "mine");
    assert_ne!(std::fs::read_to_string(unit(&machine)).unwrap(), "mine");
}

#[test]
fn an_interval_timer_cannot_be_installed_with_the_launchd_adapter() {
    let profile = r#"schema = 1
name = "Desk"

[expects]
scheduler = "launchd-agent"

[timers.poll]
every = "30m"

[[install]]
id = "timer"
install_timer = "poll"
"#;
    let mut machine = Machine::new(profile);
    machine.timers.shipped = shipped();
    let outcome = machine.install(&Choices::default());
    assert_eq!(outcome.done, 0);
    let message = &outcome.failed[0].message;
    assert!(
        message.contains("launchd-agent") && message.contains("every"),
        "{message}"
    );
    assert!(machine.scheduler.all_calls().is_empty());
    assert!(machine.manifest().is_none());
}

#[test]
fn on_macos_a_logged_out_timer_line_says_timers_run_only_while_logged_in() {
    let machine = Machine::new(TIMER_PROFILE);
    let note = "on macOS timers run only while you are logged in";
    let line = |os: &str| {
        machine
            .plan_on(os)
            .lines
            .iter()
            .find(|line| line.action_id == "timer")
            .unwrap()
            .text
            .clone()
    };
    assert!(line("macos").contains(note), "{}", line("macos"));
    assert!(!line("linux").contains(note));
}

#[test]
fn verify_reports_not_installed_disabled_a_changed_unit_a_missing_command_and_the_next_run() {
    let machine = Machine::new(TIMER_PROFILE);
    assert!(machine.install(&Choices::default()).succeeded());
    let record = record(&machine);
    let scheduler = &machine.scheduler;

    scheduler.answer("status", true, "enabled=yes\nnext=Tue 02:30\n");
    assert_eq!(
        check(&record, &*machine.scheduler),
        Ok(Some("next run Tue 02:30".to_string()))
    );

    scheduler.answer("status", true, "enabled=no\n");
    assert_eq!(
        check(&record, &*machine.scheduler),
        Err("installed but disabled".to_string())
    );

    scheduler.answer("status", false, "");
    assert_eq!(
        check(&record, &*machine.scheduler),
        Err("not installed".to_string())
    );

    scheduler.answer("status", true, "enabled=yes\n");
    std::fs::write(unit(&machine), "edited").unwrap();
    assert_eq!(
        check(&record, &*machine.scheduler),
        Err("unit file differs from what was installed".to_string())
    );

    std::fs::remove_file(unit(&machine)).unwrap();
    assert_eq!(
        check(&record, &*machine.scheduler),
        Err("not installed".to_string())
    );

    std::fs::remove_file(machine.path("bongos-cli")).unwrap();
    assert_eq!(
        check(&record, &*machine.scheduler),
        Err(format!(
            "the bongos command at {} is missing; install again",
            machine.text("bongos-cli")
        ))
    );
}

/// A run a timer fires gets the installed variables and a secret read from its file now, and
/// none of them reach a lane job.
#[gpui::test]
async fn a_trigger_run_gets_the_installed_timer_variables_and_none_reach_a_lane_job(
    cx: &mut TestAppContext,
) {
    let harness = Harness::new(cx);
    let secret = harness._home.path().join("api-token");
    let write_secret = |value: &str| {
        std::fs::write(&secret, value).unwrap();
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&secret, std::fs::Permissions::from_mode(0o600)).unwrap();
    };
    write_secret("first-token\n");
    let text = desk(2, "on", 25)
        + &format!(
            r#"
[secrets.API_TOKEN]
from = ["file:{}"]

[timers.nightly]
at = ["02:30"]

[[variable]]
scope = "timer:nightly"
name = "NIGHTLY"
value = "the live value, never used"

[[variable]]
scope = "timer:nightly"
name = "TOKEN"
secret = "API_TOKEN"
"#,
            secret.display()
        );
    harness.repos.commit("c1", master_files(&text));
    harness.repos.verify("c1");
    harness.point_at("desk");
    assert!(harness.start_dispatcher(cx));

    let pools = ProfilePools(harness.source.clone());
    // Nothing is installed yet: only the project's `all` variables, not the timer's live value.
    assert_eq!(pools.trigger_env("p1", "nightly"), [set("FLAG", "on")]);

    let folder = crate::install::env_dir(harness.profiles.store(), "p1", "desk").unwrap();
    std::fs::create_dir_all(&folder).unwrap();
    let stem = bongos_project_profile_model::plan::env_file_stem("timer:nightly");
    std::fs::write(
        folder.join(format!("{stem}.env")),
        "# written by the install\nNIGHTLY='it'\\''s installed'\n# TOKEN from secret API_TOKEN\n",
    )
    .unwrap();
    assert_eq!(
        pools.trigger_env("p1", "nightly"),
        [
            set("FLAG", "on"),
            set("NIGHTLY", "it's installed"),
            EnvEdit::secret(
                "TOKEN".to_string(),
                "API_TOKEN".to_string(),
                "first-token".to_string()
            )
        ]
    );
    // The secret is read when the run starts, not when it was installed.
    write_secret("second-token");
    assert_eq!(
        pools.trigger_env("p1", "nightly")[2],
        EnvEdit::secret(
            "TOKEN".to_string(),
            "API_TOKEN".to_string(),
            "second-token".to_string()
        )
    );
    // A secret that does not resolve sets nothing.
    std::fs::remove_file(&secret).unwrap();
    assert_eq!(
        pools.trigger_env("p1", "nightly"),
        [set("FLAG", "on"), set("NIGHTLY", "it's installed")]
    );
    assert_eq!(pools.trigger_env("p1", "other"), [set("FLAG", "on")]);

    // A later lane job gets the profile's live variables only.
    write_secret("third-token");
    let (env, _) = harness.job(&lane("build", 1), cx);
    assert_eq!(env, [set("FLAG", "on"), set("BUILD_PARALLELISM", "4")]);
}

/// A trigger run has no lane, so it gets the project's `all` variables first and then the timer's,
/// which win on a name both set.
#[gpui::test]
async fn a_trigger_run_gets_the_project_variables_and_the_timer_wins_a_conflict(
    cx: &mut TestAppContext,
) {
    let harness = Harness::new(cx);
    let text = desk(2, "on", 25)
        + r#"
[timers.nightly]
at = ["02:30"]

[[variable]]
scope = "timer:nightly"
name = "FLAG"
value = "never used"
"#;
    harness.repos.commit("c1", master_files(&text));
    harness.repos.verify("c1");
    harness.point_at("desk");
    assert!(harness.start_dispatcher(cx));
    let pools = ProfilePools(harness.source.clone());

    let folder = crate::install::env_dir(harness.profiles.store(), "p1", "desk").unwrap();
    std::fs::create_dir_all(&folder).unwrap();
    let stem = bongos_project_profile_model::plan::env_file_stem("timer:nightly");
    std::fs::write(
        folder.join(format!("{stem}.env")),
        "FLAG='timer'\nNIGHTLY='yes'\n",
    )
    .unwrap();
    assert_eq!(
        pools.trigger_env("p1", "nightly"),
        [
            set("FLAG", "on"),
            set("FLAG", "timer"),
            set("NIGHTLY", "yes")
        ]
    );
}

#[test]
fn a_timer_variable_bound_to_an_engine_only_secret_is_refused() {
    let text =
        "NIGHTLY='x'\n# PROJECT_PAT from secret PROJECT_TOKEN\n# REPO_PAT from secret APP_TOKEN\n";
    let resolve = |name: &str| Some(format!("value-of-{name}"));
    let registry = EngineOnlySecrets::new(["PROJECT_TOKEN".to_string()]);
    let edits = env_edits(text, &resolve, &registry);
    assert_eq!(
        edits,
        [
            set("NIGHTLY", "x"),
            EnvEdit::Refused {
                name: "PROJECT_PAT".to_string(),
                secret: "PROJECT_TOKEN".to_string(),
            },
            EnvEdit::secret(
                "REPO_PAT".to_string(),
                "APP_TOKEN".to_string(),
                "value-of-APP_TOKEN".to_string()
            ),
        ]
    );
    // An empty registry refuses nothing.
    let edits = env_edits(text, &resolve, &EngineOnlySecrets::default());
    assert!(
        edits
            .iter()
            .all(|edit| !matches!(edit, EnvEdit::Refused { .. }))
    );
}
