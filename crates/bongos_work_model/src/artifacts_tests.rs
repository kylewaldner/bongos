//! Artifacts and the shared set (D22). The promise: a human-only artifact's path and description
//! never reach what a chat session is told. Every check searches the serialized context, and
//! first shows that the same search finds a shared artifact.

use std::fs;
use std::path::{Path, PathBuf};

use tempfile::TempDir;

use crate::artifacts::{
    artifact_key, manifest_visibility, merge, note_description, read_task_artifacts,
    session_context, session_context_in_tree, shared_artifacts,
};
use crate::commands::{
    self, Context, NewProject, NewTask, Outcome, artifact_hide, artifact_hide_all, artifact_link,
    artifact_set_entry, artifact_share, artifact_share_all, set_default_visibility,
};
use crate::layout;
use crate::store::{WorkTree, load};
use crate::*;

const SECRET_PATH: &str = "notes/salary-review.md";
const SECRET_DESCRIPTION: &str = "Compensation numbers for the team";
const PUBLIC_PATH: &str = "docs/design.md";
const PUBLIC_DESCRIPTION: &str = "The backfill design";
const WORKTREE: &str = "/repos/invoicing/.bongos-worktrees/backfill";

fn write(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

fn ctx() -> Context {
    Context::new("kyle", "2026-11-08T12:00:00Z".parse().unwrap())
}

fn task_toml(id: &str, goal: &str, edit: impl FnOnce(&mut TaskFile)) -> String {
    let mut file = TaskFile::new(goal, Kind::PrShip);
    file.id = id.to_string();
    edit(&mut file);
    serialize_task(&file).unwrap()
}

/// A project `invoicing` (`g1`) holding the leaf `backfill` (`l1`) with a worktree, a shared and
/// described `docs/design.md`, a described `notes/salary-review.md`, a `chats/` transcript and a
/// `plan.md`. Returns the root and the leaf's directory.
fn seed(temp: &TempDir) -> (PathBuf, PathBuf) {
    let root = temp.path().join("work");
    let project = layout::project_dir(&root, "invoicing");
    write(
        &layout::project_file(&project),
        "schema = 1\ntitle = \"Invoicing\"\n",
    );
    write(
        &layout::task_file(&project),
        &task_toml("g1", "Invoicing", |_| {}),
    );
    let backfill = layout::child_dir(&project, "backfill");
    write(
        &layout::task_file(&backfill),
        &task_toml("l1", "Backfill usage events", |file| {
            file.todos = commands::default_todos(Kind::PrShip);
            file.worktree = Some(WORKTREE.to_string());
        }),
    );
    write(&backfill.join(PUBLIC_PATH), "# design\n");
    write(&backfill.join(SECRET_PATH), "# numbers\n");
    write(&backfill.join("plan.md"), "# plan\n");
    write(&backfill.join("chats/one.md"), "a transcript\n");
    write(
        &layout::artifacts_file(&backfill),
        &format!(
            "schema = 1\n\n[[artifact]]\npath = \"{PUBLIC_PATH}\"\ndescription = \"{PUBLIC_DESCRIPTION}\"\n\n\
             [[artifact]]\npath = \"{SECRET_PATH}\"\ndescription = \"{SECRET_DESCRIPTION}\"\n"
        ),
    );
    (root, backfill)
}

/// Runs `command` on the tree under `root` as loaded now and writes its change.
fn run(root: &Path, command: impl FnOnce(&WorkTree) -> Outcome) -> commands::Change {
    let tree = load(root);
    let change = command(&tree).expect("the command should be accepted");
    commands::apply(root, &change).unwrap();
    change
}

/// The context and the shared list of `dir`, serialized as a chat session would receive them.
fn serialized(dir: &Path) -> String {
    let context = session_context(dir).unwrap();
    let list = shared_artifacts(dir);
    format!(
        "{}\n{}",
        serde_json::to_string(&context).unwrap(),
        serde_json::to_string(&list).unwrap()
    )
}

fn shared_paths(dir: &Path) -> Vec<PathBuf> {
    shared_artifacts(dir)
        .into_iter()
        .map(|artifact| artifact.path)
        .collect()
}

#[test]
fn a_hidden_artifact_never_appears_in_the_shared_list_or_the_session_context() {
    let temp = TempDir::new().unwrap();
    let (root, backfill) = seed(&temp);

    // Before hiding, the search finds both, so a miss below means the artifact is left out.
    let before = serialized(&backfill);
    for needle in [
        SECRET_PATH,
        SECRET_DESCRIPTION,
        PUBLIC_PATH,
        PUBLIC_DESCRIPTION,
    ] {
        assert!(
            before.contains(needle),
            "{needle} should be found in {before}"
        );
    }

    let change = run(&root, |tree| artifact_hide(tree, &ctx(), "l1", SECRET_PATH));
    // Only `artifacts.toml` was written.
    assert_eq!(
        change
            .writes
            .iter()
            .map(|write| write.path())
            .collect::<Vec<_>>(),
        [layout::artifacts_file(&backfill)]
    );

    let after = serialized(&backfill);
    for needle in [PUBLIC_PATH, PUBLIC_DESCRIPTION] {
        assert!(
            after.contains(needle),
            "{needle} should be found in {after}"
        );
    }
    for needle in [SECRET_PATH, SECRET_DESCRIPTION, "salary"] {
        assert!(!after.contains(needle), "{needle} leaked into {after}");
    }
    // The manifest still holds the description, for the human.
    let manifest = read_artifacts(&layout::artifacts_file(&backfill)).unwrap();
    let secret = manifest
        .artifacts
        .iter()
        .find(|artifact| artifact.path == SECRET_PATH)
        .unwrap();
    assert_eq!(secret.visibility, Some(Visibility::HumanOnly));
    assert_eq!(secret.description, SECRET_DESCRIPTION);

    let context = session_context(&backfill).unwrap();
    assert_eq!(context.goal, "Backfill usage events");
    assert_eq!(context.parent_goal.as_deref(), Some("Invoicing"));
    assert_eq!(context.worktree, Some(PathBuf::from(WORKTREE)));
    assert_eq!(context.task_toml, layout::task_file(&backfill));

    // Sharing it again brings it back.
    run(&root, |tree| {
        artifact_share(tree, &ctx(), "l1", SECRET_PATH)
    });
    assert!(serialized(&backfill).contains(SECRET_DESCRIPTION));
}

#[test]
fn a_task_read_by_the_caller_gets_the_context_a_task_toml_on_disk_would() {
    let temp = TempDir::new().unwrap();
    let (_, backfill) = seed(&temp);
    let read = session_context(&backfill).unwrap();
    let file = crate::io::read_task(&layout::task_file(&backfill)).unwrap();
    let given = artifacts::session_context_of(
        &backfill,
        layout::task_file(&backfill),
        &file,
        Some("Invoicing".to_string()),
    );
    assert_eq!(given, read);

    // A task of a new-format project: its files folder holds no `task.toml`, and its file
    // names another path.
    let files = temp.path().join("files/l1");
    fs::create_dir_all(&files).unwrap();
    assert!(session_context(&files).is_err());
    let definition = temp.path().join("definitions/tasks/backfill/task.toml");
    let context = artifacts::session_context_of(&files, definition.clone(), &file, None);
    assert_eq!(context.goal, "Backfill usage events");
    assert_eq!(context.task_toml, definition);
    assert_eq!(context.task_dir, files);
    assert_eq!(context.worktree, Some(PathBuf::from(WORKTREE)));
}

#[test]
fn hide_all_leaves_only_the_goal_and_task_paths() {
    let temp = TempDir::new().unwrap();
    let (root, backfill) = seed(&temp);
    let before = serialized(&backfill);
    assert!(before.contains("plan.md") && before.contains(PUBLIC_PATH));

    run(&root, |tree| artifact_hide_all(tree, &ctx(), "l1"));

    let context = session_context(&backfill).unwrap();
    assert!(context.artifacts.is_empty());
    assert!(shared_artifacts(&backfill).is_empty());
    let expected = serde_json::json!({
        "goal": "Backfill usage events",
        "task_toml": layout::task_file(&backfill),
        "task_dir": backfill,
        "worktree": WORKTREE,
        "parent_goal": "Invoicing",
        "artifacts": [],
        "default_note": null,
    });
    assert_eq!(serde_json::to_value(&context).unwrap(), expected);
    let after = serialized(&backfill);
    for needle in [
        "plan.md",
        "docs",
        "design",
        SECRET_PATH,
        PUBLIC_DESCRIPTION,
        SECRET_DESCRIPTION,
    ] {
        assert!(!after.contains(needle), "{needle} leaked into {after}");
    }
    // A second hide all has nothing to do.
    let tree = load(&root);
    assert!(artifact_hide_all(&tree, &ctx(), "l1").is_err());
}

#[test]
fn share_all_round_trips() {
    let temp = TempDir::new().unwrap();
    let (root, backfill) = seed(&temp);
    let original = shared_artifacts(&backfill);
    assert_eq!(original.len(), 3, "{original:?}");

    run(&root, |tree| artifact_hide_all(tree, &ctx(), "l1"));
    assert!(shared_artifacts(&backfill).is_empty());
    run(&root, |tree| artifact_share_all(tree, &ctx(), "l1"));

    assert_eq!(shared_artifacts(&backfill), original);
    let manifest = read_artifacts(&layout::artifacts_file(&backfill)).unwrap();
    let paths: Vec<&str> = manifest
        .artifacts
        .iter()
        .map(|artifact| artifact.path.as_str())
        .collect();
    assert_eq!(paths, [PUBLIC_PATH, SECRET_PATH, "plan.md"]);
    // `task.toml` was never touched: no history entry.
    let file = read_task(&layout::task_file(&backfill)).unwrap();
    assert!(file.history.is_empty());
}

#[test]
fn a_new_file_takes_the_default_visibility_and_a_gone_file_is_dropped() {
    let temp = TempDir::new().unwrap();
    let (root, backfill) = seed(&temp);
    write(&backfill.join("notes/findings.md"), "found\n");
    fs::remove_file(backfill.join(PUBLIC_PATH)).unwrap();

    let list = read_task_artifacts(&backfill).unwrap();
    let findings = list
        .artifacts
        .iter()
        .find(|artifact| artifact.path == "notes/findings.md")
        .unwrap();
    assert_eq!(findings.visibility, Some(Visibility::Shared));
    assert_eq!(findings.description, "");
    assert!(
        list.artifacts
            .iter()
            .all(|artifact| artifact.path != PUBLIC_PATH)
    );
    assert!(shared_paths(&backfill).contains(&backfill.join("notes/findings.md")));

    // The next write adds the new file to the manifest and drops the gone one.
    run(&root, |tree| artifact_hide(tree, &ctx(), "l1", "plan.md"));
    let manifest = read_artifacts(&layout::artifacts_file(&backfill)).unwrap();
    let paths: Vec<&str> = manifest
        .artifacts
        .iter()
        .map(|artifact| artifact.path.as_str())
        .collect();
    assert_eq!(paths, ["notes/findings.md", SECRET_PATH, "plan.md"]);

    // Reserved files never count.
    assert!(
        manifest
            .artifacts
            .iter()
            .all(|artifact| !artifact.path.starts_with("chats") && artifact.path != "task.toml")
    );
}

#[test]
fn a_human_only_default_hides_files_an_agent_adds() {
    let temp = TempDir::new().unwrap();
    let (root, backfill) = seed(&temp);
    // A write pins the visibility of every file in the manifest.
    run(&root, |tree| artifact_hide(tree, &ctx(), "l1", "plan.md"));
    let change = run(&root, |tree| {
        set_default_visibility(tree, &ctx(), "l1", Visibility::HumanOnly)
    });
    assert_eq!(change.entry.event, "default visibility set");
    assert_eq!(
        read_task(&layout::task_file(&backfill))
            .unwrap()
            .default_visibility,
        Visibility::HumanOnly
    );

    // An agent writes a file; it is hidden without anyone touching the manifest.
    write(&backfill.join("notes/agent-scratch.md"), "secret scratch\n");
    let context = serialized(&backfill);
    assert!(context.contains(PUBLIC_PATH), "{context}");
    assert!(!context.contains("agent-scratch"), "{context}");
    // Files the manifest lists with a visibility keep it.
    assert!(context.contains(SECRET_PATH), "{context}");

    let tree = load(&root);
    assert!(set_default_visibility(&tree, &ctx(), "l1", Visibility::HumanOnly).is_err());
}

#[test]
fn a_hidden_file_with_a_backslash_in_its_name_stays_hidden() {
    let temp = TempDir::new().unwrap();
    let (root, backfill) = seed(&temp);
    // One file name holding a backslash, not `payroll/secret.md`.
    let name = "notes/payroll\\secret.md";
    write(&backfill.join(name), "numbers\n");
    assert!(serialized(&backfill).contains("secret.md"));

    run(&root, |tree| artifact_hide(tree, &ctx(), "l1", name));
    let after = serialized(&backfill);
    assert!(after.contains(PUBLIC_PATH), "{after}");
    for needle in ["secret.md", "payroll"] {
        assert!(!after.contains(needle), "{needle} leaked into {after}");
    }
    let manifest = read_artifacts(&layout::artifacts_file(&backfill)).unwrap();
    assert!(manifest.artifacts.iter().any(
        |artifact| artifact.path == name && artifact.visibility == Some(Visibility::HumanOnly)
    ));
}

#[test]
fn an_entry_without_a_visibility_follows_the_default() {
    let temp = TempDir::new().unwrap();
    let (root, backfill) = seed(&temp);
    // No visibility, and a misspelled key that is kept but means nothing.
    write(
        &layout::artifacts_file(&backfill),
        &format!(
            "schema = 1\n\n[[artifact]]\npath = \"{PUBLIC_PATH}\"\ndescription = \"{PUBLIC_DESCRIPTION}\"\n\n\
             [[artifact]]\npath = \"{SECRET_PATH}\"\ndescription = \"{SECRET_DESCRIPTION}\"\n\
             visiblity = \"shared\"\n"
        ),
    );
    // Under the shared default both are told, so the search below would find them.
    let shared = serialized(&backfill);
    for needle in [
        PUBLIC_PATH,
        PUBLIC_DESCRIPTION,
        SECRET_PATH,
        SECRET_DESCRIPTION,
    ] {
        assert!(
            shared.contains(needle),
            "{needle} should be found in {shared}"
        );
    }

    run(&root, |tree| {
        set_default_visibility(tree, &ctx(), "l1", Visibility::HumanOnly)
    });
    let hidden = serialized(&backfill);
    for needle in [
        PUBLIC_PATH,
        PUBLIC_DESCRIPTION,
        SECRET_PATH,
        SECRET_DESCRIPTION,
    ] {
        assert!(!hidden.contains(needle), "{needle} leaked into {hidden}");
    }
    // A write pins the resolved visibility and keeps the unknown key.
    run(&root, |tree| artifact_share(tree, &ctx(), "l1", "plan.md"));
    let manifest = read_artifacts(&layout::artifacts_file(&backfill)).unwrap();
    let secret = manifest
        .artifacts
        .iter()
        .find(|artifact| artifact.path == SECRET_PATH)
        .unwrap();
    assert_eq!(secret.visibility, Some(Visibility::HumanOnly));
    assert!(secret.extra.contains_key("visiblity"));
    assert!(!serialized(&backfill).contains(SECRET_PATH));
}

#[test]
fn a_manifest_that_does_not_parse_shares_nothing() {
    let temp = TempDir::new().unwrap();
    let (_, backfill) = seed(&temp);
    write(
        &layout::artifacts_file(&backfill),
        "schema = 1\n[[artifact]\npath = \"docs/design.md\"\n",
    );
    assert!(shared_artifacts(&backfill).is_empty());
    let context = serialized(&backfill);
    assert!(!context.contains("design") && !context.contains("salary"));
}

#[test]
fn a_users_own_git_directory_is_never_an_artifact() {
    let temp = TempDir::new().unwrap();
    let (_root, backfill) = seed(&temp);
    write(&backfill.join(".git/HEAD"), "ref: refs/heads/main\n");
    write(&backfill.join(".git/config"), "[core]\n");
    let file = read_task_artifacts(&backfill).unwrap();
    assert!(file.artifacts.iter().all(|a| !a.path.starts_with(".git")));
    assert!(shared_paths(&backfill).iter().all(|p| {
        p.strip_prefix(&backfill)
            .unwrap_or(p)
            .components()
            .all(|c| c.as_os_str() != ".git")
    }));
}

#[test]
fn every_new_task_and_project_gets_a_shared_prompts_file() {
    let temp = TempDir::new().unwrap();
    let (root, backfill) = seed(&temp);
    let child = run(&root, |tree| {
        commands::new_child(
            tree,
            &ctx(),
            "g1",
            NewTask {
                goal: "Proration".to_string(),
                ..NewTask::default()
            },
        )
    });
    assert!(layout::prompts_file(&child.dir).is_file());
    let project = run(&root, |tree| {
        commands::project_new(
            tree,
            &ctx(),
            NewProject {
                title: "Payments".to_string(),
                repositories: Vec::new(),
            },
        )
    });
    assert!(layout::prompts_file(&project.dir).is_file());
    assert_eq!(
        shared_paths(&project.dir),
        [layout::prompts_file(&project.dir)]
    );

    // An edit of an existing task creates none, and a split child under a human-only default
    // still shares its prompts.
    run(&root, |tree| commands::todo_skip(tree, &ctx(), "l1", None));
    assert!(!layout::prompts_file(&backfill).exists());
    run(&root, |tree| {
        set_default_visibility(tree, &ctx(), "l1", Visibility::HumanOnly)
    });
    let split = run(&root, |tree| {
        commands::split(tree, &ctx(), "l1", Some("Part one"))
    });
    let split_child = split
        .writes
        .iter()
        .find_map(|write| match write {
            commands::Write::Task { dir, file } if file.goal == "Part one" => Some(dir.clone()),
            _ => None,
        })
        .unwrap();
    assert_eq!(
        shared_paths(&split_child),
        [layout::prompts_file(&split_child)]
    );
}

#[test]
fn a_link_is_an_artifact_file() {
    let temp = TempDir::new().unwrap();
    let (root, backfill) = seed(&temp);
    let change = run(&root, |tree| {
        artifact_link(
            tree,
            &ctx(),
            "l1",
            "https://notion.so/acme/Spec-123",
            "Billing spec",
        )
    });
    let path = backfill.join("billing-spec.link.toml");
    assert_eq!(change.writes[0].path(), path);
    let link = read_link(&path).unwrap();
    assert_eq!(link.url, "https://notion.so/acme/Spec-123");
    assert_eq!(link.title, "Billing spec");
    assert!(shared_paths(&backfill).contains(&path));

    // A second link with the same title gets its own file.
    let second = run(&root, |tree| {
        artifact_link(tree, &ctx(), "l1", "https://example.com", "Billing spec")
    });
    assert_eq!(
        second.writes[0].path(),
        backfill.join("billing-spec-2.link.toml")
    );
    let tree = load(&root);
    assert!(artifact_link(&tree, &ctx(), "l1", " ", "x").is_err());
}

#[test]
fn merge_keeps_the_strictest_duplicate_and_normalizes_paths() {
    let manifest = parse_artifacts(
        "schema = 1\n\
         [[artifact]]\npath = \"./notes//a.md\"\ndescription = \"first\"\n\
         [[artifact]]\npath = \"notes/a.md\"\nvisibility = \"human-only\"\n\
         [[artifact]]\npath = \"gone.md\"\n",
    )
    .unwrap();
    let merged = merge(
        &["notes/a.md".to_string(), "prompts.txt".to_string()],
        Some(&manifest),
        Visibility::HumanOnly,
    );
    assert_eq!(merged.artifacts.len(), 2);
    assert_eq!(merged.artifacts[0].path, "notes/a.md");
    assert_eq!(merged.artifacts[0].description, "first");
    assert_eq!(merged.artifacts[0].visibility, Some(Visibility::HumanOnly));
    assert_eq!(merged.artifacts[1].visibility, Some(Visibility::Shared));
}

#[test]
fn manifest_visibility_resolves_a_path_as_merge_does() {
    let manifest = parse_artifacts(
        "schema = 1\n\
         [[artifact]]\npath = \"notes/a.md\"\nvisibility = \"shared\"\n\
         [[artifact]]\npath = \"./notes//a.md\"\nvisibility = \"human-only\"\n\
         [[artifact]]\npath = \"./notes/b.md\"\nvisibility = \"shared\"\n\
         [[artifact]]\npath = \"notes/c.md\"\n",
    )
    .unwrap();
    let of = |path: &str, default| manifest_visibility(Some(&manifest), path, default);
    for path in ["notes/a.md", "./notes/a.md", "notes//a.md"] {
        assert_eq!(
            of(path, Visibility::Shared),
            Visibility::HumanOnly,
            "{path}"
        );
    }
    assert_eq!(of("notes/b.md", Visibility::HumanOnly), Visibility::Shared);
    assert_eq!(
        of("notes/c.md", Visibility::HumanOnly),
        Visibility::HumanOnly
    );
    assert_eq!(of("notes/d.md", Visibility::Shared), Visibility::Shared);
    assert_eq!(
        manifest_visibility(None, "prompts.txt", Visibility::HumanOnly),
        Visibility::Shared
    );
}

#[test]
fn the_project_context_names_the_project_its_documents_and_shared_files_and_no_task() {
    let temp = TempDir::new().unwrap();
    let (root, backfill) = seed(&temp);
    let tree = load(&root);
    let project = &tree.projects[0];
    let files = temp.path().join("files").join("g1");
    write(&files.join("roadmap.md"), "# roadmap\n");
    write(&files.join("budget.md"), "# budget\n");
    write(
        &layout::artifacts_file(&files),
        "schema = 1\n\n[[artifact]]\npath = \"roadmap.md\"\ndescription = \"The roadmap\"\n\
         visibility = \"shared\"\n\n[[artifact]]\npath = \"budget.md\"\n\
         description = \"The budget\"\nvisibility = \"human-only\"\n",
    );
    let definitions = temp.path().join("snapshot").join("definitions");

    let context = artifacts::project_session_context(project, &files, &definitions).unwrap();
    assert_eq!(context.name, "Invoicing");
    assert_eq!(context.goal, "Invoicing");
    assert_eq!(context.documents, definitions.join("documents"));
    assert_eq!(context.files_dir, files);
    assert_eq!(context.definitions, definitions);
    assert_eq!(
        context.artifacts,
        vec![SharedArtifact {
            path: files.join("roadmap.md"),
            description: "The roadmap".to_string(),
        }]
    );
    // No task's path or file is in what the agent is told, and no human-only file.
    let text = serde_json::to_string(&context).unwrap();
    for needle in [
        backfill.to_string_lossy().into_owned(),
        layout::task_file(&project.task.dir)
            .to_string_lossy()
            .into_owned(),
        WORKTREE.to_string(),
        "budget.md".to_string(),
    ] {
        assert!(!text.contains(&needle), "{needle} is in {text}");
    }
}

fn list_keys(dir: &Path) -> Vec<String> {
    read_task_artifacts(dir)
        .unwrap()
        .artifacts
        .into_iter()
        .map(|artifact| artifact.path)
        .collect()
}

fn manifest_for(dir: &Path, entries: &[(&str, &str)]) {
    let mut text = String::from("schema = 1\n");
    for (path, visibility) in entries {
        text.push_str(&format!(
            "\n[[artifact]]\npath = \"{path}\"\nvisibility = \"{visibility}\"\n"
        ));
    }
    write(&layout::artifacts_file(dir), &text);
}

#[test]
fn a_trashed_human_only_note_is_in_no_artifact_list() {
    let temp = TempDir::new().unwrap();
    let (_, backfill) = seed(&temp);
    write(&backfill.join("notes/.trash/gone.md"), "# gone\n");
    manifest_for(&backfill, &[("notes/.trash/gone.md", "human-only")]);
    assert!(
        !list_keys(&backfill)
            .iter()
            .any(|key| key.contains(".trash"))
    );
    assert!(!serialized(&backfill).contains("gone.md"));
}

#[test]
fn a_trashed_shared_note_is_in_no_artifact_list() {
    let temp = TempDir::new().unwrap();
    let (_, backfill) = seed(&temp);
    write(&backfill.join("notes/.trash/gone.md"), "# gone\n");
    manifest_for(&backfill, &[("notes/.trash/gone.md", "shared")]);
    assert!(
        !list_keys(&backfill)
            .iter()
            .any(|key| key.contains(".trash"))
    );
    assert!(!serialized(&backfill).contains("gone.md"));
}

#[test]
fn the_notes_manifest_and_sidecars_are_not_artifacts() {
    let temp = TempDir::new().unwrap();
    let (_, backfill) = seed(&temp);
    write(&backfill.join("notes/.notes.toml"), "schema = 1\n");
    write(&backfill.join("notes/.plan.md.notion.toml"), "id = \"x\"\n");
    write(&backfill.join("notes/plan.md"), "# plan\n");
    let keys = list_keys(&backfill);
    assert!(keys.contains(&"notes/plan.md".to_string()), "{keys:?}");
    assert!(!keys.iter().any(|key| key.contains("/.")), "{keys:?}");
    for private in ["notes/.notes.toml", "notes/.plan.md.notion.toml"] {
        assert_eq!(artifact_key(Path::new(private)), None, "{private}");
    }
}

#[test]
fn set_entry_keeps_an_entry_for_a_file_not_on_disk_yet() {
    let temp = TempDir::new().unwrap();
    let (root, backfill) = seed(&temp);
    run(&root, |tree| {
        artifact_set_entry(
            tree,
            &ctx(),
            "l1",
            "notes/later.md",
            Visibility::Shared,
            "Written later",
        )
    });
    let raw = read_artifacts(&layout::artifacts_file(&backfill)).unwrap();
    let entry = raw
        .artifacts
        .iter()
        .find(|entry| entry.path == "notes/later.md")
        .expect("the entry is in the raw manifest");
    assert_eq!(entry.visibility, Some(Visibility::Shared));
    assert_eq!(entry.description, "Written later");
    // The entries already there are kept, and the list has no file that is not on disk.
    assert!(raw.artifacts.iter().any(|entry| entry.path == SECRET_PATH));
    assert!(!list_keys(&backfill).contains(&"notes/later.md".to_string()));
    // A second call edits the entry instead of adding one.
    run(&root, |tree| {
        artifact_set_entry(
            tree,
            &ctx(),
            "l1",
            "./notes/later.md",
            Visibility::HumanOnly,
            "",
        )
    });
    let raw = read_artifacts(&layout::artifacts_file(&backfill)).unwrap();
    let entries: Vec<_> = raw
        .artifacts
        .iter()
        .filter(|entry| entry.path == "notes/later.md")
        .collect();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].visibility, Some(Visibility::HumanOnly));
    // A key that can never be an artifact is refused.
    let tree = load(&root);
    for key in ["notes/.trash/x.md", "notes/.notes.toml", "../x.md", ""] {
        assert!(
            artifact_set_entry(&tree, &ctx(), "l1", key, Visibility::Shared, "").is_err(),
            "{key}"
        );
    }
}

#[test]
fn a_file_that_appears_later_takes_the_entrys_visibility() {
    let temp = TempDir::new().unwrap();
    let (root, backfill) = seed(&temp);
    run(&root, |tree| {
        artifact_set_entry(
            tree,
            &ctx(),
            "l1",
            "notes/later.md",
            Visibility::Shared,
            "Later",
        )
    });
    assert!(!shared_paths(&backfill).contains(&backfill.join("notes/later.md")));
    write(&backfill.join("notes/later.md"), "# Later note\n");
    let shared = shared_artifacts(&backfill);
    let later = shared
        .iter()
        .find(|artifact| artifact.path == backfill.join("notes/later.md"))
        .expect("the new file is shared");
    assert_eq!(later.description, "Later");
}

#[test]
fn a_shared_note_without_a_description_gets_its_title() {
    let temp = TempDir::new().unwrap();
    let (root, backfill) = seed(&temp);
    write(
        &backfill.join("notes/headed.md"),
        "intro\n\n### The  Title ###\nbody\n",
    );
    write(&backfill.join("notes/bare.md"), "no heading here\n");
    write(&backfill.join("notes/described.md"), "# Ignored\n");
    for (key, description) in [
        ("notes/headed.md", ""),
        ("notes/bare.md", ""),
        ("notes/described.md", "Mine"),
    ] {
        run(&root, |tree| {
            artifact_set_entry(tree, &ctx(), "l1", key, Visibility::Shared, description)
        });
    }
    let description_of = |name: &str| {
        shared_artifacts(&backfill)
            .into_iter()
            .find(|artifact| artifact.path == backfill.join(name))
            .map(|artifact| artifact.description)
    };
    assert_eq!(
        description_of("notes/headed.md").as_deref(),
        Some("The  Title")
    );
    assert_eq!(description_of("notes/bare.md").as_deref(), Some("bare"));
    assert_eq!(
        description_of("notes/described.md").as_deref(),
        Some("Mine")
    );
    // A note that cannot be read has an empty description, not an error.
    assert_eq!(note_description(&backfill.join("notes/missing.md")), "");
    // The title is computed on read and never written.
    let raw = read_artifacts(&layout::artifacts_file(&backfill)).unwrap();
    let written = raw
        .artifacts
        .iter()
        .find(|entry| entry.path == "notes/headed.md")
        .unwrap();
    assert_eq!(written.description, "");
}

#[test]
fn a_shared_default_note_is_in_the_context_and_a_human_only_one_is_not() {
    let temp = TempDir::new().unwrap();
    let (root, backfill) = seed(&temp);
    assert_eq!(session_context(&backfill).unwrap().default_note, None);
    write(
        &backfill.join("notes/.notes.toml"),
        "schema = 1\ndefault = \"main.md\"\n",
    );
    write(&backfill.join("notes/main.md"), "# Main\n");
    run(&root, |tree| {
        artifact_set_entry(tree, &ctx(), "l1", "notes/main.md", Visibility::Shared, "")
    });
    assert_eq!(
        session_context(&backfill).unwrap().default_note,
        Some(backfill.join("notes/main.md"))
    );
    run(&root, |tree| {
        artifact_set_entry(
            tree,
            &ctx(),
            "l1",
            "notes/main.md",
            Visibility::HumanOnly,
            "",
        )
    });
    let context = session_context(&backfill).unwrap();
    assert_eq!(context.default_note, None);
    assert!(!serialized(&backfill).contains("main.md"));
}

#[test]
fn a_broken_notes_manifest_gives_no_default_note() {
    let temp = TempDir::new().unwrap();
    let (root, backfill) = seed(&temp);
    write(&backfill.join("notes/task.md"), "# Task\n");
    run(&root, |tree| {
        artifact_set_entry(tree, &ctx(), "l1", "notes/task.md", Visibility::Shared, "")
    });
    assert_eq!(
        session_context(&backfill).unwrap().default_note,
        Some(backfill.join("notes/task.md"))
    );
    write(&backfill.join("notes/.notes.toml"), "default = [\n");
    assert_eq!(session_context(&backfill).unwrap().default_note, None);
}

/// A task of a new-format project has its definition in the repository, so its files folder holds
/// no `task.toml`; its context comes from the tree and still leaves out a hidden note.
#[test]
fn a_new_format_task_gets_its_context_from_the_tree_without_a_task_toml() {
    let temp = TempDir::new().unwrap();
    let (root, backfill) = seed(&temp);
    write(&backfill.join("notes/open.md"), "# Open\n");
    write(&backfill.join("notes/secret.md"), "# Secret\n");
    run(&root, |tree| {
        artifact_set_entry(tree, &ctx(), "l1", "notes/open.md", Visibility::Shared, "")
    });
    run(&root, |tree| {
        artifact_set_entry(
            tree,
            &ctx(),
            "l1",
            "notes/secret.md",
            Visibility::HumanOnly,
            "",
        )
    });
    let mut tree = load(&root);
    let leaf = &mut tree.projects[0].task.children[0];
    leaf.definition = Some(PathBuf::from("backfill"));
    fs::remove_file(layout::task_file(&backfill)).unwrap();

    assert!(session_context(&backfill).is_err());
    assert!(session_context_in_tree(&tree, "nope").is_none());
    let context = session_context_in_tree(&tree, "l1").unwrap();
    assert_eq!(context.goal, "Backfill usage events");
    assert_eq!(context.parent_goal.as_deref(), Some("Invoicing"));
    assert_eq!(context.task_dir, backfill);
    let text = serde_json::to_string(&context).unwrap();
    assert!(text.contains("open.md"), "{text}");
    assert!(!text.contains("secret.md"), "{text}");
}
