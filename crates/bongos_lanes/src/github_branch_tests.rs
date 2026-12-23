use bongos_hosted_model::plan::PlanRepository;
use serde_json::json;

use super::*;

#[test]
fn the_payload_names_the_request_round_and_index() {
    let job =
        job_of(&json!({ "request": "f0123456789abcdef0123", "round": 2, "index": 7 })).unwrap();
    assert_eq!(
        job,
        BranchJob {
            request: "f0123456789abcdef0123".to_string(),
            round: 2,
            index: 7,
        }
    );
    for payload in [
        json!({ "round": 2, "index": 7 }),
        json!({ "request": "not-an-id", "round": 2, "index": 7 }),
        json!({ "request": "f0123456789abcdef0123", "index": 7 }),
        json!({ "request": "f0123456789abcdef0123", "round": 2, "index": -1 }),
    ] {
        assert!(job_of(&payload).is_err(), "{payload}");
    }
}

#[test]
fn the_declared_repositories_carry_the_plans_token_names() {
    let repository = |name: &str, token: &str, read_token: Option<&str>| PlanRepository {
        name: name.to_string(),
        url: format!("https://example.com/owner/{name}.git"),
        default_branch: None,
        merge_method: "squash".to_string(),
        merge_is_ship: false,
        deployments: false,
        token: token.to_string(),
        read_token: read_token.map(str::to_string),
        is_host: false,
    };
    let plan = HostedPlan {
        repositories: vec![
            repository("actions-host", "HOST_TOKEN", None),
            repository("app", "APP_TOKEN", Some("APP_READ_TOKEN")),
        ],
        ..HostedPlan::default()
    };
    let declared = declared(&plan);
    let tokens: Vec<(&str, Option<&str>, Option<&str>)> = declared
        .iter()
        .map(|repository| {
            (
                repository.name.as_str(),
                repository.token.as_deref(),
                repository.read_token.as_deref(),
            )
        })
        .collect();
    assert_eq!(
        tokens,
        [
            ("actions-host", Some("HOST_TOKEN"), None),
            ("app", Some("APP_TOKEN"), Some("APP_READ_TOKEN")),
        ]
    );
}

#[test]
fn an_item_and_the_frozen_inputs_reach_the_node_as_a_run_gives_them() {
    assert_eq!(item_text(&json!("alpha")), "alpha");
    assert_eq!(item_text(&json!({ "name": "beta" })), r#"{"name":"beta"}"#);
    let request = FanRequest {
        inputs: [
            ("topic".to_string(), json!("login")),
            ("tags".to_string(), json!(["a", "b"])),
            ("fast".to_string(), json!(true)),
        ]
        .into_iter()
        .collect(),
        ..request()
    };
    let inputs = inputs_of(&request);
    let values: Vec<(&str, Option<InputValue>)> = inputs
        .iter()
        .map(|input| (input.name.as_str(), input.value.clone()))
        .collect();
    assert_eq!(
        values,
        [
            ("fast", Some(InputValue::Bool(true))),
            ("tags", Some(InputValue::List(vec!["a".into(), "b".into()]))),
            ("topic", Some(InputValue::Text("login".into()))),
        ]
    );
    assert!(
        inputs
            .iter()
            .all(|input| !input.missing && input.source == INPUT_SOURCE)
    );
}

const DEFINITION_TOML: &str = "schema = 1\n\
name = \"ship\"\n\
description = \"Ship\"\n\
start = \"work\"\n\
\n\
[inputs]\n\
goal = { type = \"text\", from = \"task.goal\" }\n\
\n\
[nodes.work]\n\
kind = \"agent\"\n\
purpose = \"Do the work\"\n\
prompt = \"work.md\"\n\
output = { summary = { type = \"text\" } }\n\
routes = [{ to = \"done\" }]\n\
\n\
[ends.done]\n\
kind = \"success\"\n";

/// A layer directory holding the definition `ship`.
fn layer_with_ship(root: &Path, layer: &str) -> PathBuf {
    let dir = root.join(layer);
    std::fs::create_dir_all(dir.join("ship")).unwrap();
    std::fs::write(dir.join("ship").join("workflow.toml"), DEFINITION_TOML).unwrap();
    dir
}

#[test]
fn the_definition_commit_is_the_project_layers_whichever_layer_the_workflow_is_in() {
    let root = tempfile::tempdir().unwrap();
    let shipped = layer_with_ship(root.path(), "shipped");
    let profile = layer_with_ship(root.path(), "profile");
    let empty_project = root.path().join("empty-project");
    std::fs::create_dir_all(&empty_project).unwrap();
    let project = layer_with_ship(root.path(), "project");
    let commit = "d".repeat(40);
    let layered = |profile: Option<&PathBuf>| LayerDirs {
        shipped: Some(shipped.clone()),
        profile: profile.cloned(),
        project: None,
    };
    // A shipped workflow of a project with a repository: the attempt recorded the project
    // layer's commit, and so does the branch.
    let shipped_request = FanRequest {
        layer: "shipped".to_string(),
        ..request()
    };
    let read = resolve_in(
        layered(None),
        Some((empty_project.clone(), commit.clone())),
        &shipped_request,
    )
    .unwrap();
    assert_eq!(read.commit, commit);
    assert_eq!(read.dir, shipped.join("ship"));
    assert_eq!(read.definition.name, "ship");
    // A profile one too.
    let profile_request = FanRequest {
        layer: "profile".to_string(),
        ..request()
    };
    let read = resolve_in(
        layered(Some(&profile)),
        Some((empty_project, commit.clone())),
        &profile_request,
    )
    .unwrap();
    assert_eq!(
        (read.commit.as_str(), read.dir),
        (commit.as_str(), profile.join("ship"))
    );
    // A project one.
    let read = resolve_in(
        layered(Some(&profile)),
        Some((project.clone(), commit.clone())),
        &request(),
    )
    .unwrap();
    assert_eq!(
        (read.commit.as_str(), read.dir),
        (commit.as_str(), project.join("ship"))
    );
    // No project layer read: no commit.
    let read = resolve_in(layered(None), None, &shipped_request).unwrap();
    assert_eq!(read.commit, "");
    // The workflow resolves in another layer than the request recorded.
    let error = resolve_in(layered(None), Some((project, commit)), &shipped_request)
        .err()
        .unwrap();
    assert_eq!(
        error,
        "the workflow is in the project layer here, not the shipped layer"
    );
}

#[test]
fn kinds_sharing_a_label_give_a_branch_only_the_edits_they_all_give() {
    let set = |name: &str, value: &str| EnvEdit::Set {
        name: name.to_string(),
        value: value.to_string(),
    };
    let path = EnvEdit::PrependPath {
        dirs: vec!["/opt/bin".into()],
    };
    let env = label_env_of([
        (
            "ubuntu-24.04".to_string(),
            vec![
                set("SHARED", "1"),
                set("ONLY_IMPLEMENT", "x"),
                path.clone(),
                set("DIFFERS", "a"),
            ],
        ),
        ("ubuntu-latest".to_string(), vec![set("OTHER", "y")]),
        (
            "ubuntu-24.04".to_string(),
            vec![path.clone(), set("DIFFERS", "b"), set("SHARED", "1")],
        ),
    ]);
    assert_eq!(
        env,
        BTreeMap::from([
            ("ubuntu-24.04".to_string(), vec![set("SHARED", "1"), path]),
            ("ubuntu-latest".to_string(), vec![set("OTHER", "y")]),
        ])
    );
}

fn git() -> Git {
    Git::new("git")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
}

fn run_git(dir: &Path, args: &[&str]) -> String {
    smol::block_on(git().run(dir, args)).unwrap()
}

#[test]
fn a_rerun_of_one_index_and_round_on_one_machine_can_add_its_worktree_again() {
    let root = tempfile::tempdir().unwrap();
    let repository = root.path().join("clone");
    std::fs::create_dir_all(&repository).unwrap();
    run_git(&repository, &["init", "--quiet"]);
    run_git(
        &repository,
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.invalid",
            "commit",
            "--quiet",
            "--allow-empty",
            "-m",
            "one",
        ],
    );
    let head = run_git(&repository, &["rev-parse", "HEAD"]);
    let branch = fan_branch::local_branch("f0123456789abcdef0123", 2, 1);
    let dir = root.path().join("work");
    let add = |dir: &Path| {
        smol::block_on(git().run(
            &repository,
            &[
                "worktree",
                "add",
                "--quiet",
                "-b",
                &branch,
                &dir.join("tree").to_string_lossy(),
                &head,
            ],
        ))
    };
    // Nothing there yet.
    fresh_work_dir(&git(), &repository, &dir, &branch).unwrap();
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
    add(&dir).unwrap();
    std::fs::write(dir.join("records.json"), "{}").unwrap();
    // The same index and round again: the old worktree and branch are in the way.
    assert!(add(&dir).is_err());
    fresh_work_dir(&git(), &repository, &dir, &branch).unwrap();
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
    let local = format!("refs/heads/{branch}");
    assert!(
        smol::block_on(git().run(&repository, &["rev-parse", "--verify", "--quiet", &local]))
            .is_err()
    );
    add(&dir).unwrap();
    assert_eq!(run_git(&dir.join("tree"), &["rev-parse", "HEAD"]), head);
}

fn request() -> FanRequest {
    let items = vec![json!("alpha")];
    FanRequest {
        run: "run-one".to_string(),
        attempt: 1,
        workflow: "ship".to_string(),
        layer: "project".to_string(),
        definition_commit: "d".repeat(40),
        fan: "tests".to_string(),
        node: "run-suite".to_string(),
        head: "a".repeat(40),
        repository: "app".to_string(),
        label: "ubuntu-24.04".to_string(),
        created_at: 1,
        branch_list: bongos_hosted_model::fan::branch_list(&items),
        indexes: vec![bongos_hosted_model::fan::IndexState::Requested; items.len()],
        items,
        inputs: BTreeMap::new(),
        upstream: BTreeMap::new(),
        driver: bongos_hosted_model::note::HostedRun {
            run_id: "4242".to_string(),
            attempt: 1,
            url: "https://example.invalid/runs/4242".to_string(),
        },
        rounds: Vec::new(),
        started_by: String::new(),
        nodes: Vec::new(),
        task: None,
        results: BTreeMap::new(),
        branch: String::new(),
        run_branch: String::new(),
        base_branch: String::new(),
        frozen: BTreeMap::new(),
    }
}
