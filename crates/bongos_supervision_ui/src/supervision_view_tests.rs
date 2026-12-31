//! The Supervision view in a test window, over a source that holds its rows in memory: its
//! sections, its keys and the commands that open it. Every time is injected, nothing sleeps and
//! each test writes only into its own `TempDir`.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

use anyhow::Result;
use bongos_lanes::{DispatcherPhase, LaneStatus, LanesStatus};
use bongos_lanes_model::{LaneId, LaneState};
use bongos_supervision_model::compat::{DECLARATION_FILE, Kind, Mark};
use bongos_supervision_model::heal::{HealLogRow, KeptCopy};
use bongos_supervision_model::roll::{
    CanaryRow, CanaryState, ChangeRow, LaneCommit, SetBy, StopRow, StopState,
};
use bongos_supervision_model::router::{AlertState, WakeMode};
use bongos_unattended_model::waiting::{WaitingKind, WaitingRow};
use bongos_work_model::Author;
use bongos_work_model::commands::Context as WorkContext;
use futures::channel::mpsc;
use gpui::{
    AppContext as _, BorrowAppContext as _, Entity, Task, TestAppContext, VisualTestContext,
};
use project::Project;
use serde_json::{Value, json};
use settings::{Settings as _, SettingsStore};
use tempfile::TempDir;
use workspace::{AppState, MultiWorkspace, Workspace};

use crate::heal_command::HealCommand;
use crate::supervision_commands::{action_types, heal_log_text, parse_watch_add, toggled_wake};
use crate::supervision_view::{
    ADD_COMPATIBILITY, Section, SupervisionView, SupervisionViewCommand, Target,
};
use bongos_supervision::SupervisionSettings;
use bongos_supervision::declaration_edit::FileEdit;
use bongos_supervision::heal::hand_off::OpenDecision;
use bongos_supervision::sections::{OpenTarget, SectionsInput};
use bongos_supervision::supervision_rows::SupervisionRows;
use bongos_supervision::supervision_source::{
    SupervisionSource, declared_watchers, lane_counts, write_hand_off,
};
use bongos_supervision::test_support::{T0, active, alert, input};
use bongos_supervision_model::estimate::{Estimate, EstimateSource};
use bongos_supervision_model::snapshot::{
    AreaWait, Attention, Hold, HoldLevel, Lifecycle, Owner, OwnerState, Run, Snapshot, Timestamp,
};
use bongos_supervision_model::stuck::StuckAction;

/// What a key sent to the writer or wrote.
#[derive(Debug, Clone, PartialEq)]
enum Sent {
    Command(HealCommand),
    Agree,
    Edit { path: String, name: String },
}

type Log = Rc<RefCell<Vec<Sent>>>;

struct FakeSource {
    input: SectionsInput,
    state_dir: PathBuf,
    decisions: Vec<OpenDecision>,
    files: Vec<(&'static str, &'static str)>,
    sent: Log,
    snapshot: Option<Snapshot>,
}

impl FakeSource {
    fn new(input: SectionsInput, state_dir: PathBuf) -> (Rc<Self>, Log) {
        Self::with_snapshot(input, state_dir, None, Vec::new())
    }

    /// A source whose watch snapshot is `snapshot` and whose definitions hold `files`.
    fn with_snapshot(
        input: SectionsInput,
        state_dir: PathBuf,
        snapshot: Option<Snapshot>,
        files: Vec<(&'static str, &'static str)>,
    ) -> (Rc<Self>, Log) {
        let sent = Log::default();
        let source = Rc::new(Self {
            snapshot,
            input,
            state_dir,
            decisions: vec![OpenDecision {
                id: "d1".into(),
                summary: "keep the cache (took yes)".into(),
            }],
            files,
            sent: sent.clone(),
        });
        (source, sent)
    }
}

impl SupervisionSource for FakeSource {
    fn project(&self) -> String {
        "p1".into()
    }
    fn state_dir(&self) -> Option<PathBuf> {
        Some(self.state_dir.clone())
    }
    fn input(&self, now: Timestamp, _cx: &gpui::App) -> Result<SectionsInput> {
        Ok(SectionsInput {
            now,
            ..self.input.clone()
        })
    }
    fn decisions(&self, _cx: &gpui::App) -> Result<Vec<OpenDecision>> {
        Ok(self.decisions.clone())
    }
    fn definition_text(&self, relative: &str) -> Option<String> {
        self.files
            .iter()
            .find(|(path, _)| *path == relative)
            .map(|(_, text)| text.to_string())
    }
    fn change_text(&self, commit: &str) -> Result<String> {
        Ok(format!("diff of {commit}"))
    }
    fn heal_diff(&self, row: &HealLogRow) -> String {
        format!("diff of {}", row.commit.clone().unwrap_or_default())
    }
    fn send(&self, command: &HealCommand, _cx: &mut gpui::App) -> Task<Result<Value>> {
        self.sent.borrow_mut().push(Sent::Command(command.clone()));
        Task::ready(Ok(json!({ "message": "sent" })))
    }
    fn agree(&self, _ctx: WorkContext, _cx: &mut gpui::App) -> Task<Result<String>> {
        self.sent.borrow_mut().push(Sent::Agree);
        Task::ready(Ok("agreed".into()))
    }
    fn write_edit(
        &self,
        edit: FileEdit,
        name: String,
        _author: Author,
        _cx: &mut gpui::App,
    ) -> Task<Result<PathBuf>> {
        self.sent.borrow_mut().push(Sent::Edit {
            path: edit.path.clone(),
            name,
        });
        Task::ready(Ok(PathBuf::from("/copy/definitions").join(edit.path)))
    }
    fn watch_snapshot(&self) -> Option<Snapshot> {
        self.snapshot.clone()
    }
    fn changes(&self) -> Option<mpsc::UnboundedReceiver<bongos_project_repo::StateEvent>> {
        None
    }
}

fn change(seq: u64, commit: &str, kind: Kind) -> ChangeRow {
    ChangeRow {
        seq,
        commit: commit.into(),
        change_id: format!("c{seq}"),
        subject: format!("change {seq}"),
        kind,
        mark: Mark::Safe,
        reason: String::new(),
        set_by: SetBy::default(),
        landed_at: T0,
        files: Vec::new(),
    }
}

/// Rows with something in every section and wake mode `jobs`.
fn rows() -> SupervisionRows {
    let mut rows = SupervisionRows::default();
    rows.wake = Some(WakeMode::Jobs);
    rows.alerts
        .push(alert(1, "stall", "run r1 is stalled", AlertState::Woke));
    rows.alerts
        .push(alert(2, "halt", "run r2 halted", AlertState::Shown));
    rows.active.insert("build".into(), active("build"));
    rows.log.push((
        1,
        HealLogRow {
            at: T0,
            run: "run-1".into(),
            workflow: "build".into(),
            key: "boom".into(),
            action: "retry".into(),
            outcome: "landed".into(),
            commit: Some("abc123".into()),
            cause: "a bad prompt".into(),
            class: "definition".into(),
            cost_usd: 0.25,
            ..HealLogRow::default()
        },
    ));
    rows.kept.push(KeptCopy {
        heal_id: "heal-x".into(),
        working_copy: "heal-x-copy".into(),
        workflow: "build".into(),
        run: "run-1".into(),
        why: "past its wall time".into(),
        at: T0,
    });
    rows.changes = vec![change(1, "aaa", Kind::Live), change(2, "bbb", Kind::Marked)];
    rows.stops.push(StopRow {
        seq: 2,
        commit: "bbb".into(),
        reason: "changes the dispatcher".into(),
        state: StopState::Asked,
        asked_at: T0,
        hand_started: Vec::new(),
        restart: None,
        note: String::new(),
    });
    rows
}

fn enable(cx: &mut TestAppContext) {
    cx.update(|cx| {
        SupervisionSettings::register(cx);
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.supervision.get_or_insert_default().enabled = Some(true);
            });
        });
    });
}

async fn workspace_window(cx: &mut TestAppContext) -> (Entity<Workspace>, &mut VisualTestContext) {
    let app_state = cx.update(|cx| {
        let app_state = AppState::test(cx);
        let store = SettingsStore::new(cx, &settings::default_settings());
        cx.set_global(store);
        app_state
    });
    enable(cx);
    let project = Project::test(app_state.fs.clone(), [], cx).await;
    let window = cx.add_window(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let workspace = window
        .read_with(cx, |multi, _| multi.workspace().clone())
        .unwrap();
    let cx = VisualTestContext::from_window(window.into(), cx).into_mut();
    (workspace, cx)
}

fn open(
    source: Rc<dyn SupervisionSource>,
    workspace: &Entity<Workspace>,
    cx: &mut VisualTestContext,
) -> Entity<SupervisionView> {
    workspace.update_in(cx, |workspace, window, cx| {
        let view = cx.new(|cx| SupervisionView::with_clock(source, Rc::new(|| T0), cx));
        workspace.add_item_to_active_pane(Box::new(view.clone()), None, true, window, cx);
        view
    })
}

fn commands(
    view: &Entity<SupervisionView>,
    cx: &mut VisualTestContext,
) -> Rc<RefCell<Vec<SupervisionViewCommand>>> {
    let seen = Rc::new(RefCell::new(Vec::new()));
    let log = seen.clone();
    cx.update(|_, cx| {
        cx.subscribe(view, move |_, command: &SupervisionViewCommand, _| {
            log.borrow_mut().push(command.clone())
        })
        .detach()
    });
    seen
}

#[gpui::test]
async fn the_view_opens_from_the_rows_with_every_section_and_a_header_naming_the_wake_mode(
    cx: &mut TestAppContext,
) {
    let temp = TempDir::new().unwrap();
    let (source, _) = FakeSource::new(input(rows()), temp.path().to_path_buf());
    let (workspace, cx) = workspace_window(cx).await;
    let view = open(source, &workspace, cx);
    view.read_with(cx, |view, _| {
        let texts = view.line_texts();
        assert!(view.error().is_none(), "{:?}", view.error());
        assert!(texts[0].contains("wake: jobs"), "{}", texts[0]);
        assert!(texts[0].contains("healing: on"), "{}", texts[0]);
        assert!(texts[0].contains("2 running"), "{}", texts[0]);
        assert_eq!(texts[1], "ledger: show");
        for section in Section::ALL {
            assert!(
                texts.iter().any(|text| text == section.title()),
                "{} is shown",
                section.title()
            );
        }
        assert!(texts.iter().any(|text| text.contains("run r1 is stalled")));
        assert!(
            texts
                .iter()
                .any(|text| text.contains("a bad prompt") || text.contains("landed"))
        );
        assert!(texts.iter().any(|text| text.contains("heal-x-copy")));
        assert!(
            texts
                .iter()
                .any(|text| text.contains("changes the dispatcher")
                    && text.contains("y: Stop and restart"))
        );
        assert!(texts.iter().any(|text| text.starts_with("heal heal-build")));
        // No declaration in the project: the view offers one.
        assert!(texts.iter().any(|text| text == ADD_COMPATIBILITY));
    });
}

#[gpui::test]
async fn watch_list_shows_the_eleven_shipped_watchers_with_the_last_report_time(
    cx: &mut TestAppContext,
) {
    let temp = TempDir::new().unwrap();
    let (source, _) = FakeSource::new(input(rows()), temp.path().to_path_buf());
    let (workspace, cx) = workspace_window(cx).await;
    let view = open(source, &workspace, cx);
    view.update(cx, |view, cx| view.show_section(Section::Watchers, cx));
    view.read_with(cx, |view, _| {
        let rows: Vec<&str> = view
            .lines()
            .iter()
            .filter(|line| line.section == Some(Section::Watchers) && line.target.is_some())
            .map(|line| line.text.as_str())
            .collect();
        assert_eq!(rows.len(), 11, "{rows:?}");
        let stall = rows.iter().find(|row| row.starts_with("stall")).unwrap();
        assert!(stall.contains("last report 2027-"), "{stall}");
        assert!(stall.contains("run r1 is stalled"), "{stall}");
        let halt = rows.iter().find(|row| row.starts_with("halt")).unwrap();
        assert!(halt.contains("last report"), "{halt}");
        assert!(
            rows.iter()
                .any(|row| row.starts_with("heartbeat") && row.contains("no report yet"))
        );
        let point = view.point_line().unwrap();
        assert_eq!(point.section, Some(Section::Watchers));
    });
}

#[gpui::test]
async fn enter_opens_the_row_and_y_agrees_only_on_an_ask(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let (source, sent) = FakeSource::new(input(rows()), temp.path().to_path_buf());
    let (workspace, cx) = workspace_window(cx).await;
    let view = open(source, &workspace, cx);
    let seen = commands(&view, cx);

    // `y` on the ledger link agrees to nothing.
    view.update_in(cx, |view, window, cx| view.stop_and_restart(window, cx));
    assert!(sent.borrow().is_empty());
    assert!(view.read_with(cx, |view, _| view.message().unwrap().contains("ask")));

    // `RET` on the link opens the ledger; on a watcher, its declaration.
    view.update_in(cx, |view, window, cx| view.open(window, cx));
    view.update(cx, |view, cx| view.show_section(Section::Watchers, cx));
    view.update(cx, |view, cx| {
        assert!(view.point_at_text("stall", cx));
    });
    view.update_in(cx, |view, window, cx| view.open(window, cx));
    // On an alert of a project target, its text; on the ask, its reason.
    view.update(cx, |view, cx| {
        assert!(view.point_at_text("halt: run r2 halted", cx));
    });
    view.update_in(cx, |view, window, cx| view.open(window, cx));
    {
        let seen = seen.borrow();
        assert_eq!(seen[0], SupervisionViewCommand::ShowLedger);
        assert!(matches!(
            &seen[1],
            SupervisionViewCommand::ShowText { title, text }
                if title == "Watcher stall" && !text.is_empty()
        ));
        assert!(matches!(
            &seen[2],
            SupervisionViewCommand::ShowText { title, .. } if title.starts_with("Alert")
        ));
    }

    view.update(cx, |view, cx| {
        assert!(view.point_at_text("changes the dispatcher", cx));
    });
    view.update_in(cx, |view, window, cx| view.stop_and_restart(window, cx));
    cx.run_until_parked();
    assert_eq!(*sent.borrow(), vec![Sent::Agree]);
    assert!(view.read_with(cx, |view, _| view.message() == Some("agreed")));
    view.update_in(cx, |view, window, cx| view.open(window, cx));
    assert!(matches!(
        seen.borrow().last(),
        Some(SupervisionViewCommand::ShowText { text, .. }) if text.contains("Stop and restart")
    ));
}

#[gpui::test]
async fn tab_and_backtab_move_between_sections(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let (source, _) = FakeSource::new(input(rows()), temp.path().to_path_buf());
    let (workspace, cx) = workspace_window(cx).await;
    let view = open(source, &workspace, cx);
    let section = |view: &Entity<SupervisionView>, cx: &mut VisualTestContext| {
        view.read_with(cx, |view, _| {
            view.point_line().and_then(|line| line.section)
        })
    };
    view.update(cx, |view, cx| view.show_section(Section::Watchers, cx));
    view.update(cx, |view, cx| view.next_section(cx));
    assert_eq!(section(&view, cx), Some(Section::Alerts));
    view.update(cx, |view, cx| view.next_section(cx));
    assert_eq!(section(&view, cx), Some(Section::HealLog));
    view.update(cx, |view, cx| view.previous_section(cx));
    view.update(cx, |view, cx| view.previous_section(cx));
    assert_eq!(section(&view, cx), Some(Section::Watchers));
    view.update(cx, |view, cx| view.previous_section(cx));
    assert_eq!(section(&view, cx), Some(Section::Asks));
}

#[gpui::test]
async fn a_missing_compatibility_declaration_is_offered_and_written_into_a_working_copy(
    cx: &mut TestAppContext,
) {
    let temp = TempDir::new().unwrap();
    let (source, sent) = FakeSource::new(input(rows()), temp.path().to_path_buf());
    let (workspace, cx) = workspace_window(cx).await;
    let view = open(source, &workspace, cx);
    let seen = commands(&view, cx);
    view.update(cx, |view, cx| {
        assert!(view.point_at_text(ADD_COMPATIBILITY, cx));
    });
    assert_eq!(
        view.read_with(cx, |view, _| view.point_line().unwrap().target.clone()),
        Some(Target::AddCompatibility)
    );
    view.update_in(cx, |view, window, cx| view.open(window, cx));
    cx.run_until_parked();
    assert_eq!(
        *sent.borrow(),
        vec![Sent::Edit {
            path: DECLARATION_FILE.into(),
            name: "compatibility-declaration".into()
        }]
    );
    assert_eq!(
        seen.borrow().last(),
        Some(&SupervisionViewCommand::OpenFile(PathBuf::from(
            "/copy/definitions/supervision/compatibility.toml"
        )))
    );

    // With a declaration there is no such row.
    let temp = TempDir::new().unwrap();
    let (mut source, _) = FakeSource::new(input(rows()), temp.path().to_path_buf());
    Rc::get_mut(&mut source)
        .unwrap()
        .files
        .push((DECLARATION_FILE, "live = []\n"));
    let other = open(source, &workspace, cx);
    other.read_with(cx, |view, _| {
        assert!(
            !view
                .line_texts()
                .iter()
                .any(|text| text == ADD_COMPATIBILITY)
        );
    });
}

#[gpui::test]
fn the_hand_off_writes_the_wake_mode_the_open_decisions_and_the_heals_in_progress(
    cx: &mut TestAppContext,
) {
    let temp = TempDir::new().unwrap();
    let (source, _) = FakeSource::new(input(rows()), temp.path().to_path_buf());
    let path = cx
        .update(|cx| write_hand_off(source.as_ref(), T0, cx))
        .unwrap();
    assert!(path.starts_with(temp.path().join("supervision")));
    assert!(
        path.file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("hand-off-")
    );
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(text.contains("Wake mode: jobs"), "{text}");
    assert!(text.contains("d1: keep the cache"), "{text}");
    assert!(text.contains("heal-build: run run-1, key boom"), "{text}");
    assert!(text.contains("changes the dispatcher"), "{text}");
}

#[gpui::test]
fn the_commands_are_in_the_palette_only_while_supervision_is_on(cx: &mut TestAppContext) {
    use command_palette_hooks::CommandPaletteFilter;
    use gpui::Action;

    fn hidden(cx: &gpui::App) -> Vec<bool> {
        let filter = CommandPaletteFilter::try_global(cx).expect("the filter is set");
        let commands: Vec<Box<dyn Action>> = vec![
            Box::new(crate::supervision_commands::Show),
            Box::new(crate::supervision_commands::HandOff),
            Box::new(crate::supervision_commands::ShowLog),
            Box::new(crate::supervision_commands::Promote),
            Box::new(crate::supervision_commands::Add),
            Box::new(crate::supervision_commands::List),
            Box::new(crate::supervision_commands::Stop),
            Box::new(crate::supervision_commands::WakeMode),
            Box::new(crate::supervision_commands::ToggleMute),
        ];
        assert_eq!(commands.len(), action_types().len());
        commands
            .iter()
            .map(|command| filter.is_hidden(command.as_ref()))
            .collect()
    }

    cx.update(|cx| {
        let store = SettingsStore::new(cx, &settings::default_settings());
        cx.set_global(store);
        command_palette_hooks::init(cx);
        bongos_supervision::init(cx);
        crate::init_palette(cx);
    });
    for (enabled, hidden_now) in [(false, true), (true, false)] {
        cx.update(|cx| {
            cx.update_global::<SettingsStore, _>(|store, cx| {
                store.update_user_settings(cx, |content| {
                    content.supervision.get_or_insert_default().enabled = Some(enabled);
                });
            });
        });
        cx.update(|cx| assert_eq!(hidden(cx), vec![hidden_now; 9]));
    }
}

#[gpui::test]
async fn the_actions_say_supervision_is_off_without_opening_anything(cx: &mut TestAppContext) {
    let (workspace, cx) = workspace_window(cx).await;
    cx.update(|_, cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.supervision.get_or_insert_default().enabled = Some(false);
            });
        });
        assert!(!crate::supervision_commands::enabled(cx));
    });
    cx.dispatch_action(crate::supervision_commands::Show);
    cx.run_until_parked();
    workspace.read_with(cx, |workspace, cx| {
        assert!(
            workspace
                .items_of_type::<SupervisionView>(cx)
                .next()
                .is_none()
        );
    });
}

#[test]
fn a_heal_log_block_has_the_time_the_run_the_class_the_cause_the_cost_and_the_diff() {
    let log = rows().log;
    let text = heal_log_text(&log, &|row| {
        format!("diff of {}", row.commit.clone().unwrap())
    });
    for expected in [
        "## Heal 1",
        "time: 2027-",
        "run: run-1",
        "class: definition",
        "key: boom",
        "cause: a bad prompt",
        "action: retry",
        "cost: $0.25",
        "diff:\ndiff of abc123",
    ] {
        assert!(text.contains(expected), "{expected}: {text}");
    }
    assert_eq!(heal_log_text(&[], &|_| String::new()), "No heals yet\n");
}

#[test]
fn watch_add_reads_a_built_in_or_a_name_and_a_script() {
    assert_eq!(parse_watch_add("stall").unwrap().0, "stall");
    let (name, _) = parse_watch_add("mine watchers/mine.sh").unwrap();
    assert_eq!(name, "mine");
    assert!(parse_watch_add("").is_err());
    assert!(parse_watch_add("a b c").is_err());
}

#[test]
fn the_wake_mode_toggles_between_alerts_and_jobs() {
    assert_eq!(toggled_wake(WakeMode::Alerts), WakeMode::Jobs);
    assert_eq!(toggled_wake(WakeMode::Jobs), WakeMode::Alerts);
    assert_eq!(toggled_wake(WakeMode::Never), WakeMode::Alerts);
}

#[test]
fn declared_watchers_come_from_the_project_files_and_a_bad_one_is_failed() {
    let files = [
        (
            "watchers/mine.toml".to_string(),
            "program = \"watchers/mine.sh\"\nwatches = \"project\"\nseverity = \"alert\"\nto = \"person\"\n"
                .to_string(),
        ),
        ("watchers/stall.toml".to_string(), "enabled = false\n".to_string()),
        ("watchers/broken.toml".to_string(), "nonsense = 1\n".to_string()),
        ("watchers/mine.sh".to_string(), "#!/bin/sh\n".to_string()),
    ]
    .into_iter()
    .collect();
    let declared = declared_watchers(&files);
    assert_eq!(declared.len(), 3);
    let find = |name: &str| declared.iter().find(|d| d.name == name).unwrap();
    assert!(find("mine").script && find("mine").failed.is_none());
    assert!(!find("stall").enabled);
    assert!(find("broken").failed.is_some());
}

#[test]
fn lanes_are_counted_by_what_they_wait_on() {
    let lane = |kind: &str, state: LaneState, asked: Option<&str>| LaneStatus {
        id: LaneId {
            kind: kind.into(),
            index: 1,
        },
        state,
        reason: None,
        task: None,
        pause_requested: false,
        stop_requested: false,
        asked: asked.map(str::to_string),
        job: None,
        jobs_done: 0,
        runs_on: None,
    };
    let status = LanesStatus {
        phase: Some(DispatcherPhase::Running),
        table_commit: None,
        table_wait: None,
        lanes: vec![
            lane("build", LaneState::Running, None),
            lane("test", LaneState::Waiting, None),
            lane("docs", LaneState::Waiting, Some("which one?")),
            lane("lint", LaneState::Stopped, None),
            lane("idle", LaneState::Idle, None),
        ],
    };
    let waits = vec![WaitingRow::environment(
        "lane:test-1",
        "wait",
        WaitingKind::Lane,
        "drive is not mounted".to_string(),
        "2026-12-01T11:30:00Z",
        None,
        false,
    )];
    let counts = lane_counts(&status, &waits);
    assert_eq!(
        (
            counts.running,
            counts.waiting_on_environment,
            counts.waiting_on_you,
            counts.stopped
        ),
        (1, 1, 1, 1)
    );
}

#[test]
fn every_row_of_the_sections_names_what_enter_opens() {
    let sections = bongos_supervision::sections::SupervisionSections::build(&input(rows()));
    let lines = crate::supervision_view::lines_of(&sections, false);
    for line in &lines {
        if let Some(Target::Open(target)) = &line.target {
            assert!(
                !matches!(target, OpenTarget::Ledger) || line.text == "ledger: show",
                "{}",
                line.text
            );
        }
    }
    assert!(
        lines
            .iter()
            .any(|line| matches!(line.target, Some(Target::Open(OpenTarget::Ask { seq: 2 }))))
    );
}

const MIN: i64 = 60_000;

/// A snapshot with a halted `t-a` holding the area `editor` for `t-b`, and `t-c` held at a gate
/// keeping the pool `gpu` for `r9`.
fn stuck_snapshot() -> Snapshot {
    let run = |id: &str, lane: &str, lifecycle, attention| Run {
        id: id.into(),
        workflow: "ship".into(),
        lane: lane.into(),
        lifecycle,
        attention,
        ..Run::default()
    };
    Snapshot {
        at: T0,
        owners: vec![
            Owner {
                task: "t-a".into(),
                lane: "l1".into(),
                state: OwnerState::Halted,
                since: T0 - 300 * MIN,
            },
            Owner {
                task: "t-c".into(),
                lane: "l2".into(),
                state: OwnerState::Active,
                since: T0 - 300 * MIN,
            },
        ],
        runs: vec![
            run("r1", "l1", Lifecycle::Halted, Attention::Failure),
            run("r2", "l2", Lifecycle::Running, Attention::Waiting),
        ],
        area_waits: vec![AreaWait {
            task: "t-b".into(),
            tag: "editor".into(),
            with: "t-a".into(),
            where_: "l3".into(),
        }],
        holds: vec![Hold {
            pool: "gpu".into(),
            holder: "r2".into(),
            level: HoldLevel::Job,
            since: T0 - 200 * MIN,
            waiters: vec!["r9".into()],
        }],
        ..Snapshot::default()
    }
}

fn stuck_alert(seq: u64, key: &str) -> (String, bongos_supervision_model::router::AlertRow) {
    let (row_key, mut row) = alert(seq, "stuck-holder", "t holds something", AlertState::Woke);
    row.line.key = key.into();
    (row_key, row)
}

fn stuck_rows() -> SupervisionRows {
    let mut rows = SupervisionRows::default();
    rows.alerts.push(stuck_alert(1, "stuck:t-a:editor"));
    rows.alerts.push(stuck_alert(2, "stuck:t-c:gpu"));
    rows.alerts.push(stuck_alert(3, "stuck:t-z:gone"));
    rows
}

fn offer_at(
    view: &Entity<SupervisionView>,
    key: &str,
    seen: &Rc<RefCell<Vec<SupervisionViewCommand>>>,
    cx: &mut VisualTestContext,
) -> Option<Vec<StuckAction>> {
    seen.borrow_mut().clear();
    // The alert text of every row is the same; each row is found by its position in the list.
    let index = view.read_with(cx, |view, _| {
        view.sections()
            .unwrap()
            .alerts
            .iter()
            .position(|alert| alert.key.ends_with(key))
    });
    let index = index.expect("the alert row");
    view.update(cx, |view, cx| {
        view.show_section(Section::Alerts, cx);
        for _ in 0..index {
            view.move_point_for_test(1, cx);
        }
    });
    view.update_in(cx, |view, window, cx| view.open(window, cx));
    seen.borrow().iter().find_map(|command| match command {
        SupervisionViewCommand::Offer { choices, .. } => Some(choices.clone()),
        _ => None,
    })
}

#[gpui::test]
async fn ret_on_a_stuck_holder_row_offers_that_lines_actions(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let (source, sent) = FakeSource::with_snapshot(
        input(stuck_rows()),
        temp.path().to_path_buf(),
        Some(stuck_snapshot()),
        Vec::new(),
    );
    let (workspace, cx) = workspace_window(cx).await;
    let view = open(source, &workspace, cx);
    let seen = commands(&view, cx);

    // Newest first: seq 3 (nothing held now), 2 (pool), 1 (area).
    let pool = offer_at(&view, "2", &seen, cx).expect("an offer for the pool line");
    assert_eq!(
        pool,
        vec![
            StuckAction::PoolRelease { pool: "gpu".into() },
            StuckAction::WorkflowCancel { run: "r2".into() },
        ]
    );
    let area = offer_at(&view, "1", &seen, cx).expect("an offer for the area line");
    let names: Vec<&str> = area.iter().map(StuckAction::command).collect();
    assert_eq!(
        names,
        ["task: drop", "[[exempt]] in the lane table", "lanes: adopt"]
    );
    // A line that holds nothing now offers nothing and says so.
    assert!(offer_at(&view, "3", &seen, cx).is_none());
    assert!(view.read_with(cx, |view, _| view.message().unwrap().contains("no longer")));
    // Choosing nothing changed no state: the view sent nothing to the writer.
    assert!(sent.borrow().is_empty());
}

#[gpui::test]
async fn ret_on_another_alert_still_opens_it(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let (source, _) = FakeSource::new(input(rows()), temp.path().to_path_buf());
    let (workspace, cx) = workspace_window(cx).await;
    let view = open(source, &workspace, cx);
    let seen = commands(&view, cx);
    view.update(cx, |view, cx| view.show_section(Section::Alerts, cx));
    view.update_in(cx, |view, window, cx| view.open(window, cx));
    assert!(
        seen.borrow()
            .iter()
            .all(|command| !matches!(command, SupervisionViewCommand::Offer { .. }))
    );
    assert_eq!(seen.borrow().len(), 1);
}

#[gpui::test]
async fn a_chosen_action_runs_the_existing_command_or_the_lane_table_change(
    cx: &mut TestAppContext,
) {
    let temp = TempDir::new().unwrap();
    let (source, sent) = FakeSource::with_snapshot(
        input(stuck_rows()),
        temp.path().to_path_buf(),
        Some(stuck_snapshot()),
        vec![(
            "lanes/lanes.toml",
            "schema = 1\n\n[[kind]]\nname = \"build\"\n",
        )],
    );
    let (workspace, cx) = workspace_window(cx).await;
    let view = open(source, &workspace, cx);
    let seen = commands(&view, cx);

    for (choice, action, run) in [
        (
            StuckAction::TaskDrop { task: "t-a".into() },
            "task::Drop",
            None,
        ),
        (
            StuckAction::LanesAdopt { task: "t-a".into() },
            "lanes::Adopt",
            None,
        ),
        (
            StuckAction::PoolRelease { pool: "gpu".into() },
            "pool::Release",
            None,
        ),
        (
            StuckAction::WorkflowCancel { run: "r2".into() },
            "workflow::Cancel",
            Some("r2".to_string()),
        ),
    ] {
        seen.borrow_mut().clear();
        view.update_in(cx, |view, window, cx| view.choose(choice, window, cx));
        assert_eq!(
            *seen.borrow(),
            vec![SupervisionViewCommand::Dispatch { action, run }]
        );
    }
    // The commands run elsewhere, with their own confirmation: the view wrote nothing.
    assert!(sent.borrow().is_empty());

    // The lane-table change is written into a working copy, as a definition change to land.
    view.update_in(cx, |view, window, cx| {
        view.choose(
            StuckAction::Exempt {
                tag: "editor".into(),
                tasks: vec!["t-a".into(), "t-b".into()],
            },
            window,
            cx,
        )
    });
    cx.run_until_parked();
    assert_eq!(
        *sent.borrow(),
        vec![Sent::Edit {
            path: "lanes/lanes.toml".into(),
            name: "lane-table-exemption".into()
        }]
    );
}

#[gpui::test]
async fn the_exempt_change_needs_a_lane_table(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let (source, sent) = FakeSource::with_snapshot(
        input(stuck_rows()),
        temp.path().to_path_buf(),
        Some(stuck_snapshot()),
        Vec::new(),
    );
    let (workspace, cx) = workspace_window(cx).await;
    let view = open(source, &workspace, cx);
    view.update_in(cx, |view, window, cx| {
        view.choose(
            StuckAction::Exempt {
                tag: "editor".into(),
                tasks: vec!["t-a".into(), "t-b".into()],
            },
            window,
            cx,
        )
    });
    assert!(sent.borrow().is_empty());
    assert!(view.read_with(cx, |view, _| view.message().unwrap().contains("lane table")));
}

#[gpui::test]
async fn the_view_shows_each_estimate_with_the_age_of_its_row(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let mut rows = SupervisionRows::default();
    rows.estimates.push((
        "r1".into(),
        Estimate {
            estimate: 100 * MIN,
            margin: 50 * MIN,
            source: EstimateSource::History { n: 12 },
            at: T0 - 5 * MIN,
        },
    ));
    let (source, _) = FakeSource::new(input(rows), temp.path().to_path_buf());
    let (workspace, cx) = workspace_window(cx).await;
    let view = open(source, &workspace, cx);
    view.read_with(cx, |view, _| {
        let texts = view.line_texts();
        let text = texts
            .iter()
            .find(|text| text.starts_with("estimate run r1"))
            .expect("an estimate row");
        assert_eq!(
            text,
            "estimate run r1: 1 h 40 m plus 50 m from 12 earlier jobs, written 5 m ago"
        );
    });
}

#[gpui::test]
async fn workflow_roll_shows_each_lanes_commit_and_the_lanes_still_waiting(
    cx: &mut TestAppContext,
) {
    let temp = TempDir::new().unwrap();
    let mut rows = rows();
    for (lane, commit) in [("lane-a", "aaa"), ("lane-b", "bbb")] {
        rows.lane_commits.insert(
            lane.into(),
            LaneCommit {
                commit: commit.into(),
                run: format!("run-{lane}"),
                at: T0,
            },
        );
    }
    rows.changes[1].reason = "marked safe: wording".into();
    rows.changes[1].set_by = SetBy {
        kind: "person".into(),
        name: "kim".into(),
    };
    rows.changes[1].landed_at = T0 - 5 * 60_000;
    rows.canary = Some(CanaryRow {
        seq: 2,
        commit: "bbb".into(),
        lane: "lane-b".into(),
        passes: 1,
        state: CanaryState::Probing,
        note: String::new(),
    });
    // How long the waiting lane has waited is read against the clock the sections are built at.
    let at_t0 = bongos_supervision::sections::SupervisionSections::build(&SectionsInput {
        now: T0,
        ..input(rows.clone())
    });
    let waiting = crate::supervision_view::rolling_line(
        at_t0.rolling.iter().find(|row| row.seq == 2).unwrap(),
    );
    assert!(
        waiting.contains("waiting for a job boundary: lane-a for 5 m"),
        "{waiting}"
    );
    let (source, _) = FakeSource::new(input(rows), temp.path().to_path_buf());
    let (workspace, cx) = workspace_window(cx).await;
    let view = workspace.update_in(cx, |workspace, window, cx| {
        crate::roll_command::show_rolling(source, workspace, window, cx)
    });
    view.read_with(cx, |view, _| {
        let line = view
            .lines()
            .iter()
            .find(|line| line.section == Some(Section::Rolling) && line.text.contains("change 2"))
            .map(|line| line.text.clone())
            .expect("the rolling change is listed");
        assert!(line.contains("marked safe: wording"), "{line}");
        assert!(line.contains("set by person kim"), "{line}");
        assert!(line.contains("lane-a at aaa, lane-b at bbb"), "{line}");
        assert!(line.contains("running it: lane-b;"), "{line}");
        assert!(
            line.contains("waiting for a job boundary: lane-a for "),
            "{line}"
        );
        assert!(
            line.contains("canary: probing on lane-b (1 passes)"),
            "{line}"
        );
    });
}

#[gpui::test]
async fn supervision_dump_view_writes_the_views_rows_and_the_settings_page(
    cx: &mut TestAppContext,
) {
    let temp = TempDir::new().unwrap();
    let (source, _) = FakeSource::new(input(rows()), temp.path().to_path_buf());
    let (workspace, cx) = workspace_window(cx).await;
    let dumps = temp.path().join("dumps");
    cx.update(|_, cx| {
        cx.set_global(crate::supervision_dump::DumpDir(dumps.clone()));
    });
    workspace.update(cx, |workspace, _| {
        crate::supervision_dump::register(workspace)
    });
    let view = open(source, &workspace, cx);
    let lines = view.read_with(cx, |view, _| view.line_texts());

    cx.dispatch_action(crate::supervision_dump::DumpView);
    cx.run_until_parked();
    let text = std::fs::read_to_string(dumps.join(crate::supervision_dump::DUMP_VIEW_FILE))
        .expect("the view dump was written");
    assert_eq!(text.lines().next(), Some("view:"));
    for line in &lines {
        assert!(
            text.lines().any(|out| out.get(2..) == Some(line.as_str())),
            "{line} is in the dump:\n{text}"
        );
    }
    assert_eq!(
        text.lines().filter(|line| line.starts_with('>')).count(),
        1,
        "the row at point is marked:\n{text}"
    );
    assert!(text.contains("\nsettings (no project):\n"), "{text}");
    assert!(text.contains("  heal.max_per_job: 3 (default)\n"), "{text}");

    cx.dispatch_action(crate::supervision_dump::Dump);
    cx.run_until_parked();
    let text = std::fs::read_to_string(dumps.join(crate::supervision_dump::DUMP_FILE))
        .expect("the dump was written");
    assert!(
        text.starts_with("supervision: on\nheal: off\noverrun_cancel: off\n"),
        "{text}"
    );
    assert!(text.contains("writer: not registered\n"), "{text}");
    assert!(text.contains("  heal.max_per_job: 3 (default)\n"), "{text}");
}

#[gpui::test]
async fn a_supervision_tab_reports_supervision_mode(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let (workspace, cx) = workspace_window(cx).await;
    let (source, _) = FakeSource::new(input(rows()), temp.path().to_path_buf());
    let view = open(source, &workspace, cx);
    let mode = cx.read(|cx| {
        workspace::item::ItemHandle::major_mode(&view, cx)
            .as_str()
            .to_string()
    });
    assert_eq!(mode, "supervision-mode");
}
