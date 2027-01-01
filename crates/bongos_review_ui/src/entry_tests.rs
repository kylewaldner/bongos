//! Tests of the entry commands: `task: new review`, the picker model, `review: start`,
//! `review: exit`, the trunk diff and `review: ask agent`. GitHub is the counting fake; no process
//! of the CLI runs, and every test makes its own temporary directories.

use std::cell::RefCell;
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use bongos_review_model::{
    Checks, FakeClock, GhError, Operation, PrKey, PrState, RefName, StackEntry, parse_pr_ref,
};
use bongos_work::{Focus, RowChipsRegistry, WorkDirs, WorkStore};
use bongos_work_model::store::WorkTree;
use fs::{FakeFs, RealFs};
use futures::StreamExt as _;
use futures::channel::mpsc;
use gpui::{
    AppContext as _, BorrowAppContext as _, Entity, TestAppContext, VisualTestContext, WindowHandle,
};
use project::Project;
use settings::{Settings as _, SettingsStore};
use theme::LoadThemes;
use workspace::item::test::TestItem;
use workspace::{MultiWorkspace, Workspace};

use crate::entry::{
    self, CUMULATIVE_FOOTER, NO_PROJECT, PickerHost, PickerPurpose, PrPickerItem, PrPickerModel,
    THIS_TAB, parse_review_url, review_prs, set_picker_host, tests_support::Dispatched,
};
use crate::start_dialog::StartDialog;
use crate::view::ReviewView;
use bongos_review::objects_fixture::Fixture;
use bongos_review::state::ViewStateStore;
use bongos_review::store::{PrData, ReviewStore};
use bongos_review::store_fixture::work::{seed, wait_for_status, write};
use bongos_review::store_fixture::{Setup, pull_request, simple_pr};

const URL: &str = "https://github.com/acme/widgets/pull/2";
const START: u64 = 1_700_000_000;

fn init_test(cx: &mut TestAppContext) {
    cx.update(|cx| {
        let store = SettingsStore::test(cx);
        cx.set_global(store);
        theme_settings::init(LoadThemes::JustBase, cx);
        language::language_settings::AllLanguageSettings::register(cx);
        editor::init(cx);
        project::project_settings::ProjectSettings::register(cx);
        project::WorktreeSettings::register(cx);
        workspace::WorkspaceSettings::register(cx);
        command_palette_hooks::init(cx);
        bongos_minibuffer::init(cx);
        crate::entry::init(cx);
    });
}

/// Starts the work store over `root` and turns Review mode on.
fn start_work(root: &Path, cx: &mut TestAppContext) -> Entity<WorkStore> {
    cx.update(|cx| {
        let fs = Arc::new(RealFs::new(None, cx.background_executor().clone()));
        bongos_work::WorkSettings::register(cx);
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.review.get_or_insert_default().enabled = Some(true);
                content.work.get_or_insert_default().enabled = Some(true);
                content.project_repository.get_or_insert_default().enabled = Some(false);
            });
        });
        bongos_work::init(fs, WorkDirs::for_test(root.to_path_buf()), cx);
        WorkStore::global(cx).expect("the work store")
    })
}

pub(crate) struct Rig {
    pub(crate) setup: Setup,
    pub(crate) work: Entity<WorkStore>,
    pub(crate) workspace: Entity<Workspace>,
    pub(crate) head: String,
    _root: tempfile::TempDir,
}

/// A window, the work store holding the seeded project (or none), the counting fake GitHub knowing
/// `acme/widgets#2`, and the review store over a temporary repository.
pub(crate) async fn rig(
    with_project: bool,
    cx: &mut TestAppContext,
) -> (Rig, &mut VisualTestContext) {
    init_test(cx);
    let fixture = Fixture::new();
    let head = simple_pr(&fixture);
    let setup = Setup::new(fixture, cx);
    setup.fake.set_pr(pull_request(&head, "main"));
    cx.update(|cx| ReviewStore::set_global(setup.store.clone(), cx));

    let root_dir = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(root_dir.path())
        .unwrap()
        .join("bongos");
    std::fs::create_dir_all(&root).unwrap();
    if with_project {
        seed(&root);
    }
    let work = start_work(&root, cx);
    if with_project {
        wait_for_status(&work, bongos_work_model::Status::Open, cx).await;
    } else {
        wait_for_tree(&work, cx).await;
    }

    let fs = FakeFs::new(cx.background_executor.clone());
    let project = Project::test(fs, [], cx).await;
    let window: WindowHandle<MultiWorkspace> =
        cx.add_window(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let workspace = window
        .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
        .unwrap();
    let cx = VisualTestContext::from_window(window.into(), cx).into_mut();
    (
        Rig {
            setup,
            work,
            workspace,
            head,
            _root: root_dir,
        },
        cx,
    )
}

/// Waits until the work store has a tree.
async fn wait_for_tree(work: &Entity<WorkStore>, cx: &mut TestAppContext) {
    let (sender, mut changed) = mpsc::unbounded();
    let _subscription = cx.update(|cx| {
        cx.subscribe(work, move |_, _: &bongos_work::WorkStoreEvent, _| {
            sender.unbounded_send(()).ok();
        })
    });
    while work.read_with(cx, |work, _| work.snapshot().is_none()) {
        changed.next().await.unwrap();
    }
}

fn tree(rig: &Rig, cx: &mut VisualTestContext) -> Arc<WorkTree> {
    rig.work.read_with(cx, |work, _| work.snapshot().unwrap())
}

fn task_count(rig: &Rig, cx: &mut VisualTestContext) -> usize {
    tree(rig, cx).tasks().len()
}

fn dispatched(cx: &mut VisualTestContext) -> Vec<String> {
    cx.update(|_, cx| cx.default_global::<Dispatched>().0.clone())
}

pub(crate) fn active_review(rig: &Rig, cx: &mut VisualTestContext) -> Option<Entity<ReviewView>> {
    rig.workspace.read_with(cx, |workspace, cx| {
        workspace.active_item_as::<ReviewView>(cx)
    })
}

pub(crate) fn key(text: &str) -> PrKey {
    parse_pr_ref(text).unwrap()
}

async fn new_review(
    rig: &Rig,
    text: &str,
    cx: &mut VisualTestContext,
) -> Result<entry::Opened, String> {
    let task = rig.workspace.update_in(cx, |workspace, window, cx| {
        entry::new_review(workspace, text, window, cx)
    });
    task.await
}

#[gpui::test]
async fn an_invalid_url_creates_nothing(cx: &mut TestAppContext) {
    let (rig, cx) = rig(true, cx).await;
    let before = task_count(&rig, cx);
    for text in [
        "not a url",
        "https://example.com/acme/widgets/pull/2",
        "https://github.com/acme/widgets/pull/2 --repo x; rm -rf /",
        "",
    ] {
        assert!(new_review(&rig, text, cx).await.is_err(), "{text:?}");
    }
    assert_eq!(task_count(&rig, cx), before);
    assert_eq!(rig.setup.client.calls(Operation::FetchPr), 0);
    assert_eq!(rig.setup.client.calls(Operation::FetchThreads), 0);
    assert!(active_review(&rig, cx).is_none());
}

#[gpui::test]
async fn a_valid_url_opens_the_tab_after_one_fetch_of_each(cx: &mut TestAppContext) {
    let (rig, cx) = rig(true, cx).await;
    let before = task_count(&rig, cx);

    let opened = new_review(&rig, URL, cx).await.expect("the review opens");

    assert_eq!(task_count(&rig, cx), before + 1);
    assert_eq!(rig.setup.client.calls(Operation::FetchPr), 1);
    assert_eq!(rig.setup.client.calls(Operation::FetchThreads), 1);
    assert!(opened.offline.is_none());
    // No repository matches: nothing is started.
    assert!(!opened.started);
    assert!(dispatched(cx).is_empty());

    let tree = tree(&rig, cx);
    let file = tree
        .task_by_id(&opened.task_id)
        .and_then(|task| task.file.as_ref())
        .expect("the task");
    assert_eq!(file.kind, bongos_work_model::Kind::Review);
    let result = file.result.as_ref().expect("the result");
    assert_eq!(result.kind, bongos_work_model::ResultKind::Pr);
    assert_eq!(result.url.as_deref(), Some(URL));
    assert_eq!(result.state, Some(bongos_work_model::ResultState::Open));
    assert_eq!(review_prs(file), [key("acme/widgets#2")]);

    let view = active_review(&rig, cx).expect("the Review tab is active");
    assert_eq!(
        view.read_with(cx, |view, cx| view.key(cx)),
        key("acme/widgets#2")
    );
    assert!(
        rig.workspace
            .read_with(cx, |workspace, cx| workspace
                .active_modal::<StartDialog>(cx))
            .is_some(),
        "the start dialog is open"
    );
    let chips = cx.update(|_, cx| RowChipsRegistry::chips(&opened.task_id, cx));
    assert_eq!(chips, ["review"]);
    let other = cx.update(|_, cx| RowChipsRegistry::chips("someone-else", cx));
    assert!(other.is_empty());
}

#[gpui::test]
async fn no_project_refuses_and_makes_nothing(cx: &mut TestAppContext) {
    let (rig, cx) = rig(false, cx).await;

    let refused = new_review(&rig, URL, cx).await.err();

    assert_eq!(refused.as_deref(), Some(NO_PROJECT));
    assert_eq!(NO_PROJECT, "create a project first");
    assert_eq!(task_count(&rig, cx), 0);
    assert_eq!(rig.setup.client.calls(Operation::FetchPr), 0);
}

#[gpui::test]
async fn a_failed_first_fetch_keeps_the_task_and_opens_offline(cx: &mut TestAppContext) {
    let (rig, cx) = rig(true, cx).await;
    let before = task_count(&rig, cx);
    rig.setup
        .fake
        .fail_next(Operation::FetchPr, GhError::Offline);

    let opened = new_review(&rig, URL, cx)
        .await
        .expect("the tab opens offline");

    assert!(opened.offline.is_some());
    assert_eq!(task_count(&rig, cx), before + 1);
    assert!(tree(&rig, cx).task_by_id(&opened.task_id).is_some());
    assert!(active_review(&rig, cx).is_some());
    assert!(
        opened
            .view
            .read_with(cx, |view, cx| view.top_bar(cx))
            .is_none(),
        "nothing was fetched"
    );
}

/// Gives the seeded leaf `l1` the result `result` (TOML).
pub(crate) fn give_result(rig: &Rig, result: &str, cx: &mut VisualTestContext) {
    let leaf = tree(rig, cx)
        .task_by_id("l1")
        .map(|task| task.dir.join("task.toml"))
        .expect("the seeded leaf");
    let text = format!(
        "{}\n{result}\n",
        bongos_review::store_fixture::work::task_toml("open")
    );
    write(&leaf, &text);
}

pub(crate) async fn wait_for_prs(rig: &Rig, count: usize, cx: &mut VisualTestContext) {
    let (sender, mut changed) = mpsc::unbounded();
    let _subscription = cx.update(|_, cx| {
        cx.subscribe(&rig.work, move |_, _: &bongos_work::WorkStoreEvent, _| {
            sender.unbounded_send(()).ok();
        })
    });
    loop {
        let found = tree(rig, cx)
            .task_by_id("l1")
            .and_then(|task| task.file.as_ref().map(|file| review_prs(file).len()));
        if found == Some(count) {
            return;
        }
        changed.next().await.unwrap();
    }
}

fn focus_review_task(cx: &mut VisualTestContext) {
    cx.update(|_, cx| {
        let focus = Focus::global(cx).expect("the focus");
        focus.update(cx, |focus, cx| focus.set(Some("l1".to_string()), cx));
    });
}

type Shown = Rc<RefCell<Vec<(PrPickerModel, PickerPurpose)>>>;

fn count_pickers(cx: &mut VisualTestContext) -> Shown {
    let shown: Shown = Rc::new(RefCell::new(Vec::new()));
    let host: PickerHost = {
        let shown = shown.clone();
        Rc::new(move |model, purpose, _, _, _| shown.borrow_mut().push((model, purpose)))
    };
    cx.update(|_, cx| set_picker_host(Some(host), cx));
    shown
}

#[gpui::test]
async fn one_pull_request_skips_the_picker(cx: &mut TestAppContext) {
    let (rig, cx) = rig(true, cx).await;
    give_result(
        &rig,
        "[result]\nkind = \"pr\"\nurl = \"https://github.com/acme/widgets/pull/2\"\nstate = \"open\"",
        cx,
    );
    wait_for_prs(&rig, 1, cx).await;
    focus_review_task(cx);
    let pickers = count_pickers(cx);

    rig.workspace.update_in(cx, |workspace, window, cx| {
        entry::start(workspace, window, cx)
    });

    assert!(pickers.borrow().is_empty());
    let view = active_review(&rig, cx).expect("the tab opened");
    assert_eq!(
        view.read_with(cx, |view, cx| view.key(cx)),
        key("acme/widgets#2")
    );
}

#[gpui::test]
async fn three_pull_requests_show_all_three_and_open_the_chosen_one(cx: &mut TestAppContext) {
    let (rig, cx) = rig(true, cx).await;
    give_result(
        &rig,
        "[result]\nkind = \"prs\"\nurls = [\"https://github.com/acme/widgets/pull/1\", \
         \"https://github.com/acme/widgets/pull/2\", \"https://github.com/acme/widgets/pull/3\"]",
        cx,
    );
    wait_for_prs(&rig, 3, cx).await;
    focus_review_task(cx);
    let pickers = count_pickers(cx);

    rig.workspace.update_in(cx, |workspace, window, cx| {
        entry::start(workspace, window, cx)
    });

    assert!(
        active_review(&rig, cx).is_none(),
        "nothing opens before a choice"
    );
    let (model, purpose) = pickers.borrow()[0].clone();
    assert_eq!(purpose, PickerPurpose::Start);
    let numbers: Vec<u64> = model.visible().iter().map(|item| item.number).collect();
    assert_eq!(numbers, [1, 2, 3]);
    assert_eq!(model.position_label(), "1/3");

    let chosen = key("acme/widgets#3");
    let view = rig
        .workspace
        .update_in(cx, |workspace, window, cx| {
            entry::choose(workspace, "l1", purpose, chosen.clone(), window, cx)
        })
        .expect("the chosen pull request opens");
    assert_eq!(view.read_with(cx, |view, cx| view.key(cx)), chosen);
    assert_eq!(
        active_review(&rig, cx).map(|view| view.read_with(cx, |view, cx| view.key(cx))),
        Some(chosen)
    );
    // A picker made now marks the open tab and starts on it.
    let reopened = cx.update(|_, cx| {
        entry::picker_model(
            "l1",
            &[key("acme/widgets#1"), key("acme/widgets#3")],
            SystemTime::now(),
            cx,
        )
    });
    assert_eq!(reopened.selected_item().map(|item| item.number), Some(3));
    assert_eq!(
        reopened.selected_item().and_then(PrPickerItem::marker),
        Some(THIS_TAB)
    );
}

fn set_review_enabled(enabled: bool, cx: &mut VisualTestContext) {
    cx.update(|_, cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.review.get_or_insert_default().enabled = Some(enabled);
            });
        });
    });
}

#[gpui::test]
async fn choose_refuses_a_key_the_task_does_not_have(cx: &mut TestAppContext) {
    let (rig, cx) = rig(true, cx).await;
    give_result(
        &rig,
        "[result]\nkind = \"pr\"\nurl = \"https://github.com/acme/widgets/pull/2\"\nstate = \"open\"",
        cx,
    );
    wait_for_prs(&rig, 1, cx).await;

    let refused = rig.workspace.update_in(cx, |workspace, window, cx| {
        entry::choose(
            workspace,
            "l1",
            PickerPurpose::Start,
            key("acme/widgets#9"),
            window,
            cx,
        )
    });

    assert!(refused.is_err());
    assert!(active_review(&rig, cx).is_none(), "nothing opened");
}

#[gpui::test]
async fn switch_does_not_load_into_the_tab_of_another_task(cx: &mut TestAppContext) {
    let (rig, cx) = rig(true, cx).await;
    give_result(
        &rig,
        "[result]\nkind = \"prs\"\nurls = [\"https://github.com/acme/widgets/pull/2\", \
         \"https://github.com/acme/widgets/pull/3\"]",
        cx,
    );
    wait_for_prs(&rig, 2, cx).await;
    let other = rig
        .workspace
        .update_in(cx, |workspace, window, cx| {
            entry::open_tab(workspace, "other", key("acme/widgets#2"), None, window, cx)
        })
        .expect("the tab of the other task opens");

    let chosen = rig
        .workspace
        .update_in(cx, |workspace, window, cx| {
            entry::choose(
                workspace,
                "l1",
                PickerPurpose::Switch,
                key("acme/widgets#3"),
                window,
                cx,
            )
        })
        .expect("the choice opens");

    assert_ne!(chosen.entity_id(), other.entity_id());
    assert_eq!(
        other.read_with(cx, |view, cx| view.key(cx)),
        key("acme/widgets#2")
    );
    assert_eq!(
        chosen.read_with(cx, |view, _| view.task_id().to_string()),
        "l1"
    );
}

#[gpui::test]
async fn nothing_is_created_or_opened_while_review_is_off(cx: &mut TestAppContext) {
    let (rig, cx) = rig(true, cx).await;
    let before = task_count(&rig, cx);
    set_review_enabled(false, cx);

    let refused = new_review(&rig, URL, cx).await;

    assert!(refused.is_err());
    assert_eq!(task_count(&rig, cx), before);
    assert!(active_review(&rig, cx).is_none());
    assert_eq!(rig.setup.client.calls(Operation::FetchPr), 0);
    let chosen = rig.workspace.update_in(cx, |workspace, window, cx| {
        entry::choose(
            workspace,
            "l1",
            PickerPurpose::Start,
            key("acme/widgets#2"),
            window,
            cx,
        )
    });
    assert!(chosen.is_err());
    assert!(active_review(&rig, cx).is_none());
}

pub(crate) fn stacked(head: &str) -> PrData {
    let mut pr = pull_request(head, "invoice-rounding-1");
    pr.checks = Checks {
        passed: 5,
        failed: 0,
        pending: 1,
    };
    PrData {
        pr,
        threads: Vec::new(),
        stack: vec![StackEntry {
            key: key("acme/widgets#1"),
            title: "Add the parent".into(),
            state: PrState::Open,
            base_ref: RefName::new("main").unwrap(),
            head_ref: RefName::new("invoice-rounding-1").unwrap(),
        }],
        files: Vec::new(),
        fetched_at: SystemTime::UNIX_EPOCH + Duration::from_secs(START - 180),
    }
}

#[gpui::test]
async fn the_trunk_diff_is_labelled_and_toggles(cx: &mut TestAppContext) {
    let (rig, cx) = rig(true, cx).await;
    let state_dir = tempfile::tempdir().unwrap();
    let session = rig.setup.session(cx);
    let data = stacked(&rig.head);
    session.update(cx, |session, cx| session.set_data_for_test(data, cx));
    let clock = Arc::new(FakeClock::at_unix_seconds(START));
    let view = cx.new(|cx| {
        ReviewView::with_notes_file(
            session.clone(),
            ViewStateStore::new(state_dir.path().to_path_buf()),
            clock,
            None,
            cx,
        )
    });
    rig.workspace.update_in(cx, |workspace, window, cx| {
        workspace.add_item_to_active_pane(Box::new(view.clone()), None, true, window, cx)
    });

    let before = view.read_with(cx, |view, cx| view.top_bar(cx).unwrap().base_label);
    assert_eq!(before, "against invoice-rounding-1");
    assert!(cx.update(|_, cx| entry::trunk_label(&view, cx)).is_none());

    let label = rig
        .workspace
        .update(cx, |workspace, cx| entry::diff_against_trunk(workspace, cx));
    assert_eq!(label.as_deref(), Some("against main (cumulative)"));
    assert_eq!(
        cx.update(|_, cx| entry::trunk_label(&view, cx)).as_deref(),
        Some("against main (cumulative)")
    );
    let model = PrPickerModel::new(Vec::new(), cx.update(|_, cx| entry::trunk_label(&view, cx)));
    assert_eq!(model.footer(), Some(CUMULATIVE_FOOTER));
    assert_eq!(model.trunk(), Some("against main (cumulative)"));

    // A second use swaps back.
    let label = rig
        .workspace
        .update(cx, |workspace, cx| entry::diff_against_trunk(workspace, cx));
    assert_eq!(label.as_deref(), Some("against invoice-rounding-1"));
    assert_eq!(PrPickerModel::new(Vec::new(), None).footer(), None);
}

#[gpui::test]
async fn exit_reactivates_the_item_that_was_active_on_entering(cx: &mut TestAppContext) {
    let (rig, cx) = rig(true, cx).await;
    let other = cx.new(TestItem::new);
    rig.workspace.update_in(cx, |workspace, window, cx| {
        workspace.add_item_to_active_pane(Box::new(other.clone()), None, true, window, cx)
    });
    let other_id = other.entity_id();

    let view = rig
        .workspace
        .update_in(cx, |workspace, window, cx| {
            entry::open_tab(workspace, "l1", key("acme/widgets#2"), None, window, cx)
        })
        .expect("the tab opens");
    assert_eq!(
        active_review(&rig, cx).map(|view| view.entity_id()),
        Some(view.entity_id())
    );

    let closed = rig.workspace.update_in(cx, |workspace, window, cx| {
        entry::exit(workspace, window, cx)
    });

    assert!(closed);
    assert!(active_review(&rig, cx).is_none());
    let active = rig.workspace.read_with(cx, |workspace, cx| {
        workspace.active_item(cx).map(|item| item.item_id())
    });
    assert_eq!(active, Some(other_id));
    // Nothing is left to exit.
    let again = rig.workspace.update_in(cx, |workspace, window, cx| {
        entry::exit(workspace, window, cx)
    });
    assert!(!again);
}

#[gpui::test]
async fn ask_agent_dispatches_the_review_chat_on_the_task(cx: &mut TestAppContext) {
    let (rig, cx) = rig(true, cx).await;
    rig.workspace
        .update_in(cx, |workspace, window, cx| {
            entry::open_tab(workspace, "l1", key("acme/widgets#2"), None, window, cx)
        })
        .expect("the tab opens");

    let task = rig.workspace.update_in(cx, |workspace, window, cx| {
        entry::ask_agent(workspace, window, cx)
    });

    assert_eq!(task.as_deref(), Some("l1"));
    assert_eq!(dispatched(cx), ["chat::NewReview"]);
    let focused = cx.update(|_, cx| {
        Focus::global(cx).and_then(|focus| focus.read(cx).task_id().map(str::to_string))
    });
    assert_eq!(focused.as_deref(), Some("l1"));
}

fn items(count: u64) -> Vec<PrPickerItem> {
    (1..=count)
        .map(|number| {
            let key = key(&format!("acme/widgets#{number}"));
            let mut item = PrPickerItem::unfetched(key, number == 2);
            item.title = format!("Round the invoice {number}");
            item.head_branch = format!("rounding-{number}");
            item
        })
        .collect()
}

#[test]
fn the_picker_filters_by_number_title_and_branch_and_counts_its_position() {
    let mut model = PrPickerModel::new(items(4), None);
    // The pull request of the open tab starts selected.
    assert_eq!(model.position_label(), "2/4");
    assert_eq!(
        model.selected_item().and_then(PrPickerItem::marker),
        Some(THIS_TAB)
    );
    assert_eq!(model.footer(), None);

    model.set_query("#3");
    assert_eq!(model.visible().len(), 1);
    assert_eq!(model.confirm(), Some(key("acme/widgets#3")));
    assert_eq!(model.position_label(), "1/1");

    model.set_query("rounding-4");
    assert_eq!(model.confirm(), Some(key("acme/widgets#4")));
    model.set_query("INVOICE 9");
    assert_eq!(model.position_label(), "0/0");
    assert_eq!(model.confirm(), None);
    assert_eq!(model.preview(), None);

    model.set_query("");
    assert_eq!(model.visible().len(), 4);
    model.select(3);
    model.move_selection(1);
    assert_eq!(model.position_label(), "1/4");
    model.move_selection(-1);
    assert_eq!(model.position_label(), "4/4");
}

#[test]
fn the_preview_shows_the_stack_position() {
    let data = stacked(&"a".repeat(40));
    let item = PrPickerItem::from_data(
        &data,
        SystemTime::UNIX_EPOCH + Duration::from_secs(START),
        false,
    );
    assert_eq!(item.stack_position, Some((2, 2)));
    assert_eq!(item.age, "3 minutes ago");
    let model = PrPickerModel::new(vec![item], None);
    assert_eq!(
        model.preview().and_then(|preview| preview.stack).as_deref(),
        Some("2/2")
    );
}

#[test]
fn a_pasted_url_is_read_before_anything_runs() {
    assert!(parse_review_url(URL).is_ok());
    assert!(parse_review_url("gh pr checkout 2; echo hi").is_err());
    assert!(parse_review_url("--repo=evil/x#1").is_err());
}
