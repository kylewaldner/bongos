use crate::work_ahead::{WorkAheadParent, opted_out};
use crate::*;

fn file(extra: &str) -> TaskFile {
    let mut file = TaskFile::new("goal", Kind::Other);
    file.extra = toml::from_str(extra).unwrap();
    file
}

#[test]
fn an_absent_key_is_not_opted_out() {
    assert!(!opted_out(&file(""), &[]));
    assert!(!opted_out(&file(""), &[&file("")]));
}

#[test]
fn pipeline_true_is_not_opted_out() {
    assert!(!opted_out(&file("pipeline = true"), &[]));
    assert!(!opted_out(&file("pipeline = \"no\""), &[]));
}

#[test]
fn a_leaf_false_covers_only_itself() {
    let leaf = file("pipeline = false");
    let sibling = file("");
    let group = file("");
    assert!(opted_out(&leaf, &[&group]));
    assert!(!opted_out(&sibling, &[&group]));
    // The leaf's own false does not reach a group above it.
    assert!(!opted_out(&group, &[]));
}

#[test]
fn a_group_false_covers_its_leaves() {
    let group = file("pipeline = false");
    let outer = file("");
    let leaf = file("");
    assert!(opted_out(&leaf, &[&group]));
    assert!(opted_out(&leaf, &[&outer, &group]));
    assert!(opted_out(&group, &[]));
}

#[test]
fn the_opt_out_key_survives_a_task_file_round_trip() {
    let task = file("pipeline = false");
    let text = serialize_task(&task).unwrap();
    assert!(text.contains("pipeline = false"), "{text}");
    assert!(opted_out(&parse_task(&text).unwrap(), &[]));
}

#[test]
fn work_ahead_parent_round_trips_and_is_absent_by_default() {
    let plain = TaskFile::new("goal", Kind::Other);
    assert_eq!(plain.work_ahead_parent, None);
    assert_eq!(WorkAheadParent::of(&plain), None);
    let text = serialize_task(&plain).unwrap();
    assert!(!text.contains("work_ahead_parent"), "{text}");

    let mut task = plain;
    task.work_ahead_parent = Some("parent-task".to_string());
    let text = serialize_task(&task).unwrap();
    assert!(
        text.contains("work_ahead_parent = \"parent-task\""),
        "{text}"
    );
    let back = parse_task(&text).unwrap();
    assert_eq!(back, task);
    let parent = WorkAheadParent::of(&back).unwrap();
    assert_eq!(parent, WorkAheadParent("parent-task".to_string()));
    let json = serde_json::to_string(&parent).unwrap();
    assert_eq!(json, "\"parent-task\"");
    assert_eq!(
        serde_json::from_str::<WorkAheadParent>(&json).unwrap(),
        parent
    );
}

mod late_merge {
    use crate::commands::{advance, todo_reopen_review, work_ahead_landed};
    use crate::derive::State;
    use crate::fixtures::*;
    use crate::rules::{self, Place};
    use crate::store::{Task, WorkTree};
    use crate::*;

    #[test]
    fn a_done_review_opens_again_with_the_reason_in_its_history() {
        let t = tree(vec![done(pr_ship("c"), &[0, 1])]);
        let id = id_of(&t, "c");
        let change = todo_reopen_review(&t, &ctx(), &id, "forward merge of p changed a.rs, b.rs")
            .expect("the review reopens");
        let file = change.file().unwrap();
        assert_eq!(file.todos[1].state, TodoState::Open);
        assert_eq!(file.todos[0].state, TodoState::Done);
        assert_eq!(change.entry.event, "reopened");
        assert_eq!(
            change.entry.detail.as_deref(),
            Some("forward merge of p changed a.rs, b.rs")
        );
    }

    #[test]
    fn a_review_that_has_not_started_is_left_alone() {
        let t = tree(vec![done(pr_ship("c"), &[0])]);
        let id = id_of(&t, "c");
        assert!(todo_reopen_review(&t, &ctx(), &id, "x").is_err());
    }

    #[test]
    fn a_started_review_stays_open_and_the_history_says_why() {
        let mut c = done(pr_ship("c"), &[0]);
        file_mut(&mut c).todos[1].started = Some(at("2026-11-08T11:00:00Z"));
        let t = tree(vec![c]);
        let id = id_of(&t, "c");
        let change = todo_reopen_review(&t, &ctx(), &id, "why").expect("recorded");
        assert_eq!(change.file().unwrap().todos[1].state, TodoState::Open);
        assert_eq!(change.entry.detail.as_deref(), Some("why"));
    }

    /// A parent `p` and a child `c` worked ahead of it.
    fn pair(parent: Task) -> WorkTree {
        let mut c = done(pr_ship("c"), &[0, 1]);
        file_mut(&mut c).work_ahead_parent = parent.id().map(str::to_string);
        tree(vec![parent, c])
    }

    #[test]
    fn the_ships_todo_of_a_worked_ahead_child_waits_for_its_parent() {
        let t = pair(done(pr_ship("p"), &[0, 1]));
        let child = id_of(&t, "c");
        let place = Place::locate(&t, &child).unwrap();
        let file = find(&t, "c").file.clone().unwrap();
        let (waits, state) = rules::ship_waits_on(&place, &t, &file, 2).expect("waits");
        assert_eq!(waits.slug, "p");
        assert_eq!(state, State::Review);
        assert!(advance(&t, &ctx(), &child, false).is_err());
        // The review todo does not wait.
        assert!(rules::ship_waits_on(&place, &t, &file, 1).is_none());
    }

    #[test]
    fn the_ships_todo_does_not_wait_once_the_parent_is_done() {
        let t = pair(leaf("p", Status::Done));
        let child = id_of(&t, "c");
        let place = Place::locate(&t, &child).unwrap();
        let file = find(&t, "c").file.clone().unwrap();
        assert!(rules::ship_waits_on(&place, &t, &file, 2).is_none());
    }
    #[test]
    fn landing_the_parent_clears_work_ahead_parent_and_sets_the_base() {
        let t = pair(done(pr_ship("p"), &[0, 1]));
        let child = id_of(&t, "c");
        let change = work_ahead_landed(&t, &ctx(), &child, "main").expect("recorded");
        let file = change.file().unwrap();
        assert_eq!(file.work_ahead_parent, None);
        assert_eq!(file.base.as_deref(), Some("main"));
    }
}
