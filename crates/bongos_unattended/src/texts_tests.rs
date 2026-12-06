use crate::texts::{ATTENDED_TEXT, PREREQUISITE_TEXT, UNATTENDED_TEXT, texts};

#[test]
fn shipped_result_texts_name_the_engine_fields() {
    for text in [UNATTENDED_TEXT, ATTENDED_TEXT] {
        for field in ["bongos_decisions", "bongos_question", "bongos_stop"] {
            assert!(text.contains(field), "{field}");
        }
        assert!(!text.contains("bongos_prerequisite"));
    }
    assert!(PREREQUISITE_TEXT.contains("bongos_prerequisite"));
    assert_ne!(UNATTENDED_TEXT, ATTENDED_TEXT);
}

#[test]
fn a_project_file_replaces_one_result_text() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("unattended")).unwrap();
    std::fs::write(dir.path().join("unattended/attended.md"), "ask me\n").unwrap();
    let found = texts(dir.path());
    assert_eq!(found.attended, "ask me\n");
    assert_eq!(found.unattended, UNATTENDED_TEXT);
    assert_eq!(found.for_run(true), UNATTENDED_TEXT);
    assert_eq!(found.for_run(false), "ask me\n");
}
