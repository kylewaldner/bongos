//! The blockers buffer text, built without a window.

use bongos_work_model::fixtures::{after, file_mut, find, group, id_of, pr_ship, tree};
use bongos_work_model::graph::state_label;
use bongos_work_model::store::WorkTree;
use bongos_work_model::{CrossEdge, Extra, UnblockPoint, derive};

use crate::blockers::{Standing, blockers_text};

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

#[test]
fn an_unblocked_task_says_so() {
    let tree = cross_tree();
    let text = blockers_text(&tree, &id_of(&tree, "b1"), &|_, _, _| None);
    assert!(text.contains("is not blocked by any edge"), "{text}");
}
