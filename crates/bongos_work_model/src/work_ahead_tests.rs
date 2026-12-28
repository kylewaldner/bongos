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
