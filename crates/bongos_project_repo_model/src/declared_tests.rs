use bongos_work_model::{ProjectFile, parse_project, serialize_project};

use crate::declared::{declaration_problems, declared_repositories, gate_rules};
use crate::test_trees::PROJECT;

const EXAMPLE: &str = r#"repositories = ["app"]

[repository]
snapshot_interval_minutes = 7

[code_repository.app]
url = "https://github.com/owner/app.git"
default_branch = "main"
setup_command = "script/setup"
merge_method = "squash"
merge_is_ship = true
deployments = true
branch_template = "{slug}"
token = "APP_TOKEN"
read_token = "APP_READ_TOKEN"

[[gates]]
workflow = "ship PR"
layer = "shipped"
hash = "9f2c"
node = "merge"
repository = "app"
ask = false
"#;

fn project(body: &str) -> ProjectFile {
    parse_project(&format!("{PROJECT}{body}")).unwrap()
}

fn reasons(body: &str) -> Vec<String> {
    declaration_problems(&project(body))
        .into_iter()
        .map(|problem| problem.reason)
        .collect()
}

fn gate(extra: &str) -> String {
    format!("[[gates]]\nworkflow = \"w\"\nlayer = \"shipped\"\nhash = \"h\"\nnode = \"n\"\n{extra}")
}

#[test]
fn the_example_parses() {
    let file = project(EXAMPLE);
    let repositories = declared_repositories(&file);
    assert_eq!(repositories.len(), 1);
    let app = &repositories[0];
    assert_eq!(app.name, "app");
    assert_eq!(app.url, "https://github.com/owner/app.git");
    assert_eq!(app.default_branch.as_deref(), Some("main"));
    assert_eq!(app.setup_command.as_deref(), Some("script/setup"));
    assert_eq!(app.merge_method, "squash");
    assert!(app.merge_is_ship && app.deployments);
    assert_eq!(app.branch_template.as_deref(), Some("{slug}"));
    assert_eq!(app.token.as_deref(), Some("APP_TOKEN"));
    assert_eq!(app.read_token.as_deref(), Some("APP_READ_TOKEN"));
    let gates = gate_rules(&file);
    assert_eq!(gates.len(), 1);
    assert_eq!(gates[0].workflow, "ship PR");
    assert_eq!(gates[0].layer, "shipped");
    assert_eq!(gates[0].hash, "9f2c");
    assert_eq!(gates[0].node, "merge");
    assert_eq!(gates[0].repository.as_deref(), Some("app"));
    assert!(!gates[0].ask);
    assert!(declaration_problems(&file).is_empty());
}

#[test]
fn the_example_round_trips_through_extra() {
    let file = project(EXAMPLE);
    let again = parse_project(&serialize_project(&file).unwrap()).unwrap();
    assert_eq!(again.extra, file.extra);
    assert_eq!(declared_repositories(&again), declared_repositories(&file));
    assert_eq!(gate_rules(&again), gate_rules(&file));
}

#[test]
fn the_settings_table_reads_beside_the_declaration() {
    let file = project(EXAMPLE);
    let settings = file
        .extra
        .get("repository")
        .and_then(|value| value.as_table());
    assert_eq!(
        settings
            .and_then(|table| table.get("snapshot_interval_minutes"))
            .and_then(|value| value.as_integer()),
        Some(7)
    );
    assert_eq!(declared_repositories(&file).len(), 1);
}

#[test]
fn neither_table_reads_as_empty() {
    let file = project("");
    assert!(declared_repositories(&file).is_empty());
    assert!(gate_rules(&file).is_empty());
    assert!(declaration_problems(&file).is_empty());
}

#[test]
fn a_merge_method_defaults_to_squash() {
    let file = project(
        "repositories = [\"app\"]\n[code_repository.app]\nurl = \"git@github.com:o/a.git\"\n",
    );
    assert_eq!(declared_repositories(&file)[0].merge_method, "squash");
    assert!(declaration_problems(&file).is_empty());
}

#[test]
fn a_name_outside_repositories_is_refused() {
    let found = reasons("[code_repository.app]\nurl = \"https://h/x.git\"\n");
    assert_eq!(
        found,
        vec!["code_repository.app is not in the project's repositories"]
    );
}

#[test]
fn a_bad_merge_method_is_refused() {
    let found = reasons(
        "repositories = [\"app\"]\n[code_repository.app]\nurl = \"https://h/x.git\"\nmerge_method = \"fast\"\n",
    );
    assert_eq!(
        found,
        vec!["code_repository.app: merge_method must be squash, merge or rebase"]
    );
}

#[test]
fn a_url_must_be_https_or_ssh() {
    for url in ["https://h/x.git", "ssh://git@h/x.git", "git@h:o/x.git"] {
        let found = reasons(&format!(
            "repositories = [\"app\"]\n[code_repository.app]\nurl = \"{url}\"\n"
        ));
        assert!(found.is_empty(), "{url}: {found:?}");
    }
    for url in [
        "http://h/x.git",
        "file:///tmp/x",
        "/tmp/x",
        "plain",
        "ftp://h/x",
    ] {
        let found = reasons(&format!(
            "repositories = [\"app\"]\n[code_repository.app]\nurl = \"{url}\"\n"
        ));
        assert_eq!(found.len(), 1, "{url}: {found:?}");
        assert!(
            found[0].starts_with("code_repository.app: url "),
            "{found:?}"
        );
    }
}

#[test]
fn a_gate_missing_a_field_is_refused() {
    for key in ["workflow", "layer", "node", "hash"] {
        let body: String = gate("")
            .lines()
            .filter(|line| !line.starts_with(key))
            .map(|line| format!("{line}\n"))
            .collect();
        assert_eq!(
            reasons(&body),
            vec![format!("gates entry 1 needs a {key}")],
            "{key}"
        );
    }
}

#[test]
fn a_gate_that_asks_is_refused() {
    assert_eq!(
        reasons(&gate("ask = true\n")),
        vec!["gates entry 1: ask = true is not allowed"]
    );
}

#[test]
fn a_gate_node_may_not_start_with_an_at_sign() {
    let body = gate("").replace("node = \"n\"", "node = \"@n\"");
    assert_eq!(
        reasons(&body),
        vec!["gates entry 1: node @n may not start with @"]
    );
}

#[test]
fn a_bad_gate_layer_is_refused() {
    let body = gate("").replace("shipped", "global");
    assert_eq!(
        reasons(&body),
        vec!["gates entry 1: layer global must be shipped, profile or project"]
    );
}
