//! The `graph-edits-scope` approval hook, through real landings and judged directly: an edit
//! inside `own-subtree` by a landed definition lands with the log line; a workflow author naming
//! an unknown or ended run waits; an edit into another project waits until a person confirmed it
//! and lands after, and a new definition hash needs a new confirmation; a profile definition
//! needs one for its own project; a change touching `workflows/`, `lanes/lanes.toml` or anything
//! outside the scope waits; another run's or a person's change never borrows a submitted row; an
//! amending check's stamp path does not trip the hook.

use std::path::Path;
use std::sync::Arc;

use bongos_project_repo::{
    AmendOutcome, AmendingCheck, ApprovalHook as _, ApprovalHooks, ApprovalInput, ApprovalOpinion,
    AutomaticRule, CheckInput, CommitId, LandMode, LandRequest, LandingEvent, LandingResult,
    MAIN_BRANCH, ProjectRepo,
};
use bongos_project_repo_model::checks::LiveFacts;
use bongos_project_repo_model::documents::TaskFolder;
use bongos_project_repo_model::{
    Author, ChangeMeta, ChangeSummary, DefinitionTree, EdgeChange, EdgeKind, FileChange, RelPath,
};
use bongos_work_model::PersonAtKeyboard;
use bongos_work_model::commands::Context as WorkContext;
use futures::FutureExt as _;
use futures::future::BoxFuture;
use gpui::{Task, TestAppContext};
use serde_json::json;
use tempfile::TempDir;

use crate::edits::{GRAPH_NAMESPACE, submitted_key};
use crate::scope_hook::{GraphEditsScope, NOT_SUBMITTED, UNKNOWN_RUN};
use crate::test_support::*;

const RUN: &str = "01900000-0000-7000-8000-000000000501";
const WEBSITE_ID: &str = "project-2";
const WEBSITE: &str = "Website";

fn author_of(run: &str) -> Author {
    let mut author = Author::workflow("planner");
    author.run = Some(run.to_string());
    author.step = Some("plan".to_string());
    author
}

/// Writes the `graph/submitted` row the sink writes, into `run_repo`'s state.
fn submitted(run_repo: &ProjectRepo, change_id: &str, run: &str, target: &str, hash: &str) {
    let row: toml::Value = toml::Value::try_from(json!({
        "run_id": run,
        "node": "plan",
        "target_project": target,
        "decl_digest": "",
        "definition_hash": hash,
        "layer": "project",
    }))
    .unwrap();
    let writer = run_repo.state().and_then(|state| state.writer()).unwrap();
    writer
        .transact(|tx| tx.kv(GRAPH_NAMESPACE).put(&submitted_key(change_id), row))
        .unwrap();
}

/// A working copy of `repo` by `author` named `name` with `files` (under `definitions/`)
/// written; its change id.
async fn change(
    repo: &ProjectRepo,
    name: &str,
    author: &Author,
    files: &[(&str, String)],
) -> String {
    let copy = repo
        .create_working_copy(name, "work/", author, now())
        .await
        .unwrap();
    for (path, text) in files {
        let path = copy.path.join("definitions").join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    copy.change_id
}

fn request(author: &Author) -> LandRequest {
    LandRequest {
        meta: ChangeMeta::new("graph: by the test", author.clone()),
        mode: LandMode::Land,
    }
}

/// How a landing went: landed, or waiting for a person with the reason (the landing goes on).
enum Landing {
    Landed,
    Waits(String, Task<anyhow::Result<LandingResult>>),
}

/// Lands `change_id` of `repo` and awaits its end or its wait for a person.
async fn land(
    repo: &ProjectRepo,
    change_id: &str,
    author: &Author,
    cx: &mut TestAppContext,
) -> Landing {
    let mut events = repo.landing_events();
    let task = cx.update(|cx| repo.land(change_id, request(author), cx));
    let (_, event) = wait_for_event(&mut events, |id, event| {
        id == change_id
            && match event {
                LandingEvent::Waiting { reason, .. } => {
                    reason.to_string().starts_with("waiting for approval")
                }
                LandingEvent::Landed { .. }
                | LandingEvent::Refused { .. }
                | LandingEvent::Conflict { .. }
                | LandingEvent::Ended { .. } => true,
                _ => false,
            }
    })
    .await;
    match event {
        LandingEvent::Landed { .. } => {
            assert!(matches!(task.await.unwrap(), LandingResult::Landed { .. }));
            Landing::Landed
        }
        LandingEvent::Waiting { reason, .. } => Landing::Waits(reason.to_string(), task),
        other => panic!("the landing ended {other:?}"),
    }
}

/// The reason `landing` waits for; panics when it landed.
fn waits(landing: &Landing) -> &str {
    match landing {
        Landing::Waits(reason, _) => reason,
        Landing::Landed => panic!("the change landed"),
    }
}

/// Lands a change that waits again, so its wait judges anew, and awaits it landing.
async fn lands_now(
    repo: &ProjectRepo,
    change_id: &str,
    author: &Author,
    landing: Landing,
    cx: &mut TestAppContext,
) {
    let Landing::Waits(_, waiting) = landing else {
        panic!("the change already landed")
    };
    cx.update(|cx| repo.land(change_id, request(author), cx))
        .await
        .ok();
    let result = waiting.await.unwrap();
    assert!(matches!(result, LandingResult::Landed { .. }), "{result:?}");
}

/// Abandons the change a landing waits on, ending the landing.
async fn give_up(repo: &ProjectRepo, change_id: &str, landing: Landing, cx: &mut TestAppContext) {
    cx.update(|cx| repo.abandon(change_id, cx)).await.unwrap();
    if let Landing::Waits(_, waiting) = landing {
        assert!(matches!(waiting.await.unwrap(), LandingResult::Abandoned));
    }
}

/// The approval line the landing of `change_id` recorded.
pub(crate) fn approval_line(repo: &ProjectRepo, change_id: &str) -> String {
    let landings = repo.state().unwrap().read(|read| read.landings()).unwrap();
    let (_, text) = landings
        .into_iter()
        .find(|(id, _)| id == change_id)
        .expect("the landing record");
    let record: toml::Table = toml::from_str(&text).unwrap();
    record["approval"].as_str().unwrap().to_string()
}

fn short(commit: &str) -> &str {
    &commit[..8]
}

// An edit inside `own-subtree`, by a definition landed in the run's project, lands through the
// sink with the hook's line, which names the landed definition's commit.
#[gpui::test]
async fn an_edit_inside_own_subtree_lands_with_the_log_line(cx: &mut TestAppContext) {
    let text = planner_text("own-subtree", "");
    let mut world = World::with_files(
        cx,
        Approval::Hook,
        &[("workflows/planner/workflow.toml", text.as_str())],
    );
    let landed = git(&world.repo, &["rev-parse", MAIN_BRANCH]);
    let run = world.add_run(
        definition("own-subtree"),
        json!({ "ops": [{ "op": "set", "task": "a", "goal": "Goal a, sharper" }] }),
    );
    world.runs.update(&run, |run| {
        run.layer = "project".to_string();
        run.definition_commit = Some(landed.clone());
    });

    let receipts = world.drive(cx).await;

    let [bongos_workflow::GraphEditReceipt::Landed { change_id, .. }] = receipts.as_slice() else {
        panic!("one landing: {receipts:?}");
    };
    assert_eq!(
        approval_line(&world.repo, change_id),
        format!(
            "approved automatically: graph edits of planner inside own-subtree, landed definition {}",
            short(&landed)
        )
    );
}

// A workflow author naming a run this process does not hold, or one that ended, waits for a
// person, whatever row it has.
#[gpui::test]
async fn a_workflow_author_naming_an_unknown_run_waits(cx: &mut TestAppContext) {
    let world = World::new(cx, Approval::Hook);
    let unknown = author_of("01900000-0000-7000-8000-000000000777");
    let edit = vec![(
        "tasks/run/tasks/a/task.toml",
        task_toml("a", "Goal a by an unknown run", ""),
    )];
    let id = change(&world.repo, "unknown", &unknown, &edit).await;
    submitted(
        &world.repo,
        &id,
        "01900000-0000-7000-8000-000000000777",
        PROJECT_ID,
        HASH,
    );
    let landing = land(&world.repo, &id, &unknown, cx).await;
    assert!(
        waits(&landing).contains(&format!("{}: {UNKNOWN_RUN}", GraphEditsScope::NAME)),
        "{}",
        waits(&landing)
    );
    give_up(&world.repo, &id, landing, cx).await;

    let mut ended = profile_run(&definition("own-subtree"), &world.repo, RUN_TASK);
    ended.ended = true;
    world.runs.add(RUN, ended);
    let author = author_of(RUN);
    let id = change(&world.repo, "ended", &author, &edit).await;
    submitted(&world.repo, &id, RUN, PROJECT_ID, HASH);
    let landing = land(&world.repo, &id, &author, cx).await;
    assert!(waits(&landing).contains(UNKNOWN_RUN), "{}", waits(&landing));
    give_up(&world.repo, &id, landing, cx).await;
}

/// The run's project (with the planner landed, declaring `projects = ["Website"]`) and the
/// website project, the hook registered over `runs`.
fn two_projects(root: &TempDir, cx: &mut TestAppContext) -> (ProjectRepo, ProjectRepo, FakeRuns) {
    cx.executor().allow_parking();
    let text = planner_text("projects", "projects = [\"Website\"]");
    let own = project_with(root, &[("workflows/planner/workflow.toml", text.as_str())]);
    let website = project_in(root, "website", WEBSITE_ID, WEBSITE, &[]);
    let runs = FakeRuns::default();
    cx.update(|cx| ApprovalHooks::register(scope_hook(&runs), cx));
    let copy = bongos_workflow_model::parse(&text).unwrap();
    let mut run = profile_run(&copy, &own, RUN_TASK);
    run.layer = "project".to_string();
    run.definition_commit = Some(git(&own, &["rev-parse", MAIN_BRANCH]));
    runs.add(RUN, run);
    (own, website, runs)
}

// PRD 2, Scenario 3: an edit into another project waits for a person until the confirmation row
// of the definition's hash exists in the run's project, and lands after it; a new definition hash
// needs a new confirmation.
#[gpui::test]
async fn an_edit_into_another_project_waits_until_confirmed_and_a_new_hash_needs_a_new_one(
    cx: &mut TestAppContext,
) {
    let root = TempDir::new().unwrap();
    let (own, website, runs) = two_projects(&root, cx);
    let author = author_of(RUN);
    let edit = |goal: &str| vec![("tasks/other/task.toml", task_toml("other", goal, ""))];

    let id = change(&website, "first", &author, &edit("Goal other, sharper")).await;
    submitted(&own, &id, RUN, WEBSITE_ID, HASH);
    let landing = land(&website, &id, &author, cx).await;
    assert!(
        waits(&landing).contains("no person confirmed the graph edits of planner in Website"),
        "{}",
        waits(&landing)
    );
    confirm(&own, HASH, WEBSITE_ID);
    lands_now(&website, &id, &author, landing, cx).await;
    assert!(
        approval_line(&website, &id).starts_with(
            "approved automatically: graph edits of planner inside projects, landed definition"
        ),
        "{}",
        approval_line(&website, &id)
    );

    // The definition changed: its new hash was never confirmed.
    runs.update(RUN, |run| run.definition_hash = "hash-2".to_string());
    let id = change(&website, "second", &author, &edit("Goal other, again")).await;
    submitted(&own, &id, RUN, WEBSITE_ID, "hash-2");
    let landing = land(&website, &id, &author, cx).await;
    assert!(
        waits(&landing).contains("no person confirmed"),
        "{}",
        waits(&landing)
    );
    confirm(&own, "hash-2", WEBSITE_ID);
    lands_now(&website, &id, &author, landing, cx).await;
}

// A profile definition was never landed by a person: it needs a confirmation for its own
// project too, and lands after one.
#[gpui::test]
async fn a_profile_definition_needs_a_confirmation_for_its_own_project(cx: &mut TestAppContext) {
    let world = World::new(cx, Approval::Hook);
    let mut run = profile_run(&definition("own-subtree"), &world.repo, RUN_TASK);
    run.definition_hash = "hash-profile".to_string();
    world.runs.add(RUN, run);
    let author = author_of(RUN);
    let edit = vec![(
        "tasks/run/tasks/a/task.toml",
        task_toml("a", "Goal a, from the profile", ""),
    )];
    let id = change(&world.repo, "profile", &author, &edit).await;
    submitted(&world.repo, &id, RUN, PROJECT_ID, "hash-profile");

    let landing = land(&world.repo, &id, &author, cx).await;
    assert!(
        waits(&landing).contains("no person confirmed the graph edits of planner in Invoicing"),
        "{}",
        waits(&landing)
    );
    confirm(&world.repo, "hash-profile", PROJECT_ID);
    lands_now(&world.repo, &id, &author, landing, cx).await;
    assert_eq!(
        approval_line(&world.repo, &id),
        "approved automatically: graph edits of planner inside own-subtree, profile definition"
    );
}

/// An amending check that writes `definitions/graph-stamp.toml`, its one stamp path.
struct Stamp;

impl AmendingCheck for Stamp {
    fn name(&self) -> &str {
        "stamp"
    }

    fn stamp_paths(&self) -> Vec<RelPath> {
        vec![RelPath::new("graph-stamp.toml").unwrap()]
    }

    fn amend(&self, _input: CheckInput, writable: &Path) -> BoxFuture<'static, AmendOutcome> {
        let path = writable.join("definitions/graph-stamp.toml");
        let outcome = if path.exists() {
            AmendOutcome::Unchanged
        } else {
            std::fs::write(&path, "stamp = 1\n").unwrap();
            AmendOutcome::Amended {
                message: "stamp".to_string(),
            }
        };
        async move { outcome }.boxed()
    }
}

// The rebalancer's stamp path does not trip the hook: a graph edit amended with it lands.
#[gpui::test]
async fn an_amending_checks_stamp_path_does_not_trip_the_hook(cx: &mut TestAppContext) {
    let mut world = World::new(cx, Approval::Hook);
    world.repo.add_amending_check(Arc::new(Stamp));
    world.add_run(
        definition("own-subtree"),
        json!({ "ops": [{ "op": "set", "task": "b", "goal": "Goal b, stamped" }] }),
    );

    let receipts = world.drive(cx).await;

    assert!(
        matches!(
            receipts.as_slice(),
            [bongos_workflow::GraphEditReceipt::Landed { .. }]
        ),
        "{receipts:?}"
    );
    assert_eq!(
        file_at_main(&world.repo, "graph-stamp.toml").as_deref(),
        Some("stamp = 1")
    );
}

/// A project in `root` with a live profile run [`RUN`] of the own-subtree planner on the task
/// `run`, a person's confirmation of it, and the row of the change `c1` submitted for it.
struct Judged {
    _root: TempDir,
    repo: ProjectRepo,
    runs: FakeRuns,
    tree: DefinitionTree,
}

fn judged() -> Judged {
    let root = TempDir::new().unwrap();
    let repo = project(&root);
    let runs = FakeRuns::default();
    runs.add(
        RUN,
        profile_run(&definition("own-subtree"), &repo, RUN_TASK),
    );
    confirm(&repo, HASH, PROJECT_ID);
    submitted(&repo, "c1", RUN, PROJECT_ID, HASH);
    let tree = DefinitionTree::parse_dir(&repo.location().repository.join("definitions")).unwrap();
    Judged {
        _root: root,
        repo,
        runs,
        tree,
    }
}

impl Judged {
    fn opinion(
        &self,
        author: Author,
        summary: &ChangeSummary,
        stamps: &[RelPath],
    ) -> ApprovalOpinion {
        self.opinion_on("c1", author, summary, stamps)
    }

    /// The hook's opinion of the change `change_id`.
    fn opinion_on(
        &self,
        change_id: &str,
        author: Author,
        summary: &ChangeSummary,
        stamps: &[RelPath],
    ) -> ApprovalOpinion {
        let hook = GraphEditsScope::new(Arc::new(self.runs.clone()), || true)
            .leaving_runless(&[bongos_checks::flaky_writer::WRITER]);
        let meta = ChangeMeta::new("graph", author);
        let live = LiveFacts::from_states(Default::default());
        hook.judge(&ApprovalInput {
            change_id,
            project_id: PROJECT_ID,
            summary,
            meta: &meta,
            live: &live,
            master: &self.tree,
            change: &self.tree,
            master_root: Path::new("master"),
            change_root: Path::new("change"),
            stamp_paths: stamps,
        })
    }
}

/// A change of the files `files` that redefines the tasks `tasks`.
fn summary(files: &[&str], tasks: &[&str]) -> ChangeSummary {
    ChangeSummary {
        files: files
            .iter()
            .map(|path| (path.to_string(), FileChange::Modified))
            .collect(),
        tasks_redefined: tasks.iter().map(|id| id.to_string()).collect(),
        ..ChangeSummary::default()
    }
}

fn is_outside(opinion: &ApprovalOpinion, what: &str) -> bool {
    *opinion
        == ApprovalOpinion::NeedsPerson(format!(
            "{what} is outside the graph edits scope of planner"
        ))
}

#[test]
fn the_hook_is_the_declared_scope_rule() {
    let hook = GraphEditsScope::new(Arc::new(FakeRuns::default()), || true);
    assert_eq!(hook.name(), "graph-edits-scope");
    assert_eq!(hook.rule(), Some(AutomaticRule::DeclaredScope));
}

// A change of the run's own subtree is approved; one touching `workflows/`, `lanes/lanes.toml`,
// `project.toml` or the top group's task file waits, even beside an allowed edit.
#[test]
fn a_change_touching_workflows_or_lanes_by_a_graph_edit_run_waits() {
    let judged = judged();
    let inside = summary(&["tasks/run/tasks/a/task.toml"], &["a"]);
    assert_eq!(
        judged.opinion(author_of(RUN), &inside, &[]),
        ApprovalOpinion::Approve(
            "graph edits of planner inside own-subtree, profile definition".to_string()
        )
    );
    for path in [
        "workflows/planner/workflow.toml",
        "lanes/lanes.toml",
        "project.toml",
        "task.toml",
        "tasks/run/tasks/a/../../../other/task.toml",
        "tasks/run/tasks/a/documents/notes.md",
    ] {
        let change = summary(&["tasks/run/tasks/a/task.toml", path], &["a"]);
        let opinion = judged.opinion(author_of(RUN), &change, &[]);
        assert!(is_outside(&opinion, path), "{path}: {opinion:?}");
    }
}

// A task or an edge endpoint outside the subtree waits, naming it.
#[test]
fn a_task_or_an_edge_outside_the_subtree_waits() {
    let judged = judged();
    let other = summary(&["tasks/other/task.toml"], &["other"]);
    assert!(is_outside(
        &judged.opinion(author_of(RUN), &other, &[]),
        "task other"
    ));
    let top = summary(&[], &["top"]);
    assert!(is_outside(
        &judged.opinion(author_of(RUN), &top, &[]),
        "task top"
    ));

    let edge = |task: &str, target: &str| ChangeSummary {
        files: vec![(
            format!("tasks/run/tasks/{task}/task.toml"),
            FileChange::Modified,
        )],
        tasks_redefined: vec![task.to_string()],
        edges_added: vec![EdgeChange {
            task: task.to_string(),
            kind: EdgeKind::After,
            target: target.to_string(),
        }],
        ..ChangeSummary::default()
    };
    assert!(matches!(
        judged.opinion(author_of(RUN), &edge("c", "a"), &[]),
        ApprovalOpinion::Approve(_)
    ));
    let outside = judged.opinion(author_of(RUN), &edge("c", "gone"), &[]);
    assert!(
        is_outside(&outside, "task gone (an edge of c)"),
        "{outside:?}"
    );
}

// A cross-task edge names its target by id: between two tasks in scope it passes, to a task
// outside the subtree it waits.
#[test]
fn a_cross_task_edge_is_judged_by_the_task_it_names() {
    let judged = judged();
    let edge = |task: &str, target: &str| ChangeSummary {
        files: vec![(
            format!("tasks/run/tasks/{task}/task.toml"),
            FileChange::Modified,
        )],
        tasks_redefined: vec![task.to_string()],
        edges_added: vec![EdgeChange {
            task: task.to_string(),
            kind: EdgeKind::DependsOn,
            target: target.to_string(),
        }],
        ..ChangeSummary::default()
    };
    assert!(matches!(
        judged.opinion(author_of(RUN), &edge("c", "a"), &[]),
        ApprovalOpinion::Approve(_)
    ));
    let outside = judged.opinion(author_of(RUN), &edge("c", "other"), &[]);
    assert!(
        is_outside(&outside, "task other (an edge of c)"),
        "{outside:?}"
    );
}

// The submitted row is matched to this run, this project and this hash: another run's change,
// a change of another project and a change of another definition never borrow it, and a change
// without one waits. A person's or an agent's change gets no opinion here.
#[test]
fn a_submitted_row_approves_only_its_own_run_project_and_hash() {
    let judged = judged();
    let inside = summary(&["tasks/run/tasks/a/task.toml"], &["a"]);
    let other_run = "01900000-0000-7000-8000-000000000502";
    judged.runs.add(
        other_run,
        profile_run(&definition("own-subtree"), &judged.repo, RUN_TASK),
    );
    assert_eq!(
        judged.opinion(author_of(other_run), &inside, &[]),
        ApprovalOpinion::NeedsPerson(NOT_SUBMITTED.to_string())
    );
    for (run, target, hash) in [
        (other_run, PROJECT_ID, HASH),
        (RUN, WEBSITE_ID, HASH),
        (RUN, PROJECT_ID, "hash-other"),
    ] {
        submitted(&judged.repo, "c1", run, target, hash);
        assert_eq!(
            judged.opinion(author_of(RUN), &inside, &[]),
            ApprovalOpinion::NeedsPerson(NOT_SUBMITTED.to_string()),
            "{run} {target} {hash}"
        );
    }
    submitted(&judged.repo, "c1", RUN, PROJECT_ID, HASH);
    assert!(matches!(
        judged.opinion(author_of(RUN), &inside, &[]),
        ApprovalOpinion::Approve(_)
    ));
    let mut person = WorkContext::at_keyboard(PersonAtKeyboard::for_test()).author;
    person.run = Some(RUN.to_string());
    assert_eq!(
        judged.opinion(person, &inside, &[]),
        ApprovalOpinion::NoOpinion
    );
    let mut agent = Author::agent("agent");
    agent.run = Some(RUN.to_string());
    assert_eq!(
        judged.opinion(agent, &inside, &[]),
        ApprovalOpinion::NoOpinion
    );
    // A workflow change that names no run waits, whoever the writer (a planner, a sync)...
    for writer in ["planner", "linear-sync"] {
        assert_eq!(
            judged.opinion(Author::workflow(writer), &inside, &[]),
            ApprovalOpinion::NeedsPerson(UNKNOWN_RUN.to_string()),
            "{writer}"
        );
    }
    // ...except the flaky test registry's writer, the one the hook leaves to another hook.
    assert_eq!(
        judged.opinion(
            Author::workflow(bongos_checks::flaky_writer::WRITER),
            &inside,
            &[]
        ),
        ApprovalOpinion::NoOpinion
    );
}

// A change the engine recorded as a document write is approved when every path it changes is a
// document of the run's task folder (or the group folder of a leaf's run, its parent's); a path
// outside that `documents/`, another task's folder or an ended run is judged as a graph edit,
// which this change was never submitted as, so it waits.
#[gpui::test]
async fn a_document_write_is_approved_only_inside_its_documents_folder(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let judged = judged();
    let main = CommitId(
        git(&judged.repo, &["rev-parse", MAIN_BRANCH])
            .trim()
            .to_string(),
    );
    let author = author_of(RUN);
    let change_id = change(&judged.repo, "doc", &author, &[]).await;
    let record = |folder: &str| {
        judged
            .repo
            .record_document_write(&change_id, &TaskFolder::new(folder).unwrap(), &main)
            .unwrap()
    };
    let opinion = |author: &Author, files: &[&str]| {
        judged.opinion_on(&change_id, author.clone(), &summary(files, &[]), &[])
    };
    let not_submitted = ApprovalOpinion::NeedsPerson(NOT_SUBMITTED.to_string());
    let notes = "tasks/run/documents/notes.md";

    // No record: not a document write.
    assert_eq!(opinion(&author, &[notes]), not_submitted);
    record("tasks/run");
    assert_eq!(
        opinion(&author, &[notes, "tasks/run/documents/deep/more.md"]),
        ApprovalOpinion::Approve(
            "document write of planner inside definitions/tasks/run/documents/".to_string()
        )
    );
    for outside in [
        "tasks/run/notes.md",
        "tasks/run/task.toml",
        "tasks/run/tasks/a/documents/notes.md",
        "tasks/other/documents/notes.md",
        "tasks/run/documents/.git/config",
        "project.toml",
    ] {
        assert_eq!(
            opinion(&author, &[notes, outside]),
            not_submitted,
            "{outside}"
        );
    }
    assert_eq!(opinion(&author, &[]), not_submitted, "an empty change");

    // A leaf's run writes its group folder, its parent's; never another task's.
    let leaf = "01900000-0000-7000-8000-000000000503";
    judged.runs.add(
        leaf,
        profile_run(&definition("own-subtree"), &judged.repo, "a"),
    );
    assert!(matches!(
        opinion(&author_of(leaf), &[notes]),
        ApprovalOpinion::Approve(_)
    ));
    record("tasks/other");
    assert_eq!(
        opinion(&author, &["tasks/other/documents/notes.md"]),
        not_submitted
    );

    // A run that ended approves nothing.
    record("tasks/run");
    judged.runs.update(RUN, |run| run.ended = true);
    assert_eq!(
        opinion(&author, &[notes]),
        ApprovalOpinion::NeedsPerson(UNKNOWN_RUN.to_string())
    );
}

// A stamp path is allowed only when an amending check of the landing stamps it.
#[test]
fn a_stamp_path_is_allowed_only_for_a_registered_amending_check() {
    let judged = judged();
    let stamped = summary(&["tasks/run/tasks/a/task.toml", "graph-stamp.toml"], &["a"]);
    assert!(is_outside(
        &judged.opinion(author_of(RUN), &stamped, &[]),
        "graph-stamp.toml"
    ));
    let stamps = [RelPath::new("graph-stamp.toml").unwrap()];
    assert!(matches!(
        judged.opinion(author_of(RUN), &stamped, &stamps),
        ApprovalOpinion::Approve(_)
    ));
}

// With graph edits off the hook has no opinion, and a run whose definition declares no graph
// edits, with no submitted row, is left to the other rules.
#[test]
fn off_or_without_a_declaration_the_hook_has_no_opinion() {
    let judged = judged();
    let inside = summary(&["tasks/run/tasks/a/task.toml"], &["a"]);
    let off = GraphEditsScope::new(Arc::new(judged.runs.clone()), || false);
    let meta = ChangeMeta::new("graph", author_of(RUN));
    let live = LiveFacts::from_states(Default::default());
    let input = ApprovalInput {
        change_id: "c1",
        project_id: PROJECT_ID,
        summary: &inside,
        meta: &meta,
        live: &live,
        master: &judged.tree,
        change: &judged.tree,
        master_root: Path::new("master"),
        change_root: Path::new("change"),
        stamp_paths: &[],
    };
    assert_eq!(off.judge(&input), ApprovalOpinion::NoOpinion);

    let plain = bongos_workflow_model::parse(
        "schema = 1\nname = \"plain\"\nstart = \"work\"\n\n[nodes.work]\nkind = \"agent\"\n\
         output = { summary = { type = \"text\" } }\nroutes = [{ to = \"done\" }]\n\n\
         [ends.done]\nkind = \"success\"\n",
    )
    .unwrap();
    let lane_run = "01900000-0000-7000-8000-000000000503";
    judged
        .runs
        .add(lane_run, profile_run(&plain, &judged.repo, RUN_TASK));
    assert_eq!(
        judged.opinion_on("c2", author_of(lane_run), &inside, &[]),
        ApprovalOpinion::NoOpinion
    );
    // A row the change has, naming another run, still holds it for a person.
    assert_eq!(
        judged.opinion(author_of(lane_run), &inside, &[]),
        ApprovalOpinion::NeedsPerson(NOT_SUBMITTED.to_string())
    );
}
