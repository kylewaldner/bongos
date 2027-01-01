//! Tests of `github: show evidence` over a fake source in a test window.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use bongos_hosted::alert_needs::{HeldTask, HeldView};
use bongos_hosted::github_words::AUTHORITY_REFUSAL;
use bongos_hosted_model::note::HostedRun;
use gpui::{App, BorrowAppContext as _, Entity, Task, TestAppContext, VisualTestContext};
use project::Project;
use settings::SettingsStore;
use theme::LoadThemes;
use workspace::{AppState, MultiWorkspace, Workspace};

use crate::actions::{OpenedResults, hosted_target_among};
use crate::evidence::{
    EVIDENCE_TITLE, EvidenceSource, Source, evidence_for, no_run_text, not_found_text,
};
use crate::held_picker::{confirm_row, open_rows};
use crate::release::NONE_HALTED;
use crate::render::REFUSAL_TITLE;

const RECORD: &str = "reason = \"out of time\"\nevents = [\"started\", \"timed out\"]\n";

struct Fake {
    local: bool,
    held: HeldView,
    record: Result<Option<String>, String>,
    reads: AtomicUsize,
    evidence_reads: Mutex<Vec<String>>,
}

impl Fake {
    fn new(held: HeldView, record: Result<Option<String>, String>) -> Arc<Self> {
        Arc::new(Self {
            local: false,
            held,
            record,
            reads: AtomicUsize::new(0),
            evidence_reads: Mutex::new(Vec::new()),
        })
    }

    fn reads(&self) -> usize {
        self.reads.load(Ordering::SeqCst)
    }

    fn evidence_reads(&self) -> Vec<String> {
        self.evidence_reads.lock().unwrap().clone()
    }
}

impl EvidenceSource for Fake {
    fn local_authority(&self) -> bool {
        self.local
    }

    fn held_read(&self) -> Result<HeldView, String> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        Ok(self.held.clone())
    }

    fn evidence(&self, run: String, _: &mut App) -> Task<Result<Option<String>, String>> {
        self.evidence_reads.lock().unwrap().push(run);
        Task::ready(self.record.clone())
    }
}

fn held(task: &str, run: Option<&str>, held_by: Option<&str>) -> HeldTask {
    HeldTask {
        task: task.to_string(),
        note: None,
        run: run.map(|run| HostedRun {
            run_id: run.to_string(),
            attempt: 1,
            url: String::new(),
        }),
        reason: None,
        halted_at: None,
        held_by: held_by.map(str::to_string),
        person_fix: false,
        fix_unseen: false,
        released: None,
        retry: None,
    }
}

fn two_held() -> HeldView {
    let mut view = HeldView::default();
    view.held.tasks = vec![
        held("t-a", Some("run-7"), None),
        held("t-b", Some("run-8"), Some("fix-1")),
    ];
    view
}

async fn window(cx: &mut TestAppContext) -> (Entity<Workspace>, &mut VisualTestContext) {
    let app_state = cx.update(AppState::test);
    cx.update(|cx| {
        let store = SettingsStore::new(cx, &settings::default_settings());
        cx.set_global(store);
        release_channel::init(semver::Version::new(0, 0, 0), cx);
        <bongos_project_repo::GithubLanesSettings as settings::Settings>::register(cx);
        theme_settings::init(LoadThemes::JustBase, cx);
        editor::init(cx);
    });
    set_enabled(cx, true);
    let project = Project::test(app_state.fs.clone(), [], cx).await;
    let window = cx.add_window(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let workspace = window
        .read_with(cx, |multi, _| multi.workspace().clone())
        .unwrap();
    let cx = VisualTestContext::from_window(window.into(), cx).into_mut();
    cx.run_until_parked();
    (workspace, cx)
}

fn set_enabled(cx: &mut TestAppContext, enabled: bool) {
    cx.update(|cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.github_lanes.get_or_insert_default().enabled = Some(enabled);
            });
        });
    });
}

fn start(
    fake: Arc<Fake>,
    run: Option<&str>,
    workspace: &Entity<Workspace>,
    cx: &mut VisualTestContext,
) {
    let targets: Vec<(String, Source)> = vec![("alpha".to_string(), fake as Source)];
    let run = run.map(str::to_string);
    workspace.update_in(cx, |workspace, window, cx| {
        let target = hosted_target_among(
            targets,
            |source: &Source| source.local_authority(),
            workspace,
            window,
            cx,
        );
        if let Some(target) = target {
            evidence_for(target, run, window, cx);
        }
    });
    cx.run_until_parked();
}

fn opened(cx: &mut VisualTestContext) -> Vec<(String, String)> {
    cx.update(|_, cx| {
        cx.try_global::<OpenedResults>()
            .map(|results| results.0.clone())
            .unwrap_or_default()
    })
}

fn pick(index: usize, workspace: &Entity<Workspace>, cx: &mut VisualTestContext) {
    let workspace = workspace.clone();
    assert!(cx.update(|window, cx| confirm_row(&workspace, index, window, cx)));
    cx.run_until_parked();
}

#[gpui::test]
async fn evidence_found_is_shown_in_full(cx: &mut TestAppContext) {
    let (workspace, cx) = window(cx).await;
    let fake = Fake::new(two_held(), Ok(Some(RECORD.to_string())));
    start(fake.clone(), None, &workspace, cx);
    let rows = workspace
        .read_with(cx, |workspace, cx| open_rows(workspace, cx))
        .expect("the list is open");
    assert!(
        rows.iter().all(|row| row.pickable),
        "reading changes nothing"
    );
    pick(0, &workspace, cx);
    assert_eq!(fake.evidence_reads(), ["run-7"]);
    assert_eq!(
        opened(cx),
        [(EVIDENCE_TITLE.to_string(), RECORD.to_string())]
    );
}

#[gpui::test]
async fn evidence_not_found_says_none_is_recorded(cx: &mut TestAppContext) {
    let (workspace, cx) = window(cx).await;
    let fake = Fake::new(two_held(), Ok(None));
    start(fake.clone(), None, &workspace, cx);
    pick(1, &workspace, cx);
    assert_eq!(fake.evidence_reads(), ["run-8"], "a task a fix holds too");
    assert_eq!(
        opened(cx),
        [(
            EVIDENCE_TITLE.to_string(),
            format!("{}\n", not_found_text("run-8"))
        )]
    );
}

#[gpui::test]
async fn evidence_of_a_named_run_reads_it_without_a_list(cx: &mut TestAppContext) {
    let (workspace, cx) = window(cx).await;
    let fake = Fake::new(HeldView::default(), Ok(Some(RECORD.to_string())));
    start(fake.clone(), Some("run-9"), &workspace, cx);
    assert_eq!(fake.reads(), 0, "no halted read for a named run");
    assert_eq!(fake.evidence_reads(), ["run-9"]);
    assert_eq!(
        opened(cx),
        [(EVIDENCE_TITLE.to_string(), RECORD.to_string())]
    );
}

#[gpui::test]
async fn evidence_with_none_halted_says_so(cx: &mut TestAppContext) {
    let (workspace, cx) = window(cx).await;
    let fake = Fake::new(HeldView::default(), Ok(None));
    start(fake.clone(), None, &workspace, cx);
    assert_eq!(
        opened(cx),
        [(EVIDENCE_TITLE.to_string(), format!("{NONE_HALTED}\n"))]
    );
    assert!(fake.evidence_reads().is_empty());
}

#[gpui::test]
async fn evidence_of_a_task_with_no_run_says_so(cx: &mut TestAppContext) {
    let (workspace, cx) = window(cx).await;
    let mut view = HeldView::default();
    view.held.tasks = vec![held("t-a", None, None)];
    let fake = Fake::new(view, Ok(None));
    start(fake.clone(), None, &workspace, cx);
    pick(0, &workspace, cx);
    assert_eq!(
        opened(cx),
        [(
            EVIDENCE_TITLE.to_string(),
            format!("{}\n", no_run_text("t-a"))
        )]
    );
    assert!(fake.evidence_reads().is_empty());
}

#[gpui::test]
async fn evidence_under_local_authority_refuses_before_any_read(cx: &mut TestAppContext) {
    let (workspace, cx) = window(cx).await;
    let fake = Arc::new(Fake {
        local: true,
        ..Arc::into_inner(Fake::new(two_held(), Ok(Some(RECORD.to_string())))).unwrap()
    });
    start(fake.clone(), Some("run-7"), &workspace, cx);
    assert_eq!(
        opened(cx),
        [(REFUSAL_TITLE.to_string(), format!("{AUTHORITY_REFUSAL}\n"))]
    );
    assert_eq!(fake.reads(), 0);
    assert!(fake.evidence_reads().is_empty(), "nothing was read");
}

#[gpui::test]
async fn evidence_read_error_is_shown_unchanged(cx: &mut TestAppContext) {
    let (workspace, cx) = window(cx).await;
    let fake = Fake::new(HeldView::default(), Err("the remote did not answer".into()));
    start(fake, Some("run-7"), &workspace, cx);
    assert_eq!(
        opened(cx),
        [(
            EVIDENCE_TITLE.to_string(),
            "the remote did not answer\n".to_string()
        )]
    );
}
