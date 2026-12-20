use crate::generate_files::generate_files;

#[test]
fn it_writes_non_empty_files_and_names_them() {
    let directory = tempfile::tempdir().unwrap();
    let written = generate_files("owner/name", directory.path()).unwrap();
    assert!(!written.is_empty());
    for path in &written {
        assert!(path.starts_with(directory.path()));
        assert!(!std::fs::read_to_string(path).unwrap().is_empty());
    }
}

#[test]
fn it_refuses_a_name_that_is_not_owner_slash_name() {
    let directory = tempfile::tempdir().unwrap();
    assert!(generate_files("nameonly", directory.path()).is_err());
}
