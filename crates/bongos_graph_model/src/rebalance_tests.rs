use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use bongos_lanes_model::table::Located;
use bongos_lanes_model::{Exemption, LaneTable};
use bongos_project_repo_model::checks::{AmendmentInput, amendment_bounds};
use bongos_project_repo_model::layout::DEFINITIONS_DIR;
use bongos_project_repo_model::{
    ChangeSummary, DefinitionOp, DefinitionTree, TaskStateRecord, summarize, work_tree_from,
};
use bongos_work_model::{EdgeScope, ProjectFile, Status, TaskId};
use serde_json::json;

use crate::rebalance::{
    Analysis, Bound, Conflict, Need, Proposal, ProposalCtx, RebalanceSettings, SplitPart,
    TodosPart, analyze, apply_proposal, plan_split, report, verify,
};
use crate::test_support::{Facts, PROJECT, nth_id, parse, task_toml};

/// Never read: no task of the fixtures has a files folder.
const FILES_ROOT: &str = "/nonexistent/rebalance-fixture";

fn todos(items: &[(&str, &str)]) -> String {
    items
        .iter()
        .map(|(id, name)| format!("[[todos]]\nid = \"{id}\"\nname = \"{name}\"\n"))
        .collect()
}

/// Master: `a` (editor, size 1), `b` after `a` (editor, size 2), `old` (Cancelled), and the group
/// `g` with `x`, `y` after `x` and `z` after `y`, which `w` comes after.
fn master_files() -> BTreeMap<String, String> {
    let mut files = BTreeMap::new();
    files.insert("project.toml".to_string(), PROJECT.to_string());
    files.insert("task.toml".to_string(), task_toml("top", "Top", ""));
    let tasks = [
        (
            "tasks/a",
            "a",
            "areas = [\"editor\"]\nsize = 1\n".to_string(),
        ),
        (
            "tasks/b",
            "b",
            "areas = [\"editor\"]\nsize = 2\nafter = [{ task = \"a\", unblock = \"merged\" }]\n"
                .to_string(),
        ),
        (
            "tasks/old",
            "old",
            "areas = [\"editor\"]\nsize = 1\n".to_string(),
        ),
        ("tasks/g", "g", "areas = [\"core\"]\n".to_string()),
        ("tasks/g/tasks/x", "x", "size = 1\n".to_string()),
        (
            "tasks/g/tasks/y",
            "y",
            "size = 1\nafter = [{ task = \"x\", unblock = \"merged\" }]\n".to_string(),
        ),
        (
            "tasks/g/tasks/z",
            "z",
            "size = 1\nafter = [{ task = \"y\", unblock = \"merged\" }]\n".to_string(),
        ),
        (
            "tasks/w",
            "w",
            "areas = [\"core\"]\nsize = 1\nafter = [{ task = \"g\", unblock = \"merged\" }]\n"
                .to_string(),
        ),
    ];
    for (folder, id, extra) in tasks {
        files.insert(
            format!("{folder}/task.toml"),
            task_toml(id, &format!("Goal {id}"), &extra),
        );
    }
    files
}

/// Master plus `n1` (no tags, size or edge), `n2` (the new tag `billing`, after the Cancelled
/// `old`) and `big` (size 8, three todos, after `b`).
fn change_files() -> BTreeMap<String, String> {
    let mut files = master_files();
    files.insert(
        "tasks/n1/task.toml".to_string(),
        task_toml("n1", "Goal n1", ""),
    );
    files.insert(
        "tasks/n2/task.toml".to_string(),
        task_toml(
            "n2",
            "Goal n2",
            "areas = [\"billing\"]\nsize = 1\nafter = [{ task = \"old\", unblock = \"merged\" }]\n",
        ),
    );
    files.insert(
        "tasks/big/task.toml".to_string(),
        task_toml(
            "big",
            "Goal big",
            &format!(
                "areas = [\"editor\"]\nsize = 8\nwork_kind = \"rust\"\nrepository = \"app\"\n\
                 merge_is_ship = true\nchecks = [\"lint\"]\nplanned_result = \"a pr\"\n\
                 after = [{{ task = \"b\", unblock = \"merged\" }}]\n{}",
                todos(&[
                    ("t1", "Write the parser"),
                    ("t2", "Write the printer"),
                    ("t3", "Wire both"),
                ])
            ),
        ),
    );
    files
}

/// Master plus one complete task: tagged, sized and after `b`.
fn complete_files() -> BTreeMap<String, String> {
    let mut files = master_files();
    files.insert(
        "tasks/c/task.toml".to_string(),
        task_toml(
            "c",
            "Goal c",
            "areas = [\"editor\"]\nsize = 1\nafter = [{ task = \"b\", unblock = \"merged\" }]\n",
        ),
    );
    files
}

fn states() -> BTreeMap<String, TaskStateRecord> {
    let cancelled = TaskStateRecord {
        status: Status::Cancelled,
        ..TaskStateRecord::default()
    };
    BTreeMap::from([("old".to_string(), cancelled)])
}

struct Fixture {
    master: DefinitionTree,
    change: DefinitionTree,
    summary: ChangeSummary,
}

fn fixture_of(change: BTreeMap<String, String>) -> Fixture {
    let master = parse(&master_files());
    let change = parse(&change);
    let summary = summarize(&master, &change);
    Fixture {
        master,
        change,
        summary,
    }
}

fn analysis_with(
    fixture: &Fixture,
    table: Option<&LaneTable>,
    settings: &RebalanceSettings,
    facts: &Facts,
) -> Analysis {
    let root = Path::new(FILES_ROOT);
    let change = work_tree_from(&fixture.change, &states(), root);
    let master = work_tree_from(&fixture.master, &states(), root);
    analyze(&change, &master, &fixture.summary, table, settings, facts)
}

fn analysis(fixture: &Fixture) -> Analysis {
    analysis_with(
        fixture,
        None,
        &RebalanceSettings::default(),
        &Facts::default(),
    )
}

fn needs_of(analysis: &Analysis, task: &str) -> Vec<Need> {
    analysis
        .needs
        .iter()
        .filter(|need| need.task() == task)
        .cloned()
        .collect()
}

/// Runs `body` with a context of `bound` over `change`, `facts` and the test id source.
fn with_ctx<T>(
    bound: Bound,
    change: &ChangeSummary,
    facts: &Facts,
    body: impl FnOnce(&ProposalCtx) -> T,
) -> T {
    with_scope(bound, change, facts, EdgeScope::Siblings, body)
}

/// [`with_ctx`] with the given edge scope.
fn with_scope<T>(
    bound: Bound,
    change: &ChangeSummary,
    facts: &Facts,
    edge_scope: EdgeScope,
    body: impl FnOnce(&ProposalCtx) -> T,
) -> T {
    let counter = Cell::new(0u64);
    let new_id = || -> TaskId {
        let n = counter.get() + 1;
        counter.set(n);
        nth_id(n)
    };
    let ctx = ProposalCtx {
        bound,
        change,
        live: facts,
        new_id: &new_id,
        edge_scope,
    };
    body(&ctx)
}

fn proposal(value: serde_json::Value) -> Proposal {
    serde_json::from_value(value).expect("the proposal parses")
}

/// The files after `ops`: moves first (each against the files the earlier ones left), then
/// writes and deletes.
fn landed(mut files: BTreeMap<String, String>, ops: &[DefinitionOp]) -> BTreeMap<String, String> {
    for op in ops {
        match op {
            DefinitionOp::Move { from, to } => {
                let prefix = format!("{from}/");
                let moving: Vec<String> = files
                    .keys()
                    .filter(|path| path.starts_with(&prefix))
                    .cloned()
                    .collect();
                assert!(!moving.is_empty(), "the move of {from} moves something");
                for path in moving {
                    let text = files.remove(&path).expect("listed");
                    files.insert(format!("{to}/{}", &path[prefix.len()..]), text);
                }
            }
            DefinitionOp::Write { path, bytes } => {
                files.insert(
                    path.as_str().to_string(),
                    String::from_utf8(bytes.clone()).expect("utf-8"),
                );
            }
            DefinitionOp::Delete { path } => {
                files.remove(path.as_str());
            }
        }
    }
    files
}

#[test]
fn a_bare_task_needs_areas_a_size_and_edges() {
    let fixture = fixture_of(change_files());
    let analysis = analysis(&fixture);
    let task = "n1".to_string();
    assert_eq!(
        needs_of(&analysis, "n1"),
        vec![
            Need::Areas { task: task.clone() },
            Need::Size { task: task.clone() },
            Need::Edges { task },
        ]
    );
    assert!(needs_of(&analysis, "n2").is_empty());
    assert!(needs_of(&analysis, "big").is_empty());
    assert!(!analysis.fast);
}

#[test]
fn a_new_tag_and_an_edge_to_a_cancelled_task_conflict() {
    let fixture = fixture_of(change_files());
    let analysis = analysis(&fixture);
    assert_eq!(
        analysis.conflicts,
        vec![
            Conflict::NewTag {
                tag: "billing".to_string(),
                task: "n2".to_string(),
            },
            Conflict::EdgeToCancelled {
                from: "n2".to_string(),
                to: "old".to_string(),
            },
        ]
    );
}

#[test]
fn an_exempted_tag_is_no_conflict() {
    let fixture = fixture_of(change_files());
    let mut table = LaneTable::implicit();
    table.exemptions.push(Exemption {
        line: 1,
        tags: vec![Located {
            line: 1,
            value: "billing".to_string(),
        }],
        tasks: Vec::new(),
    });
    let analysis = analysis_with(
        &fixture,
        Some(&table),
        &RebalanceSettings::default(),
        &Facts::default(),
    );
    assert!(
        !analysis
            .conflicts
            .iter()
            .any(|conflict| matches!(conflict, Conflict::NewTag { .. }))
    );
}

#[test]
fn a_complete_change_is_fast() {
    let fixture = fixture_of(complete_files());
    let analysis = analysis_with(
        &fixture,
        None,
        &RebalanceSettings {
            max_size: Some(1),
            ..RebalanceSettings::default()
        },
        &Facts::default(),
    );
    assert!(analysis.needs.is_empty(), "{:?}", analysis.needs);
    assert!(analysis.conflicts.is_empty(), "{:?}", analysis.conflicts);
    assert!(analysis.oversized.is_empty());
    assert!(analysis.fast);
}

#[test]
fn no_kind_using_areas_means_no_areas_need() {
    let fixture = fixture_of(change_files());
    let mut table = LaneTable::implicit();
    for kind in &mut table.kinds {
        kind.areas = false;
    }
    let analysis = analysis_with(
        &fixture,
        Some(&table),
        &RebalanceSettings::default(),
        &Facts::default(),
    );
    assert!(
        !analysis
            .needs
            .iter()
            .any(|need| matches!(need, Need::Areas { .. }))
    );
    assert!(!needs_of(&analysis, "n1").is_empty());
}

#[test]
fn a_started_task_has_no_needs() {
    let fixture = fixture_of(change_files());
    let analysis = analysis_with(
        &fixture,
        None,
        &RebalanceSettings::default(),
        &Facts::started(&["n1"]),
    );
    assert!(needs_of(&analysis, "n1").is_empty());
}

#[test]
fn an_unset_max_size_never_yields_oversized() {
    let fixture = fixture_of(change_files());
    assert!(analysis(&fixture).oversized.is_empty());

    let limited = analysis_with(
        &fixture,
        None,
        &RebalanceSettings {
            max_size: Some(3),
            ..RebalanceSettings::default()
        },
        &Facts::default(),
    );
    assert_eq!(limited.oversized.len(), 1);
    let oversized = &limited.oversized[0];
    assert_eq!(
        (oversized.task.as_str(), oversized.size, oversized.limit),
        ("big", 8, 3)
    );
    assert!(oversized.splittable);
    assert!(!limited.fast);
}

// A group is as big as its unfinished children: finishing one brings it under the limit.
#[test]
fn a_group_is_sized_by_its_unfinished_children() {
    let tree = parse(&master_files());
    let summary = ChangeSummary {
        tasks_redefined: vec!["g".to_string()],
        ..ChangeSummary::default()
    };
    let settings = RebalanceSettings {
        max_size: Some(2),
        ..RebalanceSettings::default()
    };
    let oversized_with = |states: &BTreeMap<String, TaskStateRecord>| {
        let root = Path::new(FILES_ROOT);
        let work = work_tree_from(&tree, states, root);
        analyze(&work, &work, &summary, None, &settings, &Facts::default()).oversized
    };

    // x, y and z are each one job: three over a limit of two.
    let open = oversized_with(&BTreeMap::new());
    assert_eq!(open.len(), 1);
    assert_eq!(
        (open[0].task.as_str(), open[0].size, open[0].limit),
        ("g", 3, 2)
    );
    assert!(!open[0].splittable, "a group is never a splittable leaf");

    // With x done, two unfinished children are left: no longer over.
    let done = TaskStateRecord {
        status: Status::Done,
        ..TaskStateRecord::default()
    };
    let finished = BTreeMap::from([("x".to_string(), done)]);
    assert!(oversized_with(&finished).is_empty());
}

#[test]
fn the_numbers_count_tasks_and_tags() {
    let fixture = fixture_of(change_files());
    let numbers = analysis(&fixture).numbers;
    // a, b, old, g, x, y, z, w, n1, n2, big.
    assert_eq!(numbers.tasks, 11);
    let tags: Vec<(&str, u32)> = numbers
        .top_tags
        .iter()
        .map(|tag| (tag.tag.as_str(), tag.tasks))
        .collect();
    // `core`: g and its three children (through g) and w; `editor`: a, b, old and big.
    assert_eq!(tags, vec![("core", 5), ("editor", 4), ("billing", 1)]);
    assert_eq!(numbers.lanes, 1);
    assert!(numbers.parallel >= 2, "{numbers:?}");
    assert_eq!(numbers.parallel_capped(), 1);
}

fn big_parts() -> Vec<SplitPart> {
    vec![
        SplitPart::Todos(TodosPart {
            todos: vec!["t1".to_string(), "t3".to_string()],
            areas: None,
            size: Some(5),
        }),
        SplitPart::Todos(TodosPart {
            todos: vec!["t2".to_string()],
            areas: None,
            size: None,
        }),
    ]
}

#[test]
fn a_split_preserves_todos_and_copies_the_inherited_fields() {
    let fixture = fixture_of(change_files());
    let ops = with_ctx(
        Bound::Amendment,
        &fixture.summary,
        &Facts::default(),
        |ctx| plan_split(&fixture.change, "big", &big_parts(), ctx),
    )
    .expect("the split applies");
    assert!(
        ops.iter()
            .all(|op| matches!(op, DefinitionOp::Write { .. })),
        "{ops:?}"
    );
    let after = parse(&landed(change_files(), &ops));

    // The landing engine's own bounds accept the split as an amendment.
    let changed_paths: Vec<String> = ops
        .iter()
        .filter_map(|op| match op {
            DefinitionOp::Write { path, .. } => Some(format!("{DEFINITIONS_DIR}/{path}")),
            _ => None,
        })
        .collect();
    let bounds = amendment_bounds(&AmendmentInput {
        author: &fixture.change,
        writable: &after,
        author_part: &fixture.summary,
        changed_paths: &changed_paths,
        stamp_paths: &[],
        started: &BTreeSet::new(),
    });
    assert_eq!(bounds, Ok(()));

    let before = fixture.change.task("big").expect("big").clone();
    let big = after.node("big").expect("big keeps its id");
    assert!(big.definition.todos.is_empty());
    assert_eq!(big.definition.planned_result, before.planned_result);
    assert_eq!(big.children.len(), 2);

    let first = after.task(&nth_id(1)).expect("the first part");
    let second = after.task(&nth_id(2)).expect("the second part");
    assert_eq!(first.goal, "Write the parser; Wire both");
    assert_eq!(second.goal, "Write the printer");
    assert_eq!(
        first.todos,
        vec![before.todos[0].clone(), before.todos[2].clone()]
    );
    assert_eq!(second.todos, vec![before.todos[1].clone()]);
    for part in [first, second] {
        assert_eq!(part.kind, before.kind);
        assert_eq!(part.work_kind, before.work_kind);
        assert_eq!(part.repository, before.repository);
        assert_eq!(part.repositories, before.repositories);
        assert_eq!(part.merge_is_ship, before.merge_is_ship);
        assert_eq!(part.extra.get("checks"), before.extra.get("checks"));
        assert_eq!(part.areas, before.areas);
        assert_eq!(part.created, before.created);
        assert!(part.after.is_empty() && part.stacked_on.is_none());
        assert!(part.planned_result.is_none());
    }
    assert_eq!(first.size, Some(5));
    assert_eq!(second.size, before.size);
}

#[test]
fn a_split_must_place_every_todo_exactly_once() {
    let fixture = fixture_of(change_files());
    let parts = |lists: &[&[&str]]| -> Vec<SplitPart> {
        lists
            .iter()
            .map(|todos| {
                SplitPart::Todos(TodosPart {
                    todos: todos.iter().map(|todo| todo.to_string()).collect(),
                    areas: None,
                    size: None,
                })
            })
            .collect()
    };
    for (lists, problem) in [
        (
            &[&["t1", "t2"][..], &["t2", "t3"]][..],
            "todo t2 is in more than one part",
        ),
        (&[&["t1"][..], &["t2"]][..], "todo t3 is in no part"),
        (
            &[&["t1", "t2", "t9"][..], &["t3"]][..],
            "t9 is not a todo of big",
        ),
        (&[&["t1", "t2", "t3"][..]][..], "at least two parts"),
    ] {
        let refusal = with_ctx(Bound::Full, &fixture.summary, &Facts::default(), |ctx| {
            plan_split(&fixture.change, "big", &parts(lists), ctx)
        })
        .expect_err("the split is refused");
        assert!(
            refusal.to_string().contains(problem),
            "{refusal} does not say {problem}"
        );
    }
}

#[test]
fn an_amendment_refuses_what_is_outside_it_and_returns_no_op() {
    let fixture = fixture_of(change_files());
    let cases = [
        (
            json!({ "lane_rules": { "pins": [{ "task": "n1", "kind": "default" }], "reason": "r" } }),
            Facts::default(),
            "lane rules are outside an amendment",
        ),
        (
            json!({ "sizes": [{ "task": "a", "size": 2, "reason": "r" }] }),
            Facts::default(),
            "task a is outside the amendment",
        ),
        (
            json!({ "areas": [{ "task": "n1", "areas": ["editor"], "reason": "r" }] }),
            Facts::started(&["n1"]),
            "task n1 is started",
        ),
        (
            json!({ "splits": [{ "task": "g", "parts": [{ "children": ["x"] }, { "children": ["y", "z"] }], "reason": "r" }] }),
            Facts::default(),
            "splitting a group is outside an amendment",
        ),
    ];
    for (value, facts, problem) in cases {
        // A valid entry alongside the refused one: still nothing is returned.
        let mut value = value;
        value["edges"] =
            json!([{ "from": "n1", "to": "b", "kind": "after", "add": true, "reason": "r" }]);
        let result = with_ctx(Bound::Amendment, &fixture.summary, &facts, |ctx| {
            apply_proposal(&fixture.change, &proposal(value), ctx)
        });
        let refusal = result.expect_err("the proposal is refused");
        assert!(
            refusal.problems.iter().any(|text| text.contains(problem)),
            "{refusal} does not say {problem}"
        );
    }
}

#[test]
fn an_amendment_applies_fields_of_the_change_s_tasks() {
    let fixture = fixture_of(change_files());
    let value = json!({
        "edges": [{ "from": "n1", "to": "b", "kind": "after", "add": true, "reason": "needs b" }],
        "areas": [{ "task": "n1", "areas": ["editor"], "reason": "edits the editor" }],
        "sizes": [{ "task": "n1", "size": 2, "reason": "two jobs" }],
    });
    let applied = with_ctx(
        Bound::Amendment,
        &fixture.summary,
        &Facts::default(),
        |ctx| apply_proposal(&fixture.change, &proposal(value), ctx),
    )
    .expect("the proposal applies");
    assert_eq!(applied.ops.len(), 1);
    let after = parse(&landed(change_files(), &applied.ops));
    let n1 = after.task("n1").expect("n1");
    assert_eq!(n1.areas, vec!["editor".to_string()]);
    assert_eq!(n1.size, Some(2));
    assert_eq!(n1.after[0].task, "b");
}

#[test]
fn verify_lists_every_problem() {
    let fixture = fixture_of(change_files());
    let value = json!({
        "edges": [
            { "from": "a", "to": "b", "kind": "after", "add": true, "reason": "" },
            { "from": "x", "to": "a", "kind": "after", "add": true, "reason": "r" },
        ],
        "sizes": [{ "task": "nope", "size": 1, "reason": "r" }],
    });
    let problems = with_ctx(Bound::Full, &fixture.summary, &Facts::default(), |ctx| {
        verify(&fixture.change, &proposal(value), ctx)
    });
    let text = problems.join("\n");
    assert!(text.contains("the reason is empty"), "{text}");
    assert!(
        text.contains("the edges close a cycle: a -> b -> a"),
        "{text}"
    );
    assert!(text.contains("edges join siblings only: x and a"), "{text}");
    assert!(text.contains("unknown task nope"), "{text}");
}

#[test]
fn a_full_rebalance_splits_an_unstarted_group_keeping_its_id() {
    let fixture = fixture_of(change_files());
    let value = json!({
        "splits": [{
            "task": "g",
            "parts": [{ "children": ["x"] }, { "children": ["z", "y"] }],
            "reason": "y and z can wait for x"
        }],
    });
    let applied = with_ctx(
        Bound::Full,
        &fixture.summary,
        &Facts::started(&["x"]),
        |ctx| apply_proposal(&fixture.change, &proposal(value), ctx),
    )
    .expect("the split applies");
    let new = nth_id(1);
    assert_eq!(applied.splits[0].parts, vec!["g".to_string(), new.clone()]);
    let after = parse(&landed(change_files(), &applied.ops));

    let g = after.node("g").expect("g keeps its id");
    assert_eq!(g.folder, "tasks/g");
    let kids: Vec<&str> = g
        .children
        .iter()
        .map(|kid| kid.definition.id.as_str())
        .collect();
    assert_eq!(kids, vec!["x"]);

    let group = after.node(&new).expect("the new group");
    assert_eq!(group.definition.after[0].task, "g");
    assert_eq!(group.definition.areas, vec!["core".to_string()]);
    assert_eq!(group.definition.goal, "Goal y; Goal z");
    let moved: Vec<&str> = group
        .children
        .iter()
        .map(|kid| kid.definition.id.as_str())
        .collect();
    assert_eq!(moved, vec!["y", "z"]);
    let y = after.task("y").expect("y");
    assert!(
        y.after.is_empty(),
        "the edge to x is covered by the group's"
    );
    assert_eq!(after.task("z").expect("z").after[0].task, "y");

    let w = after.task("w").expect("w");
    let targets: Vec<&str> = w.after.iter().map(|edge| edge.task.as_str()).collect();
    assert_eq!(targets, vec!["g", group.slug.as_str()]);
}

#[test]
fn a_group_split_refuses_a_started_tail_or_a_cut_out_of_order() {
    let fixture = fixture_of(change_files());
    let split = |parts: serde_json::Value| {
        proposal(json!({ "splits": [{ "task": "g", "parts": parts, "reason": "r" }] }))
    };
    let cases = [
        (
            split(json!([{ "children": ["x"] }, { "children": ["y", "z"] }])),
            Facts::started(&["z"]),
            "task z is started",
        ),
        (
            split(json!([{ "children": ["y"] }, { "children": ["x", "z"] }])),
            Facts::default(),
            "in child order (x, y, z)",
        ),
        (
            split(json!([{ "children": ["x"] }, { "children": ["y", "z"] }])),
            Facts::started(&["w"]),
            "w has an edge to g",
        ),
    ];
    for (proposal, facts, problem) in cases {
        let refusal = with_ctx(Bound::Full, &fixture.summary, &facts, |ctx| {
            apply_proposal(&fixture.change, &proposal, ctx)
        })
        .expect_err("the split is refused");
        assert!(refusal.to_string().contains(problem), "{refusal}");
    }
}

/// A leaf's definition with a produces-branch todo and a ships todo after `extra`.
fn stackable(extra: &str) -> String {
    format!(
        "{extra}[[todos]]\nid = \"p\"\nname = \"Push\"\nrole = \"produces-branch\"\n\
         [[todos]]\nid = \"s\"\nname = \"Ship\"\nrole = \"ships\"\n"
    )
}

/// The change plus stackable leaves: `s1` and `s4` in `app`, `s2` in `app` stacked on `s1`, and
/// `s3` in `other`.
fn stack_files() -> BTreeMap<String, String> {
    let mut files = change_files();
    let app = "repository = \"app\"\n";
    for (id, extra) in [
        ("s1", app.to_string()),
        (
            "s2",
            format!("{app}stacked_on = {{ task = \"s1\", unblock = \"review\" }}\n"),
        ),
        ("s3", "repository = \"other\"\n".to_string()),
        ("s4", app.to_string()),
    ] {
        files.insert(
            format!("tasks/{id}/task.toml"),
            task_toml(id, &format!("Goal {id}"), &stackable(&extra)),
        );
    }
    files
}

/// Asserts that `value` is refused with Full bound over `files`, saying `problem`.
fn assert_refused(files: BTreeMap<String, String>, value: serde_json::Value, problem: &str) {
    assert_refused_with(files, value, &Facts::default(), problem);
}

fn assert_refused_with(
    files: BTreeMap<String, String>,
    value: serde_json::Value,
    facts: &Facts,
    problem: &str,
) {
    let fixture = fixture_of(files);
    let proposal = proposal(value);
    let result = with_ctx(Bound::Full, &fixture.summary, facts, |ctx| {
        apply_proposal(&fixture.change, &proposal, ctx)
    });
    let refusal = result.expect_err("the proposal is refused and returns no op");
    assert!(
        refusal.problems.iter().any(|text| text.contains(problem)),
        "{refusal} does not say {problem}"
    );
}

#[test]
fn a_stacked_on_edge_needs_both_ends_stackable_and_in_one_repository() {
    // A valid entry alongside each refused one: still nothing is returned.
    let valid = json!({ "from": "n1", "to": "b", "kind": "after", "add": true, "reason": "r" });
    for (from, to, problem) in [
        (
            "n1",
            "s1",
            "n1 needs a produces-branch todo and a ships todo",
        ),
        ("s4", "a", "a needs a produces-branch todo and a ships todo"),
        (
            "s4",
            "s3",
            "stacked on needs both tasks in one repository; s4 is in app, s3 in other",
        ),
    ] {
        let edge =
            json!({ "from": from, "to": to, "kind": "stacked_on", "add": true, "reason": "r" });
        assert_refused(stack_files(), json!({ "edges": [valid, edge] }), problem);
    }

    let fixture = fixture_of(stack_files());
    let value = json!({
        "edges": [{ "from": "s4", "to": "s1", "kind": "stacked_on", "add": true, "reason": "r" }],
    });
    let applied = with_ctx(Bound::Full, &fixture.summary, &Facts::default(), |ctx| {
        apply_proposal(&fixture.change, &proposal(value), ctx)
    })
    .expect("two stackable leaves of one repository stack");
    let after = parse(&landed(stack_files(), &applied.ops));
    let edge = after.task("s4").expect("s4").stacked_on.clone();
    assert_eq!(edge.expect("s4 is stacked").task, "s1");
}

/// The change plus stackable leaves whose repository comes from project.toml's only one, `app`:
/// `i1` and `i2` name none, `i3` names `other`. The top group lists `other` in its own
/// `repositories`, which tasks do not inherit.
fn inherited_stack_files() -> BTreeMap<String, String> {
    let mut files = change_files();
    files.insert(
        "project.toml".to_string(),
        format!("{PROJECT}repositories = [\"app\"]\n"),
    );
    files.insert(
        "task.toml".to_string(),
        task_toml("top", "Top", "repositories = [\"other\"]\n"),
    );
    for (id, extra) in [("i1", ""), ("i2", ""), ("i3", "repository = \"other\"\n")] {
        files.insert(
            format!("tasks/{id}/task.toml"),
            task_toml(id, &format!("Goal {id}"), &stackable(extra)),
        );
    }
    files
}

#[test]
fn a_stacked_on_edge_reads_the_inherited_repository_from_the_project() {
    let edge = |from: &str, to: &str| json!({ "edges": [{ "from": from, "to": to, "kind": "stacked_on", "add": true, "reason": "r" }] });
    assert_refused(
        inherited_stack_files(),
        edge("i1", "i3"),
        "stacked on needs both tasks in one repository; i1 is in app, i3 in other",
    );

    let fixture = fixture_of(inherited_stack_files());
    let applied = with_ctx(Bound::Full, &fixture.summary, &Facts::default(), |ctx| {
        apply_proposal(&fixture.change, &proposal(edge("i2", "i1")), ctx)
    })
    .expect("two leaves inheriting the project's repository stack");
    let after = parse(&landed(inherited_stack_files(), &applied.ops));
    let stacked = after.task("i2").expect("i2").stacked_on.clone();
    assert_eq!(stacked.expect("i2 is stacked").task, "i1");
}

#[test]
fn a_leaf_in_a_stack_does_not_split() {
    let split = |task: &str| json!({ "task": task, "parts": [{ "todos": ["p"] }, { "todos": ["s"] }], "reason": "r" });
    // s2 is stacked on s1: neither end may become a group.
    for task in ["s1", "s2"] {
        assert_refused(
            stack_files(),
            json!({ "splits": [split(task)] }),
            "s2 is stacked on s1, and a group cannot be stacked",
        );
    }
    // An edge the same proposal adds counts too.
    assert_refused(
        stack_files(),
        json!({
            "edges": [{ "from": "s4", "to": "s1", "kind": "stacked_on", "add": true, "reason": "r" }],
            "splits": [split("s4")],
        }),
        "s4 is stacked on s1, and a group cannot be stacked",
    );
}

#[test]
fn a_group_split_refuses_to_drop_a_stack_or_a_proposed_edge() {
    let mut files = change_files();
    let app = "repository = \"app\"\n";
    files.insert(
        "tasks/g/tasks/x/task.toml".to_string(),
        task_toml("x", "Goal x", &stackable(app)),
    );
    files.insert(
        "tasks/g/tasks/y/task.toml".to_string(),
        task_toml(
            "y",
            "Goal y",
            &stackable(&format!(
                "{app}stacked_on = {{ task = \"x\", unblock = \"review\" }}\n"
            )),
        ),
    );
    let split = json!({
        "task": "g",
        "parts": [{ "children": ["x"] }, { "children": ["y", "z"] }],
        "reason": "r",
    });
    assert_refused(
        files,
        json!({ "splits": [split] }),
        "y is stacked on x, which stays in g while y would move to the new group",
    );

    // An edge the proposal adds from the tail to the head would be dropped.
    assert_refused(
        change_files(),
        json!({
            "edges": [{ "from": "z", "to": "x", "kind": "after", "add": true, "reason": "r" }],
            "splits": [split],
        }),
        "the proposal adds an edge z -> x, which the split would drop",
    );
}

#[test]
fn a_group_with_a_started_descendant_keeps_its_areas() {
    assert_refused_with(
        change_files(),
        json!({ "areas": [{ "task": "g", "areas": ["editor"], "reason": "r" }] }),
        &Facts::started(&["y"]),
        "task g has the started descendant y",
    );
}

#[test]
fn full_bound_returns_lane_rules_to_write_later() {
    let fixture = fixture_of(change_files());
    let value = json!({
        "lane_rules": {
            "pins": [{ "task": "a", "lane": "default-1" }],
            "exempt": [{ "tags": ["editor"] }],
            "reason": "a needs the fast lane"
        }
    });
    let applied = with_ctx(Bound::Full, &fixture.summary, &Facts::default(), |ctx| {
        apply_proposal(&fixture.change, &proposal(value), ctx)
    })
    .expect("the rules apply");
    assert!(applied.ops.is_empty());
    let rules = applied.lane_rules.expect("the rules are returned");
    assert_eq!(rules.pins[0].task, "a");
    assert_eq!(rules.exempt[0].tags, vec!["editor".to_string()]);
}

#[test]
fn the_report_names_reasons_lanes_and_tags() {
    let fixture = fixture_of(change_files());
    let mut table = LaneTable::implicit();
    table.kinds[0].count = 3;
    let settings = RebalanceSettings::default();
    let before = analysis_with(&fixture, Some(&table), &settings, &Facts::default());
    let value = json!({
        "edges": [{ "from": "n1", "to": "b", "kind": "after", "add": true, "reason": "n1 reads b's output" }],
        "areas": [{ "task": "n1", "areas": ["editor"], "reason": "n1 edits the editor" }],
        "sizes": [{ "task": "n1", "size": 2, "reason": "two jobs of work" }],
        "splits": [{ "task": "big", "parts": [{ "todos": ["t1", "t3"] }, { "todos": ["t2"] }], "reason": "the printer is separate" }],
    });
    let proposal = proposal(value);
    let applied = with_ctx(
        Bound::Amendment,
        &fixture.summary,
        &Facts::default(),
        |ctx| apply_proposal(&fixture.change, &proposal, ctx),
    )
    .expect("the proposal applies");
    let landed_tree = parse(&landed(change_files(), &applied.ops));
    let root = Path::new(FILES_ROOT);
    let after = analyze(
        &work_tree_from(&landed_tree, &states(), root),
        &work_tree_from(&fixture.master, &states(), root),
        &summarize(&fixture.master, &landed_tree),
        Some(&table),
        &settings,
        &Facts::default(),
    );
    let text = report(&before, &after, &proposal);
    for reason in [
        "n1 reads b's output",
        "n1 edits the editor",
        "two jobs of work",
        "the printer is separate",
    ] {
        assert!(text.contains(reason), "{text}");
    }
    let busy = format!(
        "{} lanes can be busy at once ({} with the table's 3 lanes)",
        before.numbers.parallel,
        before.numbers.parallel.min(3)
    );
    assert!(text.contains(&busy), "{text}");
    assert!(
        text.contains(&format!(
            "area `editor` holds {} of {} tasks",
            after.numbers.top_tags[0].tasks, after.numbers.tasks
        )),
        "{text}"
    );
    assert!(text.contains("critical path: "), "{text}");
}

#[test]
fn settings_read_the_rebalance_table() {
    let mut project = ProjectFile::new("P");
    assert_eq!(
        RebalanceSettings::from_project(&project),
        Ok(RebalanceSettings::default())
    );
    let table: toml::Table = toml::from_str(
        "[rebalance]\nmax_size = 4\nreport_top_tags = 3\non_landing = false\nworkflow = \"mine\"\n",
    )
    .expect("toml");
    project.extra = table;
    assert_eq!(
        RebalanceSettings::from_project(&project),
        Ok(RebalanceSettings {
            max_size: Some(4),
            report_top_tags: 3,
            on_landing: false,
            workflow: "mine".to_string(),
        })
    );
    for (text, key) in [
        ("[rebalance]\nmax_size = 0\n", "max_size"),
        ("[rebalance]\non_landing = \"yes\"\n", "on_landing"),
        ("[rebalance]\nmax_sise = 3\n", "max_sise"),
        ("rebalance = 3\n", "rebalance"),
    ] {
        project.extra = toml::from_str(text).expect("toml");
        let refusal = RebalanceSettings::from_project(&project).expect_err("refused");
        assert_eq!(refusal.key, key);
        assert!(refusal.to_string().contains(key));
    }
}

#[test]
fn a_proposal_reads_from_json_and_refuses_unknown_fields() {
    let value = json!({
        "edges": [{ "from": "a", "to": "b", "kind": "stacked_on", "add": false, "reason": "r" }],
        "splits": [{ "task": "g", "parts": [{ "todos": ["t1"], "size": 2 }, { "children": ["x"] }], "reason": "r" }],
    });
    let parsed = proposal(value.clone());
    assert_eq!(serde_json::to_value(&parsed).expect("json"), value);
    assert!(serde_json::from_value::<Proposal>(json!({ "goals": [] })).is_err());
    assert!(
        serde_json::from_value::<Proposal>(
            json!({ "sizes": [{ "task": "a", "size": 1, "reason": "r", "goal": "g" }] })
        )
        .is_err()
    );
}

const DEPENDS_ON_ZED: &str = "depends_on = [{ id = \"zed\", unblock = \"merged\" }]\n";

/// Master plus `zed`, a new complete top-level task tagged `core` that comes after every other
/// top-level task by name, with `zed_extra` lines, and `x` (under `g`, so also `core`) rewritten
/// with the goal `x_goal` and `x_extra` lines.
fn zed_files(zed_extra: &str, x_goal: &str, x_extra: &str) -> BTreeMap<String, String> {
    let mut files = master_files();
    files.insert(
        "tasks/zed/task.toml".to_string(),
        task_toml(
            "zed",
            "Goal zed",
            &format!("areas = [\"core\"]\nsize = 1\n{zed_extra}"),
        ),
    );
    files.insert(
        "tasks/g/tasks/x/task.toml".to_string(),
        task_toml("x", x_goal, &format!("size = 1\n{x_extra}")),
    );
    files
}

const AFTER_A: &str = "after = [{ task = \"a\", unblock = \"merged\" }]\n";

#[test]
fn a_depends_on_edge_in_or_out_satisfies_the_need_for_edges() {
    // `c` has no sibling edge but depends on `x` under `g`.
    let mut outbound = complete_files();
    outbound.insert(
        "tasks/c/task.toml".to_string(),
        task_toml(
            "c",
            "Goal c",
            "areas = [\"editor\"]\nsize = 1\ndepends_on = [{ id = \"x\", unblock = \"merged\" }]\n",
        ),
    );
    let analysis = analysis(&fixture_of(outbound));
    assert!(needs_of(&analysis, "c").is_empty(), "{:?}", analysis.needs);

    // `zed` has no edge of its own, but `x` depends on it.
    let analysis = analysis_of_zed(zed_files("", "Goal x", DEPENDS_ON_ZED));
    assert!(
        needs_of(&analysis, "zed").is_empty(),
        "{:?}",
        analysis.needs
    );

    // Without either edge `zed` still needs edges.
    let analysis = analysis_of_zed(zed_files("", "Goal x", ""));
    assert_eq!(
        needs_of(&analysis, "zed"),
        vec![Need::Edges {
            task: "zed".to_string()
        }]
    );
}

fn analysis_of_zed(files: BTreeMap<String, String>) -> Analysis {
    analysis(&fixture_of(files))
}

#[test]
fn a_depends_on_edge_to_a_cancelled_task_conflicts() {
    let mut files = master_files();
    files.insert(
        "tasks/g/tasks/c/task.toml".to_string(),
        task_toml(
            "c",
            "Goal c",
            "size = 1\ndepends_on = [{ id = \"old\", unblock = \"merged\" }]\n",
        ),
    );
    let analysis = analysis(&fixture_of(files));
    assert!(
        analysis.conflicts.contains(&Conflict::EdgeToCancelled {
            from: "c".to_string(),
            to: "old".to_string(),
        }),
        "{:?}",
        analysis.conflicts
    );
}

#[test]
fn a_dependency_against_the_area_order_is_listed_and_does_not_clear_fast() {
    let analysis = analysis_of_zed(zed_files("", "Goal x", DEPENDS_ON_ZED));
    assert_eq!(
        analysis.conflicts,
        vec![Conflict::DependencyBehindArea {
            from: "x".to_string(),
            to: "zed".to_string(),
            tag: "core".to_string(),
            mention: false,
        }]
    );
    assert!(analysis.needs.is_empty(), "{:?}", analysis.needs);
    assert!(analysis.fast);
    let text = report(&analysis, &analysis, &Proposal::default());
    assert!(
        text.contains("x depends on zed, which comes later and shares area `core`"),
        "{text}"
    );
}

#[test]
fn an_unlinked_mention_against_the_area_order_is_listed_with_fast_kept() {
    let analysis = analysis_of_zed(zed_files(AFTER_A, "Goal x waits on zed", ""));
    assert_eq!(
        analysis.conflicts,
        vec![Conflict::DependencyBehindArea {
            from: "x".to_string(),
            to: "zed".to_string(),
            tag: "core".to_string(),
            mention: true,
        }]
    );
    assert!(analysis.fast);
    let text = report(&analysis, &analysis, &Proposal::default());
    assert!(text.contains("x names zed"), "{text}");
    assert!(text.contains("(mention)"), "{text}");
}

#[test]
fn a_mention_the_graph_already_joins_is_not_listed() {
    // `x` depends on `zed`, so its mention of `zed` adds nothing: only the edge is listed.
    let analysis = analysis_of_zed(zed_files(AFTER_A, "Goal x waits on zed", DEPENDS_ON_ZED));
    assert_eq!(analysis.conflicts.len(), 1, "{:?}", analysis.conflicts);
    assert!(matches!(
        analysis.conflicts[0],
        Conflict::DependencyBehindArea { mention: false, .. }
    ));
}

#[test]
fn a_proposal_with_a_cross_task_edge_verifies_only_with_project_scope() {
    let fixture = fixture_of(zed_files(AFTER_A, "Goal x", ""));
    let value = json!({
        "edges": [{ "from": "a", "to": "x", "kind": "after", "add": true, "reason": "r" }],
    });
    let check = |scope: EdgeScope| {
        with_scope(
            Bound::Full,
            &fixture.summary,
            &Facts::default(),
            scope,
            |ctx| verify(&fixture.change, &proposal(value.clone()), ctx),
        )
    };
    assert_eq!(check(EdgeScope::Project), Vec::<String>::new());
    let refused = check(EdgeScope::Siblings).join("\n");
    assert!(
        refused.contains("edges join siblings only: a and x"),
        "{refused}"
    );
}

#[test]
fn a_proposal_refuses_a_cross_task_cycle_and_a_stack_across() {
    let fixture = fixture_of(zed_files(AFTER_A, "Goal x", ""));
    let value = json!({
        "edges": [
            { "from": "a", "to": "x", "kind": "after", "add": true, "reason": "r" },
            { "from": "x", "to": "a", "kind": "after", "add": true, "reason": "r" },
            { "from": "b", "to": "x", "kind": "stacked_on", "add": true, "reason": "r" },
        ],
    });
    let problems = with_scope(
        Bound::Full,
        &fixture.summary,
        &Facts::default(),
        EdgeScope::Project,
        |ctx| verify(&fixture.change, &proposal(value), ctx),
    )
    .join("\n");
    assert!(problems.contains("cycle: "), "{problems}");
    assert!(
        problems.contains("stacked on joins siblings only"),
        "{problems}"
    );
}
