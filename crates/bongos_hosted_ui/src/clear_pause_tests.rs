//! Tests of `github: clear pause` over a fake source in a test window.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use bongos_hosted::alert_needs::HeldView;
use bongos_hosted::dispatch::PauseRecord;
use bongos_hosted::github_words::AUTHORITY_REFUSAL;
use bongos_hosted_model::acted::{ActedBy, Actor};
use bongos_hosted_model::alerts::format_utc;
use gpui::{App, BorrowAppContext as _, Entity, Task, TestAppContext, VisualTestContext};
use project::Project;
use settings::SettingsStore;
use theme::LoadThemes;
use workspace::{AppState, MultiWorkspace, Workspace};

use crate::actions::{OpenedResults, hosted_target_among};
use crate::clear_pause::{
    CLEAR_PAUSE_TITLE, CLEAR_SENTENCE, ClearPauseSource, NO_PAUSE, PauseRead, Source,
    clear_pause_for,
};
use crate::release::LastReasonAsk;
use crate::render::REFUSAL_TITLE;

/// The fixed clock of the fake source.
const NOW: u64 = 1_800_000_000;
const LIMIT: u32 = 360;

pub(crate) struct Fake {
    local: bool,
    read: Result<PauseRead, String>,
    answer: Result<String, String>,
    reads: AtomicUsize,
    clears: Mutex<Vec<ActedBy>>,
}

impl Fake {
    pub(crate) fn new(read: Result<PauseRead, String>) -> Arc<Self> {
        Arc::new(Self {
            local: false,
            read,
            answer: Ok("the recorded pause is cleared\n".into()),
            reads: AtomicUsize::new(0),
            clears: Mutex::new(Vec::new()),
        })
    }

    fn reads(&self) -> usize {
        self.reads.load(Ordering::SeqCst)
    }

    pub(crate) fn cleared(&self) -> Vec<ActedBy> {
        self.clears.lock().unwrap().clone()
    }
}

impl ClearPauseSource for Fake {
    fn local_authority(&self) -> bool {
        self.local
    }

    fn pause_read(&self) -> Result<PauseRead, String> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        self.read.clone()
    }

    fn now(&self) -> u64 {
        NOW
    }

    fn clear(&self, acted: ActedBy, _: &mut App) -> Task<Result<String, String>> {
        self.clears.lock().unwrap().push(acted);
        Task::ready(self.answer.clone())
    }
}

/// A pause set `age` minutes ago that ends in `left` minutes.
pub(crate) fn paused(left: u64, age: u64, reason: Option<&str>) -> PauseRead {
    let mut view = HeldView::default();
    view.pause = Some(PauseRecord {
        until: NOW + left * 60,
        reason: reason.map(str::to_string),
        since: Some(NOW - age * 60),
    });
    PauseRead {
        view,
        max_pause_minutes: LIMIT,
    }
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

fn start(fake: Arc<Fake>, workspace: &Entity<Workspace>, cx: &mut VisualTestContext) {
    let targets: Vec<(String, Source)> = vec![("alpha".to_string(), fake as Source)];
    workspace.update_in(cx, |workspace, window, cx| {
        let target = hosted_target_among(
            targets,
            |source: &Source| source.local_authority(),
            workspace,
            window,
            cx,
        );
        if let Some(target) = target {
            clear_pause_for(target, window, cx);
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

fn reason_sender(cx: &mut VisualTestContext) -> Option<smol::channel::Sender<String>> {
    cx.update(|_, cx| {
        cx.try_global::<LastReasonAsk>()
            .is_some_and(|ask| ask.0.is_some())
            .then(|| cx.global_mut::<LastReasonAsk>().0.take())
            .flatten()
    })
}

/// Starts the command over `read`, leaving the confirmation open.
async fn confirming(
    read: PauseRead,
    cx: &mut TestAppContext,
) -> (Arc<Fake>, &mut VisualTestContext) {
    let (workspace, cx) = window(cx).await;
    let fake = Fake::new(Ok(read));
    start(fake.clone(), &workspace, cx);
    (fake, cx)
}

#[gpui::test]
async fn clear_pause_with_no_pause_says_so_and_asks_nothing(cx: &mut TestAppContext) {
    let (workspace, cx) = window(cx).await;
    let fake = Fake::new(Ok(PauseRead {
        view: HeldView::default(),
        max_pause_minutes: LIMIT,
    }));
    start(fake.clone(), &workspace, cx);
    assert_eq!(fake.reads(), 1);
    assert_eq!(
        opened(cx),
        [(CLEAR_PAUSE_TITLE.to_string(), format!("{NO_PAUSE}\n"))]
    );
    assert!(!cx.has_pending_prompt(), "nothing asked");
    assert!(fake.cleared().is_empty());
}

#[gpui::test]
async fn clear_pause_confirmation_states_the_pause_with_its_reason(cx: &mut TestAppContext) {
    let (fake, cx) = confirming(paused(90, 30, Some("the quota is spent")), cx).await;
    let (question, detail) = cx.pending_prompt().expect("the confirmation");
    assert_eq!(question, "Clear the pause?");
    assert_eq!(
        detail,
        format!(
            "ends {}, 90 minutes left\nage 30 minutes since it was set, within the limit of {LIMIT} minutes\nreason: the quota is spent\n\n{CLEAR_SENTENCE}",
            format_utc(NOW + 90 * 60)
        )
    );
    assert!(detail.ends_with("The next pass dispatches again."));
    assert!(
        fake.cleared().is_empty(),
        "nothing written before the answer"
    );
}

#[gpui::test]
async fn clear_pause_without_a_reason_says_no_reason_recorded(cx: &mut TestAppContext) {
    let (_fake, cx) = confirming(paused(90, 30, None), cx).await;
    let (_, detail) = cx.pending_prompt().expect("the confirmation");
    assert!(detail.contains("reason: no reason recorded"), "{detail}");
}

#[gpui::test]
async fn clear_pause_past_the_limit_says_so(cx: &mut TestAppContext) {
    let (_fake, cx) = confirming(paused(30, u64::from(LIMIT) + 10, Some("x")), cx).await;
    let (_, detail) = cx.pending_prompt().expect("the confirmation");
    assert!(
        detail.contains(&format!(
            "age {} minutes since it was set, past the limit of {LIMIT} minutes",
            LIMIT + 10
        )),
        "{detail}"
    );
}

#[gpui::test]
async fn clear_pause_keep_writes_nothing(cx: &mut TestAppContext) {
    let (fake, cx) = confirming(paused(90, 30, None), cx).await;
    cx.simulate_prompt_answer("Keep");
    cx.run_until_parked();
    assert!(reason_sender(cx).is_none(), "no reason asked");
    assert!(fake.cleared().is_empty());
    assert!(opened(cx).is_empty());
}

#[gpui::test]
async fn clear_pause_writes_as_the_person_with_the_reason(cx: &mut TestAppContext) {
    let (fake, cx) = confirming(paused(90, 30, None), cx).await;
    cx.simulate_prompt_answer("Clear");
    cx.run_until_parked();
    assert!(
        fake.cleared().is_empty(),
        "nothing written before the reason"
    );
    let reason = reason_sender(cx).expect("a reason is asked");
    reason
        .try_send("  the quota was raised  ".to_string())
        .unwrap();
    cx.run_until_parked();
    let cleared = fake.cleared();
    assert_eq!(cleared.len(), 1, "one write");
    assert!(
        matches!(cleared[0].actor, Actor::Person { .. }),
        "{:?}",
        cleared[0]
    );
    assert_eq!(cleared[0].at, NOW);
    assert_eq!(cleared[0].reason, "the quota was raised");
    assert_eq!(
        opened(cx),
        [(
            CLEAR_PAUSE_TITLE.to_string(),
            "the recorded pause is cleared\n".to_string()
        )]
    );
}

#[gpui::test]
async fn clear_pause_shows_a_refusal_unchanged(cx: &mut TestAppContext) {
    let refusal = "the pause changed on the remote before it was cleared; nothing was written";
    let (workspace, cx) = window(cx).await;
    let fake = Arc::new(Fake {
        answer: Err(refusal.to_string()),
        ..Arc::into_inner(Fake::new(Ok(paused(90, 30, None)))).unwrap()
    });
    start(fake.clone(), &workspace, cx);
    cx.simulate_prompt_answer("Clear");
    cx.run_until_parked();
    // Escape on the reason: no reason.
    drop(reason_sender(cx).expect("a reason is asked"));
    cx.run_until_parked();
    assert_eq!(fake.cleared().len(), 1);
    assert_eq!(fake.cleared()[0].reason, "");
    assert_eq!(
        opened(cx),
        [(CLEAR_PAUSE_TITLE.to_string(), format!("{refusal}\n"))]
    );
}

#[gpui::test]
async fn clear_pause_under_local_authority_refuses_before_any_read(cx: &mut TestAppContext) {
    let (workspace, cx) = window(cx).await;
    let fake = Arc::new(Fake {
        local: true,
        ..Arc::into_inner(Fake::new(Ok(paused(90, 30, None)))).unwrap()
    });
    start(fake.clone(), &workspace, cx);
    assert_eq!(
        opened(cx),
        [(REFUSAL_TITLE.to_string(), format!("{AUTHORITY_REFUSAL}\n"))]
    );
    assert_eq!(fake.reads(), 0, "nothing was read");
    assert!(!cx.has_pending_prompt());
    assert!(fake.cleared().is_empty());
}

#[gpui::test]
async fn clear_pause_after_a_failed_read_shows_its_error(cx: &mut TestAppContext) {
    let (workspace, cx) = window(cx).await;
    let error = "reading the pause: the remote did not answer";
    let fake = Fake::new(Err(error.to_string()));
    start(fake.clone(), &workspace, cx);
    assert_eq!(
        opened(cx),
        [(CLEAR_PAUSE_TITLE.to_string(), format!("{error}\n"))]
    );
    assert!(!cx.has_pending_prompt());
    assert!(fake.cleared().is_empty());
}
