use std::fs;
use std::path::Path;

use bongos_mcp_model::{Dispatch, DispatchFlags, Scope, SessionIdentity, SessionKind, dispatch};
use bongos_work_model::layout;
use bongos_work_model::store::{WorkTree, load};
use serde_json::{Value, json};
use tempfile::TempDir;

use super::{ToolContext, all, reply};

fn write(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

fn task_toml(id: &str, goal: &str, status: &str, extra: &str) -> String {
    format!(
        "schema = 1\nid = \"{id}\"\ngoal = \"{goal}\"\nkind = \"pr-ship\"\nstatus = \"{status}\"\n\
         created = 2026-11-08T10:00:00Z\n{extra}"
    )
}

fn add_project(root: &Path, slug: &str, id: &str, archived: bool, top: &str) -> std::path::PathBuf {
    let dir = layout::project_dir(root, slug);
    write(
        &layout::project_file(&dir),
        &format!("schema = 1\nid = \"{id}\"\ntitle = \"{slug} title\"\narchived = {archived}\n"),
    );
    write(&layout::task_file(&dir), &task_toml(top, slug, "open", ""));
    dir
}

/// Project `proj-a` with tasks t-1 (notes, a PR, a branch), t-2 (after t-1) and t-3 (done), and
/// the archived project `proj-b` with t-9.
fn fixture() -> (TempDir, WorkTree) {
    let temp = TempDir::new().unwrap();
    let root = temp.path();
    let a = add_project(root, "alpha", "proj-a", false, "g-a");
    let t1 = layout::child_dir(&a, "backfill");
    write(
        &layout::task_file(&t1),
        &task_toml(
            "t-1",
            "Backfill",
            "open",
            "branch = \"feature/backfill\"\nworktree = \"/w/backfill\"\n\
             [result]\nkind = \"pr\"\nurl = \"https://example.test/pr/1\"\n",
        ),
    );
    write(&t1.join("notes/plan.md"), "intro\n# Backfill plan\n");
    write(&t1.join("notes/sub/deep.md"), "no heading here\n");
    write(&t1.join("notes/.trash/gone.md"), "# Deleted\n");
    let t2 = layout::child_dir(&a, "review");
    write(
        &layout::task_file(&t2),
        &task_toml(
            "t-2",
            "Review it",
            "open",
            "after = [{ task = \"backfill\", unblock = \"merged\" }]\n",
        ),
    );
    let t3 = layout::child_dir(&a, "shipped");
    write(
        &layout::task_file(&t3),
        &task_toml("t-3", "Shipped", "done", ""),
    );
    let b = add_project(root, "beta", "proj-b", true, "g-b");
    let t9 = layout::child_dir(&b, "old");
    write(
        &layout::task_file(&t9),
        &task_toml("t-9", "Old", "open", ""),
    );
    let tree = load(root);
    (temp, tree)
}

fn identity(kind: SessionKind, project: Option<&str>, task: Option<&str>) -> SessionIdentity {
    SessionIdentity {
        id: "s".into(),
        kind,
        project: project.map(Into::into),
        task: task.map(Into::into),
        label: "test".into(),
    }
}

fn chat(project: Option<&str>, task: Option<&str>) -> SessionIdentity {
    identity(
        SessionKind::Chat {
            chat_id: "c".into(),
        },
        project,
        task,
    )
}

fn step(scope: Scope, project: Option<&str>, task: Option<&str>) -> SessionIdentity {
    identity(
        SessionKind::Step {
            run: "r".into(),
            node: "n".into(),
            workflow: "w".into(),
            scope,
            own_subtree_edits: false,
        },
        project,
        task,
    )
}

fn ids(output: &Value) -> Vec<String> {
    output["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|task| task["id"].as_str().unwrap().to_string())
        .collect()
}

fn list(tree: &WorkTree, who: &SessionIdentity, input: Value) -> Value {
    let context = ToolContext {
        tree,
        identity: who,
    };
    super::tasks_read::list_tasks(&context, &input).unwrap()
}

fn get(tree: &WorkTree, who: &SessionIdentity) -> Result<Value, String> {
    let context = ToolContext {
        tree,
        identity: who,
    };
    super::tasks_read::get_context(&context, &json!({}))
}

#[test]
fn own_task_is_returned_whatever_task_is_focused() {
    let (_temp, tree) = fixture();
    // The IDE may focus t-1; the session's identity names t-2 and only that counts.
    let output = get(&tree, &chat(Some("proj-a"), Some("t-2"))).unwrap();
    assert_eq!(output["task"]["id"], "t-2");
    assert_eq!(output["task"]["title"], "Review it");
    assert_eq!(output["task"]["stage"], "Blocked");
    assert_eq!(output["task"]["dependencies"], json!(["t-1"]));
    assert_eq!(
        output["project"],
        json!({ "id": "proj-a", "name": "alpha title" })
    );
    assert_eq!(output["session_type"], "chat");

    let output = get(&tree, &chat(Some("proj-a"), Some("t-1"))).unwrap();
    assert_eq!(output["task"]["branch"], "feature/backfill");
    assert_eq!(output["task"]["worktree"], "/w/backfill");
    assert_eq!(
        output["pull_requests"],
        json!(["https://example.test/pr/1"])
    );
    assert_eq!(
        output["notes"],
        json!([
            { "id": "plan.md", "title": "Backfill plan" },
            { "id": "sub/deep.md", "title": "deep" },
        ])
    );
}

#[test]
fn project_chat_has_no_task() {
    let (_temp, tree) = fixture();
    let output = get(&tree, &chat(Some("proj-a"), None)).unwrap();
    assert_eq!(output["task"], Value::Null);
    assert_eq!(output["project"]["name"], "alpha title");
    assert_eq!(output["session_type"], "chat");
}

#[test]
fn step_outside_its_scope_is_refused() {
    let (_temp, tree) = fixture();
    // A task-scoped step without a task reaches nothing.
    let error = get(&tree, &step(Scope::Task, Some("proj-a"), None)).unwrap_err();
    assert!(error.contains("outside this step's scope"), "{error}");
    // A project-scoped step in another project's task is refused too.
    let error = get(&tree, &step(Scope::Project, Some("proj-b"), Some("t-1"))).unwrap_err();
    assert!(error.contains("outside this step's scope"), "{error}");
    // Its own task is fine, and list_tasks shows a task-scoped step only its task.
    let own = step(Scope::Task, Some("proj-a"), Some("t-1"));
    assert_eq!(get(&tree, &own).unwrap()["task"]["id"], "t-1");
    assert_eq!(ids(&list(&tree, &own, json!({}))), ["t-1"]);
    let wide = step(Scope::Project, Some("proj-a"), Some("t-1"));
    assert_eq!(ids(&list(&tree, &wide, json!({}))), ["t-1", "t-2", "t-3"]);
}

#[test]
fn filters_narrow_the_list() {
    let (_temp, tree) = fixture();
    let who = chat(Some("proj-a"), None);
    assert_eq!(ids(&list(&tree, &who, json!({}))), ["t-1", "t-2", "t-3"]);
    assert_eq!(
        ids(&list(&tree, &who, json!({ "project": "proj-b" }))),
        Vec::<String>::new()
    );
    assert_eq!(
        ids(&list(
            &tree,
            &who,
            json!({ "project": "proj-b", "include_archived": true })
        )),
        ["t-9"]
    );
    assert_eq!(ids(&list(&tree, &who, json!({ "stage": "done" }))), ["t-3"]);
    assert_eq!(ids(&list(&tree, &who, json!({ "stage": "plan" }))), ["t-2"]);
    assert_eq!(
        ids(&list(&tree, &who, json!({ "stage": "implement" }))),
        ["t-1"]
    );
    assert_eq!(ids(&list(&tree, &who, json!({ "blocked": true }))), ["t-2"]);
    assert_eq!(
        ids(&list(&tree, &who, json!({ "blocked": false }))),
        ["t-1", "t-3"]
    );
    let one = list(&tree, &who, json!({ "blocked": true }));
    assert_eq!(one["tasks"][0]["dependencies"], json!(["t-1"]));
}

#[test]
fn unknown_task_error_names_list_tasks() {
    let (_temp, tree) = fixture();
    let error = get(&tree, &chat(Some("proj-a"), Some("t-99"))).unwrap_err();
    assert!(
        error.contains("`t-99`") && error.contains("list_tasks"),
        "{error}"
    );
}

fn call_line(name: &str, arguments: Value) -> String {
    json!({
        "jsonrpc": "2.0", "id": 7, "method": "tools/call",
        "params": { "name": name, "arguments": arguments },
    })
    .to_string()
}

#[test]
fn dispatched_call_reaches_the_handler_and_is_refused_outside_scope() {
    let (_temp, tree) = fixture();
    let flags = DispatchFlags {
        writes_disabled: false,
        project_writes: false,
        records: false,
        initialized: true,
    };
    let run = |who: &SessionIdentity, name: &str| {
        let Dispatch::Call { id, tool, input } = dispatch(&call_line(name, json!({})), who, &flags)
        else {
            panic!("expected a tool call");
        };
        let context = ToolContext {
            tree: &tree,
            identity: who,
        };
        let line = reply(&all(), &context, &id, tool, &input);
        serde_json::from_str::<Value>(&line).unwrap()["result"].clone()
    };
    let inside = run(
        &step(Scope::Task, Some("proj-a"), Some("t-1")),
        "get_context",
    );
    assert_eq!(inside["isError"], false);
    assert_eq!(inside["structuredContent"]["task"]["id"], "t-1");
    let outside = run(&step(Scope::Task, Some("proj-a"), None), "get_context");
    assert_eq!(outside["isError"], true);
    assert!(
        outside["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("outside this step's scope")
    );
}
