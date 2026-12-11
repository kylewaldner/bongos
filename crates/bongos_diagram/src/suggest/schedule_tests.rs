//! Scheduling suggestions: the idle timer and the cache, cancelling on an edit, a selection change
//! or the tab closing, the per-diagram switch and pause, the call cap, privacy of the request, and
//! failures. A fake suggester counts the calls; the idle time runs on the test executor's clock.
//! Real files in a temporary directory per test, and a key-value store per test.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Result, anyhow};
use bongos_diagram_model::{CodeBinding, NodeMeta};
use bongos_diagram_model::{Diagram, Direction, Node, NodeType, render};
use bongos_suggest_model::accept::CallBudget;
use bongos_suggest_model::types::{
    CandidateOrigin, CandidateRef, Candidates, Proposal, SuggestOp, SuggestReply, SuggestRequest,
};
use bongos_work::{WorkDirs, WorkSettings, WorkStore};
use bongos_work_model::commands::Context as WorkContext;
use bongos_work_model::{PersonAtKeyboard, layout};
use db::AppDatabase;
use db::kvp::KeyValueStore;
use fs::{FakeFs, RealFs};
use futures::channel::oneshot;
use gpui::{
    App, AppContext as _, BorrowAppContext as _, Entity, Focusable as _, Task, TestAppContext,
    VisualTestContext, WeakEntity,
};
use settings::{Settings as _, SettingsStore};
use tempfile::TempDir;

use super::{FAILED_NOTE, KVP_NAMESPACE, OFF, PAUSED, diagram_key, is_on, is_paused};
use crate::DiagramSettings;
use crate::actions::{ClearSelection, ToggleSuggestions};
use crate::freeform::commit::commit;
use crate::store::DiagramStore;
use crate::store::artifacts::describe_with;
use crate::store::disk::canvas_path;
use crate::store::edit::DiagramEdit;
use crate::suggest::{
    CandidateSource, GlobalCandidateSource, GlobalSuggester, Suggester, suggest_status,
    update_suggest_status,
};
use crate::view::{DiagramView, ViewRow};

const IDLE: Duration = Duration::from_millis(600);

/// What the fake suggester does with a request.
#[derive(Clone)]
enum Mode {
    Reply(SuggestReply),
    Fail,
    /// Keeps the request until the test answers it.
    Hold,
}

#[derive(Default)]
struct FakeState {
    requests: Vec<SuggestRequest>,
    held: Vec<oneshot::Sender<Result<SuggestReply>>>,
    mode: Option<Mode>,
    /// Set, the fake keeps one call count and spend for the app as a session does: it refuses
    /// at the cap and writes the count to the status.
    budget: Option<CallBudget>,
}

#[derive(Clone, Default)]
struct Fake(Arc<Mutex<FakeState>>);

impl Fake {
    fn set_mode(&self, mode: Mode) {
        self.0.lock().unwrap().mode = Some(mode);
    }

    fn calls(&self) -> usize {
        self.0.lock().unwrap().requests.len()
    }

    fn request(&self, index: usize) -> SuggestRequest {
        self.0.lock().unwrap().requests[index].clone()
    }

    fn take_held(&self) -> Vec<oneshot::Sender<Result<SuggestReply>>> {
        std::mem::take(&mut self.0.lock().unwrap().held)
    }
}

impl Suggester for Fake {
    fn suggest(&self, req: SuggestRequest, cx: &mut App) -> Task<Result<SuggestReply>> {
        let mut state = self.0.lock().unwrap();
        state.requests.push(req);
        if let Some(budget) = state.budget.as_mut() {
            if budget.cap_reached() {
                return Task::ready(Err(anyhow!("the session reached its call cap")));
            }
            budget.record_call(0.25);
            let budget = budget.clone();
            update_suggest_status(cx, |status| budget.fill_status(status));
        }
        match state.mode.clone().unwrap_or(Mode::Hold) {
            Mode::Reply(reply) => Task::ready(Ok(reply)),
            Mode::Fail => Task::ready(Err(anyhow!("the model process exited"))),
            Mode::Hold => {
                let (tx, rx) = oneshot::channel();
                state.held.push(tx);
                cx.background_spawn(async move {
                    rx.await
                        .unwrap_or_else(|_| Err(anyhow!("the request was dropped")))
                })
            }
        }
    }
}

fn add_edge(from: &str, to: &str) -> Proposal {
    Proposal {
        op: SuggestOp::AddEdge {
            from: from.to_string(),
            to: to.to_string(),
            label: None,
            style: None,
        },
        why: None,
    }
}

fn reply(proposals: Vec<Proposal>) -> SuggestReply {
    SuggestReply { proposals }
}

fn init(cx: &mut TestAppContext, freeform: bool) {
    cx.update(|cx| {
        let store = SettingsStore::test(cx);
        cx.set_global(store);
        cx.set_global(AppDatabase::test_new());
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        DiagramSettings::register(cx);
        WorkSettings::register(cx);
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.work.get_or_insert_default().enabled = Some(true);
                content.project_repository.get_or_insert_default().enabled = Some(false);
                let diagram = content.diagram.get_or_insert_default();
                diagram.enabled = Some(true);
                diagram.freeform = Some(freeform);
                diagram.suggestions.get_or_insert_default().enabled = Some(true);
            });
        });
        crate::suggest::init(cx);
    });
}

fn set_call_cap(cx: &mut TestAppContext, cap: u32) {
    cx.update(|cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                let diagram = content.diagram.get_or_insert_default();
                diagram.suggestions.get_or_insert_default().call_cap = Some(cap);
            });
        });
    });
}

/// Registers a fake suggester and returns it.
fn fake(cx: &mut TestAppContext, mode: Mode) -> Fake {
    let fake = Fake::default();
    fake.set_mode(mode);
    let suggester: Arc<dyn Suggester> = Arc::new(fake.clone());
    cx.update(|cx| cx.set_global(GlobalSuggester(suggester)));
    fake
}

/// Registers a fake suggester that keeps one call count and spend for the app, as the session
/// does, capped at `cap`, and returns it.
fn session_fake(cx: &mut TestAppContext, mode: Mode, cap: u32) -> Fake {
    let fake = fake(cx, mode);
    fake.0.lock().unwrap().budget = Some(CallBudget::new(cap));
    fake
}

/// A candidate source answering every lookup with `items` from the call hierarchy, counting the
/// lookups.
#[derive(Clone, Default)]
struct FakeCandidates(Arc<Mutex<(Vec<CandidateRef>, usize)>>);

impl CandidateSource for FakeCandidates {
    fn candidates(
        &self,
        _project: WeakEntity<project::Project>,
        _binding: CodeBinding,
        _cx: &mut App,
    ) -> Task<Candidates> {
        let mut state = self.0.lock().unwrap();
        state.1 += 1;
        Task::ready(Candidates {
            origin: CandidateOrigin::CallHierarchy,
            items: state.0.clone(),
        })
    }
}

fn fake_candidates(cx: &mut TestAppContext, items: Vec<CandidateRef>) -> FakeCandidates {
    let source = FakeCandidates(Arc::new(Mutex::new((items, 0))));
    let global: Arc<dyn CandidateSource> = Arc::new(source.clone());
    cx.update(|cx| cx.set_global(GlobalCandidateSource(global)));
    source
}

fn code(symbol: &str) -> CodeBinding {
    CodeBinding {
        path: "src/billing.kt".into(),
        start_line: 1,
        end_line: 5,
        symbol: Some(symbol.into()),
        snippet: None,
        state: None,
        proposal: None,
        extra: Default::default(),
    }
}

fn candidate(title: &str) -> CandidateRef {
    CandidateRef {
        title: title.into(),
        binding: Some(code(title)),
        label: Some("calls".into()),
    }
}

/// Binds the box `a` of the review diagram `flow` to `charge` and the box `b` to `refund`.
fn bind_boxes(task: &Path) {
    let mut diagram = Diagram::default();
    diagram.nodes = vec![boxed("a", 0), boxed("b", 220), boxed("c", 440)];
    for (id, symbol) in [("a", "charge"), ("b", "refund")] {
        let node = diagram.nodes.iter_mut().find(|node| node.id == id).unwrap();
        node.bongos = Some(NodeMeta {
            code: Some(code(symbol)),
            ..NodeMeta::default()
        });
    }
    write(&canvas_path(task, "flow"), &render(&diagram));
}

fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

fn task_toml(id: &str, goal: &str) -> String {
    format!(
        "schema = 1\nid = \"{id}\"\ngoal = \"{goal}\"\nkind = \"pr-ship\"\nstatus = \"open\"\n\
         created = 2020-01-01T10:00:00Z\n"
    )
}

fn boxed(id: &str, x: i64) -> Node {
    let mut node = Node::new(id, NodeType::Text, x, 0, 160, 60);
    node.text = Some(format!("# Box {id}"));
    node
}

/// The task `l1` under the work root of `temp`, with the diagrams `flow` and `other` (boxes `a`,
/// `b` and `c`), and a loaded work store over it. `prepare` runs on the task directory first.
async fn seeded(
    cx: &mut TestAppContext,
    temp: &TempDir,
    freeform: bool,
    prepare: impl FnOnce(&Path),
) -> (PathBuf, Entity<WorkStore>) {
    let root = std::fs::canonicalize(temp.path()).unwrap().join("work");
    let project = layout::project_dir(&root, "invoicing");
    write(
        &layout::project_file(&project),
        "schema = 1\ntitle = \"Invoicing\"\nrepositories = [\"invoicing\"]\n",
    );
    write(&layout::task_file(&project), &task_toml("g1", "Invoicing"));
    let task = layout::child_dir(&project, "backfill");
    write(&layout::task_file(&task), &task_toml("l1", "Backfill"));
    for slug in ["flow", "other"] {
        let mut diagram = if freeform {
            Diagram::new_freeform("Flow", Direction::Right)
        } else {
            Diagram::default()
        };
        diagram.nodes = vec![boxed("a", 0), boxed("b", 220), boxed("c", 440)];
        write(&canvas_path(&task, slug), &render(&diagram));
    }
    prepare(&task);
    // The work store reads on real threads; awaiting its first load parks until it lands.
    cx.executor().allow_parking();
    let fs = Arc::new(RealFs::new(None, cx.executor()));
    let work = cx.new(|cx| WorkStore::new(fs, WorkDirs::for_test(root.clone()), cx));
    cx.update(|cx| {
        describe_with(
            &work,
            WorkContext::at_keyboard(PersonAtKeyboard::for_test()),
            "l1",
            "flow",
            3,
            cx,
        )
    })
    .await
    .unwrap();
    (task, work)
}

fn store(cx: &mut TestAppContext, temp: &TempDir) -> Entity<DiagramStore> {
    let fs = FakeFs::new(cx.executor());
    let state = temp.path().join("state");
    cx.new(|_| {
        let mut store = DiagramStore::new(fs);
        store.set_state_dir(state);
        store
    })
}

/// A tab on the diagram `slug`, loaded, with no window.
fn open(
    cx: &mut TestAppContext,
    task: &Path,
    slug: &str,
    store: &Entity<DiagramStore>,
    work: &Entity<WorkStore>,
) -> Entity<DiagramView> {
    let view = cx.new(|cx| {
        let mut view = DiagramView::new(
            ViewRow::new("l1", slug),
            task.to_path_buf(),
            store.clone(),
            WeakEntity::new_invalid(),
            cx,
        );
        view.set_work_store(Some(work.clone()));
        view
    });
    cx.run_until_parked();
    assert!(view.read_with(cx, |view, _| view.diagram().is_some()));
    view
}

/// A focused, painted tab on the diagram `flow` in a window.
fn windowed<'a>(
    cx: &'a mut TestAppContext,
    task: &Path,
    store: &Entity<DiagramStore>,
    work: Entity<WorkStore>,
) -> (Entity<DiagramView>, &'a mut VisualTestContext) {
    let (view, vcx) = cx.add_window_view({
        let (task, store) = (task.to_path_buf(), store.clone());
        move |_, cx| {
            let mut view = DiagramView::new(
                ViewRow::new("l1", "flow"),
                task,
                store,
                WeakEntity::new_invalid(),
                cx,
            );
            view.set_work_store(Some(work));
            view
        }
    });
    view.update_in(vcx, |view, window, cx| {
        window.focus(&view.focus_handle(cx), cx)
    });
    vcx.run_until_parked();
    vcx.update(|window, cx| window.draw(cx).clear());
    (view, vcx)
}

fn select(view: &Entity<DiagramView>, id: &str, cx: &mut TestAppContext) {
    view.update(cx, |view, cx| {
        view.select_box(Some(id.to_string()), false, cx)
    });
    cx.run_until_parked();
}

/// Lets the idle time pass and everything run.
fn idle(cx: &mut TestAppContext) {
    cx.executor().advance_clock(IDLE);
    cx.run_until_parked();
}

fn showing(view: &Entity<DiagramView>, cx: &mut TestAppContext) -> bool {
    view.read_with(cx, |view, _| view.ghosts().is_showing())
}

fn saved(view: &Entity<DiagramView>, cx: &mut TestAppContext) -> Option<String> {
    let key = view.read_with(cx, |view, _| diagram_key(view));
    cx.update(|cx| {
        KeyValueStore::global(cx)
            .scoped(KVP_NAMESPACE)
            .read(&key)
            .unwrap()
    })
}

#[gpui::test]
async fn a_selection_left_idle_asks_once_and_the_reply_shows_a_ghost(cx: &mut TestAppContext) {
    init(cx, false);
    let fake = session_fake(cx, Mode::Reply(reply(vec![add_edge("a", "b")])), 300);
    let temp = TempDir::new().unwrap();
    let (task, work) = seeded(cx, &temp, false, |_| {}).await;
    let store = store(cx, &temp);
    let view = open(cx, &task, "flow", &store, &work);

    select(&view, "a", cx);
    cx.executor().advance_clock(IDLE - Duration::from_millis(1));
    cx.run_until_parked();
    assert_eq!(fake.calls(), 0, "nothing is asked before the idle time");
    assert!(!showing(&view, cx));

    cx.executor().advance_clock(Duration::from_millis(1));
    cx.run_until_parked();
    assert_eq!(fake.calls(), 1);
    assert!(showing(&view, cx));
    let request = fake.request(0);
    assert!(request.prompt.contains("Selected box: a"));
    let id = view.entity_id().as_u64();
    assert_eq!(request.view, Some(id));
    let status = cx.update(|cx| suggest_status(cx));
    assert!(!status.fetching);
    assert_eq!(status.calls, 1);
}

#[gpui::test]
async fn an_edit_before_the_reply_cancels_the_request(cx: &mut TestAppContext) {
    init(cx, false);
    let fake = fake(cx, Mode::Hold);
    let temp = TempDir::new().unwrap();
    let (task, work) = seeded(cx, &temp, false, |_| {}).await;
    let store = store(cx, &temp);
    let view = open(cx, &task, "flow", &store, &work);

    select(&view, "a", cx);
    idle(cx);
    assert_eq!(fake.calls(), 1);
    assert!(cx.update(|cx| suggest_status(cx)).fetching);

    let edit = store.update(cx, |store, cx| {
        store.edit(
            &task,
            "flow",
            vec![DiagramEdit::AddNode(boxed("d", 660))],
            cx,
        )
    });
    edit.await.unwrap();
    cx.run_until_parked();

    let held = fake.take_held();
    assert!(held[0].is_canceled(), "the edit dropped the request");
    assert!(!cx.update(|cx| suggest_status(cx)).fetching);
    assert!(view.read_with(cx, |view, _| view.suggest.turn.is_none()));
    assert!(!showing(&view, cx));
}

#[gpui::test]
async fn esc_cancels_the_request_waiting_for_the_idle_time(cx: &mut TestAppContext) {
    init(cx, false);
    let fake = fake(cx, Mode::Reply(reply(vec![add_edge("a", "b")])));
    let temp = TempDir::new().unwrap();
    let (task, work) = seeded(cx, &temp, false, |_| {}).await;
    let store = store(cx, &temp);
    let (view, vcx) = windowed(cx, &task, &store, work);

    view.update(vcx, |view, cx| {
        view.select_box(Some("a".to_string()), false, cx)
    });
    vcx.dispatch_action(ClearSelection);
    vcx.run_until_parked();
    assert!(view.read_with(vcx, |view, _| view.suggest.turn.is_none()));
    idle(vcx);
    assert_eq!(fake.calls(), 0);
}

#[gpui::test]
async fn a_repeated_selection_hits_the_cache_with_no_call(cx: &mut TestAppContext) {
    init(cx, false);
    let fake = fake(cx, Mode::Reply(reply(vec![add_edge("a", "b")])));
    let temp = TempDir::new().unwrap();
    let (task, work) = seeded(cx, &temp, false, |_| {}).await;
    let store = store(cx, &temp);
    let view = open(cx, &task, "flow", &store, &work);

    select(&view, "a", cx);
    idle(cx);
    select(&view, "b", cx);
    idle(cx);
    assert_eq!(fake.calls(), 2);
    assert!(showing(&view, cx));

    select(&view, "a", cx);
    assert!(!showing(&view, cx), "a new selection hides the ghost");
    idle(cx);
    assert_eq!(fake.calls(), 2, "the cache answered");
    assert!(showing(&view, cx));
}

#[gpui::test]
async fn toggled_off_a_diagram_makes_no_call_and_the_switch_is_kept(cx: &mut TestAppContext) {
    init(cx, false);
    let fake = fake(cx, Mode::Reply(reply(vec![add_edge("a", "b")])));
    let temp = TempDir::new().unwrap();
    let (task, work) = seeded(cx, &temp, false, |_| {}).await;
    let store = store(cx, &temp);
    let (view, vcx) = windowed(cx, &task, &store, work);

    vcx.dispatch_action(ToggleSuggestions);
    vcx.run_until_parked();
    let cx = &mut vcx.cx;
    assert!(!view.update(cx, |view, cx| is_on(view, cx)));
    assert_eq!(saved(&view, cx).as_deref(), Some(OFF));

    select(&view, "a", cx);
    idle(cx);
    assert_eq!(fake.calls(), 0);

    view.update(cx, |view, cx| super::super::commands::toggle(view, cx));
    cx.run_until_parked();
    assert!(view.update(cx, |view, cx| is_on(view, cx)));
    assert_eq!(saved(&view, cx), None, "on is no key at all");
    select(&view, "b", cx);
    idle(cx);
    assert_eq!(fake.calls(), 1);
}

#[gpui::test]
async fn twenty_ignored_suggestions_pause_that_diagram_only(cx: &mut TestAppContext) {
    init(cx, false);
    let fake = fake(cx, Mode::Reply(reply(vec![add_edge("a", "b")])));
    let temp = TempDir::new().unwrap();
    let (task, work) = seeded(cx, &temp, false, |_| {}).await;
    let store = store(cx, &temp);
    let flow = open(cx, &task, "flow", &store, &work);
    let other = open(cx, &task, "other", &store, &work);

    for round in 0..20 {
        select(&flow, if round % 2 == 0 { "a" } else { "b" }, cx);
        idle(cx);
        assert!(showing(&flow, cx), "suggestion {round} shows");
    }
    assert!(flow.update(cx, |view, cx| is_paused(view, cx)));
    assert_eq!(saved(&flow, cx).as_deref(), Some(PAUSED));
    assert!(cx.update(|cx| suggest_status(cx)).paused);

    select(&flow, "c", cx);
    idle(cx);
    assert!(!showing(&flow, cx));
    assert_eq!(fake.calls(), 2, "the paused diagram asks nothing");

    select(&other, "c", cx);
    idle(cx);
    assert_eq!(fake.calls(), 3);
    assert!(showing(&other, cx), "another diagram still suggests");
    assert!(!other.update(cx, |view, cx| is_paused(view, cx)));

    // Toggling on ends the pause.
    flow.update(cx, |view, cx| super::super::commands::toggle(view, cx));
    cx.run_until_parked();
    assert!(!flow.update(cx, |view, cx| is_paused(view, cx)));
    assert_eq!(saved(&flow, cx), None);
    select(&flow, "a", cx);
    idle(cx);
    assert!(showing(&flow, cx));
}

#[gpui::test]
async fn the_session_spend_stays_in_the_status_after_a_shown_reply(cx: &mut TestAppContext) {
    init(cx, false);
    let fake = session_fake(cx, Mode::Reply(reply(vec![add_edge("a", "b")])), 300);
    let temp = TempDir::new().unwrap();
    let (task, work) = seeded(cx, &temp, false, |_| {}).await;
    let store = store(cx, &temp);
    let view = open(cx, &task, "flow", &store, &work);

    for id in ["a", "b"] {
        select(&view, id, cx);
        idle(cx);
        assert!(showing(&view, cx));
    }
    assert_eq!(fake.calls(), 2);
    let status = cx.update(|cx| suggest_status(cx));
    assert_eq!((status.calls, status.call_cap), (2, 300));
    assert!(
        (status.spend_usd - 0.5).abs() < 1e-9,
        "{}",
        status.spend_usd
    );

    // A reply from the cache, and the switch, leave the session's count alone too.
    select(&view, "a", cx);
    idle(cx);
    assert!(showing(&view, cx));
    view.update(cx, |view, cx| super::super::commands::toggle(view, cx));
    cx.run_until_parked();
    let status = cx.update(|cx| suggest_status(cx));
    assert_eq!((status.calls, status.call_cap), (2, 300));
    assert!(
        (status.spend_usd - 0.5).abs() < 1e-9,
        "{}",
        status.spend_usd
    );
}

#[gpui::test]
async fn the_session_cap_holds_across_diagrams(cx: &mut TestAppContext) {
    init(cx, false);
    let fake = session_fake(cx, Mode::Reply(reply(vec![add_edge("a", "b")])), 2);
    let temp = TempDir::new().unwrap();
    let (task, work) = seeded(cx, &temp, false, |_| {}).await;
    let store = store(cx, &temp);
    let flow = open(cx, &task, "flow", &store, &work);
    let other = open(cx, &task, "other", &store, &work);

    select(&flow, "a", cx);
    idle(cx);
    select(&other, "b", cx);
    idle(cx);
    assert!(showing(&other, cx));
    select(&other, "c", cx);
    idle(cx);
    assert!(!showing(&other, cx), "the session refused the third call");
    assert_eq!(fake.calls(), 3);
    let status = cx.update(|cx| suggest_status(cx));
    assert_eq!((status.calls, status.call_cap), (2, 2), "cap reached");
}

#[gpui::test]
async fn refused_requests_cost_a_diagram_nothing(cx: &mut TestAppContext) {
    init(cx, false);
    set_call_cap(cx, 1);
    let fake = fake(cx, Mode::Fail);
    let temp = TempDir::new().unwrap();
    let (task, work) = seeded(cx, &temp, false, |_| {}).await;
    let store = store(cx, &temp);
    let view = open(cx, &task, "flow", &store, &work);

    for id in ["a", "b", "c"] {
        select(&view, id, cx);
        idle(cx);
    }
    assert_eq!(
        fake.calls(),
        3,
        "the scheduler leaves the cap to the suggester"
    );
    let status = cx.update(|cx| suggest_status(cx));
    assert_eq!((status.calls, status.call_cap), (0, 0));

    fake.set_mode(Mode::Reply(reply(vec![add_edge("a", "b")])));
    select(&view, "a", cx);
    idle(cx);
    assert_eq!(fake.calls(), 4);
    assert!(showing(&view, cx));
}

#[gpui::test]
async fn one_candidate_left_shows_its_box_with_no_model_call(cx: &mut TestAppContext) {
    init(cx, false);
    let fake = fake(cx, Mode::Reply(reply(vec![add_edge("a", "c")])));
    let source = fake_candidates(cx, vec![candidate("invoice")]);
    let temp = TempDir::new().unwrap();
    let (task, work) = seeded(cx, &temp, false, bind_boxes).await;
    let store = store(cx, &temp);
    let view = open(cx, &task, "flow", &store, &work);

    select(&view, "a", cx);
    idle(cx);
    assert_eq!(source.0.lock().unwrap().1, 1);
    assert_eq!(fake.calls(), 0, "one candidate needs no model");
    let current = view.read_with(cx, |view, _| view.ghosts().current().cloned());
    assert_eq!(
        current.map(|proposal| proposal.op),
        Some(SuggestOp::AddBox {
            anchor: "a".into(),
            title: "invoice".into(),
            kind: None,
            edge_label: Some("calls".into()),
            binding: Some(candidate("invoice")),
        })
    );
    let status = cx.update(|cx| suggest_status(cx));
    assert_eq!(status.origin, Some(CandidateOrigin::CallHierarchy));
    assert!(!status.fetching);
}

#[gpui::test]
async fn candidates_on_the_canvas_are_dropped_before_asking(cx: &mut TestAppContext) {
    init(cx, false);
    let fake = fake(cx, Mode::Reply(reply(vec![add_edge("a", "c")])));
    // `refund` is bound to the box `b` and `Box c` is the title of the box `c`.
    let source = fake_candidates(
        cx,
        vec![
            candidate("refund"),
            candidate("Box c"),
            candidate("invoice"),
            candidate("ledger"),
        ],
    );
    let temp = TempDir::new().unwrap();
    let (task, work) = seeded(cx, &temp, false, bind_boxes).await;
    let store = store(cx, &temp);
    let view = open(cx, &task, "flow", &store, &work);

    select(&view, "a", cx);
    idle(cx);
    assert_eq!(fake.calls(), 1, "two candidates are left: the model picks");
    let prompt = fake.request(0).prompt;
    assert!(
        prompt.contains("- \"invoice\"") && prompt.contains("- \"ledger\""),
        "{prompt}"
    );
    assert!(!prompt.contains("- \"refund\""), "{prompt}");
    assert!(!prompt.contains("- \"Box c\""), "{prompt}");

    // With `ledger` gone too, the one left needs no call.
    source.0.lock().unwrap().0 = vec![
        candidate("refund"),
        candidate("Box c"),
        candidate("invoice"),
    ];
    select(&view, "b", cx);
    idle(cx);
    assert_eq!(fake.calls(), 1);
    assert!(showing(&view, cx));
}

#[gpui::test]
async fn a_human_only_note_is_left_out_of_the_request(cx: &mut TestAppContext) {
    init(cx, false);
    let fake = fake(cx, Mode::Reply(reply(vec![add_edge("a", "b")])));
    let temp = TempDir::new().unwrap();
    let (task, work) = seeded(cx, &temp, false, |task| {
        write(&task.join("notes/flow/a.md"), "shared words");
        write(&task.join("notes/flow/b.md"), "secret words");
        write(
            &layout::artifacts_file(task),
            "schema = 1\n\n[[artifact]]\npath = \"notes/flow/b.md\"\ndescription = \"\"\n\
             visibility = \"human-only\"\n",
        );
    })
    .await;
    let store = store(cx, &temp);
    let view = open(cx, &task, "flow", &store, &work);
    assert_eq!(view.read_with(cx, |view, _| view.notes().total()), 2);

    select(&view, "a", cx);
    idle(cx);
    assert_eq!(fake.calls(), 1);
    let prompt = fake.request(0).prompt;
    assert!(prompt.contains("shared words"), "{prompt}");
    assert!(!prompt.contains("secret words"), "{prompt}");
}

#[gpui::test]
async fn a_human_only_diagram_makes_no_call(cx: &mut TestAppContext) {
    init(cx, false);
    let fake = fake(cx, Mode::Reply(reply(vec![add_edge("a", "b")])));
    let temp = TempDir::new().unwrap();
    let (task, work) = seeded(cx, &temp, false, |task| {
        write(
            &layout::artifacts_file(task),
            "schema = 1\n\n[[artifact]]\npath = \"diagrams/flow.canvas\"\ndescription = \"\"\n\
             visibility = \"human-only\"\n",
        );
    })
    .await;
    let store = store(cx, &temp);
    let view = open(cx, &task, "flow", &store, &work);

    select(&view, "a", cx);
    idle(cx);
    assert_eq!(fake.calls(), 0);
    assert!(!showing(&view, cx));
}

#[gpui::test]
async fn with_no_suggester_nothing_is_asked(cx: &mut TestAppContext) {
    init(cx, false);
    let temp = TempDir::new().unwrap();
    let (task, work) = seeded(cx, &temp, false, |_| {}).await;
    let store = store(cx, &temp);
    let view = open(cx, &task, "flow", &store, &work);

    select(&view, "a", cx);
    assert!(view.read_with(cx, |view, _| view.suggest.turn.is_none()));
    idle(cx);
    assert!(!showing(&view, cx));
    let status = cx.update(|cx| suggest_status(cx));
    assert_eq!((status.calls, status.note), (0, None));
}

#[gpui::test]
async fn a_failure_shows_no_ghost_and_one_status_note(cx: &mut TestAppContext) {
    init(cx, false);
    let fake = fake(cx, Mode::Fail);
    let temp = TempDir::new().unwrap();
    let (task, work) = seeded(cx, &temp, false, |_| {}).await;
    let store = store(cx, &temp);
    let view = open(cx, &task, "flow", &store, &work);

    select(&view, "a", cx);
    idle(cx);
    assert_eq!(fake.calls(), 1);
    assert!(!showing(&view, cx));
    let status = cx.update(|cx| suggest_status(cx));
    assert!(!status.fetching);
    let note = status.note.unwrap();
    assert!(note.starts_with(FAILED_NOTE), "{note}");
    assert_eq!(note.matches(FAILED_NOTE).count(), 1, "one note: {note}");

    // A reply whose proposals do not fit the diagram is a failure too.
    fake.set_mode(Mode::Reply(reply(vec![add_edge("a", "nowhere")])));
    select(&view, "b", cx);
    idle(cx);
    assert!(!showing(&view, cx));
    assert!(
        cx.update(|cx| suggest_status(cx))
            .note
            .is_some_and(|note| note.starts_with(FAILED_NOTE))
    );

    // A reply that works clears the note.
    fake.set_mode(Mode::Reply(reply(vec![add_edge("a", "b")])));
    select(&view, "c", cx);
    idle(cx);
    assert!(showing(&view, cx));
    assert_eq!(cx.update(|cx| suggest_status(cx)).note, None);
}

#[gpui::test]
async fn the_newest_request_wins(cx: &mut TestAppContext) {
    init(cx, false);
    let fake = fake(cx, Mode::Hold);
    let temp = TempDir::new().unwrap();
    let (task, work) = seeded(cx, &temp, false, |_| {}).await;
    let store = store(cx, &temp);
    let view = open(cx, &task, "flow", &store, &work);

    select(&view, "a", cx);
    idle(cx);
    select(&view, "b", cx);
    idle(cx);
    assert_eq!(fake.calls(), 2);
    let mut held = fake.take_held();
    let newest = held.pop().unwrap();
    let first = held.pop().unwrap();
    assert!(first.is_canceled(), "the older request was dropped");
    assert!(first.send(Ok(reply(vec![add_edge("a", "c")]))).is_err());

    newest.send(Ok(reply(vec![add_edge("b", "c")]))).unwrap();
    cx.run_until_parked();
    let current = view.read_with(cx, |view, _| view.ghosts().current().cloned());
    assert_eq!(current, Some(add_edge("b", "c")));
}

#[gpui::test]
async fn closing_the_tab_drops_its_request(cx: &mut TestAppContext) {
    init(cx, false);
    let fake = fake(cx, Mode::Hold);
    let temp = TempDir::new().unwrap();
    let (task, work) = seeded(cx, &temp, false, |_| {}).await;
    let store = store(cx, &temp);
    let view = open(cx, &task, "flow", &store, &work);

    select(&view, "a", cx);
    idle(cx);
    assert_eq!(fake.calls(), 1);
    let weak = view.downgrade();
    drop(view);
    // The tab is released when the app next flushes its effects.
    cx.update(|_| {});
    cx.run_until_parked();
    assert!(weak.upgrade().is_none(), "the tab is closed");

    let held = fake.take_held();
    assert!(
        held[0].is_canceled(),
        "the closed tab's request was dropped"
    );
    assert!(!cx.update(|cx| suggest_status(cx)).fetching);
}

#[gpui::test]
async fn a_commit_asks_at_once(cx: &mut TestAppContext) {
    init(cx, true);
    let fake = fake(cx, Mode::Reply(reply(vec![add_edge("a", "b")])));
    let temp = TempDir::new().unwrap();
    let (task, work) = seeded(cx, &temp, true, |_| {}).await;
    let store = store(cx, &temp);
    let view = open(cx, &task, "flow", &store, &work);

    select(&view, "a", cx);
    view.update(cx, |view, cx| {
        commit(
            view,
            "add box",
            vec![DiagramEdit::AddNode(boxed("d", 660))],
            cx,
        )
        .unwrap();
    });
    cx.run_until_parked();
    assert_eq!(fake.calls(), 1, "asked without waiting for the idle time");
    assert!(showing(&view, cx));
}
