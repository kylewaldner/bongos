//! The blockers buffer text, built without a window.

use bongos_work_model::fixtures::{
    after, branch_group, file_mut, find, group, id_of, landed, pr_ship, stacked_on, tree,
};
use bongos_work_model::graph::state_label;
use bongos_work_model::store::WorkTree;
use bongos_work_model::{CrossEdge, Extra, Status, UnblockPoint, derive};

use bongos_wait_graph::{GraphSnapshot, ItemRef, WaitArrival};
use bongos_wait_graph_model::{Chain, ChainEnd, Classified, EdgeKind, Link};

use crate::blockers::{Standing, blockers_text, blockers_text_with};
use crate::wait_arrival::item_arrival;

/// `t1 / a3` depends on `t2 / b1`, which is not merged.
fn cross_tree() -> WorkTree {
    let mut a3 = pr_ship("a3");
    let b1 = pr_ship("b1");
    let mut edges = file_mut(&mut a3).depends_on();
    edges.push(CrossEdge {
        id: b1.id().unwrap().to_string(),
        unblock: UnblockPoint::Merged,
        extra: Extra::new(),
    });
    file_mut(&mut a3).set_depends_on(&edges);
    tree(vec![group("t1", vec![a3]), group("t2", vec![b1])])
}

fn running(_: &str, _: &str, _: &str) -> Option<Standing> {
    Some(Standing {
        owner_lane: Some("feature-1".into()),
        owner_state: Some("active".into()),
        run: Some("run-9".into()),
        node: Some("implement".into()),
        picker_reason: None,
    })
}

#[test]
fn a_blocker_shows_by_path_with_its_point_state_and_standing() {
    let tree = cross_tree();
    let text = blockers_text(&tree, &id_of(&tree, "a3"), &running);
    let state = state_label(derive::state(find(&tree, "b1"), &tree));
    assert!(text.contains("t2 / b1"), "{text}");
    assert!(text.contains("waits for: merged"), "{text}");
    assert!(text.contains(&format!("state: {state}")), "{text}");
    assert!(
        text.contains("standing: owner feature-1 (active), run run-9, node implement"),
        "{text}"
    );
}

#[test]
fn a_blocker_not_running_shows_the_pickers_reason() {
    let tree = cross_tree();
    let waiting = |_: &str, _: &str, _: &str| {
        Some(Standing {
            owner_lane: Some("feature-1".into()),
            owner_state: Some("stopped".into()),
            picker_reason: Some("waits for t3 / c1".into()),
            ..Standing::default()
        })
    };
    let text = blockers_text(&tree, &id_of(&tree, "a3"), &waiting);
    assert!(text.contains("owner feature-1 (stopped)"), "{text}");
    assert!(text.contains("not running: waits for t3 / c1"), "{text}");
    assert!(!text.contains("run "), "{text}");
}

#[test]
fn with_no_source_the_standing_line_is_left_out() {
    let tree = cross_tree();
    let text = blockers_text(&tree, &id_of(&tree, "a3"), &|_, _, _| None);
    assert!(text.contains("t2 / b1"), "{text}");
    assert!(!text.contains("standing"), "{text}");
}

#[test]
fn a_sibling_blocker_and_an_ancestors_blocker_are_both_listed() {
    let a3 = after(pr_ship("a3"), "s2", UnblockPoint::Merged);
    let g = after(
        group("g", vec![a3, pr_ship("s2")]),
        "e1",
        UnblockPoint::Review,
    );
    let tree = tree(vec![pr_ship("e1"), g]);
    let text = blockers_text(&tree, &id_of(&tree, "a3"), &|_, _, _| None);
    assert!(text.contains("Blockers of g / a3"), "{text}");
    assert!(text.contains("\ng / s2\n  waits for: merged"), "{text}");
    assert!(text.contains("\ne1\n  waits for: review"), "{text}");
}

fn branch_tree(sibling_landed: bool) -> WorkTree {
    let a3 = stacked_on(pr_ship("a3"), "s2", UnblockPoint::Merged);
    let s2 = if sibling_landed {
        // A landed sibling has reached every point, so only a cancelled stacked-on target is
        // still listed.
        let mut s2 = landed(pr_ship("s2"), "strip-picker");
        file_mut(&mut s2).status = Status::Cancelled;
        s2
    } else {
        pr_ship("s2")
    };
    tree(vec![branch_group("g", "strip-picker", vec![a3, s2])])
}

#[test]
fn a_sibling_under_a_branch_group_says_whether_it_landed() {
    let tree = branch_tree(false);
    let text = blockers_text(&tree, &id_of(&tree, "a3"), &|_, _, _| None);
    assert!(text.contains("\ng / s2\n"), "{text}");
    assert!(text.contains("\n  not landed in strip-picker\n"), "{text}");
    let tree = branch_tree(true);
    let text = blockers_text(&tree, &id_of(&tree, "a3"), &|_, _, _| None);
    assert!(text.contains("\n  landed in strip-picker\n"), "{text}");
    assert!(!text.contains("not landed"), "{text}");
}

#[test]
fn a_group_that_owns_no_branch_adds_no_landing_line() {
    let a3 = after(pr_ship("a3"), "s2", UnblockPoint::Merged);
    let tree = tree(vec![group("g", vec![a3, pr_ship("s2")])]);
    let text = blockers_text(&tree, &id_of(&tree, "a3"), &|_, _, _| None);
    assert!(!text.contains("landed"), "{text}");
}

#[test]
fn an_unblocked_task_says_so() {
    let tree = cross_tree();
    let text = blockers_text(&tree, &id_of(&tree, "b1"), &|_, _, _| None);
    assert!(text.contains("is not blocked by any edge"), "{text}");
}

fn snapshot_with(item: &str, arrival: WaitArrival, chain: Chain, at: i64) -> GraphSnapshot {
    GraphSnapshot {
        at,
        items: vec![(
            ItemRef::Task(item.to_string()),
            Classified {
                arrival,
                chain,
                since: 1_000,
            },
        )],
        ..GraphSnapshot::default()
    }
}

fn no_chain() -> Chain {
    Chain {
        links: Vec::new(),
        end: ChainEnd::Running,
        more: 0,
    }
}

#[test]
fn a_blocker_shows_the_arrival_a_stub_gives_and_the_chain_when_it_cannot_arrive() {
    let tree = cross_tree();
    let b1 = id_of(&tree, "b1");
    let chain = Chain {
        links: vec![Link {
            item: ItemRef::Task(b1.clone()),
            kind: EdgeKind::Dependency,
            why: String::new(),
            label: "b1".to_string(),
        }],
        end: ChainEnd::Never,
        more: 0,
    };
    let snapshot = snapshot_with(
        &b1,
        WaitArrival::CannotArrive {
            reason: "its dependency was dropped".to_string(),
        },
        chain,
        10_000,
    );
    let arrival =
        |_: &str, task: &str| item_arrival(&snapshot, &ItemRef::Task(task.into()), 14_000);
    let text = blockers_text_with(&tree, &id_of(&tree, "a3"), &|_, _, _| None, &arrival);
    assert!(
        text.contains("  arrival: cannot arrive: its dependency was dropped (as of 4 s ago)\n"),
        "{text}"
    );
    assert!(text.contains("  because: b1 cannot arrive"), "{text}");
    assert!(text.contains(&format!("  item: task:{b1}\n")), "{text}");
}

#[test]
fn explain_at_point_on_a_waiting_blockers_row_finds_the_item() {
    let tree = cross_tree();
    let b1 = id_of(&tree, "b1");
    let snapshot = snapshot_with(
        &b1,
        WaitArrival::CannotArrive {
            reason: "its dependency was dropped".to_string(),
        },
        no_chain(),
        10_000,
    );
    let arrival =
        |_: &str, task: &str| item_arrival(&snapshot, &ItemRef::Task(task.into()), 14_000);
    let text = blockers_text_with(&tree, &id_of(&tree, "a3"), &|_, _, _| None, &arrival);
    let row = text
        .lines()
        .position(|line| line.starts_with("  arrival:"))
        .expect("the blocker has an arrival line");
    let at_point = crate::wait_explain::blocker_in(&text, row).expect("a blocker at the point");
    let explained = bongos_wait_graph::explain(Some(&snapshot), &at_point, 14_000);
    assert!(
        !explained.text.contains("is not waiting"),
        "{}",
        explained.text
    );
    assert!(
        explained.text.contains("Arrival: cannot arrive"),
        "{}",
        explained.text
    );
}

#[test]
fn a_blocker_that_will_arrive_has_no_chain_line_and_no_arrival_means_no_arrival_line() {
    let tree = cross_tree();
    let b1 = id_of(&tree, "b1");
    let snapshot = snapshot_with(
        &b1,
        WaitArrival::WillArrive {
            next: "a run".to_string(),
        },
        no_chain(),
        0,
    );
    let arrival =
        |_: &str, task: &str| item_arrival(&snapshot, &ItemRef::Task(task.into()), 90_000);
    let text = blockers_text_with(&tree, &id_of(&tree, "a3"), &|_, _, _| None, &arrival);
    assert!(
        text.contains("  arrival: will arrive: next a run (as of 1 min ago)\n"),
        "{text}"
    );
    assert!(!text.contains("because"), "{text}");
    let plain = blockers_text(&tree, &id_of(&tree, "a3"), &|_, _, _| None);
    assert_eq!(
        blockers_text_with(&tree, &id_of(&tree, "a3"), &|_, _, _| None, &|_, _| None),
        plain
    );
    assert!(!plain.contains("arrival"), "{plain}");
}

#[test]
fn the_arrival_data_has_every_key_and_the_snapshot_age_follows_the_clock() {
    let snapshot = snapshot_with(
        "t",
        WaitArrival::NeedsYou {
            who: "kyle".into(),
            what: "an answer".into(),
        },
        no_chain(),
        5_000,
    );
    let item = ItemRef::Task("t".into());
    let arrival = item_arrival(&snapshot, &item, 5_000 + 3_700_000).unwrap();
    assert_eq!(
        arrival.text,
        "needs you: an answer for kyle (as of 1 h ago)"
    );
    assert_eq!(
        arrival.json(),
        serde_json::json!({
            "value": "needs_you",
            "text": "needs you: an answer for kyle (as of 1 h ago)",
            "chain": null,
            "since": 1000,
            "as_of": 5000,
        })
    );
    assert_eq!(
        arrival.appended_to("waits"),
        "waits - needs you: an answer for kyle (as of 1 h ago)"
    );
    assert!(item_arrival(&snapshot, &ItemRef::Task("other".into()), 0).is_none());
}
