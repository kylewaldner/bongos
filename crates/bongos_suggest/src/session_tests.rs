use std::sync::atomic::{AtomicUsize, Ordering};

use bongos_diagram::suggest::suggest_status;
use gpui::TestAppContext;

use super::*;
use crate::process::fake::{FakeHost, FakeTimer};

const ONE: &str = r#"{"proposals":[{"op":{"op":"set_kind","id":"a","kind":"db"}}]}"#;
const NONE: &str = r#"{"proposals":[]}"#;

fn config() -> SessionConfig {
    SessionConfig {
        model: "claude-haiku-5-5".into(),
        turns_per_process: 30,
        call_cap: 300,
        idle_shutdown: IDLE_SHUTDOWN,
        request_log: None,
        cwd: None,
    }
}

fn found() -> Gate {
    Rc::new(|_| {
        Ok(ClaudeProgram {
            program: "/opt/claude".into(),
            env: BTreeMap::new(),
        })
    })
}

struct Rig {
    session: ClaudeSession,
    host: FakeHost,
    timer: FakeTimer,
}

impl Rig {
    fn new(config: SessionConfig, gate: Gate, cx: &mut TestAppContext) -> Self {
        let host = FakeHost::new();
        let timer = FakeTimer::new();
        let session = cx.update(|cx| {
            ClaudeSession::new(
                config,
                Rc::new(host.clone()),
                Rc::new(timer.clone()),
                gate,
                cx,
            )
        });
        Self {
            session,
            host,
            timer,
        }
    }

    fn ask(&self, view: u64, prompt: &str, cx: &mut TestAppContext) -> Task<Result<SuggestReply>> {
        let task = cx.update(|cx| {
            self.session.suggest(
                SuggestRequest {
                    prompt: prompt.into(),
                    model: None,
                    view: Some(view),
                },
                cx,
            )
        });
        cx.run_until_parked();
        task
    }
}

fn assert_spend(budget: &CallBudget, expected: f64) {
    assert!(
        (budget.spend_usd() - expected).abs() < 1e-9,
        "spend {} != {expected}",
        budget.spend_usd()
    );
}

#[gpui::test]
async fn first_request_spawns_once(cx: &mut TestAppContext) {
    let rig = Rig::new(config(), found(), cx);
    assert_eq!(rig.host.spawned(), 0);
    let first = rig.ask(1, "first", cx);
    assert_eq!(rig.host.spawned(), 1);
    let process = rig.host.last();
    assert_eq!(process.spec.program, PathBuf::from("/opt/claude"));
    assert!(
        process
            .spec
            .args
            .windows(2)
            .any(|pair| pair == ["--model", "claude-haiku-5-5"])
    );
    assert_eq!(process.last_prompt().as_deref(), Some("first"));
    process.reply_last(0.01);
    cx.run_until_parked();
    assert_eq!(first.await.unwrap().proposals.len(), 0);

    let second = rig.ask(1, "second", cx);
    rig.host.last().reply_last(0.02);
    cx.run_until_parked();
    assert!(second.await.is_ok());
    assert_eq!(rig.host.spawned(), 1);
    assert_eq!(process.turn_ids().len(), 2);
    assert_eq!(rig.session.budget().calls(), 2);
}

#[gpui::test]
async fn two_views_get_their_own_replies(cx: &mut TestAppContext) {
    let rig = Rig::new(config(), found(), cx);
    let one = rig.ask(1, "view one", cx);
    let two = rig.ask(2, "view two", cx);
    let process = rig.host.last();
    // One turn in flight; the other waits.
    assert_eq!(process.turn_ids().len(), 1);
    assert_eq!(process.last_prompt().as_deref(), Some("view one"));
    process.reply(&process.turn_ids()[0], ONE, 0.01);
    cx.run_until_parked();
    assert_eq!(process.turn_ids().len(), 2);
    assert_eq!(process.last_prompt().as_deref(), Some("view two"));
    process.reply(&process.turn_ids()[1], NONE, 0.02);
    cx.run_until_parked();
    assert_eq!(one.await.unwrap().proposals.len(), 1);
    assert_eq!(two.await.unwrap().proposals.len(), 0);
}

#[gpui::test]
async fn a_newer_request_replaces_the_queued_one(cx: &mut TestAppContext) {
    let rig = Rig::new(config(), found(), cx);
    let in_flight = rig.ask(1, "a", cx);
    let older = rig.ask(2, "b", cx);
    let newer = rig.ask(2, "c", cx);
    assert!(older.await.is_err());
    let process = rig.host.last();
    process.reply_last(0.01);
    cx.run_until_parked();
    assert!(in_flight.await.is_ok());
    assert_eq!(process.last_prompt().as_deref(), Some("c"));
    process.reply_last(0.02);
    cx.run_until_parked();
    assert!(newer.await.is_ok());
    assert_eq!(process.turn_ids().len(), 2);
    assert_eq!(rig.session.budget().calls(), 2);
}

#[gpui::test]
async fn a_cancelled_turn_is_dropped_and_counted(cx: &mut TestAppContext) {
    let rig = Rig::new(config(), found(), cx);
    let in_flight = rig.ask(1, "a", cx);
    let waiting = rig.ask(2, "b", cx);
    drop(in_flight);
    drop(waiting);
    cx.run_until_parked();
    let process = rig.host.last();
    process.reply_last(0.04);
    cx.run_until_parked();
    // The turn in flight ran to its result, was discarded and counted; the waiting one was
    // never sent.
    assert_eq!(rig.session.discarded(), 1);
    assert_eq!(process.turn_ids().len(), 1);
    let budget = rig.session.budget();
    assert_eq!(budget.calls(), 1);
    assert_spend(&budget, 0.04);
}

#[gpui::test]
async fn death_mid_turn_fails_it_and_the_next_respawns_with_backoff(cx: &mut TestAppContext) {
    let rig = Rig::new(config(), found(), cx);
    let first = rig.ask(1, "a", cx);
    rig.host.last().die();
    cx.run_until_parked();
    assert!(first.await.is_err());
    assert!(!rig.host.process(0).alive());

    for (restart, wait) in BACKOFF.iter().enumerate() {
        let task = rig.ask(1, "again", cx);
        assert_eq!(rig.host.spawned(), restart + 1, "waits before restarting");
        assert_eq!(rig.timer.pending(), vec![*wait]);
        assert_eq!(rig.timer.fire(*wait), 1);
        cx.run_until_parked();
        assert_eq!(rig.host.spawned(), restart + 2);
        rig.host.last().die();
        cx.run_until_parked();
        assert!(task.await.is_err());
    }

    // Three restarts failed: the session stops and says so.
    let refused = rig.ask(1, "more", cx);
    assert!(refused.await.is_err());
    assert_eq!(rig.host.spawned(), 4);
    assert!(rig.timer.pending().is_empty());
    let status = cx.update(|cx| suggest_status(cx));
    assert!(status.note.unwrap().contains("stopped"));
    assert_eq!(rig.session.budget().calls(), 4);
}

#[gpui::test]
async fn a_good_turn_resets_the_backoff(cx: &mut TestAppContext) {
    let rig = Rig::new(config(), found(), cx);
    let first = rig.ask(1, "a", cx);
    rig.host.last().die();
    cx.run_until_parked();
    assert!(first.await.is_err());
    let second = rig.ask(1, "b", cx);
    rig.timer.fire(BACKOFF[0]);
    cx.run_until_parked();
    rig.host.last().reply_last(0.01);
    cx.run_until_parked();
    assert!(second.await.is_ok());
    rig.host.last().die();
    cx.run_until_parked();
    let third = rig.ask(1, "c", cx);
    assert_eq!(rig.timer.pending(), vec![BACKOFF[0]]);
    rig.timer.fire(BACKOFF[0]);
    cx.run_until_parked();
    rig.host.last().reply_last(0.01);
    cx.run_until_parked();
    assert!(third.await.is_ok());
}

#[gpui::test]
async fn cap_reached_spawns_nothing(cx: &mut TestAppContext) {
    let rig = Rig::new(
        SessionConfig {
            call_cap: 0,
            ..config()
        },
        found(),
        cx,
    );
    assert!(rig.ask(1, "a", cx).await.is_err());
    assert_eq!(rig.host.spawned(), 0);

    let rig = Rig::new(
        SessionConfig {
            call_cap: 1,
            ..config()
        },
        found(),
        cx,
    );
    let first = rig.ask(1, "a", cx);
    let queued = rig.ask(2, "b", cx);
    rig.host.last().reply_last(0.01);
    cx.run_until_parked();
    assert!(first.await.is_ok());
    assert!(queued.await.is_err());
    assert!(rig.ask(1, "c", cx).await.is_err());
    assert_eq!(rig.host.spawned(), 1);
    assert_eq!(rig.host.last().turn_ids().len(), 1);
    assert!(rig.session.budget().cap_reached());
}

#[gpui::test]
async fn garbage_lines_are_skipped(cx: &mut TestAppContext) {
    let rig = Rig::new(config(), found(), cx);
    let task = rig.ask(1, "a", cx);
    let process = rig.host.last();
    for line in [
        "",
        "garbage",
        "{",
        r#"{"type":"system","subtype":"init"}"#,
        r#"{"type":"assistant","message":{"content":[]}}"#,
    ] {
        process.emit(line);
    }
    cx.run_until_parked();
    process.reply_last(0.01);
    cx.run_until_parked();
    assert_eq!(task.await.unwrap().proposals.len(), 0);
}

#[gpui::test]
async fn a_turn_without_a_valid_reply_fails_and_counts(cx: &mut TestAppContext) {
    let rig = Rig::new(config(), found(), cx);
    let task = rig.ask(1, "a", cx);
    let process = rig.host.last();
    process.reply(&process.turn_ids()[0], "Sure! Here are some ideas.", 0.01);
    cx.run_until_parked();
    assert!(task.await.is_err());
    assert_eq!(rig.session.budget().calls(), 1);
    // The process is still good for the next turn.
    let next = rig.ask(1, "b", cx);
    process.reply_last(0.02);
    cx.run_until_parked();
    assert!(next.await.is_ok());
    assert_eq!(rig.host.spawned(), 1);
}

#[gpui::test]
async fn cumulative_costs_add_their_differences(cx: &mut TestAppContext) {
    let rig = Rig::new(
        SessionConfig {
            turns_per_process: 2,
            ..config()
        },
        found(),
        cx,
    );
    for total in [0.01, 0.03] {
        let task = rig.ask(1, "a", cx);
        rig.host.last().reply_last(total);
        cx.run_until_parked();
        assert!(task.await.is_ok());
    }
    assert_spend(&rig.session.budget(), 0.03);
    let status = cx.update(|cx| suggest_status(cx));
    assert_eq!(status.calls, 2);
    assert!((status.spend_usd - 0.03).abs() < 1e-9);

    // Two turns used the process up: it was replaced while idle, and the new one's total
    // starts again at zero.
    assert!(!rig.host.process(0).alive());
    let task = rig.ask(1, "b", cx);
    assert_eq!(rig.host.spawned(), 2);
    assert!(
        rig.timer
            .pending()
            .iter()
            .all(|wait| !BACKOFF.contains(wait))
    );
    rig.host.last().reply_last(0.02);
    cx.run_until_parked();
    assert!(task.await.is_ok());
    assert_spend(&rig.session.budget(), 0.05);
}

#[gpui::test]
async fn replies_are_matched_by_turn_id(cx: &mut TestAppContext) {
    let rig = Rig::new(config(), found(), cx);
    let task = rig.ask(1, "a", cx);
    let process = rig.host.last();
    process.reply("00000000-0000-4000-8000-0000000000ff", ONE, 0.5);
    cx.run_until_parked();
    process.reply(&process.turn_ids()[0], NONE, 0.01);
    cx.run_until_parked();
    assert_eq!(task.await.unwrap().proposals.len(), 0);
    assert_spend(&rig.session.budget(), 0.01);
}

#[gpui::test]
async fn no_claude_or_logged_out_refuses_fast_with_one_note(cx: &mut TestAppContext) {
    let gate: Gate = Rc::new(|_| Err(gate_from(None, None, "claude").unwrap_err()));
    let rig = Rig::new(config(), gate, cx);
    for prompt in ["a", "b", "c"] {
        assert!(rig.ask(1, prompt, cx).await.is_err());
    }
    assert_eq!(rig.host.spawned(), 0);
    assert_eq!(rig.session.status_notes(), 1);
    let status = cx.update(|cx| suggest_status(cx));
    assert!(status.login_missing);
    assert!(status.note.unwrap().contains("was not found"));

    let logged_out = HealthState::LoggedOut;
    let note = gate_from(Some("/opt/claude".into()), Some(&logged_out), "claude").unwrap_err();
    let gate: Gate = Rc::new(move |_| Err(note.clone()));
    let rig = Rig::new(config(), gate, cx);
    assert!(rig.ask(1, "a", cx).await.is_err());
    assert!(rig.ask(2, "b", cx).await.is_err());
    assert_eq!(rig.host.spawned(), 0);
    assert_eq!(rig.session.status_notes(), 1);
    assert!(
        cx.update(|cx| suggest_status(cx))
            .note
            .unwrap()
            .contains("login")
    );
}

#[test]
fn gate_reads_the_program_and_the_login() {
    let program = Some(PathBuf::from("/opt/claude"));
    assert_eq!(
        gate_from(program.clone(), None, "claude"),
        Ok("/opt/claude".into())
    );
    let unchecked = HealthState::Unchecked;
    assert!(gate_from(program.clone(), Some(&unchecked), "claude").is_ok());
    assert!(gate_from(None, Some(&unchecked), "claude").is_err());
    assert!(gate_from(program.clone(), Some(&HealthState::NotFound), "claude").is_err());
    assert!(gate_from(program, Some(&HealthState::LoggedOut), "claude").is_err());
}

#[gpui::test]
async fn idle_shutdown_and_drop_kill_the_process(cx: &mut TestAppContext) {
    let rig = Rig::new(config(), found(), cx);
    let task = rig.ask(1, "a", cx);
    rig.host.last().reply_last(0.01);
    cx.run_until_parked();
    assert!(task.await.is_ok());
    assert_eq!(rig.timer.pending(), vec![IDLE_SHUTDOWN]);
    rig.timer.fire(IDLE_SHUTDOWN);
    cx.run_until_parked();
    assert!(!rig.host.process(0).alive());

    // Shut down is not a failure: the next request starts at once.
    let task = rig.ask(1, "b", cx);
    assert_eq!(rig.host.spawned(), 2);
    rig.host.last().reply_last(0.01);
    cx.run_until_parked();
    assert!(task.await.is_ok());
    let process = rig.host.last();
    assert!(process.alive());
    drop(rig.session);
    cx.run_until_parked();
    assert!(!process.alive());
}

#[gpui::test]
async fn a_turn_without_a_result_times_out_and_counts_one_call(cx: &mut TestAppContext) {
    let rig = Rig::new(config(), found(), cx);
    let task = rig.ask(1, "a", cx);
    assert!(rig.timer.pending().contains(&TURN_TIMEOUT));
    assert!(rig.host.process(0).alive());
    rig.timer.fire(TURN_TIMEOUT);
    cx.run_until_parked();
    assert!(task.await.is_err());
    assert!(!rig.host.process(0).alive());
    let budget = rig.session.budget();
    assert_eq!(budget.calls(), 1);
    assert_spend(&budget, 0.0);
}

struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "bongos-suggest-{name}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).ok();
    }
}

#[test]
fn request_log_keeps_the_last_200_through_a_temporary_file() {
    let dir = TempDir::new("log");
    let path = dir.0.join("logs").join(REQUEST_LOG_FILE);
    for n in 0..REQUEST_LOG_TURNS {
        append_request_log(&path, &format!("turn {n}"), REQUEST_LOG_TURNS).unwrap();
    }
    assert!(!request_log_temporary(&path).exists());
    // A temporary file left by a crash is replaced, not appended to.
    std::fs::write(request_log_temporary(&path), "left over\n").unwrap();
    for n in REQUEST_LOG_TURNS..REQUEST_LOG_TURNS + 5 {
        append_request_log(&path, &format!("turn {n}"), REQUEST_LOG_TURNS).unwrap();
    }
    let text = std::fs::read_to_string(&path).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), REQUEST_LOG_TURNS);
    assert_eq!(lines[0], "turn 5");
    assert_eq!(lines[REQUEST_LOG_TURNS - 1], "turn 204");
    assert!(!text.contains("left over"));
    assert!(!request_log_temporary(&path).exists());
}

#[test]
fn request_log_closes_a_line_cut_short() {
    let dir = TempDir::new("cut");
    let path = dir.0.join(REQUEST_LOG_FILE);
    std::fs::write(&path, "half a li").unwrap();
    append_request_log(&path, "next", REQUEST_LOG_TURNS).unwrap();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "half a li\nnext\n");
}

#[gpui::test]
async fn every_sent_turn_is_logged(cx: &mut TestAppContext) {
    let dir = TempDir::new("session");
    let path = dir.0.join(REQUEST_LOG_FILE);
    let rig = Rig::new(
        SessionConfig {
            request_log: Some(path.clone()),
            ..config()
        },
        found(),
        cx,
    );
    let task = rig.ask(1, "the prompt\nwith two lines", cx);
    let process = rig.host.last();
    process.reply_last(0.01);
    cx.run_until_parked();
    assert!(task.await.is_ok());
    let text = std::fs::read_to_string(&path).unwrap();
    assert_eq!(text.lines().count(), 1);
    let entry: serde_json::Value = serde_json::from_str(text.lines().next().unwrap()).unwrap();
    assert_eq!(entry["prompt"], "the prompt\nwith two lines");
    assert_eq!(entry["turn"], process.turn_ids()[0].as_str());
}

#[gpui::test]
async fn a_failed_start_fails_the_request_and_backs_off(cx: &mut TestAppContext) {
    let rig = Rig::new(config(), found(), cx);
    rig.host.fail_spawns(true);
    assert!(rig.ask(1, "a", cx).await.is_err());
    assert_eq!(rig.host.spawned(), 0);
    rig.host.fail_spawns(false);
    let task = rig.ask(1, "b", cx);
    assert_eq!(rig.timer.pending(), vec![BACKOFF[0]]);
    rig.timer.fire(BACKOFF[0]);
    cx.run_until_parked();
    assert_eq!(rig.host.spawned(), 1);
    rig.host.last().reply_last(0.01);
    cx.run_until_parked();
    assert!(task.await.is_ok());
}

impl Rig {
    fn open(&self, cx: &mut TestAppContext) {
        cx.update(|cx| self.session.diagram_opened(cx));
        cx.run_until_parked();
    }

    fn close(&self, cx: &mut TestAppContext) {
        self.session.diagram_closed();
        cx.run_until_parked();
    }
}

#[gpui::test]
async fn a_diagram_opening_starts_the_process_before_any_request(cx: &mut TestAppContext) {
    let rig = Rig::new(config(), found(), cx);
    rig.open(cx);
    assert_eq!(rig.host.spawned(), 1, "warm before the first request");
    let process = rig.host.last();
    assert!(
        process
            .spec
            .args
            .windows(2)
            .any(|pair| pair == ["--model", "claude-haiku-5-5"])
    );
    assert!(process.turn_ids().is_empty());
    assert!(rig.timer.pending().is_empty(), "no shutdown while open");

    let task = rig.ask(1, "a", cx);
    assert_eq!(
        rig.host.spawned(),
        1,
        "the first turn uses the warm process"
    );
    process.reply_last(0.01);
    cx.run_until_parked();
    assert!(task.await.is_ok());
    assert!(
        rig.timer.pending().is_empty(),
        "an open diagram keeps the process"
    );
    assert!(process.alive());
}

#[gpui::test]
async fn the_idle_shutdown_counts_from_the_last_diagram_closing(cx: &mut TestAppContext) {
    let rig = Rig::new(config(), found(), cx);
    rig.open(cx);
    rig.open(cx);
    assert_eq!(rig.host.spawned(), 1);
    assert_eq!(rig.session.open_diagrams(), 2);
    let process = rig.host.last();

    rig.close(cx);
    assert!(rig.timer.pending().is_empty(), "one diagram is still open");
    rig.close(cx);
    assert_eq!(rig.timer.pending(), vec![IDLE_SHUTDOWN]);

    // Opening again before the shutdown keeps the same process.
    rig.open(cx);
    assert!(rig.timer.pending().is_empty());
    assert_eq!(rig.host.spawned(), 1);
    assert!(process.alive());

    rig.close(cx);
    assert_eq!(rig.timer.fire(IDLE_SHUTDOWN), 1);
    cx.run_until_parked();
    assert!(!process.alive());
    assert_eq!(rig.host.spawned(), 1);
}

#[gpui::test]
async fn opening_without_a_login_or_over_the_cap_starts_nothing(cx: &mut TestAppContext) {
    let gate: Gate = Rc::new(|_| Err(gate_from(None, None, "claude").unwrap_err()));
    let rig = Rig::new(config(), gate, cx);
    rig.open(cx);
    assert_eq!(rig.host.spawned(), 0);
    assert!(cx.update(|cx| suggest_status(cx)).login_missing);

    let rig = Rig::new(
        SessionConfig {
            call_cap: 0,
            ..config()
        },
        found(),
        cx,
    );
    rig.open(cx);
    assert_eq!(rig.host.spawned(), 0);
}
