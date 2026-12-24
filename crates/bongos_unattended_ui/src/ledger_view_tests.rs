//! The Ledger view in a test window: its tabs read from a project's state (a reader's, as a client
//! window has, or a writer's), its keys send the commands of the `wait` and `decision` host
//! commands. Real SQLite, each project in its own `TempDir`; the clock is injected and the commands
//! are recorded by the source, so nothing here depends on the time of day.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use anyhow::Result;
use bongos_project_repo::{Git, Location, ProjectRepo, StateHandle, StateStore, StateWriter};
use bongos_unattended::UnattendedRunsSettings;
use bongos_unattended::participant::ProbeTarget;
use bongos_unattended::test_support::{
    NOBODY, PROJECT, SESSION, decision, ledger_writer, run_id, work, world,
};
use bongos_unattended::waiting::replace_waiting;
use bongos_unattended_model::decisions::{
    DECISIONS_NAMESPACE, Decision, DecisionStatus, decision_key,
};
use bongos_unattended_model::ledger::{
    ExtraSample, FreeSpace, JobOutcome, JobRow, LEDGER_NAMESPACE, Row, SampleRow, StepKind,
    StepOutcome, StepRow,
};
use bongos_unattended_model::waiting::{
    GROUP_ENVIRONMENT, GROUP_WORK, GROUP_YOU, WaitingKind, WaitingRow,
};
use bongos_work_model::commands::Context as WorkContext;
use bongos_workflow_model::record::Tokens;
use bongos_workflow_model::{NodeKey, PrereqCleared};
use chrono::{DateTime, Utc};
use gpui::{
    AppContext as _, BorrowAppContext as _, Entity, Focusable as _, Task, TestAppContext,
    VisualTestContext,
};
use project::Project;
use settings::{Settings as _, SettingsStore};
use tempfile::TempDir;
use workspace::{AppState, MultiWorkspace, Workspace};

use crate::ledger_view::{
    Asker, LedgerSource, LedgerView, LedgerViewCommand, StoreLedger, Tab, ledger_view,
    show_ledger_view, wait_text,
};
use crate::wait_command::WaitCommand;

fn at(text: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(text)
        .unwrap()
        .with_timezone(&Utc)
}

fn now() -> DateTime<Utc> {
    at("2026-12-01T12:00:00Z")
}

fn clock() -> Rc<dyn Fn() -> DateTime<Utc>> {
    Rc::new(now)
}

fn location(temp: &TempDir) -> Location {
    let folder = temp.path().join("project");
    std::fs::create_dir_all(folder.join("state")).unwrap();
    Location {
        id: PROJECT.to_string(),
        repository: folder.join("repository"),
        working_copies: folder.join("working-copies"),
        files: folder.join("files"),
        state: folder.join("state"),
        folder,
        remote: None,
        converted_from: None,
    }
}

/// What a key sent.
#[derive(Debug, Clone, PartialEq)]
enum Sent {
    Wait(WaitCommand),
    Accept { id: String },
    Overturn { id: String, option: String },
}

type WaitHook = Box<dyn Fn(&WaitCommand) -> Result<String>>;
type SentLog = Rc<RefCell<Vec<Sent>>>;

/// A store source whose writes are recorded, and answered by `on_wait` for the `wait` commands.
struct Recording {
    inner: StoreLedger,
    sent: SentLog,
    on_wait: Option<WaitHook>,
    /// When the remote's cache was last fetched, for a source under a remote authority that is
    /// unreachable; `None` for a local one.
    cache_from: std::cell::Cell<Option<u64>>,
}

impl Recording {
    fn new(repo: ProjectRepo) -> (Rc<Self>, SentLog) {
        Self::hooked(repo, None)
    }

    fn hooked(repo: ProjectRepo, on_wait: Option<WaitHook>) -> (Rc<Self>, SentLog) {
        let sent = Rc::new(RefCell::new(Vec::new()));
        let source = Rc::new(Self {
            inner: StoreLedger::new(repo),
            sent: sent.clone(),
            on_wait,
            cache_from: std::cell::Cell::new(None),
        });
        (source, sent)
    }
}

impl LedgerSource for Recording {
    fn project(&self) -> String {
        self.inner.project()
    }
    fn source_note(&self, now: u64, _cx: &gpui::App) -> Option<String> {
        let at = self.cache_from.get()?;
        bongos_project_repo_model::authority::source_note(
            &bongos_project_repo_model::authority::Provenance::Cache { at: Some(at) },
            Some(Some(at)),
            now,
        )
    }
    fn jobs(&self, cx: &gpui::App) -> Result<Vec<JobRow>> {
        self.inner.jobs(cx)
    }
    fn steps(&self, run: &str, cx: &gpui::App) -> Result<Vec<StepRow>> {
        self.inner.steps(run, cx)
    }
    fn waiting(&self, cx: &gpui::App) -> Result<Vec<WaitingRow>> {
        self.inner.waiting(cx)
    }
    fn decisions(&self, cx: &gpui::App) -> Result<Vec<Decision>> {
        self.inner.decisions(cx)
    }
    fn samples(&self, cx: &gpui::App) -> Result<Vec<SampleRow>> {
        self.inner.samples(cx)
    }
    fn send_wait(&self, command: &WaitCommand, _cx: &mut gpui::App) -> Task<Result<String>> {
        self.sent.borrow_mut().push(Sent::Wait(command.clone()));
        Task::ready(match &self.on_wait {
            Some(hook) => hook(command),
            None => Ok("sent".to_string()),
        })
    }
    fn accept(&self, id: &str, _ctx: &WorkContext, _cx: &mut gpui::App) -> Task<Result<String>> {
        self.sent
            .borrow_mut()
            .push(Sent::Accept { id: id.to_string() });
        Task::ready(Ok("accepted".to_string()))
    }
    fn overturn(
        &self,
        id: &str,
        option: String,
        _ctx: WorkContext,
        _cx: &mut gpui::App,
    ) -> Task<Result<String>> {
        self.sent.borrow_mut().push(Sent::Overturn {
            id: id.to_string(),
            option,
        });
        Task::ready(Ok("overturned".to_string()))
    }
}

async fn workspace_window(cx: &mut TestAppContext) -> (Entity<Workspace>, &mut VisualTestContext) {
    let app_state = cx.update(|cx| {
        let app_state = AppState::test(cx);
        let store = SettingsStore::new(cx, &settings::default_settings());
        cx.set_global(store);
        UnattendedRunsSettings::register(cx);
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.unattended_runs.get_or_insert_default().enabled = Some(true);
            });
        });
        app_state
    });
    let project = Project::test(app_state.fs.clone(), [], cx).await;
    let window = cx.add_window(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let workspace = window
        .read_with(cx, |multi, _| multi.workspace().clone())
        .unwrap();
    let cx = VisualTestContext::from_window(window.into(), cx).into_mut();
    (workspace, cx)
}

/// Opens a view of `source` on the fixed clock, answering the prompt for text with `answer`.
fn open(
    source: Rc<dyn LedgerSource>,
    answer: Option<&'static str>,
    workspace: &Entity<Workspace>,
    cx: &mut VisualTestContext,
) -> Entity<LedgerView> {
    workspace.update_in(cx, |workspace, window, cx| {
        let view = cx.new(|cx| {
            let mut view = LedgerView::with_clock(source, clock(), cx);
            if let Some(answer) = answer {
                // As the workspace's prompt does, the text comes after the key's handler.
                let asker: Asker = Rc::new(move |_title, then, window, cx| {
                    window.defer(cx, move |window, cx| then(answer.to_string(), window, cx))
                });
                view.set_asker(asker);
            }
            view
        });
        workspace.add_item_to_active_pane(Box::new(view.clone()), None, true, window, cx);
        view
    })
}

fn put_row(writer: &StateWriter, row: Row) {
    writer
        .transact(|tx| tx.kv(LEDGER_NAMESPACE).put(&row.key(), row.to_value()?))
        .unwrap();
}

fn job(run: &str, started: &str, outcome: JobOutcome) -> JobRow {
    JobRow {
        run: run.to_string(),
        lane: None,
        workflow: "ship".to_string(),
        task: "task-1".to_string(),
        subject: "task:task-1".to_string(),
        goal: format!("goal of {run}"),
        work_kind: None,
        started: started.to_string(),
        ended: None,
        unattended: None,
        outcome,
        failure: None,
        cost_usd: 0.0,
        turns: 0,
        tokens: Tokens::default(),
        minutes_active: 0.0,
        minutes_waiting: 0.0,
        prs: Vec::new(),
        heals: None,
        tier_max: None,
        model: None,
        verified: None,
        test_mode: false,
        system: String::new(),
        runs_on: String::new(),
        bongos_version: String::new(),
        run_url: String::new(),
    }
}

fn step(run: &str, key: &str, kind: StepKind, outcome: StepOutcome, detail: &str) -> StepRow {
    StepRow {
        run: run.to_string(),
        key: key.to_string(),
        try_number: 1,
        node: key.to_string(),
        kind,
        runner: None,
        tier: None,
        model: None,
        effort: None,
        rule: None,
        cost_usd: 0.0,
        turns: 0,
        tokens: Tokens::default(),
        seconds: 0.0,
        resumed: None,
        session_lost: false,
        outcome,
        detail: detail.to_string(),
        gate_not_asked: false,
    }
}

fn put_decision(writer: &StateWriter, decision: &Decision) {
    let value = toml::Value::try_from(decision).unwrap();
    writer
        .transact(|tx| {
            tx.kv(DECISIONS_NAMESPACE)
                .put(&decision_key(&decision.id), value)
        })
        .unwrap();
}

const JOB_A: &str = "0190aaaa-0000-7000-8000-00000000000a";
const JOB_B: &str = "0190aaaa-0000-7000-8000-00000000000b";

/// A project's writer with two jobs (the first with a judge and a probe step), the waiting rows of
/// a lane's environment wait and of a judge-halted run, three decisions and some samples.
fn seed(writer: &StateWriter) {
    put_row(
        writer,
        Row::Job(job(JOB_A, "2026-12-01T10:00:00Z", JobOutcome::Halted)),
    );
    put_row(
        writer,
        Row::Job(job(JOB_B, "2026-12-01T11:00:00Z", JobOutcome::Running)),
    );
    for row in [
        step(
            JOB_A,
            "build#1",
            StepKind::Agent,
            StepOutcome::Succeeded,
            "",
        ),
        step(
            JOB_A,
            "judge",
            StepKind::Judge,
            StepOutcome::Failed,
            "tests are missing",
        ),
        step(
            JOB_A,
            "probe",
            StepKind::Probe,
            StepOutcome::Waiting,
            "limit not reset",
        ),
    ] {
        put_row(writer, Row::Step(row));
    }
    let rows = vec![
        WaitingRow::environment(
            "lane:build-1",
            "wait",
            WaitingKind::Lane,
            "lane build-1: drive /mnt/x is not mounted".to_string(),
            "2026-12-01T11:30:00Z",
            Some("2026-12-01T12:05:00Z".to_string()),
            false,
        ),
        WaitingRow::for_you(
            JOB_A,
            "judge-halt",
            WaitingKind::JudgeHalt,
            "Waiting on you: the judge halted the run".to_string(),
            "",
        ),
        WaitingRow::for_you(
            JOB_B,
            "attention",
            WaitingKind::Attention,
            "Waiting on you: which parser should it use?".to_string(),
            "2026-12-01T11:45:00Z",
        ),
    ];
    replace_waiting(writer, &rows).unwrap();
    let mut accepted = decision("d2", at("2026-12-01T11:00:00Z"));
    accepted.status = DecisionStatus::Accepted {
        by: "ana".to_string(),
        at: "2026-12-01T11:30:00Z".to_string(),
    };
    put_decision(writer, &decision("d1", at("2026-12-01T10:00:00Z")));
    put_decision(writer, &accepted);
    put_decision(writer, &decision("d3", at("2026-12-01T09:00:00Z")));
    let sample = |time: &str, load: f64, extra: bool| SampleRow {
        at: time.to_string(),
        load1: load,
        mem_available: 1 << 30,
        mem_pressure: 40.0,
        swap_used: 0,
        free: vec![FreeSpace {
            location: "/data".to_string(),
            bytes: 5_000,
        }],
        io_read: 0,
        io_write: 0,
        extra: if extra {
            vec![ExtraSample {
                name: "queue".to_string(),
                value: "7".to_string(),
            }]
        } else {
            Vec::new()
        },
    };
    for row in [
        sample("2026-12-01T09:00:00Z", 9.0, false),
        sample("2026-12-01T11:10:00Z", 1.0, false),
        sample("2026-12-01T11:40:00Z", 2.0, false),
        sample("2026-12-01T11:55:00Z", 3.0, true),
    ] {
        put_row(writer, Row::Sample(row));
    }
}

/// A repo whose state is a reader of `location`'s, as a client window has.
fn client_repo(location: &Location) -> ProjectRepo {
    let reader = StateStore::open_reader(location).unwrap();
    ProjectRepo::new(location.clone(), Git::at(PathBuf::from("git")))
        .with_state(StateHandle::Reader(Arc::new(reader)))
}

fn texts(view: &Entity<LedgerView>, cx: &mut VisualTestContext) -> Vec<String> {
    view.read_with(cx, |view, _| view.line_texts())
}

/// The lines under the heading `group`, up to the next heading.
fn group(view: &Entity<LedgerView>, group: &str, cx: &mut VisualTestContext) -> Vec<String> {
    let lines = texts(view, cx);
    let Some(start) = lines.iter().position(|line| line == group) else {
        return Vec::new();
    };
    lines[start + 1..]
        .iter()
        .take_while(|line| line.starts_with("  "))
        .cloned()
        .collect()
}

fn contains(lines: &[String], text: &str) -> bool {
    lines.iter().any(|line| line.contains(text))
}

struct Fixture {
    _root: TempDir,
    _writer: Arc<StateWriter>,
    location: Location,
}

fn fixture() -> Fixture {
    let root = TempDir::new().unwrap();
    let location = location(&root);
    let writer = ledger_writer(&location);
    seed(&writer);
    Fixture {
        _root: root,
        _writer: writer,
        location,
    }
}

// A client window (a state reader, no writer, no engine) shows the jobs before any event; `enter`
// expands a job to its steps, the judge's and the probe's included, and again collapses it.
#[gpui::test]
async fn a_client_window_renders_the_jobs_and_expands_their_steps(cx: &mut TestAppContext) {
    let fixture = fixture();
    let repo = client_repo(&fixture.location);
    let (workspace, cx) = workspace_window(cx).await;
    let source = Rc::new(StoreLedger::new(repo));
    let view = workspace.update_in(cx, |workspace, window, cx| {
        show_ledger_view(source, workspace, window, cx)
    });
    let lines = texts(&view, cx);
    assert_eq!(lines.len(), 2, "{lines:?}");
    // Newest first.
    assert!(
        lines[0].contains("0190aaaa") && lines[0].contains("running"),
        "{lines:?}"
    );
    assert!(
        lines[1].contains("halted") && lines[1].contains("goal of"),
        "{lines:?}"
    );

    view.update(cx, |view, cx| {
        assert!(view.point_at_text("halted", cx));
        view.open(cx);
    });
    let lines = texts(&view, cx);
    assert_eq!(lines.len(), 5, "{lines:?}");
    assert!(contains(&lines, "build#1 try 1"));
    assert!(contains(
        &lines,
        "judge try 1  Judge  Failed  tests are missing"
    ));
    assert!(contains(&lines, "probe try 1  Probe  Waiting"));

    view.update(cx, |view, cx| view.open(cx));
    assert_eq!(texts(&view, cx).len(), 2);
}

// A test-mode job shows with a "test" mark; an ordinary job does not.
#[gpui::test]
async fn a_test_mode_job_shows_with_a_test_mark(cx: &mut TestAppContext) {
    let fixture = fixture();
    let mut test_job = job(
        "0190cccc-0000-7000-8000-000000000003",
        "2026-12-01T12:00:00Z",
        JobOutcome::Running,
    );
    test_job.test_mode = true;
    put_row(&fixture._writer, Row::Job(test_job));
    let repo = client_repo(&fixture.location);
    let (workspace, cx) = workspace_window(cx).await;
    let source = Rc::new(StoreLedger::new(repo));
    let view = workspace.update_in(cx, |workspace, window, cx| {
        show_ledger_view(source, workspace, window, cx)
    });
    let lines = texts(&view, cx);
    assert_eq!(lines.len(), 3, "{lines:?}");
    // Newest first: the test job, then the two ordinary ones.
    assert!(
        lines[0].contains("0190cccc") && lines[0].contains("[test]"),
        "{lines:?}"
    );
    assert!(
        !lines[1].contains("test") && !lines[2].contains("test"),
        "{lines:?}"
    );
}

// A lane's environment wait and a judge-halted run show on the Waits tab, read from the rows the
// writer kept; the lane row shows its age, next check and the key to press.
#[gpui::test]
async fn the_waits_tab_lists_a_lane_wait_and_a_judge_halted_run(cx: &mut TestAppContext) {
    let fixture = fixture();
    let (workspace, cx) = workspace_window(cx).await;
    let (source, _) = Recording::new(client_repo(&fixture.location));
    let view = open(source, None, &workspace, cx);
    view.update(cx, |view, cx| view.show_tab(Tab::Waits, cx));

    let environment = group(&view, GROUP_ENVIRONMENT, cx);
    assert_eq!(environment.len(), 1, "{environment:?}");
    assert!(environment[0].contains("lane build-1: drive /mnt/x is not mounted"));
    assert!(environment[0].contains("waiting 30 min"), "{environment:?}");
    assert!(
        environment[0].contains("next check in 5 min"),
        "{environment:?}"
    );
    assert!(environment[0].contains("e: probe now"), "{environment:?}");

    let you = group(&view, GROUP_YOU, cx);
    assert!(contains(&you, "the judge halted the run"), "{you:?}");
    assert!(contains(&you, "which parser should it use?"), "{you:?}");
    assert!(group(&view, GROUP_WORK, cx).is_empty());
}

// `e` rechecks the lane at point through the `wait` command; the point on a judge halt is refused.
#[gpui::test]
async fn e_probes_the_environment_wait_at_point(cx: &mut TestAppContext) {
    let fixture = fixture();
    let (workspace, cx) = workspace_window(cx).await;
    let (source, sent) = Recording::new(client_repo(&fixture.location));
    let view = open(source, None, &workspace, cx);
    view.update(cx, |view, cx| {
        view.show_tab(Tab::Waits, cx);
        view.point_at_text("drive /mnt/x", cx);
        view.probe_now(cx);
    });
    assert_eq!(
        *sent.borrow(),
        [Sent::Wait(WaitCommand::ProbeNow {
            target: ProbeTarget::Lane("build-1".to_string())
        })]
    );
    sent.borrow_mut().clear();
    view.update(cx, |view, cx| {
        view.point_at_text("the judge halted", cx);
        view.probe_now(cx);
        assert_eq!(view.message(), Some("this wait is not on the environment"));
    });
    assert!(sent.borrow().is_empty());
}

// `a` on a question sends the answer the person typed; on a judge halt it takes the run on; an
// empty answer is refused and sends nothing.
#[gpui::test]
async fn a_answers_a_question_and_passes_a_judge_halt(cx: &mut TestAppContext) {
    let fixture = fixture();
    let (workspace, cx) = workspace_window(cx).await;
    let (source, sent) = Recording::new(client_repo(&fixture.location));
    let view = open(source, Some("use the old parser"), &workspace, cx);
    view.update_in(cx, |view, window, cx| {
        view.show_tab(Tab::Waits, cx);
        assert!(view.point_at_text("which parser", cx));
        view.answer(window, cx);
    });
    cx.run_until_parked();
    let sent_now = sent.borrow().clone();
    let [
        Sent::Wait(WaitCommand::Answer {
            run,
            key,
            text,
            person,
        }),
    ] = sent_now.as_slice()
    else {
        panic!("{sent_now:?}");
    };
    assert_eq!(run, JOB_B);
    assert_eq!(*key, None, "the row key `attention` is not a step");
    assert_eq!(text, "use the old parser");
    assert!(person.is_some());

    sent.borrow_mut().clear();
    view.update_in(cx, |view, window, cx| {
        view.point_at_text("the judge halted", cx);
        view.answer(window, cx);
    });
    cx.run_until_parked();
    let sent_now = sent.borrow().clone();
    let [Sent::Wait(WaitCommand::PassJudge { run, .. })] = sent_now.as_slice() else {
        panic!("{sent_now:?}");
    };
    assert_eq!(run, JOB_A);

    sent.borrow_mut().clear();
    let row = view.read_with(cx, |view, _| {
        match view.point_line().unwrap().target.clone() {
            Some(crate::ledger_view::Target::Wait(row)) => *row,
            other => panic!("{other:?}"),
        }
    });
    view.update(cx, |view, cx| {
        let ctx = WorkContext::at_keyboard(bongos_work_model::PersonAtKeyboard::for_test());
        view.answered(&row, "   ", ctx, cx);
        assert_eq!(view.message(), Some("say what the answer is"));
    });
    assert!(sent.borrow().is_empty());
}

// A step parked on a prerequisite that cannot arrive shows under "Waiting on work" with the text of
// the run's attention; `a` sends `Unblock` with the person's text, which clears the wait and resumes
// the step's session told that text.
#[gpui::test]
async fn a_prerequisite_wait_shows_under_work_and_a_resumes_the_step(cx: &mut TestAppContext) {
    let world = world(cx);
    world.park(1, NOBODY);
    world.reevaluate(cx);
    let rows = cx.update(|cx| world.runs().waiting_list(PROJECT, cx));
    replace_waiting(&world.state, &rows).unwrap();

    let repo = ProjectRepo::new(location(&world.temp), Git::at(PathBuf::from("git")))
        .with_state(StateHandle::Writer(world.state.clone()));
    let fake = world.fake.clone();
    let hook: WaitHook = Box::new(move |command| {
        let WaitCommand::Unblock {
            run,
            key,
            text,
            person,
        } = command
        else {
            anyhow::bail!("unexpected {command:?}");
        };
        let key: NodeKey = key.clone().unwrap().parse().unwrap();
        let text = text.clone().unwrap();
        fake.runtime
            .borrow_mut()
            .clear_prereq_wait_by(
                run,
                &key,
                PrereqCleared::Person {
                    by: person.clone().unwrap(),
                    answer: text.clone(),
                },
                &text,
            )
            .map_err(|error| anyhow::anyhow!("{error}"))?;
        Ok("Answered the prerequisite wait".to_string())
    });
    let (source, sent) = Recording::hooked(repo, Some(hook));
    let (workspace, cx) = workspace_window(cx).await;
    let view = open(
        source,
        Some("use the parser in the old module"),
        &workspace,
        cx,
    );
    view.update(cx, |view, cx| view.show_tab(Tab::Waits, cx));

    let work_rows = group(&view, GROUP_WORK, cx);
    assert_eq!(work_rows.len(), 1, "{work_rows:?}");
    assert!(work_rows[0].contains("cannot arrive"), "{work_rows:?}");
    assert!(
        work_rows[0].contains("a: say how to go on"),
        "{work_rows:?}"
    );

    view.update_in(cx, |view, window, cx| {
        assert!(view.point_at_text("cannot arrive", cx));
        view.answer(window, cx);
    });
    cx.run_until_parked();
    let sent_now = sent.borrow().clone();
    let [Sent::Wait(WaitCommand::Unblock { run, key, text, .. })] = sent_now.as_slice() else {
        panic!("{sent_now:?}");
    };
    assert_eq!(*run, run_id(1));
    assert_eq!(key.as_deref(), Some(work().to_string().as_str()));
    assert_eq!(text.as_deref(), Some("use the parser in the old module"));

    world.settle();
    assert_eq!(
        world.resumes(),
        vec![(work(), None), (work(), Some(SESSION.to_string()))]
    );
    assert!(world.state(1).ended.is_some());
}

// `y` accepts the pending decision at point and `Y` overturns the one at point with the first other
// option; pending decisions come first, then the reviewed ones; a reviewed one is not accepted again.
#[gpui::test]
async fn y_accepts_and_shift_y_overturns_the_decision_at_point(cx: &mut TestAppContext) {
    let fixture = fixture();
    let (workspace, cx) = workspace_window(cx).await;
    let (source, sent) = Recording::new(client_repo(&fixture.location));
    let view = open(source, None, &workspace, cx);
    view.update(cx, |view, cx| view.show_tab(Tab::Decisions, cx));
    let lines = texts(&view, cx);
    let order: Vec<&str> = lines
        .iter()
        .map(|line| line.split_whitespace().nth(1).unwrap())
        .collect();
    assert_eq!(order, ["d1", "d3", "d2"], "{lines:?}");
    assert!(lines[2].contains("accepted by ana"));

    view.update_in(cx, |view, window, cx| {
        assert!(view.point_at_text("d3", cx));
        view.accept(window, cx);
        view.overturn(window, cx);
        view.point_at_text("d2", cx);
        view.accept(window, cx);
        assert_eq!(view.message(), Some("Decision d2 was already reviewed"));
    });
    cx.run_until_parked();
    assert_eq!(
        *sent.borrow(),
        [
            Sent::Accept {
                id: "d3".to_string()
            },
            Sent::Overturn {
                id: "d3".to_string(),
                option: "postgres".to_string()
            },
        ]
    );
    // `enter` expands a decision to its options and why.
    view.update(cx, |view, cx| {
        view.point_at_text("d1", cx);
        view.open(cx);
    });
    let lines = texts(&view, cx);
    assert!(contains(&lines, "options: postgres, sqlite"), "{lines:?}");
    assert!(contains(&lines, "why: fewer moving parts"), "{lines:?}");
}

// The Samples tab shows the latest value of each source and a sparkline of the last hour at the
// injected `now` (the sample of three hours before is not drawn).
#[gpui::test]
async fn the_samples_tab_shows_the_latest_value_and_a_sparkline_of_the_last_hour(
    cx: &mut TestAppContext,
) {
    let fixture = fixture();
    let (workspace, cx) = workspace_window(cx).await;
    let (source, _) = Recording::new(client_repo(&fixture.location));
    let view = open(source, None, &workspace, cx);
    view.update(cx, |view, cx| view.show_tab(Tab::Samples, cx));
    let lines = texts(&view, cx);
    let load = lines.iter().find(|line| line.starts_with("load")).unwrap();
    assert!(load.contains("3.00"), "{load}");
    // Five-minute cells from 11:00: 1.0 at 11:10, 2.0 at 11:40 and 3.0 at 11:55.
    assert!(load.contains("  ▁     ▅  █"), "{load}");
    assert!(contains(&lines, "free /data  5000"), "{lines:?}");
    let queue = lines.iter().find(|line| line.starts_with("queue")).unwrap();
    assert!(queue.contains("  7  "), "{queue}");
}

// `tab` and `backtab` cycle the four tabs, through the actions of the key context.
#[gpui::test]
async fn tab_and_backtab_cycle_the_tabs(cx: &mut TestAppContext) {
    let fixture = fixture();
    let (workspace, cx) = workspace_window(cx).await;
    let (source, _) = Recording::new(client_repo(&fixture.location));
    let view = open(source, None, &workspace, cx);
    view.update_in(cx, |view, window, cx| {
        window.focus(&view.focus_handle(cx), cx)
    });
    let tab = |cx: &mut VisualTestContext| view.read_with(cx, |view, _| view.tab());
    assert_eq!(tab(cx), Tab::Jobs);
    for expected in [Tab::Waits, Tab::Decisions, Tab::Samples, Tab::Jobs] {
        cx.dispatch_action(ledger_view::NextTab);
        assert_eq!(tab(cx), expected);
    }
    cx.dispatch_action(ledger_view::PreviousTab);
    assert_eq!(tab(cx), Tab::Samples);
}

// `enter` on a wait that has a run asks the workspace to open it.
#[gpui::test]
async fn enter_on_a_wait_with_a_run_opens_it(cx: &mut TestAppContext) {
    let fixture = fixture();
    let (workspace, cx) = workspace_window(cx).await;
    let (source, _) = Recording::new(client_repo(&fixture.location));
    let view = open(source, None, &workspace, cx);
    let seen = Rc::new(RefCell::new(Vec::new()));
    let sink = seen.clone();
    cx.update(|_, cx| {
        cx.subscribe(&view, move |_, command: &LedgerViewCommand, _| {
            sink.borrow_mut().push(command.clone())
        })
        .detach();
    });
    view.update(cx, |view, cx| {
        view.show_tab(Tab::Waits, cx);
        view.point_at_text("which parser", cx);
        view.open(cx);
    });
    assert_eq!(
        *seen.borrow(),
        [LedgerViewCommand::OpenRun {
            run: JOB_B.to_string()
        }]
    );
}

#[gpui::test]
async fn a_ledger_tab_reports_ledger_mode(cx: &mut TestAppContext) {
    let fixture = fixture();
    let (workspace, cx) = workspace_window(cx).await;
    let (source, _) = Recording::new(client_repo(&fixture.location));
    let view = open(source, None, &workspace, cx);
    let mode = cx.read(|cx| {
        workspace::item::ItemHandle::major_mode(&view, cx)
            .as_str()
            .to_string()
    });
    assert_eq!(mode, "ledger-mode");
}

#[gpui::test]
async fn an_unreachable_remote_is_worded_on_the_ledger_and_local_adds_nothing(
    cx: &mut TestAppContext,
) {
    let fixture = fixture();
    let (workspace, cx) = workspace_window(cx).await;

    let (local, _) = Recording::new(client_repo(&fixture.location));
    let view = open(local, None, &workspace, cx);
    view.read_with(cx, |view, _| assert_eq!(view.source_note(), None));

    let (remote, _) = Recording::new(client_repo(&fixture.location));
    remote.cache_from.set(Some(now().timestamp() as u64 - 180));
    let view = open(remote, None, &workspace, cx);
    view.read_with(cx, |view, _| {
        assert_eq!(
            view.source_note(),
            Some("remote unreachable, showing cache from 3m ago")
        );
    });
}

// The Waits tab shows the arrival and the chain when the graph has them, and nothing more with
// the graph off.
#[test]
fn the_tab_row_shows_the_arrival_and_the_chain_only_when_the_graph_has_them() {
    let now = chrono::DateTime::from_timestamp(1_700_000_000, 0).unwrap();
    let mut row = WaitingRow::for_you("r1", "work#1", WaitingKind::Prerequisite, "text".into(), "");
    let plain = wait_text(&row, now);
    assert!(!plain.contains("arrival"), "{plain}");
    row.arrival = Some("will arrive: next the grammar".to_string());
    row.chain = Some("the parser waits for the grammar".to_string());
    let shown = wait_text(&row, now);
    assert!(
        shown.contains("(will arrive: next the grammar; the parser waits for the grammar)"),
        "{shown}"
    );
}

// A job of another engine shows its system and its run link; a local job shows neither.
#[test]
fn a_job_of_another_engine_shows_its_system_and_run_link() {
    let mut other = job(
        "0190dddd-0000-7000-8000-000000000004",
        "2026-12-01T12:00:00Z",
        JobOutcome::Running,
    );
    other.system = "github".to_string();
    other.run_url = "https://example.test/runs/9".to_string();
    let text = crate::ledger_view::job_text(&other, false);
    assert!(text.contains("system github"), "{text}");
    assert!(text.ends_with("https://example.test/runs/9"), "{text}");

    other.system = bongos_unattended_model::ledger::LOCAL_SYSTEM.to_string();
    other.run_url.clear();
    let text = crate::ledger_view::job_text(&other, false);
    assert!(!text.contains("system"), "{text}");
}
