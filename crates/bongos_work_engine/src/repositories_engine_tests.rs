use std::path::{Path, PathBuf};

use bongos_project_repo_model::DeclaredRepository;
use bongos_work_model::fixtures::{file_mut, id_of, pr_ship, tree};

use super::{RepositorySource, resolve_repository};
use crate::settings::Repository;
use crate::worktrees_engine::{Layout, plan_with};

fn machine(name: &str, path: &str) -> Repository {
    Repository {
        name: name.to_string(),
        path: path.to_string(),
        setup_command: Some("make".to_string()),
        merge_is_ship: true,
        deployments: true,
        branch_template: "{slug}".to_string(),
        worktree_root: Some("~/trees/{repository}".to_string()),
        url: None,
        default_branch: None,
        merge_method: None,
        token: None,
    }
}

fn declared(name: &str) -> DeclaredRepository {
    DeclaredRepository {
        name: name.to_string(),
        url: format!("https://example.com/org/{name}.git"),
        default_branch: Some("trunk".to_string()),
        setup_command: None,
        merge_method: "rebase".to_string(),
        merge_is_ship: false,
        deployments: false,
        branch_template: Some("t/{slug}".to_string()),
        token: Some("INVOICING_TOKEN".to_string()),
        read_token: None,
        named_tokens: Vec::new(),
    }
}

fn source(label: Option<&str>) -> RepositorySource {
    RepositorySource::new(label.map(str::to_string), PathBuf::from("/state"))
}

#[test]
fn without_a_declaration_the_machine_entries_are_unchanged() {
    let machine = vec![
        machine("invoicing", "~/src/invoicing"),
        machine("site", "/s"),
    ];
    assert_eq!(source(None).merge(&machine, &[]), machine);
    // A runner label alone changes nothing for an undeclared repository.
    assert_eq!(source(Some("mac")).merge(&machine, &[]), machine);
}

#[test]
fn a_declared_repository_takes_the_declaration_and_the_machine_path() {
    let machine = vec![machine("invoicing", "~/src/invoicing")];
    let merged = source(None).merge(&machine, &[declared("invoicing")]);
    assert_eq!(merged.len(), 1);
    let repository = &merged[0];
    assert_eq!(repository.path, "~/src/invoicing");
    assert_eq!(
        repository.worktree_root.as_deref(),
        Some("~/trees/{repository}")
    );
    assert_eq!(
        repository.url.as_deref(),
        Some("https://example.com/org/invoicing.git")
    );
    assert_eq!(repository.default_branch.as_deref(), Some("trunk"));
    assert_eq!(repository.merge_method.as_deref(), Some("rebase"));
    assert_eq!(repository.token.as_deref(), Some("INVOICING_TOKEN"));
    assert_eq!(repository.branch_template, "t/{slug}");
    assert!(!repository.merge_is_ship && !repository.deployments);
    assert_eq!(repository.setup_command, None);
}

#[test]
fn a_declared_repository_without_a_machine_path_has_none() {
    let merged = source(None).merge(&[machine("site", "/s")], &[declared("invoicing")]);
    assert_eq!(merged.len(), 2);
    assert_eq!(merged[0].name, "site");
    let repository = &merged[1];
    assert_eq!(repository.name, "invoicing");
    assert!(!repository.has_path());
    assert_eq!(repository.token.as_deref(), Some("INVOICING_TOKEN"));
}

#[test]
fn starting_in_a_declared_repository_without_a_path_names_it() {
    let mut task = pr_ship("t");
    file_mut(&mut task).repository = Some("invoicing".to_string());
    let tree = tree(vec![task]);
    let id = id_of(&tree, "t");
    let repositories = source(None).merge(&[], &[declared("invoicing")]);
    assert!(resolve_repository(&tree, &id, &repositories).is_some());
    let layout = Layout {
        default_root: None,
        home: PathBuf::from("/home"),
        central: PathBuf::from("/central"),
    };
    let refusal = plan_with(&tree, &id, &repositories, &layout, &|_, _| None)
        .err()
        .expect("refused");
    assert!(refusal.contains("invoicing"), "{refusal}");
    assert!(refusal.contains("no checkout"), "{refusal}");
    // A repository nobody declares keeps the old refusal.
    let refusal = plan_with(&tree, &id, &[], &layout, &|_, _| None)
        .err()
        .expect("refused");
    assert!(refusal.contains("has no repository"), "{refusal}");
}

#[test]
fn under_a_runner_label_the_path_is_the_clone_in_the_state_directory() {
    let with_path = source(Some("mac")).merge(
        &[machine("invoicing", "~/src/invoicing")],
        &[declared("invoicing")],
    );
    let without = source(Some("mac")).merge(&[], &[declared("invoicing")]);
    let expected = Path::new("/state").join("repositories").join("invoicing");
    assert_eq!(Path::new(&with_path[0].path), expected);
    assert_eq!(Path::new(&without[0].path), expected);
    assert_eq!(
        with_path[0].worktree_root.as_deref(),
        Some("~/trees/{repository}")
    );
}
