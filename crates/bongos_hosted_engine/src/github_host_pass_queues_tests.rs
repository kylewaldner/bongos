//! The pass's `explain` of the hosted plan and its fix queue over fakes: the fix items and the
//! work items a pass counts for each kind, the lines and waits a fix gets from its groups and
//! changed-file records, and the queue's ended items.

use std::collections::BTreeMap;
use std::sync::Arc;

use bongos_hosted::dispatch::{Records, Stored};
use bongos_lanes_model::{LanesState, TaskId, TaskState};
use bongos_project_repo_model::authority::{EngineId, RecordKey};
use bongos_work_model::fixtures::{done, file_mut, id_of, pr_ship, tree};
use bongos_work_model::store::WorkTree;

use crate::pass::with_fix_lines;
use crate::pass_queues::{HostedQueues, free_fix_item, hosted_explain, queue_fixes};

const LINKS_TABLE: &str = "schema = 1\n[[kind]]\nname = \"build\"\ncount = 1\n\
     pulls = { queue = \"fixes\", workflow = \"fix\" }\n[[kind]]\nname = \"review\"\ncount = 1\n";

/// A project whose task `a` no lane takes (implemented and reviewed, its pull request open) and,
/// with `open`, a task `b` any kind would take; `build` pulls queue `fixes`, `review` pulls none.
fn links_project(open: bool) -> (bongos_lanes::read_modes::Loaded, WorkTree) {
    let mut tasks = vec![done(pr_ship("a"), &[0, 1])];
    if open {
        let mut b = pr_ship("b");
        file_mut(&mut b).todos[0].workflow = Some("implement".to_string());
        tasks.push(b);
    }
    let tree = tree(tasks);
    let live = bongos_lanes::live_facts_on_disk(&tree);
    let graph = bongos_lanes_model::from_work_tree(&tree, "p", &live).unwrap();
    let table = bongos_lanes_model::parse(LINKS_TABLE).unwrap();
    let loaded = bongos_lanes::read_modes::Loaded {
        graph,
        table,
        options: Default::default(),
    };
    (loaded, tree)
}

fn stamp() -> bongos_pools_model::Stamp {
    bongos_pools_model::Stamp {
        by: "kyle".to_string(),
        at: "2026-12-21T00:00:00Z".to_string(),
    }
}

/// Open fix `seq` of queue `fixes`, linked before and after the tasks given (id, name).
fn fix(seq: u64, before: &[(&str, &str)], after: &[(&str, &str)]) -> bongos_pools_model::Item {
    let links = |links: &[(&str, &str)]| {
        links
            .iter()
            .map(|(id, name)| bongos_pools_model::Link {
                kind: bongos_pools_model::LinkKind::Task,
                id: id.to_string(),
                name: name.to_string(),
                started: false,
                stopped: false,
                added: stamp(),
            })
            .collect()
    };
    bongos_pools_model::Item {
        scope: None,
        id: format!("item-{seq}"),
        queue: "fixes".to_string(),
        seq,
        fields: Default::default(),
        state: bongos_pools_model::ItemState::Open,
        attempts: 0,
        claim: None,
        failures: Vec::new(),
        pushed: stamp(),
        ended: None,
        unattended: None,
        refused: None,
        before: links(before),
        after: links(after),
        link_notes: Vec::new(),
        healing: None,
        areas: Vec::new(),
        paths: Vec::new(),
    }
}

/// The records of one pass holding queue `fixes`'s record with `items`, each with its holder.
fn fixes_records(items: &[(Option<&str>, bongos_pools_model::Item)]) -> Records {
    let items: Vec<toml::Value> = items
        .iter()
        .map(|(holder, item)| {
            let mut entry = toml::Table::new();
            if let Some(holder) = holder {
                entry.insert("holder".into(), (*holder).into());
            }
            entry.insert("item".into(), toml::Value::try_from(item).unwrap());
            toml::Value::Table(entry)
        })
        .collect();
    let mut body = toml::Table::new();
    body.insert("sequence".into(), 1.into());
    body.insert("items".into(), toml::Value::Array(items));
    let mut records = Records::new();
    records.insert(
        RecordKey::Queue("fixes".into()),
        Stored {
            version: "q1".into(),
            body: toml::to_string(&body).unwrap(),
        },
    );
    records
}

// The health step's read of the fix queue: only its `Done` and `Closed` items ended, each named
// as a held record's `held_by` names it, with the evidence its stops name.
#[test]
fn the_fix_queues_ended_items_are_its_done_and_closed_items_with_their_evidence() {
    use bongos_pools_model::{Healing, ItemState, StopEntry};
    let with = |seq: u64, state: ItemState, evidence: &[Option<&str>]| {
        let mut item = fix(seq, &[], &[]);
        item.state = state;
        item.healing = (!evidence.is_empty()).then(|| Healing {
            stops: evidence
                .iter()
                .map(|path| StopEntry {
                    run: "r".to_string(),
                    task: "t1".to_string(),
                    at: "2026-12-21T00:00:00Z".to_string(),
                    evidence: path.map(str::to_string),
                })
                .collect(),
            ..Healing::default()
        });
        (None, item)
    };
    let records = fixes_records(&[
        with(1, ItemState::Done, &[Some("hosted/evidence-r1"), None]),
        with(2, ItemState::Open, &[Some("hosted/evidence-r2")]),
        with(3, ItemState::Claimed, &[]),
        with(4, ItemState::Closed, &[]),
        with(5, ItemState::Exhausted, &[]),
    ]);
    let body = &records[&RecordKey::Queue("fixes".into())].body;

    let ended = crate::pass_seams::ended_items_of(body).unwrap();

    assert_eq!(
        ended,
        vec![
            bongos_hosted::health::EndedItem {
                name: "fixes#1".to_string(),
                evidence: vec!["hosted/evidence-r1".to_string()],
            },
            bongos_hosted::health::EndedItem {
                name: "fixes#4".to_string(),
                evidence: Vec::new(),
            },
        ]
    );
    assert!(crate::pass_seams::ended_items_of("items = 3").is_err());
}

// Evidence an ended item names is not its to delete while an item of the same queue that has
// not ended also names it.
#[test]
fn an_ended_items_evidence_that_an_open_item_also_names_is_kept() {
    use bongos_pools_model::{Healing, ItemState, StopEntry};
    let with = |seq: u64, state: ItemState, evidence: &[&str]| {
        let mut item = fix(seq, &[], &[]);
        item.state = state;
        item.healing = Some(Healing {
            stops: evidence
                .iter()
                .map(|path| StopEntry {
                    run: "r".to_string(),
                    task: "t1".to_string(),
                    at: "2026-12-21T00:00:00Z".to_string(),
                    evidence: Some(path.to_string()),
                })
                .collect(),
            ..Healing::default()
        });
        (None, item)
    };
    let records = fixes_records(&[
        with(
            1,
            ItemState::Done,
            &["hosted/evidence-shared", "hosted/evidence-r1"],
        ),
        with(2, ItemState::Open, &["hosted/evidence-shared"]),
        with(3, ItemState::Closed, &["hosted/evidence-r3"]),
    ]);
    let body = &records[&RecordKey::Queue("fixes".into())].body;

    let ended = crate::pass_seams::ended_items_of(body).unwrap();

    assert_eq!(
        ended,
        vec![
            bongos_hosted::health::EndedItem {
                name: "fixes#1".to_string(),
                evidence: vec!["hosted/evidence-r1".to_string()],
            },
            bongos_hosted::health::EndedItem {
                name: "fixes#3".to_string(),
                evidence: vec!["hosted/evidence-r3".to_string()],
            },
        ]
    );
}

/// The `explain` of a pass over `project` with the links of the queues `names` followed, and
/// where it keeps its fix lines.
fn links_explain(
    project: (bongos_lanes::read_modes::Loaded, WorkTree),
    names: &[&str],
) -> (
    impl Fn(&Records) -> BTreeMap<String, Vec<bongos_hosted_model::dispatch::WorkItem>>,
    Arc<std::sync::Mutex<Vec<String>>>,
) {
    let (loaded, tree) = project;
    let kinds = vec!["build".to_string(), "review".to_string()];
    let names = names.iter().map(|name| name.to_string()).collect();
    let queues = HostedQueues::new(names, &loaded.table, &kinds);
    let lines = queues.lines.clone();
    let explain = hosted_explain(
        loaded,
        tree,
        Arc::new(std::sync::Mutex::new(Vec::new())),
        LanesState::default(),
        kinds,
        Default::default(),
        queues,
        false,
    );
    (explain, lines)
}

/// The number of work items `explain` gives each kind of `project` over `records`, with the
/// links of `names` followed, and the fix lines of that plan.
fn explained(
    project: (bongos_lanes::read_modes::Loaded, WorkTree),
    names: &[&str],
    records: &Records,
) -> (BTreeMap<String, usize>, Vec<String>) {
    let (explain, lines) = links_explain(project, names);
    let counts = explain(records)
        .into_iter()
        .map(|(kind, items)| (kind, items.len()))
        .collect();
    let lines = lines.lock().unwrap().clone();
    (counts, lines)
}

fn counts(build: usize, review: usize) -> BTreeMap<String, usize> {
    BTreeMap::from([("build".to_string(), build), ("review".to_string(), review)])
}

// With `queues.links` off the pass names no queue, so it reads no queue key: a queue record the
// read happens to carry changes no count, and the plan says no fix line.
#[test]
fn with_links_off_the_hosted_plan_reads_no_queue_and_counts_as_without_links() {
    let records = fixes_records(&[(None, fix(1, &[], &[]))]);
    let (loaded, _) = links_project(true);
    let off = HostedQueues::new(Vec::new(), &loaded.table, &["build".to_string()]);
    assert!(off.names.is_empty(), "no queue key is read");

    let (without, _) = explained(links_project(true), &[], &Records::new());
    let (with_record, lines) = explained(links_project(true), &[], &records);

    assert_eq!(without, counts(1, 1), "b is counted for each kind");
    assert_eq!(with_record, without);
    assert!(lines.is_empty(), "{lines:?}");
}

// A free fix of a queue `build` pulls is one more ready item of `build` only, and the plan starts
// a lane of `build` for it though no task is ready; `review`, which pulls no queue, gets nothing.
#[test]
fn a_free_fix_counts_for_the_kind_that_pulls_its_queue_and_starts_a_lane() {
    use bongos_hosted_model::dispatch::{KindInput, LaneRef, PlanInput, Start, VerifyState, plan};
    let records = fixes_records(&[(None, fix(1, &[], &[]))]);

    let (none, _) = explained(links_project(false), &["fixes"], &Records::new());
    let (counted, lines) = explained(links_project(false), &["fixes"], &records);

    assert_eq!(none, counts(0, 0));
    assert_eq!(counted, counts(1, 0));
    assert_eq!(lines, ["fixes#1 is free for build"]);

    let (explain, _) = links_explain(links_project(false), &["fixes"]);
    let mut items = explain(&records);
    let input = PlanInput {
        kinds: ["build", "review"]
            .iter()
            .map(|kind| KindInput {
                name: kind.to_string(),
                cap: 1,
                explain: items.remove(*kind).unwrap_or_default(),
                lanes: vec![LaneRef {
                    slot: 1,
                    holds_task: false,
                }],
            })
            .collect(),
        runs: Vec::new(),
        recent_starts: Vec::new(),
        firings: Vec::new(),
        total_cap: 4,
        trigger_kind: None,
        switches: bongos_hosted_model::Switches {
            dispatch: true,
            ..Default::default()
        },
        start_grace_minutes: 10,
        queued_grace_minutes: 10,
        max_pause_minutes: 60,
        verify: VerifyState::Passed,
        pause: None,
        report_only: false,
        fans: Vec::new(),
        fan_live: 0,
        fan_cap: 0,
        fair: None,
        max_failed_starts: 3,
    };
    assert_eq!(
        plan(&input).starts,
        [Start {
            kind: "build".to_string(),
            slot: 1
        }]
    );
}

// A fix linked before task b holds it: no kind counts b, and the fix itself is free for `build`.
#[test]
fn a_task_held_by_a_fix_is_not_counted() {
    let project = links_project(true);
    let b = id_of(&project.1, "b");
    let records = fixes_records(&[(None, fix(1, &[(b.as_str(), "b")], &[]))]);

    let (held, lines) = explained(project, &["fixes"], &records);

    assert_eq!(held, counts(1, 0), "b is held; the fix is build's");
    assert_eq!(lines, ["fixes#1 is free for build"]);
}

// A fix linked after task b, which is not done, waits: it is not counted, and the report says
// what it waits for.
#[test]
fn a_fix_after_an_open_task_is_not_counted() {
    let project = links_project(true);
    let b = id_of(&project.1, "b");
    let records = fixes_records(&[(None, fix(1, &[], &[(b.as_str(), "b")]))]);

    let (waiting, lines) = explained(project, &["fixes"], &records);

    assert_eq!(waiting, counts(1, 1), "only b is counted");
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(lines[0].starts_with("fixes#1 waits: after "), "{lines:?}");
}

// A taken fix (one with a holder) is not free, even while its item still reads open.
#[test]
fn a_fix_with_a_holder_is_not_counted() {
    let records = fixes_records(&[(Some("hosted-build-1"), fix(1, &[], &[]))]);

    let (taken, lines) = explained(links_project(false), &["fixes"], &records);

    assert_eq!(taken, counts(0, 0));
    assert!(lines.is_empty(), "{lines:?}");
}

// A queue record that does not parse is skipped: it counts nothing, holds nothing, and the
// report names it.
#[test]
fn an_unparsable_queue_record_counts_nothing_and_is_reported() {
    let mut records = Records::new();
    records.insert(
        RecordKey::Queue("fixes".into()),
        Stored {
            version: "q1".into(),
            body: "items = [ not toml".into(),
        },
    );

    let (skipped, lines) = explained(links_project(true), &["fixes"], &records);

    assert_eq!(skipped, counts(1, 1), "as with no record");
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(
        lines[0].starts_with("queue fixes: its record could not be read and is skipped"),
        "{lines:?}"
    );
    let text = with_fix_lines("github dispatch: no job to start\n".to_string(), &lines);
    assert!(
        text.contains("github dispatch: fix queue fixes: its record could not be read"),
        "{text}"
    );
}

/// The records of one pass holding queue `fixes`'s record with `body`.
fn body_records(body: String) -> Records {
    let mut records = Records::new();
    records.insert(
        RecordKey::Queue("fixes".into()),
        Stored {
            version: "q1".into(),
            body,
        },
    );
    records
}

/// The body the pools write for queue `fixes` holding `items`, each with its holder.
fn pools_body(items: &[(Option<&str>, bongos_pools_model::Item)]) -> String {
    let record = bongos_pools::QueueRecord {
        sequence: 3,
        items: items
            .iter()
            .map(|(holder, item)| bongos_pools::RemoteItem {
                holder: holder.map(|holder| EngineId::new(holder).unwrap()),
                run: None,
                item: item.clone(),
            })
            .collect(),
        needs_you: Vec::new(),
    };
    toml::to_string(&record).unwrap()
}

// A record as the pools write it plans the same fixes as a hand-written body of the same items:
// the free fix is free for `build` and the taken one is not counted.
#[test]
fn a_record_the_pools_write_plans_the_same_fixes_as_a_hand_written_body() {
    let items = [
        (None, fix(1, &[], &[])),
        (Some("hosted-build-1"), fix(2, &[], &[])),
    ];
    let written = body_records(pools_body(&items));

    let (by_pools, pools_lines) = explained(links_project(false), &["fixes"], &written);
    let (by_hand, hand_lines) = explained(links_project(false), &["fixes"], &fixes_records(&items));

    assert_eq!(by_pools, counts(1, 0));
    assert_eq!(pools_lines, ["fixes#1 is free for build"]);
    assert_eq!(by_pools, by_hand);
    assert_eq!(pools_lines, hand_lines);
}

// The health step's and the alert sync's reads of the fix queue read a record the pools write.
#[test]
fn a_record_the_pools_write_gives_its_ended_and_fix_items() {
    use bongos_pools_model::ItemState;
    let mut done = fix(1, &[], &[]);
    done.state = ItemState::Done;
    let body = pools_body(&[(None, done), (Some("hosted-build-1"), fix(2, &[], &[]))]);

    let ended = crate::pass_seams::ended_items_of(&body).unwrap();
    let fixes = crate::pass_seams::fix_items_of(&body).unwrap();

    assert_eq!(
        ended,
        vec![bongos_hosted::health::EndedItem {
            name: "fixes#1".to_string(),
            evidence: Vec::new(),
        }]
    );
    let names: Vec<(String, ItemState)> = fixes
        .into_iter()
        .map(|item| (item.name, item.state))
        .collect();
    assert_eq!(
        names,
        [
            ("fixes#1".to_string(), ItemState::Done),
            ("fixes#2".to_string(), ItemState::Open),
        ]
    );
}

// A queue record without its `sequence` is not a record the pools write: it is skipped with the
// line of any record that cannot be read, and counts and holds nothing.
#[test]
fn a_queue_record_missing_its_sequence_is_skipped_and_reported() {
    let project = links_project(true);
    let b = id_of(&project.1, "b");
    let mut body: toml::Table = toml::from_str(
        &fixes_records(&[(None, fix(1, &[(b.as_str(), "b")], &[]))])
            [&RecordKey::Queue("fixes".into())]
            .body,
    )
    .unwrap();
    body.remove("sequence");
    let body = toml::to_string(&body).unwrap();
    let records = body_records(body.clone());

    let (skipped, lines) = explained(project, &["fixes"], &records);

    assert_eq!(skipped, counts(1, 1), "as with no record: b is not held");
    assert_eq!(
        lines,
        ["queue fixes: its record could not be read and is skipped: missing field `sequence`"]
    );
    assert_eq!(
        crate::pass_seams::ended_items_of(&body),
        Err("missing field `sequence`".to_string())
    );
    assert!(crate::pass_seams::fix_items_of(&body).is_err());
}

// Of a free fix and a taken one (with a holder), only the free one is counted and named free.
#[test]
fn a_taken_fix_is_never_free_beside_a_free_one() {
    let records = fixes_records(&[
        (Some("hosted-build-1"), fix(1, &[], &[])),
        (None, fix(2, &[], &[])),
    ]);

    let (counted, lines) = explained(links_project(false), &["fixes"], &records);

    assert_eq!(counted, counts(1, 0));
    assert_eq!(lines, ["fixes#2 is free for build"]);
}

// A kind whose `pulls` does not name the queue gets no work item for its fix, even with the queue
// read for another kind.
#[test]
fn a_kind_that_does_not_pull_the_queue_gets_no_work_item_for_its_fix() {
    let (loaded, _) = links_project(false);
    let queues = HostedQueues::new(
        vec!["fixes".to_string()],
        &loaded.table,
        &["build".to_string(), "review".to_string()],
    );
    assert_eq!(
        queues.pulls["build"],
        std::collections::BTreeSet::from(["fixes".to_string()])
    );
    assert!(queues.pulls["review"].is_empty());

    let records = fixes_records(&[(None, fix(1, &[], &[])), (None, fix(2, &[], &[]))]);
    let (counted, _) = explained(links_project(false), &["fixes"], &records);
    assert_eq!(counted, counts(2, 0));
}

// A free fix is a `Fix` work item with its item id, aged from when it was pushed; a task a lane
// would take is a `Step` with its task id and no age yet (the pass fills it).
#[test]
fn a_free_fix_is_a_fix_item_with_its_id_and_push_time() {
    use bongos_hosted_model::dispatch::{WorkClass, WorkItem};
    let records = fixes_records(&[(None, fix(1, &[], &[]))]);
    let pushed = chrono::DateTime::parse_from_rfc3339("2026-12-21T00:00:00Z")
        .unwrap()
        .timestamp() as u64;

    let (explain, _) = links_explain(links_project(false), &["fixes"]);
    assert_eq!(
        explain(&records)["build"],
        vec![WorkItem {
            id: "item-1".to_string(),
            class: WorkClass::Fix,
            since: Some(pushed),
            ..WorkItem::default()
        }]
    );

    let (project, tree) = links_project(true);
    let b = id_of(&tree, "b");
    let (explain, _) = links_explain((project, tree), &[]);
    assert_eq!(
        explain(&Records::new())["build"],
        vec![WorkItem {
            id: b,
            class: WorkClass::Step,
            since: None,
            ..WorkItem::default()
        }]
    );
}

// An assignment whose task has every leaf finished is a `Finish` with the task id; one with an
// unfinished leaf is a `Step`.
#[test]
fn an_assignment_whose_leaves_are_all_finished_is_a_finish_item() {
    use bongos_hosted_model::dispatch::WorkClass;
    let assignment = |task: &str| bongos_lanes_model::Assignment {
        work: bongos_lanes_model::AssignedWork::Leaf {
            task: TaskId::new(task.to_string()),
            todo_index: None,
        },
        workflow: "implement".to_string(),
        inputs: Vec::new(),
        rank: bongos_lanes_model::RankKey { levels: Vec::new() },
        reason: String::new(),
        owner_change: Vec::new(),
        refresh_first: false,
        refresh: None,
        run_id: None,
        unattended: None,
        exemptions: Vec::new(),
        work_ahead: None,
    };
    let (open, open_tree) = links_project(true);
    let finished_tree = tree(vec![bongos_work_model::fixtures::leaf(
        "a",
        bongos_work_model::Status::Done,
    )]);
    let live = bongos_lanes::live_facts_on_disk(&finished_tree);
    let finished = bongos_lanes_model::from_work_tree(&finished_tree, "p", &live).unwrap();
    let a = id_of(&finished_tree, "a");
    let b = id_of(&open_tree, "b");

    let item = crate::pass_queues::assignment_item(&finished, &assignment(&a));
    assert_eq!(
        (item.id.as_str(), item.class),
        (a.as_str(), WorkClass::Finish)
    );
    let item = crate::pass_queues::assignment_item(&open.graph, &assignment(&b));
    assert_eq!(
        (item.id.as_str(), item.class),
        (b.as_str(), WorkClass::Step)
    );
}

// A fix with an area that a started group shares waits for it in the hosted line; the hosted
// pass knows no changed files, so a fix with paths says they were not checked.
// A placed fix a group holds does not hold back an unplaced one: the unplaced one is free and
// its work item carries the mark only while `queues.fix_scope` is on.
#[test]
fn an_unplaced_fix_is_free_beside_a_held_placed_one_and_is_marked_only_under_fix_scope() {
    use bongos_lanes_model::{PickGraph, PickTask, TaskId};
    let mut running = PickTask::leaf("g1");
    running.active_run = Some("run".to_string());
    running.areas = vec!["ui".to_string()];
    let mut group = PickTask::group("g", &["g1"]);
    group.name = "Group G".to_string();
    let graph = PickGraph::new(vec![TaskId::new("g")], vec![group, running]);
    let (loaded, _) = links_project(false);
    let queues = HostedQueues::new(
        vec!["fixes".to_string()],
        &loaded.table,
        &["build".to_string()],
    );
    let mut placed = fix(1, &[], &[]);
    placed.areas = vec!["ui".to_string()];
    let unplaced = fix(2, &[], &[]);
    let records = fixes_records(&[(None, placed), (None, unplaced)]);

    let fixes = queue_fixes(
        &queues,
        &records,
        &graph,
        Default::default(),
        Default::default(),
    );
    let ready = &fixes.ready["build"];
    assert_eq!(ready.len(), 1, "{ready:?}");
    assert!(!ready[0].placed);
    assert!(free_fix_item(&ready[0], true).unplaced);
    assert!(!free_fix_item(&ready[0], false).unplaced);
}

#[test]
fn a_hosted_fix_line_names_the_group_and_says_paths_were_not_checked() {
    use bongos_lanes_model::{PickGraph, PickTask, TaskId};
    let mut running = PickTask::leaf("g1");
    running.active_run = Some("run".to_string());
    running.areas = vec!["ui".to_string()];
    let mut group = PickTask::group("g", &["g1"]);
    group.name = "Group G".to_string();
    let graph = PickGraph::new(vec![TaskId::new("g")], vec![group, running]);
    let (loaded, _) = links_project(false);
    let queues = HostedQueues::new(
        vec!["fixes".to_string()],
        &loaded.table,
        &["build".to_string()],
    );

    let mut with_paths = fix(1, &[], &[]);
    with_paths.areas = vec!["ui".to_string()];
    with_paths.paths = vec!["crates/foo/**".to_string()];
    let mut without_paths = fix(2, &[], &[]);
    without_paths.areas = vec!["ui".to_string()];
    let records = fixes_records(&[(None, with_paths), (None, without_paths)]);

    let lines = queue_fixes(
        &queues,
        &records,
        &graph,
        Default::default(),
        Default::default(),
    )
    .lines;

    assert_eq!(
        lines,
        [
            "fixes#1 waits: waits for task group Group G (area ui); paths not checked here",
            "fixes#2 waits: waits for task group Group G (area ui)",
        ]
    );
    let parked = std::iter::once(TaskId::new("g1")).collect();
    let lines = queue_fixes(&queues, &records, &graph, parked, Default::default()).lines;
    assert_eq!(
        lines,
        [
            "fixes#1 is free for build; paths not checked here",
            "fixes#2 is free for build",
        ]
    );
}

// A leaf a hosted job owns (its claim names a lane on the remote) moves, though the dispatcher's
// own graph sees no run of it: its group is in flight and a fix sharing its area waits for it,
// until the leaf parks.
#[test]
fn a_hosted_fix_waits_for_a_group_whose_leaf_a_lane_elsewhere_owns() {
    use bongos_lanes_model::{PickGraph, PickTask, TaskId};
    let mut claimed = PickTask::leaf("g1");
    claimed.areas = vec!["billing".to_string()];
    let mut group = PickTask::group("g", &["g1"]);
    group.name = "Invoice export".to_string();
    let graph = PickGraph::new(vec![TaskId::new("g")], vec![group, claimed]);
    let (loaded, _) = links_project(false);
    let queues = HostedQueues::new(
        vec!["fixes".to_string()],
        &loaded.table,
        &["build".to_string()],
    );
    let mut item = fix(1, &[], &[]);
    item.areas = vec!["billing".to_string()];
    let records = fixes_records(&[(None, item)]);
    let moving = || std::iter::once(TaskId::new("g1")).collect();

    let unseen = queue_fixes(
        &queues,
        &records,
        &graph,
        Default::default(),
        Default::default(),
    );
    assert_eq!(unseen.lines, ["fixes#1 is free for build"]);
    assert!(unseen.waits.is_empty());
    let owned = queue_fixes(&queues, &records, &graph, Default::default(), moving());
    assert_eq!(
        owned.lines,
        ["fixes#1 waits: waits for task group Invoice export (area billing)"]
    );
    assert_eq!(owned.waits, owned.lines);
    let parked = std::iter::once(TaskId::new("g1")).collect();
    let parked = queue_fixes(&queues, &records, &graph, parked, moving());
    assert_eq!(parked.lines, ["fixes#1 is free for build"]);
}

/// A started group "g" ("Group G") of leaves g1 (running, area "ui") and g2, a finished leaf
/// "d", the queues read with `fix_scope`, and a fix over paths `crates/billing/**`.
fn changed_world(
    fix_scope: bool,
) -> (
    bongos_lanes_model::PickGraph,
    HostedQueues,
    bongos_pools_model::Item,
) {
    use bongos_lanes_model::{PickGraph, PickTask, TaskId, TaskState};
    let mut running = PickTask::leaf("g1");
    running.active_run = Some("run".to_string());
    running.areas = vec!["ui".to_string()];
    let mut group = PickTask::group("g", &["g1", "g2"]);
    group.name = "Group G".to_string();
    let mut finished = PickTask::leaf("d");
    finished.state = TaskState::Done;
    let graph = PickGraph::new(
        vec![TaskId::new("g"), TaskId::new("d")],
        vec![group, running, PickTask::leaf("g2"), finished],
    );
    let (loaded, _) = links_project(false);
    let mut queues = HostedQueues::new(
        vec!["fixes".to_string()],
        &loaded.table,
        &["build".to_string()],
    );
    queues.fix_scope = fix_scope;
    let mut item = fix(1, &[], &[]);
    item.paths = vec!["crates/billing/**".to_string()];
    (graph, queues, item)
}

/// Adds the changed-file record of `task` at `version` naming `files`.
fn put_changed(records: &mut Records, task: &str, version: &str, files: &[&str]) {
    let record = bongos_hosted_model::changed::ChangedRecord::new(
        task,
        "head",
        files.iter().map(|file| file.to_string()),
    );
    records.insert(
        bongos_hosted_model::changed::changed_key(task),
        Stored {
            version: version.to_string(),
            body: record.to_body().unwrap(),
        },
    );
}

#[test]
fn a_hosted_fix_with_paths_and_no_changed_record_says_its_group_was_not_checked() {
    let (graph, queues, item) = changed_world(true);
    let records = fixes_records(&[(None, item)]);
    let fixes = queue_fixes(
        &queues,
        &records,
        &graph,
        Default::default(),
        Default::default(),
    );
    assert_eq!(
        fixes.lines,
        [
            "fixes#1 is free for build; paths not checked against task group Group G: no changed \
          files recorded yet"
        ]
    );
    assert!(fixes.stale_changed.is_empty());
}

// With a leaf's record naming a file under the fix's glob, the hosted line waits naming the
// group; a record that cannot be read leaves every group unknown and the line says so.
#[test]
fn a_hosted_fix_waits_on_a_leaf_record_and_a_failed_read_says_paths_were_not_checked() {
    let (graph, queues, item) = changed_world(true);
    let mut records = fixes_records(&[(None, item)]);
    put_changed(&mut records, "g1", "c1", &["crates/billing/lib.rs"]);
    let fixes = queue_fixes(
        &queues,
        &records,
        &graph,
        Default::default(),
        Default::default(),
    );
    assert_eq!(
        fixes.lines,
        ["fixes#1 waits: waits for task group Group G (path crates/billing/**)"]
    );
    records.insert(
        bongos_hosted_model::changed::changed_key("g2"),
        Stored {
            version: "c2".to_string(),
            body: "not a record".to_string(),
        },
    );
    let lines = queue_fixes(
        &queues,
        &records,
        &graph,
        Default::default(),
        Default::default(),
    )
    .lines;
    assert_eq!(lines.len(), 1);
    assert!(
        lines[0].starts_with(
            "fixes#1 is free for build; paths not checked against task groups: the changed-file \
             record of g2 could not be read"
        ),
        "{lines:?}"
    );
}

// The records of a finished task and of a task gone from the graph are named stale at the
// version read; a live leaf's is kept.
#[test]
fn a_finished_or_vanished_tasks_changed_record_is_named_stale_at_its_version() {
    let (graph, queues, item) = changed_world(true);
    let mut records = fixes_records(&[(None, item)]);
    put_changed(&mut records, "g1", "c1", &["a.rs"]);
    put_changed(&mut records, "d", "c2", &["b.rs"]);
    put_changed(&mut records, "gone", "c3", &["c.rs"]);
    let fixes = queue_fixes(
        &queues,
        &records,
        &graph,
        Default::default(),
        Default::default(),
    );
    assert_eq!(
        fixes.stale_changed,
        [
            ("d".to_string(), "c2".to_string()),
            ("gone".to_string(), "c3".to_string())
        ]
    );
    // Named even while `queues.links` reads no queue.
    let mut unlinked = queues;
    unlinked.names.clear();
    let fixes = queue_fixes(
        &unlinked,
        &records,
        &graph,
        Default::default(),
        Default::default(),
    );
    assert_eq!(fixes.stale_changed.len(), 2);
}

// With `queues.fix_scope` off no record is read: the group's files stay unknown, a path never
// waits, nothing is named stale and the line keeps today's note.
#[test]
fn with_fix_scope_off_changed_records_are_not_read() {
    let (graph, queues, item) = changed_world(false);
    let mut records = fixes_records(&[(None, item)]);
    put_changed(&mut records, "g1", "c1", &["crates/billing/lib.rs"]);
    put_changed(&mut records, "d", "c2", &["b.rs"]);
    let fixes = queue_fixes(
        &queues,
        &records,
        &graph,
        Default::default(),
        Default::default(),
    );
    assert_eq!(
        fixes.lines,
        ["fixes#1 is free for build; paths not checked here"]
    );
    assert!(fixes.stale_changed.is_empty());
    let groups = bongos_pools_model::links::TaskFacts::groups_in_flight(
        &bongos_pools::fix_facts::GraphFacts::new(&graph),
    );
    assert_eq!(groups[0].changed, None);
    assert!(!groups[0].truncated);
}

/// The project of a leaf `c` that waits on its sibling `a`, which is in review with a branch, and
/// a table that turns pipelining on; with its graph and lane table loaded as the pass loads them.
fn work_ahead_project() -> bongos_lanes::read_modes::Loaded {
    use bongos_lanes_model::{EdgeKind, PickEdge, PickGraph, PickTask};
    let mut parent = PickTask::leaf("a");
    parent.state = TaskState::Review;
    parent.branch = true;
    let mut child = bongos_lanes::test_support::leaf("c");
    child.edges.push(PickEdge {
        kind: EdgeKind::After,
        target: TaskId::new("a"),
        unblock: "merged".to_string(),
        reached: false,
        progress: "in-progress; needs merged".to_string(),
    });
    let graph = PickGraph::new(
        vec![TaskId::new("T")],
        vec![PickTask::group("T", &["a", "c"]), parent, child],
    );
    let table = bongos_lanes_model::parse(
        "schema = 1\n[[kind]]\nname = \"build\"\ncount = 1\n[pipeline]\nenabled = true\n",
    )
    .unwrap();
    bongos_lanes::read_modes::Loaded {
        graph,
        table,
        options: Default::default(),
    }
}

fn work_ahead_explain(
    pipelining: bool,
) -> impl Fn(&Records) -> BTreeMap<String, Vec<bongos_hosted_model::dispatch::WorkItem>> {
    hosted_explain(
        work_ahead_project(),
        tree(Vec::new()),
        Arc::new(std::sync::Mutex::new(Vec::new())),
        LanesState::default(),
        vec!["build".to_string()],
        Default::default(),
        HostedQueues::default(),
        pipelining,
    )
}

// A leaf that waits on a sibling in review is ready for its kind once pipelining is on, as a job
// of the kind would take it; a record another engine holds for it takes it out of the plan.
#[test]
fn the_pass_counts_a_work_ahead_child_as_ready_for_its_kind() {
    let records = Records::new();
    assert!(
        work_ahead_explain(false)(&records)["build"].is_empty(),
        "with pipelining off the child waits"
    );

    let items = work_ahead_explain(true)(&records);
    assert_eq!(items["build"].len(), 1, "the child is ready: {items:?}");

    let held = bongos_lanes::remote_claims::WorkAheadClaim {
        parent: TaskId::new("a"),
        edge: "after".to_string(),
        engine: Some(EngineId::new("hosted-build-2").unwrap()),
        lane: Some(bongos_lanes_model::LaneId::new("build", 1)),
        runs_on: None,
        run: None,
    };
    let mut records = Records::new();
    records.insert(
        RecordKey::WorkAhead("c".to_string()),
        Stored {
            version: "v1".into(),
            body: toml::to_string(&held).unwrap(),
        },
    );
    assert!(
        work_ahead_explain(true)(&records)["build"].is_empty(),
        "another engine's lane works the child ahead"
    );

    let free = held.released();
    records.insert(
        RecordKey::WorkAhead("c".to_string()),
        Stored {
            version: "v2".into(),
            body: toml::to_string(&free).unwrap(),
        },
    );
    assert_eq!(
        work_ahead_explain(true)(&records)["build"].len(),
        1,
        "a released record leaves the child ready"
    );
}
