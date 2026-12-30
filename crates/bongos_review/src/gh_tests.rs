//! Tests of the GitHub CLI runner, against a fake CLI script, and of the CLI status.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use bongos_review_model::{FakeGitHub, GhError, GhStatus, GitHub, Operation, PrKey, parse_pr_ref};
use futures::FutureExt as _;
use futures::channel::oneshot;
use futures::future::BoxFuture;
use gpui::{Entity, TestAppContext};

use crate::gh::{GhCli, GhStatusChanged, GhStatusModel, set_gh_client, track};

fn key() -> PrKey {
    parse_pr_ref("acme/billing#418").unwrap()
}

/// Records the status events of the app's [`GhStatusModel`].
fn record_events(
    cx: &mut TestAppContext,
) -> (Entity<GhStatusModel>, Arc<std::sync::Mutex<Vec<GhStatus>>>) {
    let events = Arc::new(std::sync::Mutex::new(Vec::new()));
    let model = cx.update(|cx| {
        let model = GhStatusModel::global(cx);
        let events = events.clone();
        cx.subscribe(&model, move |_, event: &GhStatusChanged, _| {
            events.lock().unwrap().push(event.0);
        })
        .detach();
        model
    });
    (model, events)
}

fn status(model: &Entity<GhStatusModel>, cx: &mut TestAppContext) -> Option<GhStatus> {
    cx.update(|cx| model.read(cx).status())
}

fn events_of(events: &Arc<std::sync::Mutex<Vec<GhStatus>>>) -> Vec<GhStatus> {
    events.lock().unwrap().clone()
}

#[gpui::test]
async fn a_status_change_emits_one_event(cx: &mut TestAppContext) {
    let fake = Arc::new(FakeGitHub::new());
    cx.update(|cx| set_gh_client(Some(fake.clone()), cx));
    let (model, events) = record_events(cx);
    assert_eq!(status(&model, cx), None);

    // The first call also checks the login; both say Ready, which is one change.
    fake.fail_next(Operation::FetchThreads, GhError::NotFound);
    let call = cx.update(|cx| track(fake.fetch_threads(key()), cx));
    cx.run_until_parked();
    assert_eq!(call.await, Err(GhError::NotFound));
    assert_eq!(status(&model, cx), Some(GhStatus::Ready));
    assert_eq!(events_of(&events), vec![GhStatus::Ready]);

    // A successful call while Ready changes nothing.
    let call = cx.update(|cx| track(fake.pr_comment(key(), "hello".into()), cx));
    cx.run_until_parked();
    assert!(call.await.is_ok());
    assert_eq!(events_of(&events), vec![GhStatus::Ready]);

    // A failure that is about the CLI is one change, and the same failure again is none.
    for _ in 0..2 {
        fake.fail_next(Operation::PrComment, GhError::Offline);
        let call = cx.update(|cx| track(fake.pr_comment(key(), "hello".into()), cx));
        cx.run_until_parked();
        assert_eq!(call.await, Err(GhError::Offline));
    }
    assert_eq!(status(&model, cx), Some(GhStatus::Offline));
    assert_eq!(events_of(&events), vec![GhStatus::Ready, GhStatus::Offline]);

    // A success is Ready again.
    let call = cx.update(|cx| track(fake.pr_comment(key(), "hello".into()), cx));
    cx.run_until_parked();
    assert!(call.await.is_ok());
    assert_eq!(
        events_of(&events),
        vec![GhStatus::Ready, GhStatus::Offline, GhStatus::Ready]
    );
}

#[gpui::test]
async fn the_login_is_checked_once(cx: &mut TestAppContext) {
    let fake = Arc::new(FakeGitHub::new());
    fake.set_auth_error(Some(GhError::LoggedOut));
    let auth_calls = Arc::new(AtomicUsize::new(0));
    let client = Arc::new(CountingAuth {
        inner: fake.clone(),
        calls: auth_calls.clone(),
    });
    cx.update(|cx| set_gh_client(Some(client), cx));
    let (model, events) = record_events(cx);

    fake.fail_next(Operation::FetchThreads, GhError::NotFound);
    let first = cx.update(|cx| track(fake.fetch_threads(key()), cx));
    fake.fail_next(Operation::FetchThreads, GhError::NotFound);
    let second = cx.update(|cx| track(fake.fetch_threads(key()), cx));
    cx.run_until_parked();
    assert_eq!(first.await, Err(GhError::NotFound));
    assert_eq!(second.await, Err(GhError::NotFound));

    assert_eq!(auth_calls.load(Ordering::SeqCst), 1);
    assert_eq!(status(&model, cx), Some(GhStatus::LoggedOut));
    assert_eq!(events_of(&events), vec![GhStatus::LoggedOut]);
}

#[gpui::test]
async fn status_updates_follow_the_order_calls_started_in(cx: &mut TestAppContext) {
    let fake = Arc::new(FakeGitHub::new());
    cx.update(|cx| set_gh_client(Some(fake.clone()), cx));
    let (model, events) = record_events(cx);

    let (finish_first, first_result) = oneshot::channel::<Result<(), GhError>>();
    let (finish_second, second_result) = oneshot::channel::<Result<(), GhError>>();
    let gated = |result: oneshot::Receiver<Result<(), GhError>>| -> BoxFuture<'static, Result<(), GhError>> {
        result.map(|result| result.unwrap()).boxed()
    };
    let first = cx.update(|cx| track(gated(first_result), cx));
    let second = cx.update(|cx| track(gated(second_result), cx));
    cx.run_until_parked();
    assert_eq!(status(&model, cx), Some(GhStatus::Ready), "the login check");

    // The later call finishes first; the earlier one's outcome is older news.
    finish_second.send(Err(GhError::Offline)).unwrap();
    cx.run_until_parked();
    assert_eq!(second.await, Err(GhError::Offline));
    finish_first.send(Ok(())).unwrap();
    cx.run_until_parked();
    assert_eq!(first.await, Ok(()));

    assert_eq!(status(&model, cx), Some(GhStatus::Offline));
    assert_eq!(events_of(&events), vec![GhStatus::Ready, GhStatus::Offline]);
}

#[gpui::test]
async fn a_missing_cli_is_missing_without_retrying(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("no-such-gh");
    let cli = Arc::new(GhCli::new(
        missing.to_string_lossy(),
        std::time::Duration::from_secs(60),
        never,
    ));
    cx.update(|cx| set_gh_client(Some(cli.clone()), cx));
    let (model, events) = record_events(cx);

    let call = cx.update(|cx| track(cli.fetch_pr(key()), cx));
    cx.run_until_parked();
    assert_eq!(call.await.unwrap_err(), GhError::Missing);
    assert_eq!(status(&model, cx), Some(GhStatus::Missing));
    assert_eq!(
        GhStatus::Missing.fix_text(),
        Some("Install the GitHub CLI, then run `gh auth login`")
    );
    // The login check and the call each failed once, and the status changed once.
    assert_eq!(events_of(&events), vec![GhStatus::Missing]);
}

/// A timer that never fires; a hung call is ended by the test runner's own timeout.
fn never(_: std::time::Duration) -> BoxFuture<'static, ()> {
    futures::future::pending().boxed()
}

/// A client whose login check counts its runs.
struct CountingAuth {
    inner: Arc<FakeGitHub>,
    calls: Arc<AtomicUsize>,
}

impl GitHub for CountingAuth {
    fn auth_status(&self) -> BoxFuture<'static, Result<(), GhError>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.inner.auth_status()
    }
    fn fetch_pr(
        &self,
        key: PrKey,
    ) -> BoxFuture<'static, Result<bongos_review_model::PullRequest, GhError>> {
        self.inner.fetch_pr(key)
    }
    fn fetch_threads(
        &self,
        key: PrKey,
    ) -> BoxFuture<'static, Result<Vec<bongos_review_model::Thread>, GhError>> {
        self.inner.fetch_threads(key)
    }
    fn fetch_stack(
        &self,
        key: PrKey,
        base_ref: bongos_review_model::RefName,
        head_ref: bongos_review_model::RefName,
    ) -> BoxFuture<'static, Result<Vec<bongos_review_model::StackEntry>, GhError>> {
        self.inner.fetch_stack(key, base_ref, head_ref)
    }
    fn reply(
        &self,
        thread_id: String,
        body: String,
    ) -> BoxFuture<'static, Result<bongos_review_model::Comment, GhError>> {
        self.inner.reply(thread_id, body)
    }
    fn set_resolved(
        &self,
        thread_id: String,
        resolved: bool,
    ) -> BoxFuture<'static, Result<(), GhError>> {
        self.inner.set_resolved(thread_id, resolved)
    }
    fn new_thread(
        &self,
        key: PrKey,
        thread: bongos_review_model::NewThread,
    ) -> BoxFuture<'static, Result<String, GhError>> {
        self.inner.new_thread(key, thread)
    }
    fn pr_comment(&self, key: PrKey, body: String) -> BoxFuture<'static, Result<String, GhError>> {
        self.inner.pr_comment(key, body)
    }
    fn submit_review(
        &self,
        key: PrKey,
        commit: String,
        verdict: bongos_review_model::Verdict,
        body: String,
    ) -> BoxFuture<'static, Result<String, GhError>> {
        self.inner.submit_review(key, commit, verdict, body)
    }
}

/// Tests that run the fake CLI script.
#[cfg(unix)]
mod cli {
    use std::os::unix::fs::PermissionsExt as _;
    use std::path::PathBuf;
    use std::time::{Duration, Instant};

    use bongos_review_model::{NewThread, Side, Verdict};
    use futures::FutureExt as _;
    use futures::channel::oneshot;

    use super::*;

    const SCRIPT: &[u8] = include_bytes!("../test-fixtures/fake-gh");
    const PR_JSON: &str = include_str!("../../bongos_review_model/test-fixtures/pr.json");
    const REPLY_JSON: &str = include_str!("../../bongos_review_model/test-fixtures/reply_ok.json");
    const COMMENT_JSON: &str =
        r#"{"id": 1, "html_url": "https://github.com/acme/widgets/pull/2#discussion_r1"}"#;
    /// Long enough that only a hung test reaches it (a timeout the timer of [`FakeGh::cli`]
    /// never fires for).
    const HANG_GUARD: Duration = Duration::from_secs(60);
    const BODY: &str = "--hostname elsewhere @/etc/passwd body-marker-7f3a";

    /// A copy of the fake CLI in a directory of its own.
    struct FakeGh {
        dir: tempfile::TempDir,
    }

    impl FakeGh {
        fn new(mode: &str, answer: &str) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let script = dir.path().join("gh");
            std::fs::write(&script, SCRIPT).unwrap();
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
            std::fs::write(dir.path().join("mode"), mode).unwrap();
            std::fs::write(dir.path().join("answer"), answer).unwrap();
            Self { dir }
        }

        fn command(&self) -> String {
            self.dir.path().join("gh").to_string_lossy().into_owned()
        }

        fn cli(&self) -> GhCli {
            GhCli::new(self.command(), HANG_GUARD, never)
        }

        fn path(&self, name: &str) -> PathBuf {
            self.dir.path().join(name)
        }

        fn read(&self, name: &str) -> String {
            std::fs::read_to_string(self.path(name)).unwrap_or_default()
        }

        /// The arguments of each run.
        fn runs(&self) -> Vec<Vec<String>> {
            let log = self.read("args.log");
            let mut runs = Vec::new();
            let mut run = Vec::new();
            for line in log.lines() {
                if line == "--end--" {
                    runs.push(std::mem::take(&mut run));
                } else {
                    run.push(line.to_string());
                }
            }
            runs
        }
    }

    /// Waits until `path` exists and returns its contents.
    fn wait_for_file(path: &PathBuf) -> String {
        let start = Instant::now();
        loop {
            if let Ok(text) = std::fs::read_to_string(path) {
                return text;
            }
            assert!(start.elapsed() < HANG_GUARD, "{path:?} never appeared");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn is_running(pid: u32) -> bool {
        smol::block_on(
            smol::process::Command::new("sh")
                .arg("-c")
                .arg(format!("kill -0 {pid} 2>/dev/null"))
                .status(),
        )
        .unwrap()
        .success()
    }

    #[test]
    fn a_missing_binary_is_missing() {
        let dir = tempfile::tempdir().unwrap();
        let cli = GhCli::new(
            dir.path().join("no-such-gh").to_string_lossy(),
            HANG_GUARD,
            never,
        );
        assert_eq!(smol::block_on(cli.auth_status()), Err(GhError::Missing));
        assert_eq!(
            smol::block_on(cli.pr_comment(key(), BODY.into())),
            Err(GhError::Missing)
        );
    }

    #[test]
    fn the_logged_out_script_is_logged_out() {
        let gh = FakeGh::new("logged-out", "");
        let cli = gh.cli();
        assert_eq!(smol::block_on(cli.auth_status()), Err(GhError::LoggedOut));
        assert_eq!(
            smol::block_on(cli.fetch_pr(key())).unwrap_err(),
            GhError::LoggedOut
        );
        assert_eq!(
            gh.runs()[0],
            vec!["auth", "status", "--hostname", "github.com"]
        );
    }

    #[gpui::test]
    async fn the_logged_out_script_sets_logged_out(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let gh = FakeGh::new("logged-out", "");
        let cli = Arc::new(gh.cli());
        cx.update(|cx| set_gh_client(Some(cli.clone()), cx));
        let (model, events) = record_events(cx);

        let call = cx.update(|cx| track(cli.fetch_pr(key()), cx));
        assert_eq!(call.await.unwrap_err(), GhError::LoggedOut);
        // The login check runs in its own process alongside; wait for both runs to be logged.
        if status(&model, cx).is_none() {
            let (sender, mut changed) = futures::channel::mpsc::unbounded::<()>();
            cx.update(|cx| {
                cx.subscribe(&model, move |_, _: &GhStatusChanged, _| {
                    sender.unbounded_send(()).ok();
                })
                .detach();
            });
            // The hang guard only fires when the login check really hangs.
            let guard = cx.executor().timer(HANG_GUARD);
            futures::select_biased! {
                _ = futures::StreamExt::next(&mut changed).fuse() => {}
                _ = guard.fuse() => panic!("the login check never finished"),
            }
        }
        // The fetch's outcome can set the status before the separate login process has logged its
        // run (the later call's outcome wins), so wait on the condition: both runs logged.
        let start = Instant::now();
        while gh.runs().len() < 2 {
            assert!(
                start.elapsed() < HANG_GUARD,
                "the login check never logged its run"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(gh.runs().len(), 2);
        assert_eq!(status(&model, cx), Some(GhStatus::LoggedOut));
        assert_eq!(events_of(&events), vec![GhStatus::LoggedOut]);
    }

    #[test]
    fn a_sleeping_script_times_out_offline_and_is_killed() {
        let gh = FakeGh::new("sleep", "");
        let (fire, fired) = oneshot::channel::<()>();
        let fired = fired.shared();
        let cli = GhCli::new(gh.command(), HANG_GUARD, move |_| {
            fired.clone().map(|_| ()).boxed()
        });

        // The timeout fires once the script is known to be sleeping.
        let pid_file = gh.path("sleeping.pid");
        let watcher = std::thread::spawn(move || {
            let pid: u32 = wait_for_file(&pid_file).trim().parse().unwrap();
            let was_running = is_running(pid);
            fire.send(()).unwrap();
            (pid, was_running)
        });
        let result = smol::block_on(cli.fetch_pr(key()));
        let (pid, was_running) = watcher.join().unwrap();
        assert!(was_running, "the script was sleeping");
        assert_eq!(result.unwrap_err(), GhError::Offline);
        assert!(!is_running(pid), "the timed-out process is gone");
    }

    #[test]
    fn a_body_goes_to_stdin_and_never_to_the_arguments() {
        let writes: Vec<(
            &str,
            Box<dyn Fn(&GhCli) -> BoxFuture<'static, Result<(), GhError>>>,
        )> = vec![
            (
                REPLY_JSON,
                Box::new(|cli| {
                    cli.reply("PRRT_1".into(), BODY.into())
                        .map(|r| r.map(drop))
                        .boxed()
                }),
            ),
            (
                COMMENT_JSON,
                Box::new(|cli| {
                    cli.pr_comment(key(), BODY.into())
                        .map(|r| r.map(drop))
                        .boxed()
                }),
            ),
            (
                COMMENT_JSON,
                Box::new(|cli| {
                    cli.submit_review(key(), "abc123".into(), Verdict::Comment, BODY.into())
                        .map(|r| r.map(drop))
                        .boxed()
                }),
            ),
            (
                COMMENT_JSON,
                Box::new(|cli| {
                    cli.new_thread(
                        key(),
                        NewThread {
                            commit: "abc123".into(),
                            path: "src/lib.rs".into(),
                            line: 4,
                            side: Side::Right,
                            start_line: None,
                            body: BODY.into(),
                        },
                    )
                    .map(|r| r.map(drop))
                    .boxed()
                }),
            ),
        ];
        for (answer, write) in writes {
            let gh = FakeGh::new("ok", answer);
            assert_eq!(smol::block_on(write(&gh.cli())), Ok(()));
            let args = gh.read("args.log");
            assert!(!args.contains("body-marker-7f3a"), "{args}");
            assert!(args.contains("body=@-"), "{args}");
            assert_eq!(gh.read("stdin.log"), BODY);
        }
    }

    #[test]
    fn api_requests_name_the_host_and_never_see_gh_host() {
        // SAFETY: nextest runs each test in a process of its own, and this test sets the
        // variable before it starts any thread.
        unsafe { std::env::set_var("GH_HOST", "ghe.example.invalid") };
        let gh = FakeGh::new("ok", PR_JSON);
        smol::block_on(gh.cli().fetch_pr(key())).unwrap();
        // The fake answers the pull request's JSON to the comment too, which has no address: the
        // run is what this test reads, not the answer.
        smol::block_on(gh.cli().pr_comment(key(), BODY.into())).ok();
        for run in gh.runs() {
            assert_eq!(run[..3], ["api", "--hostname", "github.com"], "{run:?}");
        }
        assert_eq!(gh.read("env.log"), "unset\nunset\n");
    }

    #[test]
    fn the_childs_token_variables_are_exactly_the_parents() {
        // SAFETY: nextest runs each test in a process of its own, and this test sets the
        // variable before it starts any thread.
        unsafe { std::env::set_var("GH_TOKEN", "parent-token-value-5c1e") };
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("gh");
        std::fs::write(&script, "#!/bin/sh\nenv > \"$(dirname \"$0\")/env.out\"\n").unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let cli = GhCli::new(script.to_string_lossy().into_owned(), HANG_GUARD, never);
        smol::block_on(cli.auth_status()).unwrap();

        let printed = std::fs::read_to_string(dir.path().join("env.out")).unwrap();
        let child = |name: &str| {
            printed
                .lines()
                .find_map(|line| line.strip_prefix(&format!("{name}=")))
                .map(str::to_string)
        };
        assert_eq!(
            child("GH_TOKEN").as_deref(),
            Some("parent-token-value-5c1e")
        );
        for name in bongos_git::gh::TOKEN_VARIABLES {
            assert_eq!(child(name), std::env::var(name).ok(), "{name}");
        }
    }

    #[test]
    fn the_ready_path_parses_the_answer() {
        let gh = FakeGh::new("ok", PR_JSON);
        let pr = smol::block_on(gh.cli().fetch_pr(key())).unwrap();
        assert_eq!(pr.key, key());
        assert_eq!(pr.title, "Retry failed invoice exports");

        let gh = FakeGh::new("ok", "not json");
        let error = smol::block_on(gh.cli().fetch_pr(key())).unwrap_err();
        assert!(matches!(error, GhError::Other(_)), "{error:?}");
    }

    #[test]
    fn concurrent_calls_each_run_their_own_process() {
        let gh = FakeGh::new("barrier", PR_JSON);
        let cli = gh.cli();
        let (first, second) =
            smol::block_on(async { futures::join!(cli.fetch_pr(key()), cli.fetch_pr(key())) });
        first.unwrap();
        second.unwrap();
        let pids = gh.read("pids.log");
        let pids: std::collections::BTreeSet<&str> = pids.lines().collect();
        assert_eq!(pids.len(), 2, "{pids:?}");
    }
}
