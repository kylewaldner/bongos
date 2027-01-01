//! The `github` host verbs over a real project repository in a temporary directory: the profiles
//! and the workflow hashes read at a commit, and the preflight and prepare refusals.

use std::collections::BTreeMap;
use std::rc::Rc;
use std::sync::Arc;

use bongos_definitions_check_model::DefinitionFiles;
use bongos_forge::{CallOptions, FakeForge, RepoRef};
use bongos_hosted::dispatch::{
    DISPATCHER_ENGINE, PASS_RECORD, PassRecord, PassStore, PassWrite, Records, Stored,
};
use bongos_hosted::github_words::AUTHORITY_REFUSAL;
use bongos_hosted_model::HostedSettings;
use bongos_project_repo_model::authority::RecordKey;
use futures::executor::block_on;
use gpui::{Task, TestAppContext};
use tempfile::TempDir;

use crate::github_host::{
    PlanSettings, RunnerPreflight, RunnerVerify, VERIFY_SANDBOX_PROBE, hosted_view, load_at,
    pick_under_budget, plan_from_files, preflight, prepare, publish_hosted_view, runner_checks,
    set_runner_preflight, set_runner_verify,
};
use crate::test_support::hosted::{GITHUB_AUTHORITY, Held, LOCAL_AUTHORITY, main_commit, project};

#[gpui::test]
async fn preflight_and_prepare_refuse_under_local_authority(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let root = TempDir::new().unwrap();
    let repo = project(&root, &[("project.toml", LOCAL_AUTHORITY)]);

    let refused = cx.update(|cx| preflight(repo.clone(), cx)).await;
    assert_eq!(refused.unwrap_err().to_string(), AUTHORITY_REFUSAL);
    let refused = cx.update(|cx| prepare(repo.clone(), cx)).await;
    assert_eq!(refused.unwrap_err().to_string(), AUTHORITY_REFUSAL);
}

#[gpui::test]
async fn preflight_runs_the_runner_preflight_that_was_set(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let root = TempDir::new().unwrap();
    let repo = project(&root, &[("project.toml", GITHUB_AUTHORITY)]);

    // None set: nothing to run.
    let answer = cx.update(|cx| preflight(repo.clone(), cx)).await.unwrap();
    assert_eq!(answer["message"], "no runner preflight");

    // One that passes, for this project.
    let seen = Rc::new(std::cell::RefCell::new(Vec::new()));
    let passes: RunnerPreflight = {
        let seen = seen.clone();
        Rc::new(move |project, _| {
            seen.borrow_mut().push(project.to_string());
            Task::ready(Ok(()))
        })
    };
    cx.update(|cx| set_runner_preflight(passes, cx));
    let answer = cx.update(|cx| preflight(repo.clone(), cx)).await.unwrap();
    assert_eq!(answer["message"], "the runner preflight passed");
    assert_eq!(*seen.borrow(), ["project-1"]);

    // One that fails: its problems are the error.
    let fails: RunnerPreflight =
        Rc::new(|_, _| Task::ready(Err("gh is not installed".to_string())));
    cx.update(|cx| set_runner_preflight(fails, cx));
    let refused = cx.update(|cx| preflight(repo.clone(), cx)).await;
    assert_eq!(refused.unwrap_err().to_string(), "gh is not installed");
}

/// A fake agent CLI: a version and every flag the runner needs, as the hosted smoke's.
const FAKE_CLAUDE: &str = "#!/bin/sh\ncase \"$1\" in\n  --version) echo \"2.1.400 (Claude Code)\" ;;\n  --help)\n    for flag in --print --output-format --verbose --model --permission-mode --allowedTools \\\n      --max-turns --json-schema --append-system-prompt-file --session-id; do\n      echo \"  $flag <value>  a flag\"\n    done ;;\n  *) exit 1 ;;\nesac\n";

/// Writes the fake agent CLI into `bin`, as a profile's install step would.
fn install_fake_claude(bin: &std::path::Path) {
    use std::os::unix::fs::PermissionsExt as _;
    let path = bin.join("claude");
    std::fs::write(&path, FAKE_CLAUDE).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// Sets the agent health of this process, with chats on and `bin` (empty for now) its only
/// `PATH`, and waits for its first round, which finds no agent CLI.
async fn health_on_path(cx: &mut TestAppContext, bin: &std::path::Path) {
    use gpui::{AppContext as _, UpdateGlobal as _};
    use settings::Settings as _;
    cx.update(|cx| {
        let store = settings::SettingsStore::test(cx);
        cx.set_global(store);
        bongos_chat_engine::ChatsSettings::register(cx);
        settings::SettingsStore::update_global(cx, |store, cx| {
            store.update_user_settings(cx, |content| {
                let chats = content.chats.get_or_insert_default();
                chats.enabled = Some(true);
                let agents = chats.agents.get_or_insert_default();
                agents.claude = Some(settings::ChatAgentContent {
                    command: Some("claude".to_string()),
                    extra_args: None,
                });
            });
        });
    });
    let env = BTreeMap::from([("PATH".to_string(), bin.to_string_lossy().into_owned())]);
    let health = cx.new(|cx| bongos_chat_engine::ChatHealth::new(env, cx));
    cx.update(|cx| bongos_chat_engine::ChatHealth::set_global(health.clone(), cx));
    cx.update(|cx| bongos_chat_engine::health::wait_for_probe(&health, cx))
        .await;
    let before = cx.update(|cx| bongos_workflow::engine::claude_check_now(cx));
    assert!(
        matches!(before, Some(Err(_))),
        "no agent CLI before the install: {before:?}"
    );
}

/// A fake agent CLI whose first `--version` never answers (a cold first start) and whose later
/// ones do. `marker` is created by the first call.
fn install_slow_first_claude(bin: &std::path::Path, marker: &std::path::Path, always_hang: bool) {
    use std::os::unix::fs::PermissionsExt as _;
    let path = bin.join("claude");
    let hang = if always_hang {
        "exec /bin/sleep 300".to_string()
    } else {
        format!(
            "if [ ! -e '{m}' ]; then : > '{m}'; exec /bin/sleep 300; fi",
            m = marker.display()
        )
    };
    let script = FAKE_CLAUDE.replace(
        "case \"$1\" in\n",
        &format!("case \"$1\" in\n  --version) {hang}; echo \"2.1.400 (Claude Code)\" ;;\n"),
    );
    std::fs::write(&path, script).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

#[gpui::test]
async fn the_agent_check_probes_again_when_the_first_version_probe_times_out(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let root = TempDir::new().unwrap();
    let bin = root.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    health_on_path(cx, &bin).await;
    install_slow_first_claude(&bin, &root.path().join("first-call"), false);

    let tries = [
        std::time::Duration::from_millis(300),
        std::time::Duration::from_secs(60),
    ];
    let marker = root.path().join("first-call");
    let task = cx.spawn(async move |mut cx| crate::github_host::agent_check(&tries, &mut cx).await);
    // The first `--version` call is running and hangs; the test clock moves only here.
    for _ in 0..3000 {
        if marker.exists() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
        cx.run_until_parked();
    }
    assert!(marker.exists(), "the first probe started");
    cx.run_until_parked();
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(1));
    let checked = task.await;
    assert!(
        checked.is_ok(),
        "the second try reads the agent: {checked:?}"
    );
}

#[gpui::test]
async fn the_agent_check_failure_names_the_probe_the_limit_and_the_tries(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let root = TempDir::new().unwrap();
    let bin = root.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    health_on_path(cx, &bin).await;
    install_slow_first_claude(&bin, &root.path().join("unused"), true);

    let tries = [
        std::time::Duration::from_millis(200),
        std::time::Duration::from_millis(300),
    ];
    let task = cx.spawn(async move |mut cx| crate::github_host::agent_check(&tries, &mut cx).await);
    // Each try's `--version` call hangs; move the test clock past each limit once its timer is set.
    let mut task = std::pin::pin!(task);
    let checked = loop {
        cx.run_until_parked();
        cx.executor()
            .advance_clock(std::time::Duration::from_secs(1));
        if let Some(done) = futures::FutureExt::now_or_never(&mut task) {
            break done;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    };
    let message = checked.expect_err("a CLI that never answers fails the check");
    assert!(
        message.contains("`--version` probe did not answer within 0.3 s after 2 tries"),
        "{message}"
    );
}

#[gpui::test]
async fn preflight_reads_the_agent_health_again_after_the_install(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let root = TempDir::new().unwrap();
    let repo = project(&root, &[("project.toml", GITHUB_AUTHORITY)]);
    let bin = root.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    health_on_path(cx, &bin).await;

    // The preflight runs the profile's install steps, which install the agent CLI.
    let installs: RunnerPreflight = {
        let bin = bin.clone();
        Rc::new(move |_, _| {
            install_fake_claude(&bin);
            Task::ready(Ok(()))
        })
    };
    cx.update(|cx| set_runner_preflight(installs, cx));
    let answer = cx.update(|cx| preflight(repo.clone(), cx)).await.unwrap();
    assert_eq!(answer["message"], "the runner preflight passed");

    let after = cx.update(|cx| bongos_workflow::engine::claude_check_now(cx));
    assert!(
        matches!(after, Some(Ok(_))),
        "the lane job reads the installed agent CLI: {after:?}"
    );
}

#[gpui::test]
async fn the_verify_job_runs_the_profile_install_before_the_sandbox_and_agent_checks(
    cx: &mut TestAppContext,
) {
    use bongos_hosted::verify_job::RunnerChecks as _;
    use std::sync::atomic::{AtomicBool, Ordering};

    cx.executor().allow_parking();
    let root = TempDir::new().unwrap();
    let bin = root.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    health_on_path(cx, &bin).await;

    // The profile check installs the agent CLI and the sandbox.
    let installed = Arc::new(AtomicBool::new(false));
    let installs: RunnerVerify = {
        let bin = bin.clone();
        let installed = installed.clone();
        Rc::new(move |_, _| {
            install_fake_claude(&bin);
            installed.store(true, Ordering::SeqCst);
            Task::ready(Ok("installed".to_string()))
        })
    };
    cx.update(|cx| set_runner_verify(installs, cx));
    let probe = move || {
        if installed.load(Ordering::SeqCst) {
            None
        } else {
            Some("bwrap was not found on PATH".to_string())
        }
    };
    let mut checks = cx
        .update(|cx| {
            cx.spawn(async move |cx| runner_checks("project-1", Vec::new(), probe, cx).await)
        })
        .await
        .unwrap();
    assert_eq!(checks.profile(), Ok("installed".to_string()));
    assert!(checks.sandbox().is_ok(), "{:?}", checks.sandbox());
    assert!(checks.agent().is_ok(), "{:?}", checks.agent());

    // The job probes the sandbox afresh, not the answer cached at the process's first ask.
    assert!(std::ptr::fn_addr_eq(
        VERIFY_SANDBOX_PROBE,
        bongos_confine::sandbox_unavailable_reason_now as fn() -> _
    ));
}

/// A sandbox that does not start says why in the check's error.
#[gpui::test]
async fn test_verify_sandbox_check_names_the_cause(cx: &mut TestAppContext) {
    use bongos_hosted::verify_job::RunnerChecks as _;

    cx.executor().allow_parking();
    let mut checks = cx
        .update(|cx| {
            cx.spawn(async move |cx| {
                runner_checks(
                    "project-1",
                    Vec::new(),
                    || Some("bwrap was not found on PATH".to_string()),
                    cx,
                )
                .await
            })
        })
        .await
        .unwrap();
    let error = checks.sandbox().unwrap_err();
    assert!(error.contains("bwrap was not found on PATH"), "{error}");
}

#[gpui::test]
fn a_hosted_pass_sets_the_views_of_the_hosted_lanes(cx: &mut TestAppContext) {
    let stored = |body: &str| Stored {
        version: "v".into(),
        body: body.into(),
    };
    let mut records = Records::new();
    records.insert(
        RecordKey::Task("t1".into()),
        stored(
            "engine = \"hosted-build-1\"\nlane = \"build-1\"\nstate = \"active\"\n\
             [run]\nrun_id = \"77\"\nattempt = 1\nurl = \"https://example.invalid/runs/77\"\n",
        ),
    );
    records.insert(RecordKey::Task("t2".into()), stored("state = \"halted\"\n"));
    let mut settings = HostedSettings::default();
    settings.caps.total = 4;
    settings.caps.kinds.insert("build".into(), 1);
    let kinds = vec!["build".to_string()];
    let forge = FakeForge::new();
    forge.default_runs_list(Ok(vec![bongos_forge::RunInfo {
        id: 77,
        status: "in_progress".into(),
        conclusion: None,
        attempt: 1,
        workflow: "bongos-lane-build.yml".into(),
        url: "https://example.invalid/runs/77".into(),
        created_at: "2027-01-15T08:00:00Z".into(),
        name: "bongos build-1".into(),
    }]));
    let options = bongos_hosted::dispatch::PassOptions {
        engine: DISPATCHER_ENGINE.into(),
        report_only: true,
        now: 1_800_000_000,
        settings: settings.clone(),
        kinds: kinds.clone(),
        task_ids: vec!["t1".into(), "t2".into()],
        repo: RepoRef::parse("owner/project").unwrap(),
        git_ref: "main".into(),
        call: CallOptions::default(),
        queues: Vec::new(),
        budget: false,
    };
    let report = bongos_hosted::dispatch::run_pass(
        &Held(records),
        &*forge,
        &mut bongos_hosted::dispatch::EmptySeams,
        &|_| Default::default(),
        &options,
    )
    .unwrap();

    cx.update(|cx| {
        publish_hosted_view("p", hosted_view(&report, &[], &settings, &kinds, false), cx)
    });

    cx.update(|cx| {
        use crate::dry_run::{HostedWait, HostedWaits};
        use crate::lanes_rows::{CapUsage, HostedCapUsage};
        let usage = |name: &str, live, cap| CapUsage {
            name: name.into(),
            live,
            cap,
        };
        assert_eq!(
            HostedCapUsage::get("p", cx),
            vec![usage("total", 1, 4), usage("build", 1, 1)]
        );
        let waits = HostedWaits::get("p", cx);
        assert!(waits.contains(&HostedWait::CapFull {
            name: "build".into()
        }));
        assert!(waits.contains(&HostedWait::Halted));
        assert!(waits.contains(&HostedWait::RemoteClaim {
            engine: "hosted-build-1".into()
        }));
        let held = crate::remote_claims::HeldTasks::get("p", cx);
        assert_eq!(held.len(), 1);
        assert_eq!(held[0].0, "t1");
        let infos = cx.global::<bongos_workflow::runs_panel::HostedRunInfos>();
        assert_eq!(
            infos.0.get("77"),
            Some(&(
                "github".to_string(),
                Some("https://example.invalid/runs/77".to_string())
            ))
        );
    });
}

#[test]
fn a_hosted_file_that_does_not_parse_is_unreadable_and_no_file_is_none() {
    use crate::github_host::settings_of_file;
    assert_eq!(settings_of_file(None), Some(None));
    assert_eq!(settings_of_file(Some("schema = [[[")), None);
    assert_eq!(settings_of_file(Some("schema = 99\n")), None);
    assert!(matches!(
        settings_of_file(Some("schema = 1\n")),
        Some(Some(_))
    ));
}

#[test]
fn reading_the_hosted_file_sets_and_clears_the_spread_limit() {
    use crate::github_host::settings_of_file_placed;
    let wiring = bongos_workflow::extensions::EngineWiring::new();
    let parsed = HostedSettings::parse("schema = 1\n").unwrap();
    let (max_branches, setting) = parsed.spread_limit();
    assert!(settings_of_file_placed(Some("schema = 1\n"), false, &wiring).is_some());
    let limit = wiring.spread_limit().expect("a file sets the limit");
    assert_eq!(limit.max_branches, max_branches);
    assert_eq!(limit.setting, setting);
    assert_eq!(settings_of_file_placed(None, false, &wiring), Some(None));
    assert_eq!(wiring.spread_limit(), None);
    settings_of_file_placed(Some("schema = 1\n"), false, &wiring);
    assert!(wiring.spread_limit().is_some());
    assert_eq!(
        settings_of_file_placed(Some("schema = [[["), false, &wiring),
        None
    );
    assert_eq!(wiring.spread_limit(), None);
}

#[test]
fn a_spread_branch_is_held_to_the_hosted_fan_job_minutes() {
    use crate::github_host::settings_of_file_placed;
    use bongos_workflow::WorkflowsSettings;
    use bongos_workflow_model::definition::AgentKind;
    use bongos_workflow_model::definition::parse;
    use bongos_workflow_model::validate;
    use std::collections::BTreeSet;

    const FIXTURE: &str = include_str!("../../bongos_workflow_model/test-fixtures/valid.toml");
    const ROUTE: &str =
        "routes = [{ fan_out = { over = \"items\", to = \"implement_item\", width = 8 } }]";
    const FILES: [&str; 6] = [
        "triage.md",
        "plan.md",
        "implement_item.md",
        "run_tests.py",
        "fix.md",
        "review.md",
    ];
    let program = |minutes: u32| {
        format!(
            "\n[nodes.lint]\nkind = \"program\"\nscript = \"run_tests.py\"\nlanguage = \"python\"\nmax_minutes = {minutes}\npermissions = {{ commands = [\"cargo\"], network = [], mcp = [] }}\noutput = {{ status = {{ type = \"choice\", values = [\"pass\", \"fail\"] }} }}\nroutes = [{{ to = \"test\" }}]\n"
        )
    };
    assert_eq!(FIXTURE.matches(ROUTE).count(), 1);
    let wiring = bongos_workflow::extensions::EngineWiring::new();
    // The messages about the branch's max_minutes under the context read from the settings.
    let refusals = |minutes: u32| -> Vec<String> {
        let text = FIXTURE.replacen(ROUTE, "routes = [{ to = [\"lint\"], spread = true }]", 1)
            + &program(minutes);
        let settings = WorkflowsSettings {
            fan_out_checks: true,
            ..WorkflowsSettings::default()
        };
        let mut context = settings.validation_context(&wiring);
        assert!(context.spread_kinds);
        context.files = FILES.iter().map(|file| file.to_string()).collect();
        context.mcp_servers =
            BTreeMap::from([(AgentKind::Claude, BTreeSet::from(["github".to_string()]))]);
        validate(&parse(&text).unwrap(), &context)
            .iter()
            .filter(|diagnostic| diagnostic.message.contains("max_minutes"))
            .map(ToString::to_string)
            .collect()
    };

    let hosted = "schema = 1\n[fan]\njob_minutes = 180\n";
    assert!(matches!(
        settings_of_file_placed(Some(hosted), false, &wiring),
        Some(Some(_))
    ));
    assert_eq!(refusals(150), Vec::<String>::new());
    let over = refusals(200);
    assert_eq!(over.len(), 1, "{over:?}");
    assert!(
        over[0].contains("above the ceiling 180 (fan.job_minutes)"),
        "{over:?}"
    );

    // With no file only the user ceiling applies.
    assert_eq!(settings_of_file_placed(None, false, &wiring), Some(None));
    assert_eq!(refusals(200), Vec::<String>::new());
    let over = refusals(400);
    assert_eq!(over.len(), 1, "{over:?}");
    assert!(
        over[0].contains("above the ceiling 360 (workflows.ceilings.spread_max_minutes)"),
        "{over:?}"
    );
    assert!(!over[0].contains("fan.job_minutes"));
}

#[gpui::test]
fn an_unreadable_hosted_file_keeps_the_last_good_settings(cx: &mut TestAppContext) {
    use crate::github_host::{hosted_settings_read_kept, on_hosted_settings};
    let told: Rc<std::cell::RefCell<Vec<Option<HostedSettings>>>> = Rc::default();
    let seen = told.clone();
    cx.update(|cx| {
        on_hosted_settings(
            Rc::new(move |settings, _cx| seen.borrow_mut().push(settings.cloned())),
            cx,
        );
        let good = HostedSettings::parse("schema = 1\n").unwrap();
        hosted_settings_read_kept("project-kept", Some(Some(good.clone())), cx);
        // A failed read tells the observers nothing, so they keep the good settings.
        hosted_settings_read_kept("project-kept", None, cx);
        assert_eq!(*told.borrow(), [Some(good)]);
        // A project with no file is told so.
        hosted_settings_read_kept("project-kept", Some(None), cx);
        assert_eq!(told.borrow().last(), Some(&None));
    });
}

mod setup_api_limits {
    use bongos_hosted::requirements_api::ApiLimits;
    use bongos_project_repo::GithubLanesSettings;
    use gpui::{TestAppContext, UpdateGlobal as _};
    use settings::{Settings as _, SettingsStore};

    use crate::github_host::api_limits;

    #[gpui::test]
    fn the_setup_api_settings_reach_the_limits(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let store = SettingsStore::test(cx);
            cx.set_global(store);
            GithubLanesSettings::register(cx);
            assert_eq!(api_limits(cx), ApiLimits::default());

            SettingsStore::update_global(cx, |store, cx| {
                store.update_user_settings(cx, |content| {
                    let setup = content
                        .github_lanes
                        .get_or_insert_default()
                        .setup
                        .get_or_insert_default();
                    setup.api_attempts = Some(5);
                    setup.api_timeout_seconds = Some(7);
                });
            });
            assert_eq!(
                api_limits(cx),
                ApiLimits {
                    attempts: 5,
                    timeout_seconds: 7,
                }
            );
        });
    }
}

// With the job budget on, `hosted_jobs = 40` makes the spread limit and the fan cap 16; off, they
// are the settings' own.
#[test]
fn the_job_budget_sets_the_spread_limit_and_the_fan_cap() {
    use crate::github_host::{fan_out_of, settings_of_file_placed, spread_limit_of};
    let wiring = bongos_workflow::extensions::EngineWiring::new();
    let text = "schema = 1\n[caps]\nhosted_jobs = 40\n";
    let settings = HostedSettings::parse(text).unwrap();

    assert_eq!(spread_limit_of(&settings, true).0, 16);
    assert_eq!(fan_out_of(&settings, true), 16);
    let (written, name) = settings.spread_limit();
    assert_eq!(
        spread_limit_of(&settings, false),
        (written, name.to_string())
    );
    assert_eq!(fan_out_of(&settings, false), settings.caps.fan_out);

    settings_of_file_placed(Some(text), true, &wiring);
    assert_eq!(wiring.spread_limit().unwrap().max_branches, 16);
    settings_of_file_placed(Some(text), false, &wiring);
    assert_eq!(wiring.spread_limit().unwrap().max_branches, written);
}

/// A store that holds a pass record (when it has one) and counts its reads.
struct PassHeld {
    record: Option<String>,
    fails: bool,
    reads: std::cell::Cell<u32>,
}

impl PassStore for PassHeld {
    fn read_fresh(&self, keys: &[RecordKey]) -> Result<Records, String> {
        self.reads.set(self.reads.get() + 1);
        if self.fails {
            return Err("the remote cannot be reached".into());
        }
        Ok(keys
            .iter()
            .filter_map(|key| match (key, &self.record) {
                (RecordKey::Hosted(name), Some(body)) if name == PASS_RECORD => Some((
                    key.clone(),
                    Stored {
                        version: "v1".into(),
                        body: body.clone(),
                    },
                )),
                _ => None,
            })
            .collect())
    }

    fn list_hosted(&self) -> Result<Vec<String>, String> {
        Ok(Vec::new())
    }

    fn swap(&self, _writes: Vec<PassWrite>) -> Result<(), String> {
        Err("no writes here".into())
    }
}

fn pass_with_pick(kind: &str, slot: u32, pick: &str) -> String {
    PassRecord {
        pending: vec![bongos_hosted::dispatch::StartEntry {
            kind: kind.into(),
            slot,
            at: 1_800_000_000,
            firing: None,
            pick: Some(pick.into()),
        }],
        ..PassRecord::default()
    }
    .to_toml_string()
}

#[test]
fn with_the_job_budget_on_the_job_takes_the_planned_pick_of_its_slot() {
    let store = PassHeld {
        record: Some(pass_with_pick("build", 2, "fixes-12")),
        fails: false,
        reads: std::cell::Cell::new(0),
    };
    assert_eq!(
        pick_under_budget(true, &store, "hosted-build-2").as_deref(),
        Some("fixes-12")
    );
    // A slot the pass planned nothing for takes none.
    assert_eq!(pick_under_budget(true, &store, "hosted-build-1"), None);
}

#[test]
fn with_the_job_budget_off_the_planned_pick_is_ignored_and_the_record_is_not_read() {
    let store = PassHeld {
        record: Some(pass_with_pick("build", 2, "fixes-12")),
        fails: false,
        reads: std::cell::Cell::new(0),
    };
    assert_eq!(pick_under_budget(false, &store, "hosted-build-2"), None);
    assert_eq!(store.reads.get(), 0);
}

#[test]
fn an_unreadable_pass_record_leaves_the_job_no_planned_pick() {
    let failing = PassHeld {
        record: Some(pass_with_pick("build", 1, "fixes-12")),
        fails: true,
        reads: std::cell::Cell::new(0),
    };
    assert_eq!(pick_under_budget(true, &failing, "hosted-build-1"), None);
    let garbled = PassHeld {
        record: Some("pending = [[[".into()),
        fails: false,
        reads: std::cell::Cell::new(0),
    };
    assert_eq!(pick_under_budget(true, &garbled, "hosted-build-1"), None);
    let missing = PassHeld {
        record: None,
        fails: false,
        reads: std::cell::Cell::new(0),
    };
    assert_eq!(pick_under_budget(true, &missing, "hosted-build-1"), None);
}

/// An extension that keeps the pick it was last told.
#[derive(Default)]
struct KeepsPick(std::sync::Mutex<Option<String>>);

impl crate::PickExtension for KeepsPick {
    fn set_planned_pick(&self, pick: Option<&str>) {
        *self.0.lock().unwrap() = pick.map(str::to_string);
    }
}

#[gpui::test]
fn setting_the_planned_pick_tells_every_extension_and_the_picks(cx: &mut TestAppContext) {
    let extension = Arc::new(KeepsPick::default());
    cx.update(|cx| {
        crate::PickExtensions::register(extension.clone(), cx);
        assert_eq!(crate::PlannedPick::current(cx), None);
        crate::PlannedPick::set(Some("fixes-12".into()), cx);
        assert_eq!(crate::PlannedPick::current(cx).as_deref(), Some("fixes-12"));
    });
    assert_eq!(extension.0.lock().unwrap().as_deref(), Some("fixes-12"));
    cx.update(|cx| crate::PlannedPick::set(None, cx));
    assert_eq!(*extension.0.lock().unwrap(), None);
}

// A person clearing the recorded pause, and releasing a task kept halted, from a PC; and the
// pause a usage limit writes.
mod person_writes {
    use bongos_hosted::dispatch::{PAUSE_CLEARED_RECORD, PAUSE_RECORD, PauseCleared, PauseRecord};
    use bongos_hosted_model::acted::{ActedBy, Actor};
    use bongos_project_repo_model::authority::{RecordKey, RetryPolicy};
    use serde_json::json;

    use crate::github_host::{clear_pause_on, payload_acted, release_halted_on, write_pause_on};
    use crate::test_support::FakeRemote;
    use crate::test_support::InstantWaiter;
    use crate::test_support::fake_remote::{held_halted, task_claim};

    /// The injected time of every clear and pause.
    const NOW: u64 = 1_800_000_000;

    fn pause_key() -> RecordKey {
        RecordKey::Hosted(PAUSE_RECORD.to_string())
    }

    fn cleared_key() -> RecordKey {
        RecordKey::Hosted(PAUSE_CLEARED_RECORD.to_string())
    }

    fn retry() -> RetryPolicy {
        RetryPolicy {
            max: 0,
            base_delay: std::time::Duration::ZERO,
            max_delay: std::time::Duration::ZERO,
        }
    }

    fn pause(until: u64, reason: &str, since: u64) -> PauseRecord {
        PauseRecord {
            until,
            reason: Some(reason.to_string()),
            since: Some(since),
        }
    }

    fn put_pause(remote: &FakeRemote, pause: &PauseRecord) -> String {
        let body = toml::to_string(pause).unwrap();
        remote.put(pause_key(), body.clone());
        body
    }

    fn stored_pause(remote: &FakeRemote) -> Option<PauseRecord> {
        remote
            .body(&pause_key())
            .map(|body| toml::from_str(&body).unwrap())
    }

    fn stored_cleared(remote: &FakeRemote) -> Option<PauseCleared> {
        remote
            .body(&cleared_key())
            .map(|body| toml::from_str(&body).unwrap())
    }

    fn agent(reason: &str) -> ActedBy {
        ActedBy {
            actor: Actor::Agent {
                name: "helper".to_string(),
            },
            at: NOW,
            reason: reason.to_string(),
        }
    }

    fn write(remote: &FakeRemote, pause: PauseRecord) -> Result<bool, String> {
        write_pause_on(remote, pause, retry(), &InstantWaiter::default())
    }

    #[test]
    fn a_first_pause_is_written_with_its_reason_and_since() {
        let remote = FakeRemote::default();
        let first = pause(2_000, "usage limit reached by run 7 of task t1", NOW);
        assert_eq!(write(&remote, first.clone()), Ok(true));
        assert_eq!(stored_pause(&remote), Some(first));
    }

    #[test]
    fn a_later_until_keeps_the_since_of_the_pause_it_extends() {
        let remote = FakeRemote::default();
        put_pause(
            &remote,
            &pause(2_000, "usage limit reached by run 7 of task t1", 100),
        );
        let later = pause(3_000, "usage limit reached by run 8 of task t2", NOW);
        assert_eq!(write(&remote, later), Ok(true));
        assert_eq!(
            stored_pause(&remote),
            Some(pause(3_000, "usage limit reached by run 8 of task t2", 100))
        );
    }

    #[test]
    fn an_earlier_or_equal_until_writes_nothing() {
        let remote = FakeRemote::default();
        let body = put_pause(&remote, &pause(2_000, "first", 100));
        for until in [1_000, 2_000] {
            assert_eq!(write(&remote, pause(until, "second", NOW)), Ok(false));
        }
        assert!(remote.swaps.lock().is_empty());
        assert_eq!(remote.body(&pause_key()), Some(body));
    }

    #[test]
    fn a_pause_whose_swap_fails_writes_nothing_and_says_why() {
        let remote = FakeRemote::default();
        *remote.unreachable.lock() = true;
        assert!(write(&remote, pause(2_000, "first", NOW)).is_err());
        assert_eq!(remote.body(&pause_key()), None);
    }

    #[test]
    fn clear_pause_with_no_pause_says_so_and_writes_nothing() {
        let remote = FakeRemote::default();
        let answer = smol::block_on(clear_pause_on(&remote, agent("done")));
        assert_eq!(answer, Ok("no pause recorded\n".to_string()));
        assert!(remote.swaps.lock().is_empty());
        assert_eq!(remote.body(&cleared_key()), None);
    }

    #[test]
    fn a_first_clear_records_who_cleared_it_and_deletes_the_pause_in_one_swap() {
        let remote = FakeRemote::default();
        put_pause(&remote, &pause(2_000, "usage limit", 100));
        let answer = smol::block_on(clear_pause_on(&remote, agent("limits reset early")));
        assert_eq!(answer, Ok("the recorded pause is cleared\n".to_string()));
        assert_eq!(remote.body(&pause_key()), None);
        assert_eq!(
            stored_cleared(&remote),
            Some(PauseCleared {
                until: 2_000,
                reason: Some("usage limit".to_string()),
                since: Some(100),
                cleared_by: agent("limits reset early"),
            })
        );
        let swaps = remote.swaps.lock().clone();
        assert_eq!(swaps.len(), 1, "{swaps:?}");
        let writes = &swaps[0];
        assert_eq!(writes.len(), 2);
        let cleared = writes
            .iter()
            .find(|write| write.key == cleared_key())
            .unwrap();
        assert_eq!(cleared.expected, None, "must be absent");
        let deleted = writes
            .iter()
            .find(|write| write.key == pause_key())
            .unwrap();
        assert_eq!(deleted.body, None);
        assert!(deleted.expected.is_some(), "at the version read");
    }

    #[test]
    fn a_second_clear_replaces_the_cleared_record_at_its_version() {
        let remote = FakeRemote::default();
        put_pause(&remote, &pause(2_000, "first", 100));
        smol::block_on(clear_pause_on(&remote, agent("one"))).unwrap();
        put_pause(&remote, &pause(5_000, "second", 200));
        let answer = smol::block_on(clear_pause_on(&remote, agent("two")));
        assert_eq!(answer, Ok("the recorded pause is cleared\n".to_string()));
        assert_eq!(remote.body(&pause_key()), None);
        let cleared = stored_cleared(&remote).unwrap();
        assert_eq!(cleared.until, 5_000);
        assert_eq!(cleared.cleared_by, agent("two"));
        let swaps = remote.swaps.lock().clone();
        let write = swaps[1]
            .iter()
            .find(|write| write.key == cleared_key())
            .unwrap();
        assert!(write.expected.is_some(), "at the version read");
    }

    #[test]
    fn a_clear_that_loses_to_another_writer_refuses_and_writes_nothing() {
        let refusal = "the pause changed on the remote before it was cleared; nothing was written"
            .to_string();
        // The pause is extended between the read and the swap.
        let remote = FakeRemote::default();
        put_pause(&remote, &pause(2_000, "first", 100));
        let extended = toml::to_string(&pause(9_000, "extended", 100)).unwrap();
        let landed = extended.clone();
        *remote.before_swap.lock() = Some(Box::new(move |remote: &FakeRemote| {
            remote.put(pause_key(), landed);
        }));
        let answer = smol::block_on(clear_pause_on(&remote, agent("one")));
        assert_eq!(answer, Err(refusal.clone()));
        assert_eq!(remote.body(&pause_key()), Some(extended));
        assert_eq!(remote.body(&cleared_key()), None);
        assert_eq!(remote.swaps.lock().len(), 1, "not retried");

        // Another clear records `pause-cleared` between the read and the swap.
        let remote = FakeRemote::default();
        let body = put_pause(&remote, &pause(2_000, "first", 100));
        let other = toml::to_string(&PauseCleared {
            until: 2_000,
            reason: None,
            since: None,
            cleared_by: agent("other"),
        })
        .unwrap();
        let landed = other.clone();
        *remote.before_swap.lock() = Some(Box::new(move |remote: &FakeRemote| {
            remote.put(cleared_key(), landed);
        }));
        let answer = smol::block_on(clear_pause_on(&remote, agent("one")));
        assert_eq!(answer, Err(refusal));
        assert_eq!(remote.body(&pause_key()), Some(body));
        assert_eq!(remote.body(&cleared_key()), Some(other));
        assert_eq!(remote.swaps.lock().len(), 1, "not retried");
    }

    #[test]
    fn clear_pause_the_remote_does_not_answer_writes_nothing_and_says_why() {
        let remote = FakeRemote::default();
        let body = put_pause(&remote, &pause(5, "first", 1));
        *remote.unreachable.lock() = true;
        let answer = smol::block_on(clear_pause_on(&remote, agent("one")));
        let why = answer.unwrap_err();
        assert!(why.starts_with("the pause was not cleared"), "{why}");
        assert_eq!(remote.body(&pause_key()), Some(body.clone()));
        assert_eq!(remote.body(&cleared_key()), None);
        assert_eq!(remote.swaps.lock().len(), 1, "not retried");

        *remote.unreachable.lock() = false;
        *remote.unreadable.lock() = true;
        let why = smol::block_on(clear_pause_on(&remote, agent("one"))).unwrap_err();
        assert!(why.starts_with("the pause cannot be read"), "{why}");
        assert_eq!(remote.body(&pause_key()), Some(body));
        assert_eq!(remote.swaps.lock().len(), 1, "nothing swapped");
    }

    #[test]
    fn a_clear_pause_payload_names_its_actor_and_an_old_one_the_command_line() {
        let old = payload_acted(&json!({ "verb": "clear-pause" }), NOW);
        assert_eq!(
            old,
            ActedBy {
                actor: Actor::CommandLine,
                at: NOW,
                reason: String::new(),
            }
        );
        let remote = FakeRemote::default();
        put_pause(&remote, &pause(2_000, "first", 100));
        smol::block_on(clear_pause_on(&remote, old)).unwrap();
        assert_eq!(
            stored_cleared(&remote).unwrap().cleared_by.actor,
            Actor::CommandLine
        );
        let new = payload_acted(
            &json!({
                "verb": "clear-pause",
                "actor": { "by": "agent", "name": "helper" },
                "reason": "limits reset early",
            }),
            NOW,
        );
        assert_eq!(new, agent("limits reset early"));
    }

    #[test]
    fn release_answers_its_text_or_the_refusal() {
        let remote = FakeRemote::default();
        held_halted(&remote, "t1", None);
        held_halted(&remote, "t2", Some("fixes#3"));
        assert_eq!(
            smol::block_on(release_halted_on(&remote, "t1", agent("done by hand"))),
            Ok("task t1 is released; a lane takes it as any released task\n".to_string())
        );
        let released = task_claim(&remote, "t1").unwrap();
        assert_eq!(released.note, None);
        assert_eq!(released.released, Some(agent("done by hand")));
        let why = smol::block_on(release_halted_on(&remote, "t2", agent("x"))).unwrap_err();
        assert!(why.contains("bongos queue close fixes#3 --reason"), "{why}");
        assert_eq!(task_claim(&remote, "t2").unwrap().released, None);
        *remote.unreachable.lock() = true;
        held_halted(&remote, "t3", None);
        let why = smol::block_on(release_halted_on(&remote, "t3", agent("x"))).unwrap_err();
        assert!(why.starts_with("task t3 was not released: "), "{why}");
        let kept = task_claim(&remote, "t3").unwrap();
        assert!(kept.note.is_some());
        assert_eq!(kept.released, None, "nothing is written");
    }

    #[test]
    fn an_old_release_payload_records_the_command_line_with_no_reason() {
        let remote = FakeRemote::default();
        held_halted(&remote, "t1", None);
        let acted = payload_acted(&json!({ "verb": "release", "task": "t1" }), NOW);
        smol::block_on(release_halted_on(&remote, "t1", acted)).unwrap();
        assert_eq!(
            task_claim(&remote, "t1").unwrap().released,
            Some(ActedBy {
                actor: Actor::CommandLine,
                at: NOW,
                reason: String::new(),
            })
        );
        let new = payload_acted(
            &json!({
                "verb": "release",
                "task": "t1",
                "actor": { "by": "agent", "name": "helper" },
                "reason": "done by hand",
            }),
            NOW,
        );
        assert_eq!(new, agent("done by hand"));
    }
}

mod run_live {
    use bongos_workflow_model::record::{EndState, RunState};
    use gpui::TestAppContext;

    use crate::github_host::{run_is_live, state_is_live};

    // The answer of `github run-live` is read from the run's state: live with a state and no end,
    // not live once it ended, not live when the engine does not know the run.
    #[test]
    fn a_run_is_live_until_it_ends_and_an_unknown_run_is_not() {
        let live = RunState::default();
        let ended = RunState {
            ended: Some((EndState::Failed, None)),
            ..RunState::default()
        };
        assert!(state_is_live(Some(&live)));
        assert!(!state_is_live(Some(&ended)));
        assert!(!state_is_live(None));
    }

    #[gpui::test]
    fn with_no_engine_a_run_is_not_live(cx: &mut TestAppContext) {
        assert!(!cx.update(|cx| run_is_live("run-1", cx)));
    }
}

const SOLO_PROJECT: &str = r#"schema = 1
id = "project-1"
title = "Solo"
repositories = ["app"]
[release]
version = "0.4.7"
[code_repository.app]
url = "https://example.com/owner/app.git"
token = "APP_TOKEN"
"#;

const SOLO_HOSTED: &str = r#"schema = 1
release_source = "https://example.com/owner/repo/releases"
trigger_kind = "implement"
[caps]
kind = { implement = 4 }
[tokens]
project = "PROJECT_TOKEN"
project_repository = "PROJECT_REPOSITORY"
actions = "job"
agent = "AGENT_TOKEN"
"#;

const SOLO_LANES: &str = r#"schema = 1
[[kind]]
name = "implement"
runner = "ubuntu-24.04"
"#;

const SOLO_PROFILE: &str = r#"schema = 1
name = "ci"
[runner]
labels = ["ubuntu-24.04"]
[secrets.APP_TOKEN]
from = ["env"]
required = true
"#;

#[test]
fn the_plan_from_the_files_is_the_plan_load_at_reads() {
    let lanes = format!(
        "{}/{}",
        crate::definitions::LANES_FOLDER,
        crate::definitions::LANES_FILE
    );
    let texts = [
        ("project.toml", SOLO_PROJECT),
        ("github/github.toml", SOLO_HOSTED),
        (lanes.as_str(), SOLO_LANES),
        ("profiles/ci/profile.toml", SOLO_PROFILE),
        (
            "profiles/broken/profile.toml",
            "schema = 1\nname = \"B\"\nspeed = 3\n",
        ),
    ];
    let root = TempDir::new().unwrap();
    let repo = project(&root, &texts);
    let mut files = DefinitionFiles::new();
    for (path, text) in texts {
        files.insert(format!("definitions/{path}"), text);
    }
    for (budget, warm) in [(false, false), (true, true)] {
        let loaded = block_on(load_at(
            &repo,
            true,
            PlanSettings {
                budget,
                warm_setup: warm,
                cache_limits: false,
                scoped_tokens: false,
            },
            0,
            None,
        ))
        .unwrap();
        assert!(!loaded.plan.is_empty());
        assert_eq!(
            plan_from_files(
                &files,
                PlanSettings {
                    budget,
                    warm_setup: warm,
                    cache_limits: false,
                    scoped_tokens: false,
                },
            )
            .unwrap(),
            loaded.plan
        );
    }
}

/// The four settings that gate later work: all off by default, read when set, and carried to the
/// hosted plan and the validation context.
mod gate_flag_tests {
    use bongos_checks::TaskChecksSettings;
    use bongos_project_repo::GithubLanesSettings;
    use bongos_workflow::WorkflowsSettings;
    use bongos_workflow_model::ValidationContext;
    use futures::executor::block_on;
    use settings::{RootUserSettings as _, Settings as _, SettingsContent};
    use tempfile::TempDir;

    use super::{GITHUB_AUTHORITY, project};
    use crate::github_host::{PlanSettings, load_at};

    fn settings_with_cache_limits(cache_limits: bool) -> PlanSettings {
        PlanSettings {
            budget: false,
            warm_setup: false,
            cache_limits,
            scoped_tokens: false,
        }
    }

    fn shipped() -> SettingsContent {
        SettingsContent::parse_json_with_comments(&settings::default_settings()).unwrap()
    }

    fn flags(content: &SettingsContent) -> [bool; 4] {
        [
            WorkflowsSettings::from_settings(content).fan_beside,
            TaskChecksSettings::from_settings(content).flaky_slices,
            TaskChecksSettings::from_settings(content).flaky_project_close,
            GithubLanesSettings::from_settings(content).cache_limits,
        ]
    }

    /// The shipped settings with the four gates turned off.
    fn turned_off() -> SettingsContent {
        let mut content = shipped();
        content.workflows.as_mut().unwrap().fan_beside = Some(false);
        content.task_checks.as_mut().unwrap().flaky_slices = Some(false);
        content.task_checks.as_mut().unwrap().flaky_project_close = Some(false);
        content.github_lanes.as_mut().unwrap().cache_limits = Some(false);
        content
    }

    #[test]
    fn the_four_gate_settings_default_on() {
        assert_eq!(flags(&shipped()), [true; 4]);
        assert!(WorkflowsSettings::default().fan_beside);
        assert!(ValidationContext::default().fan_beside);
    }

    #[test]
    fn the_four_gate_settings_overrides_are_read() {
        let mut content = turned_off();
        assert_eq!(flags(&content), [false; 4]);
        content.workflows.as_mut().unwrap().fan_beside = Some(true);
        content.task_checks.as_mut().unwrap().flaky_slices = Some(true);
        assert_eq!(flags(&content), [true, true, false, false]);
        content.task_checks.as_mut().unwrap().flaky_project_close = Some(true);
        content.github_lanes.as_mut().unwrap().cache_limits = Some(true);
        assert_eq!(flags(&content), [true; 4]);
    }

    #[test]
    fn the_hosted_plan_cache_limits_flag_follows_the_setting() {
        let root = TempDir::new().unwrap();
        let repo = project(&root, &[("project.toml", GITHUB_AUTHORITY)]);
        let mut content = turned_off();
        let off = GithubLanesSettings::from_settings(&content).cache_limits;
        let plan = block_on(load_at(
            &repo,
            true,
            settings_with_cache_limits(off),
            0,
            None,
        ))
        .unwrap()
        .plan;
        assert!(!plan.cache_limits);
        content.github_lanes.as_mut().unwrap().cache_limits = Some(true);
        let on = GithubLanesSettings::from_settings(&content).cache_limits;
        let plan = block_on(load_at(
            &repo,
            true,
            settings_with_cache_limits(on),
            0,
            None,
        ))
        .unwrap()
        .plan;
        assert!(plan.cache_limits);
    }

    #[test]
    fn the_validation_context_fan_beside_flag_follows_the_setting() {
        let mut content = turned_off();
        let off = WorkflowsSettings::from_settings(&content);
        assert!(!off.validation_context_with(None).fan_beside);
        content.workflows.as_mut().unwrap().fan_beside = Some(true);
        let on = WorkflowsSettings::from_settings(&content);
        assert!(on.validation_context_with(None).fan_beside);
    }
}

/// The production plan from `load` against the `github_lanes.warm_setup` setting.
mod warm_setup_reaches_the_plan {
    use bongos_hosted_model::generate::{GenerateOptions, WARM_INSTALL_STEP, generate_checked};
    use bongos_project_repo::GithubLanesSettings;
    use futures::executor::block_on;
    use gpui::{TestAppContext, UpdateGlobal as _};
    use settings::{Settings as _, SettingsStore};
    use tempfile::TempDir;

    use super::project;
    use crate::github_host::{PlanSettings, load, plan_settings};

    const PROJECT: &str = "schema = 1\nid = \"project-1\"\ntitle = \"Invoicing\"\nrepositories = [\"app\"]\n[authority]\nsystem = \"github\"\nhandoff = 1\n[release]\nversion = \"0.4.7\"\n[code_repository.app]\nurl = \"https://github.com/owner/app.git\"\ntoken = \"APP_TOKEN\"\n";
    const HOSTED: &str = "schema = 1\nrelease_source = \"https://example.com/owner/repo/releases\"\ntrigger_kind = \"implement\"\n[switches]\ndispatch = true\n[caps]\nkind = { implement = 4 }\n[tokens]\nproject = \"PROJECT_TOKEN\"\nproject_repository = \"PROJECT_REPOSITORY\"\nactions = \"job\"\nagent = \"AGENT_TOKEN\"\n[cache]\nkeyed = true\n";
    const LANES: &str = "schema = 1\n[[kind]]\nname = \"implement\"\nrunner = \"ubuntu-24.04\"\n[[kind]]\nname = \"review\"\ncount = 1\n";
    const PROFILE: &str = "schema = 1\nname = \"ci\"\n[runner]\nlabels = [\"ubuntu-24.04\"]\n[secrets.APP_TOKEN]\nfrom = [\"env\"]\nrequired = true\n[[variable]]\nscope = \"kind:implement\"\nname = \"GH_TOKEN\"\nsecret = \"APP_TOKEN\"\n[[cache]]\nname = \"cargo\"\npaths = [\"/home/runner/.cargo/registry\"]\nkey_files_in = [\"crates\"]\nwriter = \"warm\"\n[warm]\nrun = \"cargo build\"\nrepository = \"app\"\nevery_hours = 6\n";

    /// The plan settings as a caller reads them from the settings store.
    fn warm_setup_setting(cx: &mut TestAppContext, off: bool) -> PlanSettings {
        cx.update(|cx| {
            let store = SettingsStore::test(cx);
            cx.set_global(store);
            GithubLanesSettings::register(cx);
            if off {
                SettingsStore::update_global(cx, |store, cx| {
                    store.update_user_settings(cx, |content| {
                        content.github_lanes.get_or_insert_default().warm_setup = Some(false);
                    });
                });
            }
            plan_settings(cx)
        })
    }

    /// The loaded plan's `warm_setup` and the text of its generated warm workflow.
    fn loaded_plan(settings: PlanSettings) -> (bool, String) {
        let root = TempDir::new().unwrap();
        let repo = project(
            &root,
            &[
                ("project.toml", PROJECT),
                ("github/github.toml", HOSTED),
                ("lanes/lanes.toml", LANES),
                ("profiles/ci/profile.toml", PROFILE),
            ],
        );
        let loaded = block_on(load(&repo, true, settings)).unwrap();
        let options = GenerateOptions {
            definitions_commit: super::main_commit(&repo),
        };
        let files = generate_checked(&loaded.plan, &options)
            .unwrap_or_else(|error| panic!("the plan is refused: {error}"));
        let warm = files
            .iter()
            .find(|file| file.content.contains("Warm build"))
            .expect("a warm workflow is generated");
        (loaded.plan.warm_setup, warm.content.clone())
    }

    #[gpui::test]
    fn the_default_setting_puts_the_warm_install_step_before_the_build(cx: &mut TestAppContext) {
        let settings = warm_setup_setting(cx, false);
        assert!(settings.warm_setup);
        let (plan_warm_setup, warm) = loaded_plan(settings);
        assert!(plan_warm_setup, "the loaded plan ignores warm_setup");
        let install = warm.find(WARM_INSTALL_STEP).expect("Warm install step");
        let build = warm.find("Warm build").unwrap();
        assert!(install < build, "{warm}");
    }

    #[gpui::test]
    fn the_setting_off_leaves_the_warm_install_step_out(cx: &mut TestAppContext) {
        let settings = warm_setup_setting(cx, true);
        assert!(!settings.warm_setup);
        let (plan_warm_setup, warm) = loaded_plan(settings);
        assert!(!plan_warm_setup);
        assert!(!warm.contains(WARM_INSTALL_STEP), "{warm}");
        assert!(!warm.contains("Warm install"), "{warm}");
    }
}
