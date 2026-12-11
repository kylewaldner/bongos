use bongos_mcp_model::propose::{
    ProposeTasksInput, ProposedEdge, ProposedKind, ProposedRole, ProposedTask, ProposedTodo,
    ProposedUnblock,
};
use bongos_work_model::store::WorkTree;
use bongos_work_model::{Kind, UnblockPoint};

use crate::diff::{Choices, diff};
use crate::print::LiveSet;
use crate::test_support::*;
use crate::tool::{Caller, Explained, FALLBACK_HINT, explain, hint, render, to_input};
use crate::validate::{Checks, validate};
use crate::{Severity, parse, print};

fn task(label: &str, goal: &str) -> ProposedTask {
    ProposedTask {
        label: label.to_string(),
        goal: goal.to_string(),
        id: None,
        kind: None,
        keeps_work: None,
        drop: None,
        result: None,
        todos: Vec::new(),
        after: Vec::new(),
        stacked_on: None,
        checks: Vec::new(),
        children: Vec::new(),
    }
}

fn edge(target: &str, unblock: Option<ProposedUnblock>) -> ProposedEdge {
    ProposedEdge {
        task: target.to_string(),
        unblock,
    }
}

fn billing_tree() -> WorkTree {
    tree(group("billing", "implement proration for billing", vec![]))
}

/// The billing task split into four new leaves, with every kind of field the format holds.
fn five_tasks() -> ProposeTasksInput {
    let mut schema = task("schema", "add proration columns");
    schema.kind = Some(ProposedKind::PrShip);
    schema.result = Some("a PR adding the columns".to_string());
    schema.checks = vec!["rust".to_string(), "docs".to_string()];
    schema.todos = vec![
        ProposedTodo {
            name: "implement".to_string(),
            role: Some(ProposedRole::ProducesBranch),
            workflow: None,
        },
        ProposedTodo {
            name: "ship".to_string(),
            role: Some(ProposedRole::Ships),
            workflow: Some("review".to_string()),
        },
    ];
    let mut engine = task("engine", "proration engine");
    engine.kind = Some(ProposedKind::PrShip);
    engine.result = Some("a PR with the engine".to_string());
    engine.stacked_on = Some(edge("schema", Some(ProposedUnblock::Implemented)));
    let mut api = task("api", "proration endpoint");
    api.kind = Some(ProposedKind::PrShip);
    api.result = Some("a PR with the endpoint".to_string());
    api.after = vec![
        edge("engine", None),
        edge("schema", Some(ProposedUnblock::Review)),
    ];
    let mut docs = task("docs", "document proration");
    docs.kind = Some(ProposedKind::Document);
    docs.result = Some("a page on proration".to_string());
    docs.after = vec![edge("api", Some(ProposedUnblock::Merged))];
    let mut root = task("billing", "implement proration for billing");
    root.id = Some(id_of("billing"));
    root.kind = Some(ProposedKind::Other);
    root.children = vec![schema, engine, api, docs];
    ProposeTasksInput {
        task: Some(id_of("billing")),
        why: Some("split the work so the engine can start early".to_string()),
        root,
    }
}

fn chat() -> Caller {
    Caller::Chat {
        name: "planner".to_string(),
        id: "chat-7".to_string(),
    }
}

#[test]
fn five_tasks_render_and_parse_back_cleanly() {
    let input = five_tasks();
    let rendered = render(&input, 3, &id_of("billing"), &chat()).expect("renders");
    let parsed = parse(&rendered.text);
    assert_eq!(parsed.problems, vec![], "{}", rendered.text);
    let errors: Vec<_> = validate(&parsed, &billing_tree(), &Checks::default())
        .into_iter()
        .filter(|problem| problem.severity == Severity::Error)
        .collect();
    assert_eq!(errors, vec![], "{}", rendered.text);
    assert_eq!(rendered.lines.len(), rendered.text.lines().count());
    let api_after = rendered
        .lines
        .iter()
        .position(|path| path == "root.children[2].after[1]")
        .expect("the line of api's second edge");
    assert_eq!(
        rendered.text.lines().nth(api_after),
        Some("    after schema | unblock review")
    );

    assert_eq!(parsed.header.number.map(|n| n.value), Some(3));
    assert_eq!(parsed.root.attributes.id, Some(id_of("billing")));
    assert_eq!(parsed.root.goal, input.root.goal);
    assert_eq!(parsed.root.children.len(), 4);
    for (node, task) in parsed.root.children.iter().zip(&input.root.children) {
        assert_eq!(node.attributes.id, task.id);
        assert_eq!(node.goal, task.goal);
        let results: Vec<_> = node.results.iter().map(|r| r.value.clone()).collect();
        assert_eq!(results, task.result.iter().cloned().collect::<Vec<_>>());
        let edges: Vec<String> = node
            .edges
            .iter()
            .map(|edge| {
                format!(
                    "{:?} {} {:?}",
                    edge.kind,
                    edge.target.join("/"),
                    edge.unblock
                )
            })
            .collect();
        let mut expected: Vec<String> = task
            .after
            .iter()
            .map(|edge| format!("After {} {:?}", edge.task, edge.unblock.map(point)))
            .collect();
        expected.extend(
            task.stacked_on
                .iter()
                .map(|edge| format!("StackedOn {} {:?}", edge.task, edge.unblock.map(point))),
        );
        assert_eq!(edges, expected, "{}", task.label);
    }
}

fn point(unblock: ProposedUnblock) -> UnblockPoint {
    match unblock {
        ProposedUnblock::Implemented => UnblockPoint::Implemented,
        ProposedUnblock::Review => UnblockPoint::Review,
        ProposedUnblock::Merged => UnblockPoint::Merged,
    }
}

#[test]
fn to_input_inverts_render() {
    let input = five_tasks();
    let rendered = render(&input, 1, &id_of("billing"), &chat()).expect("renders");
    assert_eq!(to_input(&parse(&rendered.text)), input);
}

#[test]
fn a_printed_tree_through_the_tool_shape_diffs_to_nothing() {
    let schema = planned(
        leaf("schema", "add proration columns", Kind::PrShip),
        "columns",
    );
    let engine = stacked_on(
        planned(leaf("engine", "proration engine", Kind::PrShip), "engine"),
        "schema",
        UnblockPoint::Implemented,
    );
    let api = after(
        planned(leaf("api", "proration endpoint", Kind::PrShip), "endpoint"),
        "engine",
        UnblockPoint::Review,
    );
    let tree = tree(group(
        "billing",
        "implement proration for billing",
        vec![schema, engine, api],
    ));
    let live = LiveSet::default();
    let printed = print(&tree, &id_of("billing"), &live).expect("prints");
    let input = to_input(&parse(&printed));
    let rendered = render(&input, 2, &id_of("billing"), &Caller::ManualSession).expect("renders");
    let parsed = parse(&rendered.text);
    assert_eq!(parsed.problems, vec![], "{}", rendered.text);
    let result = diff(&parsed, &tree, &live, &Choices::default());
    assert!(result.is_empty(), "{}\n{:?}", rendered.text, result.ops);
}

#[test]
fn a_newline_in_a_text_field_is_refused_with_its_path() {
    let mut input = five_tasks();
    input.root.children[1].todos = vec![ProposedTodo {
        name: "write\nthe engine".to_string(),
        role: None,
        workflow: None,
    }];
    let error = render(&input, 1, &id_of("billing"), &chat()).expect_err("refused");
    assert_eq!(error.path, "root.children[1].todos[0].name");
    assert!(
        error
            .to_string()
            .starts_with("root.children[1].todos[0].name: "),
        "{error}"
    );
}

#[test]
fn a_separator_in_a_goal_is_refused_with_its_path() {
    let mut input = five_tasks();
    input.root.children[2].goal = "endpoint | with docs".to_string();
    let error = render(&input, 1, &id_of("billing"), &chat()).expect_err("refused");
    assert_eq!(error.path, "root.children[2].goal");
}

#[test]
fn the_header_has_one_comment_and_no_by_line() {
    let input = five_tasks();
    for (caller, comment) in [
        (
            chat(),
            "# proposed by chat planner (chat-7) with propose_tasks",
        ),
        (
            Caller::Workflow("ship".to_string()),
            "# proposed by workflow ship with propose_tasks",
        ),
        (
            Caller::ManualSession,
            "# proposed by the manual MCP session with propose_tasks",
        ),
    ] {
        let rendered = render(&input, 1, &id_of("billing"), &caller).expect("renders");
        let comments: Vec<&str> = rendered
            .text
            .lines()
            .filter(|line| line.trim_start().starts_with('#'))
            .collect();
        assert_eq!(comments, vec![comment]);
        assert!(
            !rendered
                .text
                .lines()
                .any(|line| line == "by" || line.starts_with("by ")),
            "{}",
            rendered.text
        );
        assert_eq!(parse(&rendered.text).header.by, None);
    }
}

/// The billing proposal with these children, explained against an empty billing group.
fn explain_children(children: Vec<ProposedTask>, checks: &Checks) -> Explained {
    let mut root = task("billing", "implement proration for billing");
    root.children = children;
    let input = ProposeTasksInput {
        task: None,
        why: None,
        root,
    };
    let rendered = render(&input, 1, &id_of("billing"), &chat()).expect("renders");
    explain(&rendered, &billing_tree(), checks)
}

fn with_result(label: &str) -> ProposedTask {
    let mut proposed = task(label, "do the work");
    proposed.result = Some("a PR".to_string());
    proposed
}

fn after_task(label: &str, targets: &[&str]) -> ProposedTask {
    let mut proposed = with_result(label);
    proposed.after = targets.iter().map(|target| edge(target, None)).collect();
    proposed
}

fn all_checks() -> Checks {
    Checks {
        workflows: Some(Default::default()),
        check_sets: Some(Default::default()),
        ..Checks::default()
    }
}

/// A proposal for each error family a rendered proposal can reach, with the checks it needs.
fn family_cases() -> Vec<(&'static str, Vec<ProposedTask>, Checks)> {
    let mut group_result = with_result("g");
    group_result.children = vec![with_result("c")];
    let mut group_todo = task("g", "a group");
    group_todo.todos = vec![ProposedTodo {
        name: "implement".to_string(),
        role: None,
        workflow: None,
    }];
    group_todo.children = vec![with_result("c")];
    let mut keeps = with_result("k");
    keeps.keeps_work = Some(true);
    let mut stacked_twice = with_result("s");
    stacked_twice.stacked_on = Some(edge("a", None));
    stacked_twice.after = vec![];
    let mut stacked_on_group = with_result("s");
    stacked_on_group.stacked_on = Some(edge("g", None));
    let mut group = with_result("g");
    group.result = None;
    group.children = vec![with_result("c")];
    let mut unknown_id = with_result("u");
    unknown_id.id = Some("no-such-task".to_string());
    let mut same_id_a = with_result("x");
    same_id_a.id = Some("same".to_string());
    let mut same_id_b = with_result("y");
    same_id_b.id = Some("same".to_string());
    let mut workflow = with_result("w");
    workflow.todos = vec![ProposedTodo {
        name: "ship".to_string(),
        role: None,
        workflow: Some("nope".to_string()),
    }];
    let mut check_set = with_result("c");
    check_set.checks = vec!["nope".to_string()];
    let mut self_edge = with_result("me");
    self_edge.after = vec![edge("me", None)];
    let mut twice = with_result("t");
    twice.after = vec![edge("a", None), edge("a", None)];
    let mut doubly_stacked = with_result("d");
    doubly_stacked.stacked_on = Some(edge("a", None));
    doubly_stacked.after = vec![];
    let mut cross = with_result("z");
    cross.after = vec![edge("g/c", None)];
    let _ = (&stacked_twice, &doubly_stacked);
    vec![
        (
            "cycle",
            vec![after_task("a", &["b"]), after_task("b", &["a"])],
            Checks::default(),
        ),
        (
            "unknown task",
            vec![after_task("a", &["ghost"])],
            Checks::default(),
        ),
        (
            "cross-level",
            vec![with_result("a"), group.clone(), cross],
            Checks::default(),
        ),
        ("group result", vec![group_result], Checks::default()),
        ("group todos", vec![group_todo], Checks::default()),
        (
            "duplicate label",
            vec![with_result("a"), with_result("a")],
            Checks::default(),
        ),
        (
            "duplicate id",
            vec![same_id_a, same_id_b],
            Checks::default(),
        ),
        ("unknown id", vec![unknown_id], Checks::default()),
        ("keeps work", vec![keeps], Checks::default()),
        ("unknown workflow", vec![workflow], all_checks()),
        ("unknown check set", vec![check_set], all_checks()),
        ("edge to itself", vec![self_edge], Checks::default()),
        (
            "edge twice",
            vec![with_result("a"), twice],
            Checks::default(),
        ),
        (
            "stacked on a group",
            vec![group, stacked_on_group],
            Checks::default(),
        ),
    ]
}

#[test]
fn a_cycle_names_both_tasks_and_the_chain_with_its_hint() {
    let explained = explain_children(
        vec![after_task("a", &["b"]), after_task("b", &["a"])],
        &Checks::default(),
    );
    let message = explained.rejection().expect("rejected");
    assert_eq!(explained.errors.len(), 1, "{message}");
    let error = &explained.errors[0];
    assert!(
        error.starts_with("root.children[1].after[0] (task 'b'): "),
        "{error}"
    );
    assert!(
        error.contains("cycle:") && error.contains("a -> b -> a"),
        "{error}"
    );
    assert!(error.contains("'b after a'"), "{error}");
    assert!(
        error.contains("Fix: remove one edge of the chain"),
        "{error}"
    );
    assert!(
        message.ends_with("Nothing was saved; call propose_tasks again with the fix."),
        "{message}"
    );
}

#[test]
fn an_unknown_dependency_and_a_group_with_a_result_get_their_hints() {
    let unknown = explain_children(vec![after_task("a", &["ghost"])], &Checks::default());
    assert_eq!(unknown.errors.len(), 1, "{unknown:?}");
    assert!(
        unknown.errors[0].contains("unknown task 'ghost'"),
        "{unknown:?}"
    );
    assert!(
        unknown.errors[0].contains("Fix: name a sibling's label"),
        "{unknown:?}"
    );

    let mut group = with_result("g");
    group.children = vec![with_result("c")];
    let grouped = explain_children(vec![group], &Checks::default());
    assert_eq!(grouped.errors.len(), 1, "{grouped:?}");
    assert!(
        grouped.errors[0].starts_with("root.children[0].result (task 'g'): "),
        "{grouped:?}"
    );
    assert!(
        grouped.errors[0].contains("Fix: remove the result from this task"),
        "{grouped:?}"
    );
}

#[test]
fn every_error_family_maps_to_a_specific_hint() {
    for (name, children, checks) in family_cases() {
        let explained = explain_children(children, &checks);
        assert!(explained.rejected(), "{name}: {explained:?}");
        for error in &explained.errors {
            assert!(
                !error.contains(FALLBACK_HINT),
                "{name} fell back to the general hint: {error}"
            );
        }
    }
    // Families a typed input cannot reach: the parser's and validation's own words.
    for message in [
        "unknown kind 'x': expected pr-ship or document",
        "unknown role 'x': expected plans or ships",
        "two results, split or merge",
        "bad label 'A b': a label is lowercase",
        "bad id 'a b': an id has no spaces",
        "task 'a' has no goal",
        "the root task needs '| id billing': it is the task this file is for",
        "the root's id a is not the task this file is for (b)",
        "stacked on needs both tasks stackable; a needs a produces-branch todo and a ships todo",
        "stacked on needs both tasks in one repository; a is in x, b in y",
        "a already has a ships todo (ship)",
        "a is already stacked on b; a task has at most one stacked on",
        "'a stacked on b/c': stacked on joins siblings only",
        "'a after b/c': a and b/c are nested; an edge cannot join a task and its ancestor",
        "'a after b/c': c is a sibling; write 'after c'",
        "a cycle: 'a after b/c': cycle: a needs b",
    ] {
        assert!(hint("root.children[0]", message).is_some(), "{message}");
    }
    assert_eq!(hint("root", "something reworded entirely"), None);
}

#[test]
fn no_message_contains_the_word_line() {
    let mut all = Vec::new();
    for (_, children, checks) in family_cases() {
        let explained = explain_children(children, &checks);
        all.extend(explained.errors);
        all.extend(explained.warnings);
    }
    all.push(
        explain_children(vec![task("a", "no result")], &Checks::default())
            .warnings
            .join(" "),
    );
    assert!(all.len() > 10);
    for message in all {
        let has_word = message
            .split(|c: char| !c.is_alphanumeric())
            .any(|word| word.eq_ignore_ascii_case("line") || word.eq_ignore_ascii_case("lines"));
        assert!(!has_word, "{message}");
    }
    assert!(
        explain_children(vec![with_result("a"), with_result("a")], &Checks::default()).errors[0]
            .contains("duplicate label 'a' among siblings")
    );
}

#[test]
fn a_warning_does_not_reject() {
    let explained = explain_children(vec![task("a", "no result named")], &Checks::default());
    assert!(!explained.rejected(), "{explained:?}");
    assert_eq!(explained.rejection(), None);
    assert_eq!(explained.errors, Vec::<String>::new());
    assert_eq!(explained.warnings.len(), 1, "{explained:?}");
    assert!(
        explained.warnings[0].starts_with("root.children[0] (task 'a'): no result named"),
        "{explained:?}"
    );
}
