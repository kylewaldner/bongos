use bongos_project_repo_model::authority::RecordKey;

use crate::changed::*;

fn names(count: usize) -> Vec<String> {
    (0..count)
        .map(|index| format!("src/f{index:05}.rs"))
        .collect()
}

#[test]
fn changed_names_are_sorted_and_kept_once() {
    let record = ChangedRecord::new(
        "t1",
        "abc",
        ["b.rs", "a.rs", "b.rs", "", "c/d.rs"].map(String::from),
    );
    assert_eq!(record.task, "t1");
    assert_eq!(record.head, "abc");
    assert_eq!(record.files, ["a.rs", "b.rs", "c/d.rs"]);
    assert!(!record.truncated);
}

#[test]
fn changed_names_up_to_the_cap_are_all_kept() {
    let record = ChangedRecord::new("t1", "abc", names(MAX_CHANGED_FILES));
    assert_eq!(record.files.len(), MAX_CHANGED_FILES);
    assert!(!record.truncated);
}

#[test]
fn changed_names_past_the_cap_are_dropped_and_marked() {
    let mut files = names(MAX_CHANGED_FILES + 1);
    files.reverse();
    let record = ChangedRecord::new("t1", "abc", files);
    assert_eq!(record.files.len(), MAX_CHANGED_FILES);
    assert!(record.truncated);
    // The first names in order are the ones kept.
    assert_eq!(record.files.first().unwrap(), "src/f00000.rs");
    assert_eq!(record.files.last().unwrap(), "src/f01999.rs");
}

#[test]
fn changed_duplicates_do_not_count_toward_the_cap() {
    let mut files = names(MAX_CHANGED_FILES);
    files.extend(names(10));
    let record = ChangedRecord::new("t1", "abc", files);
    assert_eq!(record.files.len(), MAX_CHANGED_FILES);
    assert!(!record.truncated);
}

#[test]
fn changed_record_body_round_trips() {
    let record = ChangedRecord::new("t1", "abc", names(3));
    let body = record.to_body().unwrap();
    assert_eq!(ChangedRecord::parse(&body).unwrap(), record);
    // A body without `truncated` reads as not truncated.
    let old = r#"{"task":"t1","files":["a"],"head":"h"}"#;
    assert!(!ChangedRecord::parse(old).unwrap().truncated);
    assert!(ChangedRecord::parse("not json").is_err());
}

#[test]
fn changed_key_is_under_hosted_and_names_the_task() {
    assert_eq!(changed_name("t1"), "changed-t1");
    assert_eq!(
        changed_key("t1"),
        RecordKey::Hosted("changed-t1".to_string())
    );
    assert_eq!(changed_task("changed-t1"), Some("t1"));
    assert_eq!(changed_task("changed-"), None);
    assert_eq!(changed_task("cancel-1"), None);
}
