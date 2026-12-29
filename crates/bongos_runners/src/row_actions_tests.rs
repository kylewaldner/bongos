//! Tests of the row actions of a runners view: each calls the command that already does it, on
//! the run captured when the key was pressed. Hosted commands run over a fake forge and scripted
//! prompt answers; the workflow commands are recorded by stand-in handlers that ask the
//! run-at-point provider, as the real ones do.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use bongos_forge::{CallOptions, FakeForge, RepoRef};
use bongos_hosted_ui::seam::Seam;
use bongos_lanes_model::LaneState;
use bongos_project_repo::{Git, Location, ProjectRepo};
use bongos_runners_model::{RowKey, RunKey};
use bongos_unattended_model::ledger::JobRow;
use bongos_workflow_ui::workflow;
use editor::Editor;
use gpui::{Action as _, Entity, TestAppContext};
use language::Point;

use crate::row_actions::{run_at_point, set_focus_task_hook, task_at_point};
use crate::view_tests::{
    FakeRunners, MINUTE, NOW, World, fixture, job, lane, rfc3339, running_key, setup,
};
use crate::{
    CancelRun, JumpToTask, LOG_ON_GITHUB, NO_HOSTED_RUN, NO_RUN_AT_POINT, OpenInBrowser, OpenRun,
    Refresh, RunnersView,
};

const RUN_URL: &str = "https://github.com/owner/project/actions/runs/7";
const OTHER_URL: &str = "https://github.com/owner/project/actions/runs/9";

/// A running hosted job of `task`, mirrored to the ledger, at `url`.
fn hosted_row(task: &str, url: &str, started_ago: i64) -> JobRow {
    serde_json::from_value(serde_json::json!({
        "run": format!("hosted-{started_ago}"),
        "lane": "lane-1",
        "workflow": "implement step",
        "task": task,
        "subject": format!("task:{task}"),
        "started": rfc3339(NOW - started_ago * MINUTE),
        "outcome": "running",
        "system": "github",
        "runs_on": "github-hosted",
        "run_url": url,
    }))
    .expect("a job row")
}

fn hosted_key(task: &str, url: &str) -> RowKey {
    RowKey::run(task, RunKey::Url(url.to_string()))
}

/// The project `slug`'s repository, in a temp dir; nothing runs git.
fn repo(slug: &str, temp: &tempfile::TempDir) -> ProjectRepo {
    let folder = temp.path().join(slug);
    let location = Location {
        id: format!("{slug}-id"),
        folder: folder.clone(),
        repository: folder.join("repository"),
        working_copies: folder.join("working-copies"),
        state: folder.join("state"),
        files: folder.join("files"),
        remote: None,
        converted_from: None,
    };
    ProjectRepo::new(location, Git::at(folder.join("no-git")))
}

/// Project `slug` under shared authority, with its repository and a hosted run at `RUN_URL`.
fn hosted_fixture(slug: &str, temp: &tempfile::TempDir) -> Rc<FakeRunners> {
    let source = fixture("build", "usage");
    source
        .jobs
        .borrow_mut()
        .push(hosted_row("usage", RUN_URL, 5));
    *source.lanes.note.borrow_mut() = Some("shared state on github".to_string());
    *source.repo.borrow_mut() = Some(repo(slug, temp));
    source
}

/// What the stand-in workflow handlers saw: the command and the provider's answer.
type Seen = Rc<RefCell<Vec<(&'static str, Option<String>)>>>;

/// Stands in for the workflow commands `ShowRun` and `Cancel`: each records which run the
/// run-at-point provider answers, the run the real command acts on.
fn record_workflow_commands(world: &mut World) -> Seen {
    let seen: Seen = Rc::default();
    let workspace = world.workspace.clone();
    let shown = seen.clone();
    let cancelled = seen.clone();
    world.cx.update(|_, cx| {
        workspace.update(cx, |workspace, _| {
            workspace.register_action(move |workspace, _: &workflow::ShowRun, window, cx| {
                shown
                    .borrow_mut()
                    .push(("show", run_at_point(workspace, window, cx)));
            });
            workspace.register_action(move |workspace, _: &workflow::Cancel, window, cx| {
                cancelled
                    .borrow_mut()
                    .push(("cancel", run_at_point(workspace, window, cx)));
            });
        })
    });
    seen
}

fn put_on(world: &mut World, view: &Entity<RunnersView>, key: &RowKey) {
    let line = world.line_of(view, key).expect("the row is drawn");
    world.put_cursor(view, Point::new(line as u32, 2));
}

fn messages(world: &World) -> Vec<String> {
    world.messages.borrow().clone()
}

fn run_info(id: u64, status: &str) -> bongos_forge::RunInfo {
    bongos_forge::RunInfo {
        id,
        status: status.to_string(),
        conclusion: None,
        attempt: 1,
        workflow: String::new(),
        url: String::new(),
        created_at: String::new(),
        name: format!("bongos lane-{id}"),
    }
}

fn proposal() -> bongos_hosted::set_up::Proposal {
    bongos_hosted::set_up::propose(&bongos_hosted::set_up::SetUpInput {
        local_authority: false,
        plan: bongos_hosted_model::plan::fixtures::private_with_host().build(),
        options: bongos_hosted_model::generate::GenerateOptions {
            definitions_commit: "0123456789abcdef0123456789abcdef01234567".into(),
        },
        call: CallOptions::default(),
        project_repository: RepoRef::parse("owner/project"),
    })
    .expect("a proposal")
}

/// The hosted commands' seam over a fake forge with runs 7 and 9 live, a proposal and a cancel
/// target that need no project state.
fn cancel_seam() -> (Seam, Arc<FakeForge>) {
    let forge = FakeForge::new();
    forge.default_runs_list(Ok(vec![run_info(7, "in_progress"), run_info(9, "queued")]));
    let proposal = proposal();
    let seam = Seam {
        forge: forge.clone(),
        proposal: Arc::new(move |_, _| Ok(proposal.clone())),
        target: Arc::new(|_, read, run| {
            Ok(bongos_hosted_ui::cancel::CancelTarget {
                run_id: run.run_id,
                host: read.host.clone(),
                call: read.call.clone(),
                progress_seconds: read.progress_seconds,
                lane_holds_task: false,
            })
        }),
        ..Seam::default()
    };
    (seam, forge)
}

fn active_editor_text(world: &mut World) -> Option<String> {
    let workspace = world.workspace.clone();
    world.cx.update(|_, cx| {
        let editor = workspace.read(cx).active_item_as::<Editor>(cx)?;
        Some(editor.read(cx).text(cx))
    })
}

#[gpui::test]
async fn ret_on_a_local_row_opens_its_run_view(cx: &mut TestAppContext) {
    let mut world = setup(true, cx).await;
    let seen = record_workflow_commands(&mut world);
    world.add("alpha", fixture("build", "usage"));
    let view = world.open("alpha");
    put_on(&mut world, &view, &running_key("build", "usage"));
    world.run(OpenRun);
    assert_eq!(*seen.borrow(), [("show", Some("build-run".to_string()))]);
    // The capture lasts only while the command runs.
    let after = world.cx.update(|_, cx| {
        cx.try_global::<crate::row_actions::CapturedRun>()
            .and_then(|run| run.0.clone())
    });
    assert_eq!(after, None);
}

#[gpui::test]
async fn ret_on_a_heading_folds_and_unfolds_the_group(cx: &mut TestAppContext) {
    let mut world = setup(true, cx).await;
    let seen = record_workflow_commands(&mut world);
    world.add("alpha", fixture("build", "usage"));
    let view = world.open("alpha");
    let run = running_key("build", "usage");
    put_on(&mut world, &view, &RowKey::group("usage"));
    world.run(OpenRun);
    assert_eq!(world.line_of(&view, &run), None, "the group is folded");
    world.run(OpenRun);
    assert!(
        world.line_of(&view, &run).is_some(),
        "the group is open again"
    );
    assert!(seen.borrow().is_empty(), "no run command ran");
}

#[gpui::test]
async fn ret_on_a_hosted_run_opens_its_record(cx: &mut TestAppContext) {
    let temp = tempfile::TempDir::new().unwrap();
    let mut world = setup(true, cx).await;
    let seen = record_workflow_commands(&mut world);
    world.add("alpha", hosted_fixture("alpha", &temp));
    let view = world.open("alpha");
    put_on(&mut world, &view, &hosted_key("usage", RUN_URL));
    world.run(OpenRun);
    let text = active_editor_text(&mut world).expect("a text buffer is in front");
    assert!(text.contains(RUN_URL), "{text}");
    assert!(text.contains("lane: lane-1"), "{text}");
    assert!(
        text.contains("\"run_url\""),
        "the ledger row is shown: {text}"
    );
    assert_eq!(text.trim_end().lines().last(), Some(LOG_ON_GITHUB));
    assert!(seen.borrow().is_empty(), "no local run view opens");
}

#[gpui::test]
async fn t_focuses_the_rows_task(cx: &mut TestAppContext) {
    let mut world = setup(true, cx).await;
    let focused = Rc::new(RefCell::new(Vec::new()));
    let recording = focused.clone();
    world.cx.update(|_, cx| {
        set_focus_task_hook(
            move |task, _, _, _| recording.borrow_mut().push(task.to_string()),
            cx,
        )
    });
    world.add("alpha", fixture("build", "usage"));
    let view = world.open("alpha");
    put_on(&mut world, &view, &running_key("build", "usage"));
    world.run(JumpToTask);
    assert_eq!(*focused.borrow(), ["usage".to_string()]);
    // Task commands from M-x take the row's task too.
    let workspace = world.workspace.clone();
    let at_point = world
        .cx
        .update(|window, cx| task_at_point(workspace.read(cx), window, cx));
    assert_eq!(at_point.as_deref(), Some("usage"));
}

#[gpui::test]
async fn b_on_a_hosted_row_opens_its_url(cx: &mut TestAppContext) {
    let temp = tempfile::TempDir::new().unwrap();
    let mut world = setup(true, cx).await;
    world.add("alpha", hosted_fixture("alpha", &temp));
    let view = world.open("alpha");
    put_on(&mut world, &view, &hosted_key("usage", RUN_URL));
    world.run(OpenInBrowser);
    assert_eq!(world.cx.opened_url().as_deref(), Some(RUN_URL));
    assert!(messages(&world).is_empty());
}

#[gpui::test]
async fn b_on_a_local_row_says_there_is_none_and_opens_nothing(cx: &mut TestAppContext) {
    let mut world = setup(true, cx).await;
    world.add("alpha", fixture("build", "usage"));
    let view = world.open("alpha");
    put_on(&mut world, &view, &running_key("build", "usage"));
    world.run(OpenInBrowser);
    assert_eq!(world.cx.opened_url(), None);
    assert_eq!(messages(&world), [NO_HOSTED_RUN.to_string()]);
}

#[gpui::test]
async fn k_on_a_hosted_row_asks_about_that_run_and_keep_writes_nothing(cx: &mut TestAppContext) {
    let temp = tempfile::TempDir::new().unwrap();
    let mut world = setup(true, cx).await;
    let (seam, forge) = cancel_seam();
    world.cx.update(|_, cx| cx.set_global(seam));
    world.add("alpha", hosted_fixture("alpha", &temp));
    let view = world.open("alpha");
    put_on(&mut world, &view, &hosted_key("usage", RUN_URL));
    let before = active_editor_text(&mut world);
    world.run(CancelRun);
    let (question, _) = world
        .cx
        .pending_prompt()
        .expect("the confirmation is asked");
    assert_eq!(question, "Ask run 7 to cancel?");
    world.cx.simulate_prompt_answer("Keep");
    world.cx.run_until_parked();
    assert!(world.cx.pending_prompt().is_none());
    let methods: Vec<&str> = forge.calls().iter().map(|call| call.method).collect();
    assert!(
        methods.iter().all(|method| *method == "runs_list"),
        "only the live runs are read: {methods:?}"
    );
    assert_eq!(
        active_editor_text(&mut world),
        before,
        "no outcome is shown"
    );
    assert!(world.active_view().is_some(), "the chart stays in front");
}

#[gpui::test]
async fn k_on_a_local_row_cancels_that_run_only(cx: &mut TestAppContext) {
    let mut world = setup(true, cx).await;
    let seen = record_workflow_commands(&mut world);
    let source = fixture("build", "usage");
    {
        let mut status = source.lanes.status.borrow_mut();
        let status = status.as_mut().expect("the status reads");
        let mut other = lane("build", 4, LaneState::Running, Some("aardvark"));
        other.job = Some(job("build-early", "aardvark", 50));
        status.lanes.push(other);
    }
    world.add("alpha", source);
    let view = world.open("alpha");
    put_on(&mut world, &view, &running_key("build", "usage"));
    world.run(CancelRun);
    assert_eq!(*seen.borrow(), [("cancel", Some("build-run".to_string()))]);
}

#[gpui::test]
async fn g_syncs_only_this_project_and_redraws(cx: &mut TestAppContext) {
    let temp = tempfile::TempDir::new().unwrap();
    let mut world = setup(true, cx).await;
    let read = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let reading = read.clone();
    let seam = Seam {
        source: Arc::new(move |repo, _, _| {
            reading.lock().unwrap().push(repo.location().id.clone());
            Box::new(NoHosted)
        }),
        ..cancel_seam().0
    };
    world.cx.update(|_, cx| cx.set_global(seam));
    world.add("alpha", hosted_fixture("alpha", &temp));
    world.add("beta", hosted_fixture("beta", &temp));
    let local = fixture("check", "billing");
    *local.repo.borrow_mut() = Some(repo("gamma", &temp));
    world.add("gamma", local);
    world.open("beta");
    world.open("gamma");
    let view = world.open("alpha");
    let model = world.model(&view);
    let redraws = world.cx.update(|_, cx| model.read(cx).redraws());
    world.run(Refresh);
    assert_eq!(*read.lock().unwrap(), ["alpha-id".to_string()]);
    assert!(world.cx.update(|_, cx| model.read(cx).redraws()) > redraws);

    // Under local authority `g` only redraws.
    let view = world.open("gamma");
    let model = world.model(&view);
    let redraws = world.cx.update(|_, cx| model.read(cx).redraws());
    world.run(Refresh);
    assert_eq!(*read.lock().unwrap(), ["alpha-id".to_string()]);
    assert!(world.cx.update(|_, cx| model.read(cx).redraws()) > redraws);
}

/// A hosted source whose every read fails, so a sync shows its refusal and publishes nothing.
struct NoHosted;

impl bongos_hosted_ui::HostedSource for NoHosted {
    fn local_authority(&self) -> bool {
        false
    }

    fn requirements(&self) -> Result<bongos_hosted_ui::source::RequirementsData, String> {
        Err("not read".to_string())
    }

    fn status(&self) -> Result<bongos_hosted_ui::render::StatusData, String> {
        Err("not read".to_string())
    }

    fn sync(&self) -> Result<bongos_hosted_ui::render::SyncData, String> {
        Err("not read".to_string())
    }
}

#[gpui::test]
async fn run_actions_off_a_run_say_no_run_at_point_and_do_nothing(cx: &mut TestAppContext) {
    let temp = tempfile::TempDir::new().unwrap();
    let mut world = setup(true, cx).await;
    let seen = record_workflow_commands(&mut world);
    let (seam, forge) = cancel_seam();
    world.cx.update(|_, cx| cx.set_global(seam));
    world.add("alpha", hosted_fixture("alpha", &temp));
    let view = world.open("alpha");
    // The header.
    world.put_cursor(&view, Point::new(0, 0));
    world.run(OpenRun);
    world.run(OpenInBrowser);
    world.run(CancelRun);
    // A heading: `RET` folds it, the others refuse.
    put_on(&mut world, &view, &RowKey::group("usage"));
    world.run(OpenInBrowser);
    world.run(CancelRun);
    assert_eq!(messages(&world), vec![NO_RUN_AT_POINT.to_string(); 5]);
    assert!(seen.borrow().is_empty());
    assert_eq!(world.cx.opened_url(), None);
    assert!(world.cx.pending_prompt().is_none());
    assert!(forge.calls().is_empty(), "nothing is read");
    assert!(world.active_view().is_some());
}

/// Presses `k` without letting anything run after it, and redraws with `swap` applied as the
/// first thing after the key press is handled: before any work the handler deferred, and before
/// the command's background reads.
fn cancel_then_redraw(
    world: &mut World,
    view: &Entity<RunnersView>,
    swap: impl FnOnce() + 'static,
) {
    let model = world.model(view);
    world.cx.update(|window, cx| {
        window.dispatch_action(CancelRun.boxed_clone(), cx);
        cx.defer(move |cx| {
            swap();
            model.update(cx, |model, cx| model.redraw(cx));
        });
    });
}

#[gpui::test]
async fn the_hosted_run_captured_at_the_key_press_survives_a_redraw(cx: &mut TestAppContext) {
    let temp = tempfile::TempDir::new().unwrap();
    let mut world = setup(true, cx).await;
    let (seam, _forge) = cancel_seam();
    world.cx.update(|_, cx| cx.set_global(seam));
    let source = hosted_fixture("alpha", &temp);
    world.add("alpha", source.clone());
    let view = world.open("alpha");
    let key = hosted_key("usage", RUN_URL);
    let other = hosted_key("usage", OTHER_URL);
    let line = world.line_of(&view, &key).expect("run 7 is drawn");
    put_on(&mut world, &view, &key);
    // Run 7 leaves the chart and run 9 takes its line.
    cancel_then_redraw(&mut world, &view, move || {
        let mut jobs = source.jobs.borrow_mut();
        jobs.retain(|row| row.run_url != RUN_URL);
        jobs.push(hosted_row("usage", OTHER_URL, 5));
    });
    assert_eq!(world.line_of(&view, &key), None, "run 7 is gone");
    assert_eq!(
        world.line_of(&view, &other),
        Some(line),
        "run 9 is on its line"
    );
    assert!(
        world.cx.pending_prompt().is_none(),
        "the live runs are not read yet"
    );
    world.cx.run_until_parked();
    let (question, _) = world
        .cx
        .pending_prompt()
        .expect("the confirmation is asked");
    assert_eq!(question, "Ask run 7 to cancel?");
}

#[gpui::test]
async fn the_local_run_captured_at_the_key_press_survives_a_redraw(cx: &mut TestAppContext) {
    let mut world = setup(true, cx).await;
    let seen = record_workflow_commands(&mut world);
    let source = fixture("build", "usage");
    world.add("alpha", source.clone());
    let view = world.open("alpha");
    let key = running_key("build", "usage");
    let other = RowKey::run("usage", RunKey::Local("build-later".to_string()));
    let line = world.line_of(&view, &key).expect("the run is drawn");
    put_on(&mut world, &view, &key);
    // The lane's run ends and its next run takes the line.
    cancel_then_redraw(&mut world, &view, move || {
        let mut status = source.lanes.status.borrow_mut();
        let status = status.as_mut().expect("the status reads");
        status.lanes[0].job = Some(job("build-later", "usage", 10));
    });
    assert_eq!(world.line_of(&view, &key), None, "the run is gone");
    assert_eq!(
        world.line_of(&view, &other),
        Some(line),
        "the next run is on its line"
    );
    world.cx.run_until_parked();
    assert_eq!(*seen.borrow(), [("cancel", Some("build-run".to_string()))]);
}

#[gpui::test]
async fn while_off_the_row_actions_do_nothing(cx: &mut TestAppContext) {
    let mut world = setup(true, cx).await;
    let seen = record_workflow_commands(&mut world);
    let focused = Rc::new(RefCell::new(Vec::<String>::new()));
    let recording = focused.clone();
    world.cx.update(|_, cx| {
        set_focus_task_hook(
            move |task, _, _, _| recording.borrow_mut().push(task.to_string()),
            cx,
        )
    });
    world.add("alpha", fixture("build", "usage"));
    let view = world.open("alpha");
    let model = world.model(&view);
    put_on(&mut world, &view, &running_key("build", "usage"));
    world.cx.update(|_, cx| {
        use gpui::BorrowAppContext as _;
        cx.update_global::<settings::SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.runners.get_or_insert_default().enabled = Some(false);
            });
        });
    });
    world.cx.run_until_parked();
    let redraws = world.cx.update(|_, cx| model.read(cx).redraws());
    world.run(OpenRun);
    world.run(CancelRun);
    world.run(OpenInBrowser);
    world.run(JumpToTask);
    world.run(Refresh);
    assert!(seen.borrow().is_empty());
    assert!(focused.borrow().is_empty(), "no task is focused");
    assert_eq!(
        world.cx.update(|_, cx| model.read(cx).redraws()),
        redraws,
        "nothing redraws"
    );
    assert_eq!(world.cx.opened_url(), None);
    assert!(messages(&world).is_empty());
    let workspace = world.workspace.clone();
    let provided = world
        .cx
        .update(|window, cx| run_at_point(workspace.read(cx), window, cx));
    assert_eq!(provided, None);
}
