//! The agent check and the runner checks of the `github` host: the agent CLI probe and its tries,
//! the preflight reading the agent health again after the install, and the verify job's checks.

use std::collections::BTreeMap;
use std::rc::Rc;
use std::sync::Arc;

use gpui::{Task, TestAppContext};
use tempfile::TempDir;

use crate::github_host::{
    RunnerPreflight, RunnerVerify, VERIFY_SANDBOX_PROBE, preflight, runner_checks,
    set_runner_preflight, set_runner_verify,
};
use crate::test_support::hosted::{GITHUB_AUTHORITY, project};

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
