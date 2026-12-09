use bongos_mcp_model::propose::{
    ProposeTasksInput, ProposedEdge, ProposedKind, ProposedRole, ProposedTask, ProposedTodo,
    ProposedUnblock,
};
use bongos_work_model::store::WorkTree;
use bongos_work_model::{Kind, UnblockPoint};

use crate::diff::{Choices, diff};
use crate::print::LiveSet;
use crate::test_support::*;
use crate::tool::{Caller, render, to_input};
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
