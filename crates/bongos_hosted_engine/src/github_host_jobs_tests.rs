//! The agent check and the runner checks of the `github` host: the agent CLI probe and its tries,
//! the preflight reading the agent health again after the install, and the verify job's checks.

use std::collections::BTreeMap;
use std::rc::Rc;
use std::sync::Arc;

use gpui::{Task, TestAppContext};
use tempfile::TempDir;

use crate::job_setup::{VERIFY_SANDBOX_PROBE, preflight, runner_checks};
use crate::test_support::hosted::{GITHUB_AUTHORITY, project};
use bongos_lanes::github_host::{
    RunnerPreflight, RunnerVerify, set_runner_preflight, set_runner_verify,
};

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
    let task =
        cx.spawn(async move |mut cx| bongos_lanes::github_host::agent_check(&tries, &mut cx).await);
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
    let task =
        cx.spawn(async move |mut cx| bongos_lanes::github_host::agent_check(&tries, &mut cx).await);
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

mod setup_api_limits {
    use bongos_hosted::requirements_api::ApiLimits;
    use bongos_project_repo::GithubLanesSettings;
    use gpui::{TestAppContext, UpdateGlobal as _};
    use settings::{Settings as _, SettingsStore};

    use bongos_lanes::github_host::api_limits;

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

// A person clearing the recorded pause, and releasing a task kept halted, from a PC; and the
// pause a usage limit writes.
mod person_writes {
    use bongos_hosted::dispatch::{PAUSE_CLEARED_RECORD, PAUSE_RECORD, PauseCleared, PauseRecord};
    use bongos_hosted_model::acted::{ActedBy, Actor};
    use bongos_project_repo_model::authority::{RecordKey, RetryPolicy};
    use serde_json::json;

    use crate::job_verbs::{clear_pause_on, payload_acted, release_halted_on};
    use bongos_lanes::github_host::write_pause_on;
    use bongos_lanes::test_support::FakeRemote;
    use bongos_lanes::test_support::InstantWaiter;
    use bongos_lanes::test_support::fake_remote::{held_halted, task_claim};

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

    use crate::job_verbs::{run_is_live, state_is_live};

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
