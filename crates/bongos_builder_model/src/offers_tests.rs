//! Edge offers: a todo or task text naming another task offers `after <slug path>`, accepted by
//! inserting that line under the task.

use bongos_work_model::store::{Task, WorkTree};
use bongos_work_model::{CrossEdge, Extra, Kind, UnblockPoint};

use crate::diff::{Choices, Op, diff};
use crate::offers::{Offer, accept, insertion, offer_lines, offers};
use crate::print::LiveSet;
use crate::test_support::*;
use crate::validate::{Checks, validate};
use crate::{Severity, parse};

fn fixture(edit: impl FnOnce(&mut Task)) -> WorkTree {
    let mut api = leaf("api", "Api", Kind::PrShip);
    edit(&mut api);
    tree(group(
        "proj",
        "Proj",
        vec![
            group(
                "strip-picker",
                "Strip picker",
                vec![
                    leaf("step-1", "Step 1", Kind::PrShip),
                    leaf("step-2", "Step 2", Kind::PrShip),
                ],
            ),
            group(
                "billing",
                "Billing",
                vec![
                    api,
                    group(
                        "invoices",
                        "Invoices",
                        vec![
                            leaf("draft", "Draft", Kind::PrShip),
                            leaf("send", "Send", Kind::PrShip),
                        ],
                    ),
                ],
            ),
        ],
    ))
}

const API_TODO: &str = "\
proposal 1
for id-billing
edges across

task billing: Billing | id id-billing
  task api: Api | id id-api
    todo wire up once Strip picker / step 1 lands
";

fn on() -> Checks {
    Checks {
        cross_task_edges: true,
        ..Checks::default()
    }
}

fn found(tree: &WorkTree, text: &str, setting: bool) -> Vec<Offer> {
    offers(&parse(text), tree, setting)
}

fn errors(tree: &WorkTree, text: &str) -> Vec<String> {
    let parsed = parse(text);
    let mut problems = parsed.problems.clone();
    problems.extend(validate(&parsed, tree, &on()));
    problems
        .into_iter()
        .filter(|problem| problem.severity == Severity::Error)
        .map(|problem| format!("{}: {}", problem.line, problem.message))
        .collect()
}

#[test]
fn a_todo_naming_another_task_offers_an_edge() {
    let tree = fixture(|_| {});
    let offers = found(&tree, API_TODO, true);
    assert_eq!(
        offer_lines(&offers),
        vec![
            "offer: add edge: after strip-picker/step-1 (names Strip picker / Step 1)".to_string()
        ]
    );
    assert_eq!(offers[0].line, 6);
}

#[test]
fn a_task_goal_naming_a_slug_path_offers_an_edge() {
    let tree = fixture(|_| {});
    let text = API_TODO.replace(
        "task api: Api",
        "task api: Api, after strip-picker/step-2 is done",
    );
    let offers = found(&tree, &text, true);
    assert_eq!(offers.len(), 2, "{offers:?}");
    assert_eq!(offers[0].edge_line(), "after strip-picker/step-2");
}

#[test]
fn accepting_inserts_the_line_under_the_task_and_validates_clean() {
    let tree = fixture(|_| {});
    let offers = found(&tree, API_TODO, true);
    // Nothing is changed by looking: the text still adds no edge.
    let plain = diff(&parse(API_TODO), &tree, &LiveSet::default(), &choices());
    assert!(
        !plain
            .ops
            .iter()
            .any(|op| matches!(op, Op::AddDependency { .. }))
    );

    let accepted = accept(API_TODO, &offers[0]).expect("the task line is where it was");
    assert_eq!(
        accepted,
        API_TODO.replace(
            "  task api: Api | id id-api\n",
            "  task api: Api | id id-api\n    after strip-picker/step-1\n"
        )
    );
    assert!(accepted.contains("\nedges across\n"));
    assert_eq!(errors(&tree, &accepted), Vec::<String>::new());
    let added = diff(&parse(&accepted), &tree, &LiveSet::default(), &choices());
    assert!(added.refusal.is_none(), "{:?}", added.refusal);
    assert!(
        added.ops.iter().any(|op| matches!(
            op,
            Op::AddDependency { path, .. } if path == "strip-picker/step-1"
        )),
        "{:?}",
        added.ops
    );
    // Once accepted the edge is listed, so there is no second offer.
    assert_eq!(found(&tree, &accepted, true), vec![]);
}

fn choices() -> Choices {
    Choices {
        cross_task_edges: true,
        ..Choices::default()
    }
}

#[test]
fn a_stale_offer_does_not_insert() {
    let tree = fixture(|_| {});
    let offers = found(&tree, API_TODO, true);
    let moved = format!("# note\n{API_TODO}");
    assert_eq!(insertion(&moved, &offers[0]), None);
}

#[test]
fn a_joined_pair_gets_no_offer() {
    let tree = fixture(|api| {
        let file = file_mut(api);
        let mut edges = file.depends_on();
        edges.push(CrossEdge {
            id: id_of("step-1"),
            unblock: UnblockPoint::Merged,
            extra: Extra::new(),
        });
        file.set_depends_on(&edges);
    });
    assert_eq!(found(&tree, API_TODO, true), vec![]);
}

#[test]
fn a_pair_joined_through_another_task_gets_no_offer() {
    // api waits for step-2, which is after step-1 as its sibling.
    let mut step_2 = leaf("step-2", "Step 2", Kind::PrShip);
    file_mut(&mut step_2).after.push(bongos_work_model::Edge {
        task: "step-1".to_string(),
        unblock: UnblockPoint::Merged,
        extra: Extra::new(),
    });
    let mut api = leaf("api", "Api", Kind::PrShip);
    let file = file_mut(&mut api);
    file.set_depends_on(&[CrossEdge {
        id: id_of("step-2"),
        unblock: UnblockPoint::Merged,
        extra: Extra::new(),
    }]);
    let tree = tree(group(
        "proj",
        "Proj",
        vec![
            group(
                "strip-picker",
                "Strip picker",
                vec![leaf("step-1", "Step 1", Kind::PrShip), step_2],
            ),
            group("billing", "Billing", vec![api]),
        ],
    ));
    assert_eq!(found(&tree, API_TODO, true), vec![]);
}

#[test]
fn an_edge_already_in_the_proposal_gets_no_offer() {
    let tree = fixture(|_| {});
    let text = API_TODO.replace("    todo", "    after strip-picker/step-1\n    todo");
    assert_eq!(found(&tree, &text, true), vec![]);
}

#[test]
fn naming_its_own_task_or_an_ancestor_or_descendant_offers_nothing() {
    let tree = fixture(|_| {});
    let own = "\
proposal 1
for id-draft
edges across

task draft: Draft | id id-draft
  todo finish billing/invoices/draft and then billing/invoices
";
    assert_eq!(found(&tree, own, true), vec![]);
    let below = "\
proposal 1
for id-invoices
edges across

task invoices: Invoices | id id-invoices
  todo look at billing/invoices/send and billing/invoices/draft
";
    assert_eq!(found(&tree, below, true), vec![]);
    // The same task still offers a task outside its subtree.
    let outside = below.replace("billing/invoices/draft", "strip-picker/step-2");
    assert_eq!(found(&tree, &outside, true).len(), 1);
    // A sibling of the proposal's task is outside its subtree and offered.
    let sibling = own.replace("billing/invoices/draft", "billing/invoices/send");
    assert_eq!(found(&tree, &sibling, true).len(), 1);
}

#[test]
fn with_the_setting_off_there_are_no_offers() {
    let tree = fixture(|_| {});
    assert_eq!(found(&tree, API_TODO, false), vec![]);
}
