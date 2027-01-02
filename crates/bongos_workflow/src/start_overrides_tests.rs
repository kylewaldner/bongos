//! Tests of the per-run overrides of a start (pass limits that only lower a route's bound, tiers
//! that replace a node's tier) and of a run in an existing directory.

use super::*;
use crate::lifecycle::project_work_dir;
use bongos_workflow_model::definition::Target;
use bongos_workflow_model::{NodeTier, PassLimit, RunTreeRecord};

/// `work` hands to `check`, which sends the run back to `work` up to three times.
const LOOPED: &str = r#"
schema = 1
name = "looped"
start = "work"

[nodes.work]
kind = "agent"
prompt = "work.md"
tier = "standard"
output = { summary = { type = "text" } }
routes = [{ to = "check" }]

[nodes.check]
kind = "agent"
prompt = "work.md"
tier = "light"
output = { verdict = { type = "choice", values = ["pass", "fail"] } }
routes = [
  { when = { verdict = "pass" }, to = "done" },
  { when = { verdict = "fail" }, to = "work", max_passes = 3, on_bound = "stuck" },
]

[ends.done]
kind = "success"

[ends.stuck]
kind = "failure"
reason = "never passed"
"#;

fn limit(from: &str, to: &str, max: u32) -> PassLimit {
    PassLimit {
        from: from.to_string(),
        to: to.to_string(),
        max,
    }
}

fn tier(node: &str, tier: &str) -> NodeTier {
    NodeTier {
        node: node.to_string(),
        tier: tier.to_string(),
    }
}

fn looped_world() -> World {
    let world = World::new();
    write_definition(world.profile(), "looped", LOOPED);
    world
}

/// The bound of the route from `check` back to `work` in the definition the run holds.
fn effective_bound(lifecycle: &Lifecycle<FakeRunner>, run: &str) -> Option<u32> {
    let definition = lifecycle.runtime().definition(run).unwrap();
    let route = definition
        .node("check")
        .unwrap()
        .routes
        .iter()
        .find(|route| route.to == Some(Target::One("work".to_string())))
        .unwrap();
    route.max_passes
}

fn tier_of(lifecycle: &Lifecycle<FakeRunner>, run: &str, node: &str) -> Option<String> {
    let definition = lifecycle.runtime().definition(run).unwrap();
    definition
        .node(node)
        .unwrap()
        .tier
        .as_ref()
        .map(|tier| tier.value.clone())
}

#[test]
fn a_pass_limit_above_the_declared_bound_leaves_the_declared_bound() {
    let world = looped_world();
    let mut lifecycle = world.lifecycle();
    let run = world
        .start(
            &mut lifecycle,
            StartRequest {
                pass_limits: vec![limit("check", "work", 10)],
                ..project_request("looped")
            },
        )
        .unwrap();
    assert_eq!(effective_bound(&lifecycle, &run), Some(3));
    assert_eq!(
        lifecycle.record(&run).unwrap().pass_limits,
        vec![limit("check", "work", 10)]
    );
}

#[test]
fn a_pass_limit_below_the_declared_bound_lowers_it_and_survives_a_relaunch() {
    let world = looped_world();
    let mut lifecycle = world.lifecycle();
    let run = world
        .start(
            &mut lifecycle,
            StartRequest {
                pass_limits: vec![limit("check", "work", 1)],
                ..project_request("looped")
            },
        )
        .unwrap();
    assert_eq!(effective_bound(&lifecycle, &run), Some(1));

    let mut relaunched = world.lifecycle();
    relaunched.load_runs(&world.tree).unwrap();
    assert_eq!(effective_bound(&relaunched, &run), Some(1));
}

#[test]
fn a_pass_limit_naming_a_route_the_workflow_does_not_have_refuses_the_start() {
    let world = looped_world();
    let mut lifecycle = world.lifecycle();
    for missing in [limit("work", "done", 1), limit("nothing", "work", 1)] {
        let refusal = world
            .start(
                &mut lifecycle,
                StartRequest {
                    pass_limits: vec![limit("check", "work", 1), missing.clone()],
                    ..project_request("looped")
                },
            )
            .unwrap_err();
        assert_eq!(refusal.kind, RefusalKind::BadRequest, "{refusal}");
        assert!(
            refusal.to_string().contains(&missing.from)
                && refusal.to_string().contains(&missing.to),
            "{refusal}"
        );
    }
    assert!(lifecycle.all_runs().is_empty(), "nothing started");
}

#[test]
fn a_node_tier_replaces_the_declared_tier_and_is_recorded() {
    let world = looped_world();
    let mut lifecycle = world.lifecycle();
    let run = world
        .start(
            &mut lifecycle,
            StartRequest {
                node_tiers: vec![tier("check", "standard")],
                ..project_request("looped")
            },
        )
        .unwrap();
    assert_eq!(
        tier_of(&lifecycle, &run, "check").as_deref(),
        Some("standard")
    );
    assert_eq!(
        tier_of(&lifecycle, &run, "work").as_deref(),
        Some("standard")
    );
    let text = fs::read_to_string(lifecycle.run_dir(&run).unwrap().join("run.toml")).unwrap();
    let record = RunToml::parse(&text).unwrap();
    assert_eq!(record.node_tiers, vec![tier("check", "standard")]);
    assert!(text.contains("standard"), "{text}");

    let mut relaunched = world.lifecycle();
    relaunched.load_runs(&world.tree).unwrap();
    assert_eq!(
        tier_of(&relaunched, &run, "check").as_deref(),
        Some("standard")
    );

    let refusal = world
        .start(
            &mut lifecycle,
            StartRequest {
                node_tiers: vec![tier("nothing", "light")],
                ..project_request("looped")
            },
        )
        .unwrap_err();
    assert_eq!(refusal.kind, RefusalKind::BadRequest, "{refusal}");
    assert_eq!(
        lifecycle.all_runs().len(),
        1,
        "the refused start made no run"
    );
}

#[test]
fn a_run_in_an_existing_directory_works_there_and_makes_no_branch() {
    let world = World::new();
    let mut lifecycle = world.lifecycle();
    let path = world.root.join("copy");
    fs::create_dir_all(&path).unwrap();
    let run = world
        .start(
            &mut lifecycle,
            StartRequest {
                tree: RunTree::Existing { path: path.clone() },
                ..project_request("single")
            },
        )
        .unwrap();
    let binding = lifecycle.binding(&run).unwrap();
    assert_eq!(binding.worktree.path, path);
    assert_eq!(binding.worktree.branch, "");
    assert!(!binding.setup.snapshot, "the run may write the directory");
    assert!(!binding.setup.work_dir);
    assert_eq!(
        binding.worktree.run_dir,
        project_work_dir(&world.tree.projects[0].task.dir, &run)
    );
    assert!(
        !world.root.join("runs").exists(),
        "no run worktree was made"
    );
    assert_eq!(
        lifecycle.record(&run).unwrap().tree,
        Some(RunTreeRecord::Existing { path: path.clone() })
    );
    assert_eq!(lifecycle.project_end(&run).unwrap().merge, None);

    let mut relaunched = world.lifecycle();
    relaunched.load_runs(&world.tree).unwrap();
    assert_eq!(relaunched.binding(&run).unwrap(), binding);

    let outcome = lifecycle.clear_finished();
    assert!(
        outcome.cleared.is_empty() && outcome.failed.is_empty(),
        "the run is not finished"
    );
    assert!(path.is_dir(), "the directory is the caller's");

    let mut fresh = world.lifecycle();
    for refused in [
        StartRequest {
            tree: RunTree::Existing {
                path: world.root.join("missing"),
            },
            ..project_request("single")
        },
        StartRequest {
            tree: RunTree::Existing { path },
            ..with_workflow("single")
        },
    ] {
        let refusal = world.start(&mut fresh, refused).unwrap_err();
        assert!(
            matches!(
                refusal.kind,
                RefusalKind::BadRequest | RefusalKind::Unsupported
            ),
            "{refusal}"
        );
    }
    assert!(fresh.all_runs().is_empty());
}

fn seeded(path: &Path, files: &[(&str, &str)]) -> StartRequest {
    StartRequest {
        tree: RunTree::Existing {
            path: path.to_path_buf(),
        },
        seed_files: files
            .iter()
            .map(|(name, text)| (name.to_string(), text.to_string()))
            .collect(),
        ..project_request("single")
    }
}

fn git(dir: &Path, args: &[&str]) -> String {
    bongos_test_support::git::Isolation::new().git_in(dir, args)
}

#[test]
fn seed_files_written_and_ignored() {
    let world = World::new();
    let mut lifecycle = world.lifecycle();
    let path = world.root.join("seeded");
    fs::create_dir_all(&path).unwrap();
    git(&path, &["init", "-q", "-b", "main"]);
    let run = world
        .start(
            &mut lifecycle,
            seeded(&path, &[("failure.md", "it broke\n"), ("logs/a.txt", "a")]),
        )
        .unwrap();
    // The run has started but no node has: the files are already there.
    assert!(lifecycle.runtime().events(&run).is_some());
    let root = path.join(".bongos-heal");
    assert_eq!(
        fs::read_to_string(root.join("failure.md")).unwrap(),
        "it broke\n"
    );
    assert_eq!(fs::read_to_string(root.join("logs/a.txt")).unwrap(), "a");
    assert_eq!(fs::read_to_string(root.join(".gitignore")).unwrap(), "*\n");
    assert_eq!(
        git(&path, &["status", "--porcelain", "--untracked-files=all"]),
        ""
    );
}

#[test]
fn no_seed_files_writes_nothing() {
    let world = World::new();
    let mut lifecycle = world.lifecycle();
    let path = world.root.join("plain");
    fs::create_dir_all(&path).unwrap();
    world.start(&mut lifecycle, seeded(&path, &[])).unwrap();
    assert!(!path.join(".bongos-heal").exists());
}

#[test]
fn seed_files_with_a_path_outside_the_directory_are_refused() {
    let world = World::new();
    let mut lifecycle = world.lifecycle();
    let path = world.root.join("escape");
    fs::create_dir_all(&path).unwrap();
    for bad in ["../x", "a/../../x", "/abs", "", "./a", ".gitignore"] {
        let refusal = world
            .start(&mut lifecycle, seeded(&path, &[(bad, "x")]))
            .unwrap_err();
        assert_eq!(refusal.kind, RefusalKind::BadRequest, "{bad}: {refusal}");
    }
    assert!(!path.join(".bongos-heal").exists());
    assert!(!world.root.join("x").exists());
}
