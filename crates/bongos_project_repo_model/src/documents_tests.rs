use crate::documents::*;

fn folder() -> TaskFolder {
    TaskFolder::new("tasks/a/tasks/b").unwrap()
}

fn reason(rel: &str) -> RefusalReason {
    DocumentPath::parse(&folder(), rel).unwrap_err().reason
}

#[test]
fn task_folder_validation() {
    assert!(TaskFolder::new("tasks/a").is_some());
    assert!(TaskFolder::new("").is_none());
    assert!(TaskFolder::new("tasks").is_none());
    assert!(TaskFolder::new("tasks/a/documents").is_none());
    assert!(TaskFolder::new("tasks/../x").is_none());
    assert_eq!(folder().to_string(), "tasks/a/tasks/b");
}

#[test]
fn accepts_nested_path() {
    let path = DocumentPath::parse(&folder(), "notes/deep/plan.md").unwrap();
    assert_eq!(
        path.as_rel_path(),
        "tasks/a/tasks/b/documents/notes/deep/plan.md"
    );
    assert_eq!(path.as_str(), path.as_rel_path());
    assert_eq!(
        path.repo_path(),
        "definitions/tasks/a/tasks/b/documents/notes/deep/plan.md"
    );
    assert_eq!(path.rel(), "notes/deep/plan.md");
    assert_eq!(path.folder(), &folder());
}

#[test]
fn refuses_empty_and_dot_segments() {
    assert_eq!(reason(""), RefusalReason::Empty);
    assert_eq!(reason("."), RefusalReason::DotSegment);
    assert_eq!(reason(".."), RefusalReason::DotSegment);
    assert_eq!(reason("a/../b"), RefusalReason::DotSegment);
    assert_eq!(reason("a/./b"), RefusalReason::DotSegment);
}

#[test]
fn refuses_absolute() {
    assert_eq!(reason("/etc/passwd"), RefusalReason::Absolute);
}

#[test]
fn refuses_drive_and_backslash() {
    assert_eq!(reason("C:\\x"), RefusalReason::DriveOrBackslash);
    assert_eq!(reason("a:b"), RefusalReason::DriveOrBackslash);
    assert_eq!(reason("a\\b"), RefusalReason::DriveOrBackslash);
}

#[test]
fn refuses_control_characters() {
    assert_eq!(reason("a\0b"), RefusalReason::ControlCharacter);
    assert_eq!(reason("a\nb"), RefusalReason::ControlCharacter);
    assert_eq!(reason("a\u{7f}"), RefusalReason::ControlCharacter);
}

#[test]
fn refuses_empty_segments() {
    assert_eq!(reason("a//b"), RefusalReason::EmptySegment);
    assert_eq!(reason("a/"), RefusalReason::EmptySegment);
}

#[test]
fn refuses_git_segments() {
    assert_eq!(reason(".git/config"), RefusalReason::GitSegment);
    assert_eq!(reason("a/.GIT/x"), RefusalReason::GitSegment);
    assert_eq!(reason("a/.gitignore"), RefusalReason::GitSegment);
    assert!(DocumentPath::parse(&folder(), "a/gitx").is_ok());
    assert!(DocumentPath::parse(&folder(), "é.md").is_ok());
}

#[test]
fn refuses_too_many_segments_and_long_segments() {
    assert!(DocumentPath::parse(&folder(), &["a"; 8].join("/")).is_ok());
    assert_eq!(reason(&["a"; 9].join("/")), RefusalReason::TooManySegments);
    assert!(DocumentPath::parse(&folder(), &"a".repeat(255)).is_ok());
    assert_eq!(reason(&"a".repeat(256)), RefusalReason::SegmentTooLong);
}

#[test]
fn first_use_folder_parses() {
    let fresh = TaskFolder::new("tasks/new").unwrap();
    let path = DocumentPath::parse(&fresh, "first.md").unwrap();
    assert_eq!(path.as_str(), "tasks/new/documents/first.md");
}

#[test]
fn refusal_display_names_path_and_folder() {
    let err = DocumentPath::parse(&folder(), "../x").unwrap_err();
    assert_eq!(err.path, "../x");
    let text = err.to_string();
    assert!(text.starts_with(
        "../x: only this task's documents folder (tasks/a/tasks/b/documents) is writable"
    ));
}

#[test]
fn accepted_paths_stay_under_documents() {
    let good = ["a", "a/b", "a.b/c", "..a", "a..", "x/.hidden", "é/ü"];
    let bad = [".git/x", "a/../b", "a//b", "/a", "a/", ".", "..", "a\\b"];
    let prefix = "tasks/a/tasks/b/documents/";
    for input in good {
        let path = DocumentPath::parse(&folder(), input).unwrap();
        assert!(path.as_str().starts_with(prefix), "{input}");
        assert!(!path.as_str()[prefix.len()..].split('/').any(|s| s == ".."));
        assert!(path.repo_path().starts_with("definitions/tasks/"));
    }
    for input in bad {
        assert!(DocumentPath::parse(&folder(), input).is_err(), "{input}");
    }
}

#[test]
fn task_folder_deserialization_validates() {
    #[derive(Debug, serde::Serialize, serde::Deserialize)]
    struct Holder {
        folder: TaskFolder,
    }
    let err = toml::from_str::<Holder>("folder = \"../../x\"").unwrap_err();
    assert!(err.to_string().contains("../../x"), "{err}");
    let valid = Holder {
        folder: TaskFolder::new("tasks/a").unwrap(),
    };
    let text = toml::to_string(&valid).unwrap();
    assert_eq!(
        toml::from_str::<Holder>(&text).unwrap().folder,
        valid.folder
    );
}

#[test]
fn group_of_a_group_run_is_its_own_folder() {
    let group = TaskFolder::new("tasks/g").unwrap();
    assert_eq!(group_folder_of(&group, true), Some(group));
}

#[test]
fn group_of_a_child_is_its_parent() {
    let child = TaskFolder::new("tasks/g/tasks/c").unwrap();
    assert_eq!(group_folder_of(&child, false), TaskFolder::new("tasks/g"));
}

#[test]
fn top_level_task_without_children_has_no_group() {
    let top = TaskFolder::new("tasks/t").unwrap();
    assert_eq!(group_folder_of(&top, false), None);
}

#[test]
fn trailer_keys() {
    assert_eq!(DOCUMENT_WRITE_TRAILER, "Bongos-Document-Write");
    assert_eq!(DOCUMENT_BASE_TRAILER, "Bongos-Document-Base");
}
