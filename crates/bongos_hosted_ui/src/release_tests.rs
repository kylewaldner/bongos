//! Tests of `github: release task` over a fake source in a test window.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use bongos_hosted::alert_needs::{HeldTask, HeldView};
use bongos_hosted::github_words::AUTHORITY_REFUSAL;
use bongos_hosted_model::acted::{ActedBy, Actor};
use bongos_hosted_model::note::{EndClass, HostedNote};
use gpui::{App, BorrowAppContext as _, Entity, Task, TestAppContext, VisualTestContext};
use project::Project;
use settings::SettingsStore;
use std::sync::Mutex;
use theme::LoadThemes;
use workspace::{AppState, MultiWorkspace, Workspace};

use crate::actions::{LastToast, OFF_MESSAGE, OpenedResults, hosted_target_among};
use crate::held_picker::{confirm_row, open_rows};
use crate::release::{
    LastReasonAsk, NONE_HALTED, RELEASE_SENTENCE, RELEASE_TITLE, ReleaseSource, Source, release_for,
};
use crate::render::REFUSAL_TITLE;

/// The fixed clock of the fake source.
const NOW: u64 = 1_800_000_000;

pub(crate) struct Fake {
    local: bool,
    read: Result<HeldView, String>,
    answer: Result<String, String>,
    reads: AtomicUsize,
    releases: Mutex<Vec<(String, ActedBy)>>,
}

impl Fake {
    pub(crate) fn new(read: Result<HeldView, String>) -> Arc<Self> {
        Arc::new(Self {
            local: false,
            read,
            answer: Ok("task t-a is released; a lane takes it as any released task\n".into()),
            reads: AtomicUsize::new(0),
            releases: Mutex::new(Vec::new()),
        })
    }

    fn reads(&self) -> usize {
        self.reads.load(Ordering::SeqCst)
    }

    pub(crate) fn released(&self) -> Vec<(String, ActedBy)> {
        self.releases.lock().unwrap().clone()
    }
}

impl ReleaseSource for Fake {
    fn local_authority(&self) -> bool {
        self.local
    }

    fn held_read(&self) -> Result<HeldView, String> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        self.read.clone()
    }

    fn now(&self) -> u64 {
        NOW
    }

    fn release(&self, task: String, acted: ActedBy, _: &mut App) -> Task<Result<String, String>> {
        self.releases.lock().unwrap().push((task, acted));
        Task::ready(self.answer.clone())
    }
}

fn held(task: &str, held_by: Option<&str>) -> HeldTask {
    HeldTask {
        task: task.to_string(),
        note: Some(HostedNote {
            attempts: 2,
            class: EndClass::JobTimeLimit,
            tree: "tree".to_string(),
            cancels: 0,
            held_by: held_by.map(str::to_string),
            ending: None,
            limit_ends: 0,
            usage_ends: 0,
            give_backs: 0,
        }),
        run: None,
        reason: None,
        halted_at: None,
        held_by: held_by.map(str::to_string),
        person_fix: held_by.is_some(),
        fix_unseen: false,
        released: None,
        retry: None,
    }
}

/// Tasks `t-a` and `t-c` a person may release, `t-b` held by fix `fix-1`.
pub(crate) fn three_held() -> HeldView {
    let mut view = HeldView::default();
    view.held.tasks = vec![
        held("t-a", None),
        held("t-b", Some("fix-1")),
        held("t-c", None),
    ];
    view.evidence = vec![
        (
            "t-a".to_string(),
            vec![
                "reason: out of time".to_string(),
                "class: job-time-limit".to_string(),
            ],
        ),
        ("t-b".to_string(), Vec::new()),
        ("t-c".to_string(), Vec::new()),
    ];
    view
}

pub(crate) async fn window(cx: &mut TestAppContext) -> (Entity<Workspace>, &mut VisualTestContext) {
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
    targets: Vec<(&str, Arc<Fake>)>,
    given: Option<&str>,
    workspace: &Entity<Workspace>,
    cx: &mut VisualTestContext,
) {
    let targets: Vec<(String, Source)> = targets
        .into_iter()
        .map(|(name, fake)| (name.to_string(), fake as Source))
        .collect();
    let given = given.map(str::to_string);
    workspace.update_in(cx, |workspace, window, cx| {
        let target = hosted_target_among(
            targets,
            |source: &Source| source.local_authority(),
            workspace,
            window,
            cx,
        );
        if let Some(target) = target {
            release_for(target, given, window, cx);
        }
    });
    cx.run_until_parked();
}

pub(crate) fn opened(cx: &mut VisualTestContext) -> Vec<(String, String)> {
    cx.update(|_, cx| {
        cx.try_global::<OpenedResults>()
            .map(|results| results.0.clone())
            .unwrap_or_default()
    })
}

fn rows_shown(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> Option<Vec<String>> {
    workspace.read_with(cx, |workspace, cx| {
        open_rows(workspace, cx).map(|rows| rows.into_iter().map(|row| row.task).collect())
    })
}

fn confirm(index: usize, workspace: &Entity<Workspace>, cx: &mut VisualTestContext) {
    let workspace = workspace.clone();
    assert!(cx.update(|window, cx| confirm_row(&workspace, index, window, cx)));
    cx.run_until_parked();
}

fn reason_sender(cx: &mut VisualTestContext) -> Option<smol::channel::Sender<String>> {
    cx.update(|_, cx| {
        cx.try_global::<LastReasonAsk>()
            .is_some_and(|ask| ask.0.is_some())
            .then(|| cx.global_mut::<LastReasonAsk>().0.take())
            .flatten()
    })
}

/// Starts the command over three held tasks and picks `t-a`, leaving the confirmation open.
async fn picked_t_a(
    fake: Arc<Fake>,
    cx: &mut TestAppContext,
) -> (Entity<Workspace>, &mut VisualTestContext) {
    let (workspace, cx) = window(cx).await;
    start(vec![("alpha", fake)], None, &workspace, cx);
    assert_eq!(
        rows_shown(&workspace, cx).as_deref(),
        Some(&["t-a".to_string(), "t-c".to_string(), "t-b".to_string()][..])
    );
    confirm(0, &workspace, cx);
    assert!(
        rows_shown(&workspace, cx).is_none(),
        "the pick closed the list"
    );
    (workspace, cx)
}

#[gpui::test]
async fn release_off_shows_the_off_toast_and_reads_nothing(cx: &mut TestAppContext) {
    let (workspace, cx) = window(cx).await;
    set_enabled(cx, false);
    let fake = Fake::new(Ok(three_held()));
    start(vec![("alpha", fake.clone())], None, &workspace, cx);
    cx.update(|_, cx| assert_eq!(cx.global::<LastToast>().0, OFF_MESSAGE));
    assert_eq!(fake.reads(), 0);
    assert!(opened(cx).is_empty());
    assert!(!cx.has_pending_prompt());
}

#[gpui::test]
async fn release_under_local_authority_refuses_before_any_read(cx: &mut TestAppContext) {
    let (workspace, cx) = window(cx).await;
    let fake = Arc::new(Fake {
        local: true,
        ..Arc::into_inner(Fake::new(Ok(three_held()))).unwrap()
    });
    start(vec![("alpha", fake.clone())], None, &workspace, cx);
    assert_eq!(
        opened(cx),
        [(REFUSAL_TITLE.to_string(), format!("{AUTHORITY_REFUSAL}\n"))]
    );
    assert_eq!(fake.reads(), 0, "nothing was read");
    assert!(rows_shown(&workspace, cx).is_none());
    assert!(fake.released().is_empty());
}

#[gpui::test]
async fn release_with_two_projects_asks_which_naming_each(cx: &mut TestAppContext) {
    let (workspace, cx) = window(cx).await;
    let alpha = Fake::new(Ok(three_held()));
    let beta = Fake::new(Ok(HeldView::default()));
    start(
        vec![("alpha", alpha.clone()), ("beta", beta.clone())],
        None,
        &workspace,
        cx,
    );
    let (question, detail) = cx.pending_prompt().expect("a prompt asks which project");
    assert_eq!(question, "Which project?");
    assert!(
        detail.contains("alpha") && detail.contains("beta"),
        "{detail}"
    );
    assert_eq!(
        alpha.reads() + beta.reads(),
        0,
        "nothing read before the answer"
    );
    cx.simulate_prompt_answer("beta");
    cx.run_until_parked();
    assert_eq!((alpha.reads(), beta.reads()), (0, 1));
    assert_eq!(
        opened(cx),
        [(RELEASE_TITLE.to_string(), format!("{NONE_HALTED}\n"))]
    );
}

#[gpui::test]
async fn release_with_none_halted_says_so_and_opens_no_list(cx: &mut TestAppContext) {
    let (workspace, cx) = window(cx).await;
    let fake = Fake::new(Ok(HeldView::default()));
    start(vec![("alpha", fake.clone())], None, &workspace, cx);
    assert_eq!(fake.reads(), 1);
    assert_eq!(
        opened(cx),
        [(RELEASE_TITLE.to_string(), format!("{NONE_HALTED}\n"))]
    );
    assert!(rows_shown(&workspace, cx).is_none(), "no list opened");
    assert!(!cx.has_pending_prompt(), "nothing asked");
    assert!(fake.released().is_empty());
}

#[gpui::test]
async fn release_lists_pickable_and_greyed_rows_with_the_given_task_first(cx: &mut TestAppContext) {
    let (workspace, cx) = window(cx).await;
    let fake = Fake::new(Ok(three_held()));
    start(vec![("alpha", fake)], Some("t-c"), &workspace, cx);
    let rows = workspace
        .read_with(cx, |workspace, cx| open_rows(workspace, cx))
        .expect("the list is open");
    let shown: Vec<(&str, bool)> = rows
        .iter()
        .map(|row| (row.task.as_str(), row.pickable))
        .collect();
    assert_eq!(shown, [("t-c", true), ("t-a", true), ("t-b", false)]);
    assert_eq!(
        rows[1].label,
        "t-a: class job-time-limit, attempts 2, reason: out of time, halted at an unknown time"
    );
    assert_eq!(
        rows[2].label,
        "t-b: held by fix fix-1; close the fix item instead (`queue: close`)"
    );
}

#[gpui::test]
async fn release_confirm_on_a_greyed_row_does_nothing(cx: &mut TestAppContext) {
    let (workspace, cx) = window(cx).await;
    let fake = Fake::new(Ok(three_held()));
    start(vec![("alpha", fake.clone())], None, &workspace, cx);
    let rows = rows_shown(&workspace, cx).expect("the list is open");
    let greyed = rows.iter().position(|task| task == "t-b").unwrap();
    confirm(greyed, &workspace, cx);
    assert_eq!(
        rows_shown(&workspace, cx),
        Some(rows),
        "the list stays open"
    );
    assert!(!cx.has_pending_prompt(), "nothing was picked");
    assert!(fake.released().is_empty());
    assert!(opened(cx).is_empty());
}

#[gpui::test]
async fn release_keep_writes_nothing(cx: &mut TestAppContext) {
    let fake = Fake::new(Ok(three_held()));
    let (_workspace, cx) = picked_t_a(fake.clone(), cx).await;
    let (question, detail) = cx.pending_prompt().expect("the confirmation");
    assert_eq!(question, "Release task t-a?");
    assert_eq!(
        detail,
        format!("reason: out of time\nclass: job-time-limit\n\n{RELEASE_SENTENCE}")
    );
    cx.simulate_prompt_answer("Keep");
    cx.run_until_parked();
    assert!(reason_sender(cx).is_none(), "no reason asked");
    assert!(fake.released().is_empty());
    assert!(opened(cx).is_empty());
}

#[gpui::test]
async fn release_writes_as_the_person_with_the_reason(cx: &mut TestAppContext) {
    let fake = Fake::new(Ok(three_held()));
    let (_workspace, cx) = picked_t_a(fake.clone(), cx).await;
    cx.simulate_prompt_answer("Release");
    cx.run_until_parked();
    assert!(
        fake.released().is_empty(),
        "nothing written before the reason"
    );
    let reason = reason_sender(cx).expect("a reason is asked");
    reason
        .try_send("  the runner was lost  ".to_string())
        .unwrap();
    cx.run_until_parked();
    let releases = fake.released();
    assert_eq!(releases.len(), 1, "one write");
    let (task, acted) = &releases[0];
    assert_eq!(task, "t-a");
    assert!(matches!(acted.actor, Actor::Person { .. }), "{acted:?}");
    assert_eq!(acted.at, NOW);
    assert_eq!(acted.reason, "the runner was lost");
    assert_eq!(
        opened(cx),
        [(
            RELEASE_TITLE.to_string(),
            "task t-a is released; a lane takes it as any released task\n".to_string()
        )]
    );
}

#[gpui::test]
async fn release_shows_a_refusal_unchanged(cx: &mut TestAppContext) {
    let refusal = "task t-a is not released: a lane took it since it was listed";
    let fake = Arc::new(Fake {
        answer: Err(refusal.to_string()),
        ..Arc::into_inner(Fake::new(Ok(three_held()))).unwrap()
    });
    let (_workspace, cx) = picked_t_a(fake.clone(), cx).await;
    cx.simulate_prompt_answer("Release");
    cx.run_until_parked();
    // Escape on the reason: no reason.
    drop(reason_sender(cx).expect("a reason is asked"));
    cx.run_until_parked();
    let releases = fake.released();
    assert_eq!(releases.len(), 1);
    assert_eq!(releases[0].1.reason, "");
    assert_eq!(
        opened(cx),
        [(RELEASE_TITLE.to_string(), format!("{refusal}\n"))]
    );
}

#[gpui::test]
async fn release_after_a_failed_read_shows_its_error_and_writes_nothing(cx: &mut TestAppContext) {
    let (workspace, cx) = window(cx).await;
    let error = "reading the tasks kept halted: the remote did not answer";
    let fake = Fake::new(Err(error.to_string()));
    start(vec![("alpha", fake.clone())], None, &workspace, cx);
    assert_eq!(
        opened(cx),
        [(RELEASE_TITLE.to_string(), format!("{error}\n"))]
    );
    assert!(rows_shown(&workspace, cx).is_none());
    assert!(!cx.has_pending_prompt());
    assert!(fake.released().is_empty());
}

#[gpui::test]
async fn release_offers_the_selected_halted_task_first(cx: &mut TestAppContext) {
    let (workspace, cx) = window(cx).await;
    cx.update(|_, cx| bongos_work_model::SelectedTask::set(Some("t-c".to_string()), cx));
    let fake = Fake::new(Ok(three_held()));
    start(vec![("alpha", fake)], None, &workspace, cx);
    assert_eq!(
        rows_shown(&workspace, cx).as_deref(),
        Some(&["t-c".to_string(), "t-a".to_string(), "t-b".to_string()][..])
    );
}

#[gpui::test]
async fn release_does_not_offer_a_selected_task_that_is_not_halted_first(cx: &mut TestAppContext) {
    let (workspace, cx) = window(cx).await;
    cx.update(|_, cx| bongos_work_model::SelectedTask::set(Some("t-zz".to_string()), cx));
    let fake = Fake::new(Ok(three_held()));
    start(vec![("alpha", fake)], None, &workspace, cx);
    assert_eq!(
        rows_shown(&workspace, cx).as_deref(),
        Some(&["t-a".to_string(), "t-c".to_string(), "t-b".to_string()][..])
    );
}

#[gpui::test]
async fn release_confirmation_offers_to_show_the_evidence(cx: &mut TestAppContext) {
    let fake = Fake::new(Ok(three_held()));
    let (_workspace, cx) = picked_t_a(fake.clone(), cx).await;
    assert!(cx.pending_prompt().is_some(), "the confirmation");
    cx.simulate_prompt_answer(crate::release::SHOW_EVIDENCE);
    cx.run_until_parked();
    assert!(reason_sender(cx).is_none(), "no reason asked");
    assert!(fake.released().is_empty(), "nothing released");
    assert_eq!(
        opened(cx),
        [(
            crate::evidence::EVIDENCE_TITLE.to_string(),
            format!("{}\n", crate::evidence::no_run_text("t-a"))
        )]
    );
}
