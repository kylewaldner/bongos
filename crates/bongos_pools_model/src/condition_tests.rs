use crate::condition::{Edge, TaskFacts, edge, evaluate, observe};
use crate::decl::{AllDone, On};

fn task(id: &str, kind: &str, done: bool) -> TaskFacts {
    TaskFacts {
        id: id.to_string(),
        work_kind: Some(kind.to_string()),
        ancestors: vec!["epic".to_string()],
        state_done: done,
        checks_owed: false,
        checks_done: false,
    }
}

fn all_done_kind(kind: &str) -> On {
    On::AllDone(AllDone::WorkKind(kind.to_string()))
}

/// Replays a series of views the way the hook does: before and after images against the stored
/// value; returns how many times it fired.
fn replay(condition: &On, views: &[Vec<TaskFacts>]) -> usize {
    let mut stored = None;
    let mut before = false;
    let mut fired = 0;
    for view in views {
        let after = evaluate(condition, view);
        let seen = observe(stored, before, after);
        if seen.edge == Edge::Fire {
            fired += 1;
        }
        stored = Some(seen.store);
        before = after;
    }
    fired
}

#[test]
fn all_done_needs_every_matching_task_done() {
    let condition = all_done_kind("review");
    assert!(!evaluate(
        &condition,
        &vec![task("a", "review", true), task("b", "review", false)]
    ));
    assert!(evaluate(
        &condition,
        &vec![task("a", "review", true), task("b", "review", true)]
    ));
    // Tasks of another kind do not count.
    assert!(evaluate(
        &condition,
        &vec![task("a", "review", true), task("c", "build", false)]
    ));
}

#[test]
fn an_empty_match_set_is_false() {
    assert!(!evaluate(
        &all_done_kind("review"),
        &vec![task("c", "build", true)]
    ));
    assert!(!evaluate(
        &all_done_kind("review"),
        &Vec::<TaskFacts>::new()
    ));
    assert!(!evaluate(
        &On::AllDone(AllDone::Under("other".into())),
        &vec![task("a", "x", true)]
    ));
}

#[test]
fn all_done_under_matches_descendants() {
    let condition = On::AllDone(AllDone::Under("epic".into()));
    assert!(evaluate(&condition, &vec![task("a", "x", true)]));
    assert!(!evaluate(
        &condition,
        &vec![task("a", "x", true), task("b", "y", false)]
    ));
}

#[test]
fn task_done_is_that_tasks_done() {
    let condition = On::TaskDone("a".into());
    assert!(evaluate(
        &condition,
        &vec![task("a", "x", true), task("b", "x", false)]
    ));
    assert!(!evaluate(&condition, &vec![task("a", "x", false)]));
    assert!(!evaluate(&condition, &vec![task("b", "x", true)]));
}

#[test]
fn owed_without_a_done_record_is_not_done() {
    let mut owed = task("a", "review", true);
    owed.checks_owed = true;
    assert!(!evaluate(&all_done_kind("review"), &vec![owed.clone()]));
    assert!(!evaluate(&On::TaskDone("a".into()), &vec![owed.clone()]));
    owed.checks_done = true;
    assert!(evaluate(&all_done_kind("review"), &vec![owed.clone()]));
    // A done record without a marker changes nothing; a task not Done stays not Done.
    let mut open = task("b", "review", false);
    open.checks_done = true;
    assert!(!evaluate(&On::TaskDone("b".into()), &vec![open]));
}

#[test]
fn the_edge_fires_from_stored_false_when_either_image_is_true() {
    assert_eq!(edge(false, false, true), Edge::Fire);
    assert_eq!(edge(false, true, false), Edge::Fire);
    assert_eq!(edge(false, true, true), Edge::Fire);
    assert_eq!(edge(false, false, false), Edge::NoFire);
    for before in [false, true] {
        for after in [false, true] {
            assert_eq!(edge(true, before, after), Edge::NoFire);
        }
    }
}

#[test]
fn the_first_evaluation_stores_without_firing() {
    let seen = observe(None, false, true);
    assert_eq!(seen.edge, Edge::NoFire);
    assert!(seen.store);
    let seen = observe(None, true, true);
    assert_eq!(seen.edge, Edge::NoFire);
    assert!(seen.store);
    let seen = observe(None, false, false);
    assert_eq!((seen.edge, seen.store), (Edge::NoFire, false));
}

#[test]
fn all_done_fires_once_and_again_after_a_new_task_is_finished() {
    let condition = all_done_kind("review");
    let views = vec![
        vec![task("a", "review", false)],
        vec![task("a", "review", true)],
        // Later changes while still true do not fire.
        vec![task("a", "review", true), task("c", "build", false)],
        vec![task("a", "review", true), task("c", "build", true)],
        // A new matching task turns it false; finishing it fires again.
        vec![task("a", "review", true), task("b", "review", false)],
        vec![task("a", "review", true), task("b", "review", true)],
    ];
    assert_eq!(replay(&condition, &views[..4]), 1);
    assert_eq!(replay(&condition, &views), 2);
}

#[test]
fn a_first_evaluation_already_true_records_without_firing() {
    let condition = all_done_kind("review");
    let views = vec![
        vec![task("a", "review", true)],
        vec![task("a", "review", true)],
    ];
    assert_eq!(replay(&condition, &views), 0);
}
