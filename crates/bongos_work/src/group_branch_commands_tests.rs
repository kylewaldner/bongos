//! The group branch actions: hidden and refusing while `task_groups.branches` is off, and what
//! each does while it is on. The run records and the remote are fakes; nothing runs git.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use anyhow::Result;
use bongos_work_engine::group_settings::TaskGroupsSettings;
use bongos_work_model::commands::default_todos;
use bongos_work_model::groups::{GroupJob, GroupOp, GroupRecord, Phase, Transition};
use bongos_work_model::{Extra, GroupBranch, Kind, LandingMode, Status, TaskFile, serialize_task};
use command_palette_hooks::CommandPaletteFilter;
use futures::FutureExt as _;
use futures::future::BoxFuture;
use gpui::{TestAppContext, UpdateGlobal as _, VisualTestContext};
use parking_lot::Mutex;
use settings::{Settings as _, SettingsStore};

use crate::command_tests::{Harness, Input, dispatch, harness, leaf_toml, wait_until};
use crate::commands::LastWorkToast;
use bongos_work_engine::group_forward::{GroupCall, GroupForwarder, GroupReply, GroupRequest};
use bongos_work_engine::group_store::record_body;

use crate::group_branch_commands::{
    FinishStarted, FinishStarter, ForwardedRecords, GroupBranchSeams, GroupRecords, OFF,
    RemoteBranches, action_types, install_seams,
};
use crate::store_tests::write;
use bongos_work_model::layout;

const NAMES: [&str; 4] = [
    "task::OwnBranch",
    "task::UpdateGroupBranch",
    "task::ShipGroup",
    "task::OpenGroupPullRequest",
];

#[derive(Default)]
struct FakeRecords(
    Mutex<BTreeMap<String, GroupRecord>>,
    /// The writes made so far, and the first that fails (`None`: none fails).
    Mutex<(usize, Option<usize>)>,
);

impl FakeRecords {
    /// Makes the `nth` write from now on (0 is the next) and every later one fail.
    fn fail_from(&self, nth: usize) {
        let mut writes = self.1.lock();
        writes.1 = Some(writes.0 + nth);
    }

    fn get(&self, group: &str) -> GroupRecord {
        self.0.lock().get(group).cloned().unwrap_or_default()
    }

    fn put(&self, group: &str, record: GroupRecord) {
        self.0.lock().insert(group.to_string(), record);
    }
}

struct Records(Arc<FakeRecords>);

impl GroupRecords for Records {
    fn read(&self, group: String) -> BoxFuture<'static, Result<GroupRecord>> {
        let record = self.0.get(&group);
        async move { Ok(record) }.boxed()
    }

    fn apply(&self, group: String, op: GroupOp) -> BoxFuture<'static, Result<Transition>> {
        let records = self.0.clone();
        async move {
            {
                let mut writes = records.1.lock();
                let failing = writes.1.is_some_and(|from| writes.0 >= from);
                writes.0 += 1;
                if failing {
                    anyhow::bail!("the store is gone");
                }
            }
            let mut all = records.0.lock();
            let record = all.get(&group).cloned().unwrap_or_default();
            let decided = op.decide(&record);
            if let Ok(next) = &decided {
                all.insert(group, next.clone());
            }
            Ok(decided)
        }
        .boxed()
    }
}

/// A forwarder that plays the writer: it reads the request as a client sent it and answers from
/// the records of `records`, the way the host does.
fn writer_forwarder(records: Arc<FakeRecords>) -> GroupForwarder {
    Arc::new(move |payload| {
        let records = records.clone();
        async move {
            let request: GroupRequest = serde_json::from_value(payload)?;
            let record = records.get(&request.group);
            let reply = match request.call {
                GroupCall::Read => GroupReply::Record {
                    body: record_body(&record)?,
                },
                GroupCall::Apply { op } => {
                    let decided = op.decide(&record);
                    if let Ok(next) = &decided {
                        records.put(&request.group, next.clone());
                    }
                    GroupReply::Applied {
                        result: match decided {
                            Ok(next) => Ok(record_body(&next)?),
                            Err(refusal) => Err(refusal),
                        },
                    }
                }
            };
            reply.to_value()
        }
        .boxed()
    })
}

fn forwarded(records: &Arc<FakeRecords>) -> ForwardedRecords {
    ForwardedRecords {
        project: "p".to_string(),
        forwarder: writer_forwarder(records.clone()),
    }
}

#[test]
fn forwarded_records_read_and_write_through_the_writer() {
    let records = Arc::new(FakeRecords::default());
    let client = forwarded(&records);
    futures::executor::block_on(async {
        let wrote = client
            .apply("g".to_string(), GroupOp::RetakeOrFinish)
            .await
            .unwrap()
            .unwrap();
        assert!(wrote.finish_requested);
        assert_eq!(records.get("g"), wrote);
        assert_eq!(client.read("g".to_string()).await.unwrap(), wrote);
    });
}

#[test]
fn forwarded_records_answer_a_refusal_and_a_lost_connection() {
    let records = Arc::new(FakeRecords::default());
    let client = forwarded(&records);
    futures::executor::block_on(async {
        let refused = client
            .apply(
                "g".to_string(),
                GroupOp::Retake {
                    job: GroupJob::Design,
                },
            )
            .await
            .unwrap();
        assert!(refused.is_err());
        let down = ForwardedRecords {
            project: "p".to_string(),
            forwarder: Arc::new(|_| async { anyhow::bail!("the host is down") }.boxed()),
        };
        assert!(down.read("g".to_string()).await.is_err());
        assert!(
            down.apply("g".to_string(), GroupOp::WithdrawFinish)
                .await
                .is_err()
        );
    });
}

#[derive(Default)]
struct FakeRemote {
    taken: BTreeSet<String>,
    asked: Mutex<Vec<String>>,
}

impl RemoteBranches for Arc<FakeRemote> {
    fn exists(
        &self,
        _: Option<std::path::PathBuf>,
        name: String,
    ) -> BoxFuture<'static, Result<bool>> {
        self.asked.lock().push(name.clone());
        let taken = self.taken.contains(&name);
        async move { Ok(taken) }.boxed()
    }
}

/// What a fake starter answers.
#[derive(Clone, Copy)]
enum Answer {
    Started,
    Left,
    Unrecorded,
    Fails,
}

struct Starter(Mutex<Vec<String>>, Answer);

impl FinishStarter for Arc<Starter> {
    fn start(&self, group: String) -> BoxFuture<'static, Result<FinishStarted>> {
        self.0.lock().push(group);
        let answer = self.1;
        async move {
            match answer {
                Answer::Started => Ok(FinishStarted::Started),
                Answer::Left => Ok(FinishStarted::Left),
                Answer::Unrecorded => Ok(FinishStarted::Unrecorded {
                    run: "run-7".to_string(),
                    error: "no store".to_string(),
                }),
                Answer::Fails => Err(anyhow::anyhow!("no workflow engine runs")),
            }
        }
        .boxed()
    }
}

struct Fakes {
    records: Arc<FakeRecords>,
    remote: Arc<FakeRemote>,
}

fn install(cx: &mut VisualTestContext, taken: &[&str]) -> Fakes {
    let records = Arc::new(FakeRecords::default());
    let remote = Arc::new(FakeRemote {
        taken: taken.iter().map(|name| name.to_string()).collect(),
        asked: Mutex::new(Vec::new()),
    });
    cx.update(|_, cx| {
        install_seams(
            GroupBranchSeams {
                records: Some(Arc::new(Records(records.clone()))),
                remote: Some(Arc::new(remote.clone())),
                starter: None,
            },
            cx,
        )
    });
    Fakes { records, remote }
}

fn set_branches(cx: &mut VisualTestContext, on: bool) {
    cx.update(|_, cx| {
        if TaskGroupsSettings::try_get(cx).is_none() {
            TaskGroupsSettings::register(cx);
        }
        SettingsStore::update_global(cx, |store, cx| {
            store.update_user_settings(cx, |content| {
                content.task_groups.get_or_insert_default().branches = Some(on);
            });
        });
    });
    cx.run_until_parked();
}

fn hidden(cx: &mut VisualTestContext) -> Vec<bool> {
    cx.update(|_, cx| {
        let filter = CommandPaletteFilter::try_global(cx).unwrap();
        NAMES
            .iter()
            .map(|name| filter.is_hidden(&*cx.build_action(name, None).unwrap()))
            .collect()
    })
}

fn last_toast(cx: &mut VisualTestContext) -> String {
    cx.update(|_, cx| cx.global::<LastWorkToast>().0.clone())
}

fn toml_of(file: &TaskFile) -> String {
    serialize_task(file).unwrap()
}

fn leaf_file(id: &str, status: Status, branch: Option<&str>) -> String {
    let mut file = TaskFile::new(id, Kind::PrShip);
    file.id = id.to_string();
    file.todos = default_todos(Kind::PrShip);
    file.status = status;
    file.branch = branch.map(str::to_string);
    toml_of(&file)
}

fn table(name: &str) -> GroupBranch {
    GroupBranch {
        name: name.to_string(),
        repository: None,
        landing: None,
        landing_retries: None,
        update_when_behind: None,
        design_workflow: None,
        finish_workflow: None,
        extra: Extra::new(),
    }
}

/// Rewrites `phase` (`g2`) so it owns a branch, and waits until the store has seen it.
async fn own_phase(harness: &Harness, cx: &mut VisualTestContext) {
    let mut file = TaskFile::new("Phase", Kind::PrShip);
    file.id = "g2".to_string();
    file.group_branch = Some(Box::new(table("topic/phase")));
    write(
        &layout::task_file(&harness.task_dir(&["phase"])),
        &toml_of(&file),
    );
    wait_until(cx, "phase to own a branch", |cx| {
        harness.file(cx, &["phase"]).group_branch.is_some()
    })
    .await;
}

/// Rewrites a child of `phase` as `text` and waits until `done` holds of its file.
async fn rewrite(
    harness: &Harness,
    cx: &mut VisualTestContext,
    child: &str,
    text: String,
    done: impl Fn(&TaskFile) -> bool,
) {
    write(
        &layout::task_file(&harness.task_dir(&["phase", child])),
        &text,
    );
    wait_until(cx, "the rewritten child", |cx| {
        done(&harness.file(cx, &["phase", child]))
    })
    .await;
}

#[gpui::test]
async fn the_four_actions_are_hidden_and_refuse_while_the_setting_is_off(cx: &mut TestAppContext) {
    let (harness, cx) = harness(cx, true, true).await;
    install(cx, &[]);
    set_branches(cx, false);
    assert_eq!(action_types().len(), NAMES.len());
    assert!(hidden(cx).iter().all(|hidden| *hidden), "hidden while off");
    for name in NAMES {
        harness.clear_toasts(cx);
        dispatch(cx, name);
        assert!(harness.has_toast(cx), "{name} showed no toast");
        assert_eq!(last_toast(cx), OFF);
        assert!(harness.picker(cx).is_none(), "{name} opened a picker");
    }
    set_branches(cx, true);
    assert!(hidden(cx).iter().all(|hidden| !*hidden), "shown while on");
    set_branches(cx, false);
    assert!(hidden(cx).iter().all(|hidden| *hidden), "hidden again");
}

#[gpui::test]
async fn own_branch_writes_the_table(cx: &mut TestAppContext) {
    let (harness, cx) = harness(cx, true, true).await;
    let fakes = install(cx, &[]);
    set_branches(cx, true);
    harness
        .run_and_wait(
            cx,
            "task::OwnBranch",
            &[
                Input::Pick("phase"),
                Input::Text("topic/phase"),
                Input::Pick("pull-request"),
            ],
        )
        .await;
    let file = harness.file(cx, &["phase"]);
    let table = file.group_branch.expect("the table was written");
    assert_eq!(table.name, "topic/phase");
    assert_eq!(table.landing, Some(LandingMode::PullRequest));
    assert_eq!(*fakes.remote.asked.lock(), ["topic/phase"]);
    assert_eq!(file.history.last().unwrap().event, "group branch set");
}

#[gpui::test]
async fn own_branch_writes_the_project_workflows(cx: &mut TestAppContext) {
    let (harness, cx) = harness(cx, true, true).await;
    let fakes = install(cx, &[]);
    set_branches(cx, true);
    let project = layout::project_dir(&harness.root, "invoicing");
    write(
        &layout::project_file(&project),
        &format!(
            "{}\n[task_groups]\ndesign_workflow = \"d\"\nfinish_workflow = \"f\"\n",
            crate::store_tests::project_toml("Invoicing")
        ),
    );
    wait_until(cx, "the store to read the rewritten project file", |cx| {
        harness.tree(cx).projects.iter().any(|project| {
            project
                .file
                .as_ref()
                .is_some_and(|file| file.extra.contains_key("task_groups"))
        })
    })
    .await;
    harness
        .run_and_wait(
            cx,
            "task::OwnBranch",
            &[
                Input::Pick("phase"),
                Input::Text("topic/phase"),
                Input::Pick("pull-request"),
            ],
        )
        .await;
    let table = harness
        .file(cx, &["phase"])
        .group_branch
        .expect("the table was written");
    assert_eq!(table.design_workflow.as_deref(), Some("d"));
    assert_eq!(table.finish_workflow.as_deref(), Some("f"));
    assert_eq!(*fakes.remote.asked.lock(), ["topic/phase"]);
}

#[gpui::test]
async fn own_branch_on_a_childless_task_drops_its_unstarted_todos(cx: &mut TestAppContext) {
    let (harness, cx) = harness(cx, true, true).await;
    install(cx, &[]);
    set_branches(cx, true);
    harness
        .run(cx, "task::OwnBranch", &[Input::Pick("backfill")])
        .await;
    assert!(!harness.has_toast(cx), "no refusal");
    assert!(harness.prompt(cx).is_some(), "the branch name was asked");
}

#[gpui::test]
async fn own_branch_refuses_a_nested_group(cx: &mut TestAppContext) {
    let (harness, cx) = harness(cx, true, true).await;
    install(cx, &[]);
    set_branches(cx, true);
    let inner = harness.task_dir(&["phase", "inner"]);
    let mut group = TaskFile::new("Inner", Kind::PrShip);
    group.id = "g4".to_string();
    write(&layout::task_file(&inner), &toml_of(&group));
    write(
        &layout::task_file(&layout::child_dir(&inner, "deep")),
        &leaf_toml("l5", "Deep", Kind::PrShip),
    );
    wait_until(cx, "the nested group", |cx| {
        harness.tree(cx).task_by_id("l5").is_some()
    })
    .await;
    let before = harness.writes(cx);
    harness
        .run(cx, "task::OwnBranch", &[Input::Pick("phase")])
        .await;
    assert!(last_toast(cx).contains("do not nest"), "{}", last_toast(cx));
    assert!(harness.prompt(cx).is_none());
    assert_eq!(harness.writes(cx), before);
}

#[gpui::test]
async fn own_branch_refuses_a_group_with_a_started_child(cx: &mut TestAppContext) {
    let (harness, cx) = harness(cx, true, true).await;
    install(cx, &[]);
    set_branches(cx, true);
    rewrite(
        &harness,
        cx,
        "beta",
        leaf_file("l3", Status::Open, Some("beta-work")),
        |file| file.branch.is_some(),
    )
    .await;
    let before = harness.writes(cx);
    harness
        .run(cx, "task::OwnBranch", &[Input::Pick("phase")])
        .await;
    let toast = last_toast(cx);
    assert!(toast.contains("phase has a started child beta"), "{toast}");
    assert!(harness.prompt(cx).is_none());
    assert_eq!(harness.writes(cx), before);
}

#[gpui::test]
async fn own_branch_refuses_a_name_the_remote_has(cx: &mut TestAppContext) {
    let (harness, cx) = harness(cx, true, true).await;
    let fakes = install(cx, &["topic/phase"]);
    set_branches(cx, true);
    let before = harness.writes(cx);
    harness
        .run(
            cx,
            "task::OwnBranch",
            &[
                Input::Pick("phase"),
                Input::Text("topic/phase"),
                Input::Pick("direct"),
            ],
        )
        .await;
    assert_eq!(last_toast(cx), "branch name topic/phase is taken");
    assert_eq!(*fakes.remote.asked.lock(), ["topic/phase"]);
    assert!(harness.file(cx, &["phase"]).group_branch.is_none());
    assert_eq!(harness.writes(cx), before);
}

#[gpui::test]
async fn update_group_branch_sets_the_request(cx: &mut TestAppContext) {
    let (harness, cx) = harness(cx, true, true).await;
    let fakes = install(cx, &[]);
    set_branches(cx, true);
    own_phase(&harness, cx).await;
    harness
        .run(cx, "task::UpdateGroupBranch", &[Input::Pick("phase")])
        .await;
    assert!(fakes.records.get("g2").update.is_some());
}

#[gpui::test]
async fn ship_group_refuses_naming_the_open_child_then_sets_the_request(cx: &mut TestAppContext) {
    let (harness, cx) = harness(cx, true, true).await;
    let fakes = install(cx, &[]);
    set_branches(cx, true);
    own_phase(&harness, cx).await;
    rewrite(
        &harness,
        cx,
        "beta",
        leaf_file("l3", Status::Done, None),
        |file| file.status == Status::Done,
    )
    .await;

    harness
        .run(cx, "task::ShipGroup", &[Input::Pick("phase")])
        .await;
    assert_eq!(last_toast(cx), "alpha is open");
    assert!(!fakes.records.get("g2").finish_requested);

    rewrite(
        &harness,
        cx,
        "alpha",
        leaf_file("l2", Status::Cancelled, None),
        |file| file.status == Status::Cancelled,
    )
    .await;
    harness
        .run(cx, "task::ShipGroup", &[Input::Pick("phase")])
        .await;
    assert_eq!(
        last_toast(cx),
        "finish requested; the next free lane takes it"
    );
    assert!(fakes.records.get("g2").finish_requested);
}

/// Ships `phase` (its children done) with a starter that answers `answer`, the record's writes
/// failing from the `fail_from`th on; the toast, the record and the groups the starter was asked.
async fn ship_with_starter(
    cx: &mut TestAppContext,
    answer: Answer,
    fail_from: Option<usize>,
) -> (String, GroupRecord, Vec<String>) {
    let (harness, cx) = harness(cx, true, true).await;
    let fakes = install(cx, &[]);
    let starter = Arc::new(Starter(Mutex::new(Vec::new()), answer));
    cx.update(|_, cx| {
        install_seams(
            GroupBranchSeams {
                records: Some(Arc::new(Records(fakes.records.clone()))),
                remote: None,
                starter: Some(Arc::new(starter.clone())),
            },
            cx,
        )
    });
    set_branches(cx, true);
    own_phase(&harness, cx).await;
    for (child, id) in [("alpha", "l2"), ("beta", "l3")] {
        rewrite(
            &harness,
            cx,
            child,
            leaf_file(id, Status::Done, None),
            |file| file.status == Status::Done,
        )
        .await;
    }
    if let Some(nth) = fail_from {
        fakes.records.fail_from(nth);
    }
    harness
        .run(cx, "task::ShipGroup", &[Input::Pick("phase")])
        .await;
    let asked = starter.0.lock().clone();
    (last_toast(cx), fakes.records.get("g2"), asked)
}

#[gpui::test]
async fn ship_group_starts_the_finish_through_an_installed_starter(cx: &mut TestAppContext) {
    let (toast, record, asked) = ship_with_starter(cx, Answer::Started, None).await;
    assert_eq!(toast, "finish started");
    assert_eq!(asked, ["g2"]);
    // The fake starter writes no record: the real one's write of the started run clears it.
    assert!(record.finish_requested);
}

#[gpui::test]
async fn ship_group_leaves_the_request_when_the_starter_does_not_start_here(
    cx: &mut TestAppContext,
) {
    let (toast, record, asked) = ship_with_starter(cx, Answer::Left, None).await;
    assert_eq!(toast, "finish requested; the next free lane takes it");
    assert_eq!(asked, ["g2"]);
    assert!(record.finish_requested);
}

#[gpui::test]
async fn ship_group_keeps_the_request_when_no_run_started(cx: &mut TestAppContext) {
    let (toast, record, _) = ship_with_starter(cx, Answer::Fails, None).await;
    assert_eq!(
        toast,
        "finish requested; the next free lane takes it (no workflow engine runs)"
    );
    assert!(record.finish_requested);
}

#[gpui::test]
async fn ship_group_takes_the_request_back_when_the_started_run_is_unrecorded(
    cx: &mut TestAppContext,
) {
    let (toast, record, _) = ship_with_starter(cx, Answer::Unrecorded, None).await;
    assert_eq!(
        toast,
        "finish run run-7 started, but its record was not written (no store); the request was \
         taken back"
    );
    assert!(
        !record.finish_requested,
        "no lane may start a second finish"
    );
}

#[gpui::test]
async fn ship_group_says_when_the_request_cannot_be_taken_back(cx: &mut TestAppContext) {
    // The request is written; taking it back fails.
    let (toast, record, _) = ship_with_starter(cx, Answer::Unrecorded, Some(1)).await;
    assert!(
        toast.starts_with("finish run run-7 started, but its record was not written (no store)")
            && toast.ends_with("so a lane may start the finish again"),
        "{toast}"
    );
    assert!(record.finish_requested);
}

#[gpui::test]
async fn ship_group_reports_a_failed_request_write_and_starts_nothing(cx: &mut TestAppContext) {
    let (toast, record, asked) = ship_with_starter(cx, Answer::Started, Some(0)).await;
    assert_eq!(toast, "the store is gone");
    assert!(asked.is_empty(), "no finish starts without its request");
    assert!(!record.finish_requested);
}

fn failed(reason: &str) -> Phase {
    Phase::Failed {
        reason: reason.to_string(),
        fix: None,
    }
}

#[gpui::test]
async fn ship_group_retakes_a_failed_finish_and_sets_the_request(cx: &mut TestAppContext) {
    let (harness, cx) = harness(cx, true, true).await;
    let fakes = install(cx, &[]);
    set_branches(cx, true);
    own_phase(&harness, cx).await;
    for (child, id) in [("alpha", "l2"), ("beta", "l3")] {
        rewrite(
            &harness,
            cx,
            child,
            leaf_file(id, Status::Done, None),
            |file| file.status == Status::Done,
        )
        .await;
    }
    fakes.records.put(
        "g2",
        GroupRecord {
            finish: failed("landing failed"),
            ..GroupRecord::default()
        },
    );
    harness
        .run(cx, "task::ShipGroup", &[Input::Pick("phase")])
        .await;
    let record = fakes.records.get("g2");
    assert_eq!(*record.phase(GroupJob::Finish), Phase::NotRun);
    assert!(record.finish_requested);
    let toast = last_toast(cx);
    assert!(
        toast.starts_with("retaking the failed finish of phase"),
        "{toast}"
    );
}

#[gpui::test]
async fn ship_group_retakes_only_a_failed_design(cx: &mut TestAppContext) {
    let (harness, cx) = harness(cx, true, true).await;
    let fakes = install(cx, &[]);
    set_branches(cx, true);
    own_phase(&harness, cx).await;
    fakes.records.put(
        "g2",
        GroupRecord {
            design: failed("no children"),
            ..GroupRecord::default()
        },
    );
    harness
        .run(cx, "task::ShipGroup", &[Input::Pick("phase")])
        .await;
    let record = fakes.records.get("g2");
    assert_eq!(*record.phase(GroupJob::Design), Phase::NotRun);
    assert!(!record.finish_requested);
    assert_eq!(last_toast(cx), "retaking the failed design of phase");
}

#[gpui::test]
async fn open_group_pull_request_without_one_says_the_phase(cx: &mut TestAppContext) {
    let (harness, cx) = harness(cx, true, true).await;
    install(cx, &[]);
    set_branches(cx, true);
    own_phase(&harness, cx).await;
    harness
        .run(cx, "task::OpenGroupPullRequest", &[Input::Pick("phase")])
        .await;
    assert_eq!(
        last_toast(cx),
        "no pull request yet: phase is not designed yet"
    );
}
