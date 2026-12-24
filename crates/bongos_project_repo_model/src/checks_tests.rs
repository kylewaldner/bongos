use crate::RelPath;
use crate::checks::{layout_problems, schema_problems};

const PROJECT: &str = "schema = 1\nid = \"p\"\ntitle = \"P\"\n";
const TOP: &str =
    "schema = 1\nid = \"g1\"\ngoal = \"P\"\nkind = \"other\"\ncreated = 2026-01-01T10:00:00Z\n";

#[test]
fn only_known_paths_pass_the_layout() {
    let paths = [
        ".gitattributes",
        "definitions/project.toml",
        "definitions/task.toml",
        "definitions/plan.md",
        "definitions/tasks/a/task.toml",
        "definitions/documents/notes.md",
        "definitions/stamp.txt",
        "definitions/junk.txt",
        "state/state.db",
    ];
    let problems = layout_problems(paths, &["stamp.txt".to_string()]);
    let named: Vec<&str> = problems.iter().map(|p| p.path.as_str()).collect();
    assert_eq!(named, ["junk.txt", "state/state.db"]);
}

#[test]
fn a_registered_folder_passes_the_layout() {
    let paths = ["definitions/checks/plan-format", "definitions/lanes/a.toml"];
    let problems = layout_problems(paths, &["checks/".to_string()]);
    let named: Vec<&str> = problems.iter().map(|p| p.path.as_str()).collect();
    assert_eq!(named, ["lanes/a.toml"]);
}

#[test]
fn only_bongos_workflows_pass_the_layout_outside_definitions() {
    let paths = [
        ".github/workflows/bongos-dispatch.yml",
        ".github/workflows/bongos-lane-ci.yml",
        ".github/workflows/other.yml",
        ".github/workflows/bongos-dispatch.yaml",
        ".github/workflows/nested/bongos-x.yml",
        ".github/workflows/bongos-a/b.yml",
        ".github/bongos-x.yml",
        "README.md",
    ];
    let problems = layout_problems(paths, &[]);
    let named: Vec<&str> = problems.iter().map(|p| p.path.as_str()).collect();
    assert_eq!(
        named,
        [
            ".github/workflows/other.yml",
            ".github/workflows/bongos-dispatch.yaml",
            ".github/workflows/nested/bongos-x.yml",
            ".github/workflows/bongos-a/b.yml",
            ".github/bongos-x.yml",
            "README.md",
        ]
    );
}

#[test]
fn the_schema_check_reports_unparsable_definitions() {
    let files = vec![
        (
            RelPath::new("project.toml").unwrap(),
            PROJECT.as_bytes().to_vec(),
        ),
        (RelPath::new("task.toml").unwrap(), TOP.as_bytes().to_vec()),
    ];
    assert!(schema_problems(["definitions/task.toml"], files.clone(), &[]).is_empty());
    let broken = vec![
        files[0].clone(),
        (RelPath::new("task.toml").unwrap(), b"not = [toml".to_vec()),
    ];
    let problems = schema_problems(["definitions/task.toml"], broken, &[]);
    assert_eq!(problems.len(), 1);
    assert_eq!(problems[0].path, "task.toml");
}

#[test]
fn the_schema_check_accepts_record_segments() {
    let files = vec![
        (
            RelPath::new("project.toml").unwrap(),
            PROJECT.as_bytes().to_vec(),
        ),
        (RelPath::new("task.toml").unwrap(), TOP.as_bytes().to_vec()),
        (
            RelPath::new("records/runs/2026-01-02.jsonl").unwrap(),
            b"{\"seq\":1}\n".to_vec(),
        ),
    ];
    let paths = [
        "definitions/task.toml",
        "definitions/records/runs/2026-01-02.jsonl",
    ];
    assert!(schema_problems(paths, files, &[]).is_empty());
}
