use std::path::Path;
use std::sync::Arc;

use bongos_diagram::suggest::ContextSource as _;
use fs::FakeFs;
use futures::StreamExt as _;
use gpui::TestAppContext;
use language::{FakeLspAdapter, Language, LanguageConfig, LanguageMatcher};
use serde_json::json;
use settings::SettingsStore;

use super::*;

const TASK: &str = "/work/task";

async fn project(cx: &mut TestAppContext) -> (Arc<FakeFs>, gpui::Entity<Project>) {
    cx.update(|cx| {
        let settings = SettingsStore::test(cx);
        cx.set_global(settings);
    });
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree(
        "/root",
        json!({
            "src": {
                "billing_service.rs": "",
                "Billing.md": "",
                "other.rs": "",
            },
        }),
    )
    .await;
    fs.insert_tree(
        TASK,
        json!({
            "task.toml": "schema = 1\nid = \"t\"\ngoal = \"g\"\nkind = \"pr-ship\"\nstatus = \"open\"\ncreated = 2026-11-08T10:00:00Z\n",
            "diagrams": {
                "flow.canvas": json!({
                    "nodes": [{"id": "a", "type": "text", "text": "Billing queue",
                               "x": 0, "y": 0, "width": 80, "height": 40}],
                    "edges": [],
                })
                .to_string(),
            },
        }),
    )
    .await;
    let project = Project::test(fs.clone(), [Path::new("/root")], cx).await;
    cx.executor().run_until_parked();
    (fs, project)
}

async fn complete(
    source: &ProjectTitleSource,
    project: &gpui::Entity<Project>,
    prefix: &str,
    cx: &mut TestAppContext,
) -> Vec<TitleCandidate> {
    let weak = project.downgrade();
    cx.update(|cx| source.complete(weak, prefix.to_string(), cx))
        .await
}

#[gpui::test]
async fn files_and_titles_answer_when_no_language_server_does(cx: &mut TestAppContext) {
    let (fs, project) = project(cx).await;
    let context = ProjectContextSource::new(fs);
    cx.update(|cx| context.context(project.downgrade(), TASK.into(), cx))
        .await
        .expect("a context");
    let source = ProjectTitleSource::new().with_diagram_titles(context, TASK.into());

    let found = complete(&source, &project, "bill", cx).await;
    let titles: Vec<_> = found.iter().map(|c| c.title.as_str()).collect();
    assert_eq!(titles, ["billing_service", "Billing", "Billing queue"]);
    let file = found.iter().find(|c| c.title == "billing_service").unwrap();
    assert_eq!(file.detail.as_deref(), Some("src/billing_service.rs"));
    assert_eq!(found[2].detail, None);
}

#[gpui::test]
async fn language_server_symbols_carry_path_and_line(cx: &mut TestAppContext) {
    let (_fs, project) = project(cx).await;
    let registry = project.read_with(cx, |project, _| project.languages().clone());
    registry.add(Arc::new(Language::new(
        LanguageConfig {
            name: "Rust".into(),
            matcher: LanguageMatcher {
                path_suffixes: vec!["rs".to_string()],
                ..Default::default()
            },
            ..Default::default()
        },
        None,
    )));
    let mut servers = registry.register_fake_lsp(
        "Rust",
        FakeLspAdapter {
            capabilities: lsp::ServerCapabilities {
                workspace_symbol_provider: Some(lsp::OneOf::Left(true)),
                ..Default::default()
            },
            ..Default::default()
        },
    );
    let _buffer = project
        .update(cx, |project, cx| {
            project.open_local_buffer_with_lsp("/root/src/other.rs", cx)
        })
        .await
        .unwrap();
    let server = servers.next().await.unwrap();
    cx.executor().run_until_parked();
    server.set_request_handler::<lsp::WorkspaceSymbolRequest, _, _>(|_, _| async {
        let symbol = |name: &str, path: &str, row: u32| {
            #[allow(deprecated)]
            lsp::SymbolInformation {
                name: name.to_string(),
                kind: lsp::SymbolKind::FUNCTION,
                tags: None,
                deprecated: None,
                container_name: None,
                location: lsp::Location::new(
                    lsp::Uri::from_file_path(path).unwrap(),
                    lsp::Range::new(lsp::Position::new(row, 0), lsp::Position::new(row, 4)),
                ),
            }
        };
        Ok(Some(lsp::WorkspaceSymbolResponse::Flat(vec![
            symbol("Zebra", "/root/src/other.rs", 4),
            symbol("Zulu", "/external/zulu.rs", 0),
        ])))
    });
    let found = complete(&ProjectTitleSource::new(), &project, "Z", cx).await;
    let detail = |title: &str| {
        found
            .iter()
            .find(|c| c.title == title)
            .and_then(|c| c.detail.clone())
    };
    assert_eq!(detail("Zebra").as_deref(), Some("src/other.rs:5"));
    assert_eq!(detail("Zulu").as_deref(), Some("/external/zulu.rs:1"));
}

#[gpui::test]
async fn an_empty_prefix_gives_nothing(cx: &mut TestAppContext) {
    let (_fs, project) = project(cx).await;
    let source = ProjectTitleSource::new();
    assert!(complete(&source, &project, "", cx).await.is_empty());
}

#[gpui::test]
async fn no_match_and_a_dropped_project_give_nothing(cx: &mut TestAppContext) {
    let (_fs, project) = project(cx).await;
    let source = ProjectTitleSource::new();
    assert!(complete(&source, &project, "zzz", cx).await.is_empty());
    let weak = project.downgrade();
    drop(project);
    cx.update(|_| {});
    let found = cx
        .update(|cx| source.complete(weak, "bill".into(), cx))
        .await;
    assert!(found.is_empty());
}

#[gpui::test]
async fn results_are_bounded(cx: &mut TestAppContext) {
    cx.update(|cx| {
        let settings = SettingsStore::test(cx);
        cx.set_global(settings);
    });
    let fs = FakeFs::new(cx.executor());
    let files: serde_json::Map<String, serde_json::Value> = (0..50)
        .map(|i| (format!("item{i:02}.txt"), json!("")))
        .collect();
    fs.insert_tree("/root", serde_json::Value::Object(files))
        .await;
    let project = Project::test(fs, [Path::new("/root")], cx).await;
    cx.executor().run_until_parked();
    let found = complete(&ProjectTitleSource::new(), &project, "item", cx).await;
    assert_eq!(found.len(), MAX_CANDIDATES);
}

#[test]
fn a_prefix_returns_a_ranked_symbol_with_its_location() {
    let symbols = vec![
        located_candidate("DiagramViewState", "src/state.rs", 9),
        located_candidate("DiagramView", "src/view.rs", 41),
        located_candidate("diagram_helper", "src/view.rs", 3),
    ];
    let files = vec![TitleCandidate {
        title: "DiagramView".into(),
        detail: Some("src/DiagramView.md".into()),
    }];
    let titles = vec!["Diagram".to_string(), "DiagramView".to_string()];
    let found = merge_and_rank("Diagram", symbols, files, titles);
    let names: Vec<_> = found.iter().map(|c| c.title.as_str()).collect();
    assert_eq!(
        names,
        [
            "Diagram",
            "DiagramView",
            "DiagramViewState",
            "diagram_helper"
        ]
    );
    assert_eq!(found[1].detail.as_deref(), Some("src/view.rs:42"));
    assert_eq!(found[0].detail, None);
}
