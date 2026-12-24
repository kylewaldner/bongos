//! The README names the workflow document and queue steps and the setting that turns them off.

#[test]
fn the_readme_names_the_project_write_steps_and_setting() {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../README.md");
    let readme = std::fs::read_to_string(path).unwrap();
    for needle in [
        crate::builtin_document_write::DOCUMENT_WRITE_USE,
        crate::builtin_queue_push::QUEUE_PUSH_USE,
        "documents.task",
        "workflows.project_writes",
    ] {
        assert!(readme.contains(needle), "README does not name `{needle}`");
    }
}
