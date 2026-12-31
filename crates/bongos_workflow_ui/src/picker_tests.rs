//! Tests of the picker and pre-run summary of `workflow: run`: the todo's workflow preselected,
//! another pick leaving the task as it is, a missing input blocking Enter until it is supplied,
//! and the summary dump listing permissions, sandbox state, caps and inputs. A child of the
//! view tests, so it shares the engine's test world and definitions.

use bongos_workflow_model::layers::DEFINITION_FILE;

use super::*;
use crate::picker::{Choice, Picker, Review, Row, candidates, todo_workflow};
use bongos_workflow::runner_claude::AgentDefaults;
use bongos_workflow::runner_program::ProgramSettings;
use bongos_workflow::summary::SandboxState;

/// Needs `task.pr`; an agent with its own model and mode, and a program with permissions.
const REVIEWED_PR: &str = r#"
schema = 1
name = "needspr"
description = "Review a pull request"
start = "work"

[inputs]
pr = { type = "text", from = "task.pr", required = true }
note = { type = "text", from = "literal:be kind" }

[defaults]
model = "opus"

[nodes.work]
kind = "agent"
prompt = "work.md"
permission_mode = "plan"
max_turns = 12
max_cost_usd = 2.5
max_minutes = 15
output = { summary = { type = "text" } }
routes = [{ to = "check" }]

[nodes.check]
kind = "program"
script = "check.py"
permissions = { commands = ["cargo"], network = ["github.com"], mcp = ["github"] }
output = { summary = { type = "text" } }
routes = [{ to = "done" }]

[ends.done]
kind = "success"
"#;

fn review_summary(world: &World, review: &Review, sandbox: &SandboxState) -> Summary {
    review
        .summary(
            &world.dirs,
            &world.tree,
            sandbox,
            &AgentDefaults::default(),
            &ProgramSettings::default(),
            None,
        )
        .unwrap()
}

use bongos_workflow::summary::Summary;

#[test]
fn the_todos_workflow_is_preselected() {
    let world = World::new();
    let picker = Picker::new(
        candidates(
            &world.dirs,
            &Default::default(),
            bongos_workflow::definitions::NeedsJudge::Exactly(None),
        ),
        todo_workflow(&world.tree, LEAF).as_deref(),
    );
    assert_eq!(picker.chosen(), Some("single"));
    assert_eq!(picker.labels()[picker.selected()], "single (profile)");
    // A todo that names nothing, or a definition that is gone, selects the first.
    assert_eq!(
        Picker::new(
            candidates(
                &world.dirs,
                &Default::default(),
                bongos_workflow::definitions::NeedsJudge::Exactly(None)
            ),
            None
        )
        .selected(),
        0
    );
    assert_eq!(
        Picker::new(
            candidates(
                &world.dirs,
                &Default::default(),
                bongos_workflow::definitions::NeedsJudge::Exactly(None)
            ),
            Some("gone")
        )
        .selected(),
        0
    );
}

#[test]
fn layers_are_shown_with_what_they_shadow() {
    let mut world = World::new();
    let project = world.root.join("project-layer");
    write_definition(&project, "single", SINGLE);
    world.dirs.project = Some(project);
    let labels: Vec<String> = candidates(
        &world.dirs,
        &Default::default(),
        bongos_workflow::definitions::NeedsJudge::Exactly(None),
    )
    .into_iter()
    .map(|found| found.label)
    .collect();
    assert!(
        labels.contains(&"single (project, shadows profile)".to_string()),
        "{labels:?}"
    );
}

#[gpui::test]
fn a_different_pick_leaves_the_task_as_it_is(cx: &mut TestAppContext) {
    let world = World::new();
    let task_toml = world.root.join("task.toml");
    fs::write(&task_toml, "goal = \"Add login\"\n").unwrap();
    let before = fs::read(&task_toml).unwrap();
    let linked = linked(&world, FakeRunner::new(), cx);
    let todos_before = linked.writes.leaf().file.unwrap().todos;

    let mut picker = Picker::new(
        candidates(
            &world.dirs,
            &Default::default(),
            bongos_workflow::definitions::NeedsJudge::Exactly(None),
        ),
        Some("single"),
    );
    let other = picker
        .candidates
        .iter()
        .position(|found| found.name == "two")
        .unwrap();
    picker.select(other);
    let review = Review::new(LEAF, picker.chosen().unwrap());
    let summary = review_summary(&world, &review, &SandboxState::Sandboxed);
    assert_eq!(summary.workflow, "two");
    assert!(matches!(
        review.choose(&Row::Start, &summary),
        Choice::Start(_)
    ));
    assert_eq!(fs::read(&task_toml).unwrap(), before);

    // Starting it runs `two` and still leaves the todo's own `workflow` as it was.
    let run = linked.start(review.request(), cx);
    assert_eq!(
        linked.engine.lifecycle().record(&run).unwrap().workflow,
        "two"
    );
    let todos_after = linked.writes.leaf().file.unwrap().todos;
    let workflows = |todos: &[bongos_work_model::Todo]| -> Vec<Option<String>> {
        todos.iter().map(|todo| todo.workflow.clone()).collect()
    };
    assert_eq!(workflows(&todos_after), workflows(&todos_before));
    assert_eq!(fs::read(&task_toml).unwrap(), before);
}

#[gpui::test]
fn a_missing_input_blocks_enter_until_it_is_supplied(cx: &mut TestAppContext) {
    let world = World::new();
    // MCP from program nodes is not available yet, so this one declares none.
    let text = REVIEWED_PR.replace(", mcp = [\"github\"]", "");
    write_definition(world.profile(), "needspr", &text);
    fs::write(world.profile().join("needspr").join("check.py"), "pass\n").unwrap();
    let linked = linked(&world, FakeRunner::new(), cx);
    let mut review = Review::new(LEAF, "needspr");
    let sandbox = SandboxState::Sandboxed;

    let summary = review_summary(&world, &review, &sandbox);
    assert!(!summary.can_start());
    assert_eq!(
        review.choose(&Row::Start, &summary),
        Choice::Blocked(vec!["pr".to_string()])
    );
    let rows = review.rows(&summary);
    assert!(rows[0].1.contains("blocked, missing: pr"), "{rows:?}");
    assert_eq!(
        review.first_row(&summary),
        1,
        "the missing input is highlighted first"
    );
    assert_eq!(
        review.choose(&Row::Override("pr".to_string()), &summary),
        Choice::Ask {
            name: "pr".to_string(),
            initial: String::new()
        }
    );
    assert!(summary.text().contains("Missing inputs: pr"));

    review.set_override("pr", " https://example.com/pr/9 ");
    let summary = review_summary(&world, &review, &sandbox);
    assert!(summary.can_start());
    assert!(
        summary
            .text()
            .contains("pr: https://example.com/pr/9 [from override]")
    );
    let Choice::Start(request) = review.choose(&Row::Start, &summary) else {
        panic!("Enter starts once the input has a value");
    };
    assert_eq!(request.workflow.as_deref(), Some("needspr"));
    let run = linked.start(request, cx);
    let lifecycle = linked.engine.lifecycle();
    assert_eq!(lifecycle.record(&run).unwrap().inputs[0].source, "override");
    drop(lifecycle);

    // An empty answer drops the override: blocked again.
    review.set_override("pr", "");
    assert!(!review_summary(&world, &review, &sandbox).can_start());
}

#[test]
fn the_summary_dump_lists_permissions_sandbox_caps_and_inputs() {
    let world = World::new();
    write_definition(world.profile(), "needspr", REVIEWED_PR);
    let mut review = Review::new(LEAF, "needspr");
    review.set_override("pr", "https://example.com/pr/9");
    let sandbox = SandboxState::NotSandboxed("no bwrap".to_string());
    let text = review_summary(&world, &review, &sandbox).text();
    let has = |line: &str| assert!(text.contains(line), "missing {line:?} in:\n{text}");
    has("Workflow needspr (profile)");
    has("Review a pull request");
    has(" * work -> check");
    has("check -> done");
    has("work [agent]");
    has("agent: claude");
    has("model: opus");
    has("permission mode: plan");
    has("caps: 12 turns, $2.50, 15 min");
    has("check [program]");
    has("runs: script check.py");
    has("commands: cargo");
    has("network: github.com");
    has("mcp: github");
    has("sandbox: none: no bwrap (programs ask or refuse)");
    has("caps: 10 min");
    has("pr: https://example.com/pr/9 [from override]");
    has("note: be kind [from literal:be kind]");
    let sandboxed = review_summary(&world, &review, &SandboxState::Sandboxed).text();
    assert!(sandboxed.contains("sandbox: sandboxed"));
    // The definition file is only read.
    assert!(
        world
            .profile()
            .join("needspr")
            .join(DEFINITION_FILE)
            .exists()
    );
}

#[test]
fn a_broken_definition_is_a_row_with_its_first_error_and_its_diagnostics() {
    let world = World::new();
    write_definition(
        world.profile(),
        "broken",
        &SINGLE
            .replace("name = \"single\"", "name = \"broken\"")
            .replace(
                "routes = [{ to = \"done\" }]",
                "routes = [{ to = \"nowhere\" }]",
            ),
    );
    let found = candidates(
        &world.dirs,
        &Default::default(),
        bongos_workflow::definitions::NeedsJudge::Exactly(None),
    );
    let broken = found.iter().find(|found| found.name == "broken").unwrap();
    assert!(
        broken.label.starts_with("broken (profile): error: "),
        "{}",
        broken.label
    );
    let diagnostics = broken.diagnostics.as_deref().unwrap();
    assert!(diagnostics.contains("nowhere"), "{diagnostics}");
    let single = found.iter().find(|found| found.name == "single").unwrap();
    assert_eq!(single.diagnostics, None);
}

#[test]
fn an_old_format_task_reads_its_projects_folder() {
    let root = Path::new("/work");
    let world = World::new();
    let base = world.tree.projects[0].task.children[0].clone();
    let at = |dir: &str| Task {
        dir: PathBuf::from(dir),
        ..base.clone()
    };
    let inside = at("/work/projects/web/tasks/login");
    assert_eq!(
        bongos_workflow::engine::old_format_layer(root, &inside),
        Some(PathBuf::from("/work/projects/web/workflows"))
    );
    let outside = at("/elsewhere/login");
    assert_eq!(
        bongos_workflow::engine::old_format_layer(root, &outside),
        None
    );
}

/// Adds one line naming the definition and its hash, and counts the confirmations it hears.
struct NamingLine(std::sync::Arc<std::sync::atomic::AtomicUsize>);

impl bongos_workflow::summary::SummaryLine for NamingLine {
    fn lines(
        &self,
        facts: &bongos_workflow::summary::SummaryFacts,
        _cx: &gpui::App,
    ) -> Vec<String> {
        vec![format!(
            "{} of {} in {}",
            facts.definition.name,
            facts.layer.label(),
            facts.project_id.as_deref().unwrap_or("no project")
        )]
    }

    fn confirm(
        &self,
        _facts: &bongos_workflow::summary::SummaryFacts,
        ctx: &bongos_work_model::commands::Context,
        _cx: &mut gpui::App,
    ) {
        assert!(ctx.has_attestation());
        self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
}

// A registered summary line reads the facts of the review's definition, whose hash is the one its
// attempt would record, and the summary shows its lines before the graph.
#[gpui::test]
fn the_summary_shows_the_registered_lines(cx: &mut TestAppContext) {
    let world = World::new();
    let confirmed = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    cx.update(|cx| {
        bongos_workflow::summary::SummaryLines::register(
            std::sync::Arc::new(NamingLine(confirmed.clone())),
            cx,
        )
    });
    let review = Review::new(LEAF, "single");
    let facts = review
        .facts(&world.dirs, Some("project-1".to_string()))
        .unwrap();
    assert_eq!(facts.definition.name, "single");
    assert_eq!(
        facts.definition_hash,
        bongos_workflow::definitions::definition_hash(&world.profile().join("single"))
    );
    let mut summary = review_summary(&world, &review, &SandboxState::Sandboxed);
    summary.notes = cx.update(|cx| bongos_workflow::summary::SummaryLines::lines(&facts, cx));
    let text = summary.text();
    let note = text
        .find("single of profile in project-1")
        .expect("the line");
    assert!(note < text.find("Graph (start:").unwrap(), "{text}");

    let ctx = bongos_work_model::commands::Context::at_keyboard(
        bongos_work_model::PersonAtKeyboard::for_test(),
    );
    cx.update(|cx| {
        for line in bongos_workflow::summary::SummaryLines::all(cx) {
            line.confirm(&facts, &ctx, cx);
        }
    });
    assert_eq!(confirmed.load(std::sync::atomic::Ordering::SeqCst), 1);
}

// The shipped text of a definition is found by its name and the hash an attempt copied from the
// shipped directory records, and by nothing else.
#[test]
fn a_shipped_definition_is_found_by_the_hash_of_its_copy() {
    let root = tempfile::TempDir::new().unwrap();
    bongos_workflow::definitions::materialize(
        root.path(),
        bongos_workflow::definitions::SHIPPED_FILES,
    )
    .unwrap();
    let resolution = bongos_workflow_model::layers::resolve(&LayerDirs {
        shipped: Some(root.path().to_path_buf()),
        ..LayerDirs::default()
    });
    assert!(!resolution.resolved.is_empty());
    for resolved in &resolution.resolved {
        let hash = bongos_workflow::definitions::definition_hash(&resolved.dir);
        let text = bongos_workflow::definitions::shipped_definition_text(&resolved.name, &hash)
            .unwrap_or_else(|| panic!("{} is found by its hash", resolved.name));
        assert_eq!(
            text,
            fs::read_to_string(resolved.dir.join(DEFINITION_FILE)).unwrap()
        );
        assert!(
            bongos_workflow::definitions::shipped_definition_text(&resolved.name, "fnv1a64:0")
                .is_none()
        );
        assert!(
            bongos_workflow::definitions::shipped_definition_text("not-shipped", &hash).is_none()
        );
    }
}

const FIRST: &str = "drive 'fast' is not mounted";

fn waiting_line(run: &str) -> String {
    format!("run {run} is waiting on the environment: {FIRST}")
}

#[gpui::test]
fn the_start_toast_says_how_the_start_settled(_cx: &mut TestAppContext) {
    use crate::picker::start_toast;
    assert_eq!(
        start_toast(Ok(bongos_workflow::StartOutcome::Started)),
        "Workflow run started"
    );
    assert_eq!(
        start_toast(Ok(bongos_workflow::StartOutcome::Waiting(waiting_line(
            "r1"
        )))),
        waiting_line("r1")
    );
    assert_eq!(start_toast(Err("refused".to_string())), "refused");
}
