use crate::generate_files::{NO_DEFINITIONS_COMMIT, generate_files, host_separate_plan};

#[test]
fn it_writes_non_empty_files_and_names_them() {
    let directory = tempfile::tempdir().unwrap();
    let written = generate_files("owner/name", directory.path(), None, true).unwrap();
    assert!(!written.is_empty());
    for path in &written {
        assert!(path.starts_with(directory.path()));
        let text = std::fs::read_to_string(path).unwrap();
        assert!(text.contains(NO_DEFINITIONS_COMMIT), "{}", path.display());
    }
}

#[test]
fn it_writes_the_given_definitions_commit() {
    let directory = tempfile::tempdir().unwrap();
    let commit = "89abcdef89abcdef89abcdef89abcdef89abcdef";
    let written = generate_files("owner/name", directory.path(), Some(commit), true).unwrap();
    for path in &written {
        assert!(std::fs::read_to_string(path).unwrap().contains(commit));
    }
    assert!(generate_files("owner/name", directory.path(), Some("not-a-commit"), true).is_err());
}

#[test]
fn the_plan_has_a_separate_host() {
    let plan = host_separate_plan(true).unwrap();
    assert_eq!(
        plan.host,
        bongos_hosted_model::plan::WorkflowHost::Repository("workflows".into())
    );
    assert!(!plan.kinds.is_empty());
}

#[test]
fn it_writes_files_with_the_budget_off_too() {
    let directory = tempfile::tempdir().unwrap();
    assert!(
        !generate_files("owner/name", directory.path(), None, false)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn no_generated_file_names_the_project_repository() {
    let directory = tempfile::tempdir().unwrap();
    let written = generate_files(
        "quillmoor-owner/quillmoor-ledger",
        directory.path(),
        None,
        true,
    )
    .unwrap();
    assert!(!written.is_empty());
    for path in &written {
        let text = format!(
            "{}\n{}",
            path.display(),
            std::fs::read_to_string(path).unwrap()
        )
        .to_lowercase();
        assert!(
            !text.contains("quillmoor"),
            "{} names the project",
            path.display()
        );
    }
}

#[test]
fn it_refuses_a_name_that_is_not_owner_slash_name() {
    let directory = tempfile::tempdir().unwrap();
    assert!(generate_files("nameonly", directory.path(), None, true).is_err());
}
