use std::path::Path;

use fs::FakeFs;
use futures::future::join;
use gpui::{TestAppContext, WeakEntity};
use serde_json::json;

use super::*;

const TASK: &str = "/work/task";

fn task_toml(goal: &str, extra: &str) -> String {
    format!(
        "schema = 1\nid = \"t1\"\ngoal = \"{goal}\"\nkind = \"pr-ship\"\nstatus = \"open\"\n\
         created = 2026-11-08T10:00:00Z\n{extra}"
    )
}

fn canvas(title: &str, boxes: &[&str]) -> String {
    let nodes: Vec<_> = boxes
        .iter()
        .enumerate()
        .map(|(i, text)| {
            json!({"id": format!("n{i}"), "type": "text", "text": text,
                   "x": i * 100, "y": 0, "width": 80, "height": 40})
        })
        .collect();
    json!({"nodes": nodes, "edges": [], "bongos": {"title": title}}).to_string()
}

fn manifest(entries: &[(&str, &str)]) -> String {
    let mut text = "schema = 1\n".to_string();
    for (path, visibility) in entries {
        text.push_str(&format!(
            "[[artifact]]\npath = \"{path}\"\nvisibility = \"{visibility}\"\n"
        ));
    }
    text
}

async fn fixture(cx: &mut TestAppContext) -> (Arc<FakeFs>, ProjectContextSource) {
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree(
        TASK,
        json!({
            "task.toml": task_toml("Add invoice export", ""),
            "plan.md": "# Plan\n\n## Storage layer\n```\n# not a heading\n```\n### Export job ###\ntext\n",
            "diagrams": {
                "flow.canvas": canvas("Invoice flow", &["Exporter", "Queue"]),
            },
        }),
    )
    .await;
    let source = ProjectContextSource::new(fs.clone());
    (fs, source)
}

async fn read(
    source: &ProjectContextSource,
    cx: &mut TestAppContext,
) -> Option<Arc<ProjectContext>> {
    cx.update(|cx| source.context(WeakEntity::new_invalid(), TASK.into(), cx))
        .await
}

#[gpui::test]
async fn goal_headings_and_diagram_titles_appear(cx: &mut TestAppContext) {
    let (_fs, source) = fixture(cx).await;
    let context = read(&source, cx).await.expect("a context");
    assert_eq!(context.task_goal.as_deref(), Some("Add invoice export"));
    assert_eq!(
        context.plan_headings,
        ["Plan", "Storage layer", "Export job"]
    );
    assert_eq!(
        context.diagram_titles,
        ["Invoice flow", "Exporter", "Queue"]
    );
}

#[gpui::test]
async fn human_only_plan_and_diagram_are_absent(cx: &mut TestAppContext) {
    let (fs, source) = fixture(cx).await;
    fs.insert_file(
        Path::new(TASK).join("diagrams/secret.canvas"),
        canvas("Secret design", &["Hidden box"]).into_bytes(),
    )
    .await;
    fs.insert_file(
        Path::new(TASK).join("artifacts.toml"),
        manifest(&[
            ("plan.md", "human-only"),
            ("diagrams/secret.canvas", "human-only"),
        ])
        .into_bytes(),
    )
    .await;
    let context = read(&source, cx).await.expect("a context");
    assert_eq!(context.task_goal.as_deref(), Some("Add invoice export"));
    assert!(context.plan_headings.is_empty());
    assert_eq!(
        context.diagram_titles,
        ["Invoice flow", "Exporter", "Queue"]
    );
}

#[gpui::test]
async fn a_human_only_default_hides_unlisted_files(cx: &mut TestAppContext) {
    let (fs, source) = fixture(cx).await;
    fs.insert_file(
        Path::new(TASK).join("task.toml"),
        task_toml(
            "Add invoice export",
            "default_visibility = \"human-only\"\n",
        )
        .into_bytes(),
    )
    .await;
    fs.insert_file(
        Path::new(TASK).join("artifacts.toml"),
        manifest(&[("diagrams/flow.canvas", "shared")]).into_bytes(),
    )
    .await;
    let context = read(&source, cx).await.expect("a context");
    assert!(context.plan_headings.is_empty());
    assert_eq!(
        context.diagram_titles.first().map(String::as_str),
        Some("Invoice flow")
    );
}

#[gpui::test]
async fn an_unreadable_manifest_hides_everything_that_needs_it(cx: &mut TestAppContext) {
    let (fs, source) = fixture(cx).await;
    fs.insert_file(
        Path::new(TASK).join("artifacts.toml"),
        b"schema = [broken".to_vec(),
    )
    .await;
    let context = read(&source, cx).await.expect("a context");
    assert_eq!(context.task_goal.as_deref(), Some("Add invoice export"));
    assert!(context.plan_headings.is_empty());
    assert!(context.diagram_titles.is_empty());
}

#[gpui::test]
async fn the_cache_is_reused_until_a_file_changes(cx: &mut TestAppContext) {
    let (fs, source) = fixture(cx).await;
    let first = read(&source, cx).await.expect("a context");
    let second = read(&source, cx).await.expect("a context");
    assert_eq!(source.build_count(), 1);
    assert!(Arc::ptr_eq(&first, &second));
    assert!(source.cached(Path::new(TASK)).is_some());

    fs.insert_file(
        Path::new(TASK).join("plan.md"),
        b"# Plan\n\n## Retry policy and backoff\n".to_vec(),
    )
    .await;
    let third = read(&source, cx).await.expect("a context");
    assert_eq!(source.build_count(), 2);
    assert_eq!(third.plan_headings, ["Plan", "Retry policy and backoff"]);

    fs.insert_file(
        Path::new(TASK).join("diagrams/extra.canvas"),
        canvas("Extra", &["One"]).into_bytes(),
    )
    .await;
    let fourth = read(&source, cx).await.expect("a context");
    assert_eq!(source.build_count(), 3);
    assert!(fourth.diagram_titles.contains(&"Extra".to_string()));

    source.invalidate(Path::new(TASK));
    assert!(source.cached(Path::new(TASK)).is_none());
    read(&source, cx).await;
    assert_eq!(source.build_count(), 4);
}

#[gpui::test]
async fn concurrent_callers_share_one_build(cx: &mut TestAppContext) {
    let (_fs, source) = fixture(cx).await;
    let first = cx.update(|cx| source.context(WeakEntity::new_invalid(), TASK.into(), cx));
    let second = cx.update(|cx| source.context(WeakEntity::new_invalid(), TASK.into(), cx));
    let (first, second) = join(first, second).await;
    assert_eq!(source.build_count(), 1);
    assert!(Arc::ptr_eq(&first.unwrap(), &second.unwrap()));
}

#[gpui::test]
async fn an_unreadable_file_is_skipped(cx: &mut TestAppContext) {
    let (fs, source) = fixture(cx).await;
    fs.insert_file(Path::new(TASK).join("plan.md"), vec![0xff, 0xfe, 0x23])
        .await;
    fs.insert_file(
        Path::new(TASK).join("diagrams/broken.canvas"),
        b"{ not json".to_vec(),
    )
    .await;
    let context = read(&source, cx).await.expect("a context");
    assert_eq!(context.task_goal.as_deref(), Some("Add invoice export"));
    assert!(context.plan_headings.is_empty());
    assert_eq!(
        context.diagram_titles,
        ["Invoice flow", "Exporter", "Queue"]
    );
}

#[gpui::test]
async fn an_empty_task_directory_gives_an_empty_context(cx: &mut TestAppContext) {
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree(TASK, json!({})).await;
    let source = ProjectContextSource::new(fs);
    let context = read(&source, cx).await.expect("a context");
    assert_eq!(*context, ProjectContext::default());
}

#[gpui::test]
async fn a_missing_task_directory_gives_none(cx: &mut TestAppContext) {
    let fs = FakeFs::new(cx.executor());
    let source = ProjectContextSource::new(fs);
    assert!(read(&source, cx).await.is_none());
}

#[test]
fn headings_skip_fenced_code_and_non_headings() {
    let text =
        "#nospace\n# One\n    # indented code\n~~~\n# fenced\n~~~\n####### seven\n## Two ##\n";
    assert_eq!(headings(text), ["One", "Two"]);
}
