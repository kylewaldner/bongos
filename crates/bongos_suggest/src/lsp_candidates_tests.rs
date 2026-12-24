use fs::FakeFs;
use futures::StreamExt as _;
use gpui::TestAppContext;
use language::FakeLspAdapter;
use serde_json::json;
use settings::SettingsStore;

use super::*;

const SOURCE: &str =
    "fn main() {\n    helper();\n}\n\nfn helper() {}\n\nfn caller() {\n    main();\n}\n";

fn binding(path: &str, start: u32, end: u32, symbol: Option<&str>) -> CodeBinding {
    CodeBinding {
        path: path.into(),
        start_line: start,
        end_line: end,
        symbol: symbol.map(str::to_string),
        snippet: None,
        state: None,
        proposal: None,
        extra: Default::default(),
    }
}

fn item(name: &str, line: u32) -> lsp::CallHierarchyItem {
    lsp::CallHierarchyItem {
        name: name.into(),
        kind: lsp::SymbolKind::FUNCTION,
        tags: None,
        detail: None,
        uri: lsp::Uri::from_file_path("/dir/src/lib.rs").unwrap(),
        range: lsp::Range::new(lsp::Position::new(line, 0), lsp::Position::new(line + 2, 1)),
        selection_range: lsp::Range::new(lsp::Position::new(line, 3), lsp::Position::new(line, 9)),
        data: None,
    }
}

fn init(cx: &mut TestAppContext) {
    cx.update(|cx| {
        let store = SettingsStore::test(cx);
        cx.set_global(store);
    });
}

async fn run(
    capabilities: lsp::ServerCapabilities,
    bound: Vec<CodeBinding>,
    setup: impl FnOnce(&mut lsp::FakeLanguageServer),
    cx: &mut TestAppContext,
) -> Candidates {
    init(cx);
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree("/dir", json!({ "src": { "lib.rs": SOURCE } }))
        .await;
    let project = Project::test(fs, ["/dir".as_ref()], cx).await;
    let registry = project.read_with(cx, |project, _| project.languages().clone());
    registry.add(language::rust_lang());
    let mut servers = registry.register_fake_lsp(
        "Rust",
        FakeLspAdapter {
            capabilities,
            ..FakeLspAdapter::default()
        },
    );
    // Starts the server for the file; the source opens the same buffer again.
    let (_buffer, _handle) = project
        .update(cx, |project, cx| {
            let path = project.find_project_path("src/lib.rs", cx).unwrap();
            project.open_buffer_with_lsp(path, cx)
        })
        .await
        .unwrap();
    let mut server = servers.next().await.unwrap();
    setup(&mut server);
    cx.executor().run_until_parked();

    let source = LspCandidates::new(bound);
    let weak = project.downgrade();
    let task =
        cx.update(|cx| source.candidates(weak, binding("src/lib.rs", 1, 3, Some("main")), cx));
    task.await
}

fn with_call_hierarchy(server: &mut lsp::FakeLanguageServer) {
    server.set_request_handler::<lsp::request::CallHierarchyPrepare, _, _>(|_, _| async {
        Ok(Some(vec![item("main", 0)]))
    });
    server.set_request_handler::<lsp::request::CallHierarchyOutgoingCalls, _, _>(|_, _| async {
        Ok(Some(vec![lsp::CallHierarchyOutgoingCall {
            to: item("helper", 4),
            from_ranges: Vec::new(),
        }]))
    });
    server.set_request_handler::<lsp::request::CallHierarchyIncomingCalls, _, _>(|_, _| async {
        Ok(Some(vec![lsp::CallHierarchyIncomingCall {
            from: item("caller", 6),
            from_ranges: Vec::new(),
        }]))
    });
}

fn hierarchy_capabilities() -> lsp::ServerCapabilities {
    lsp::ServerCapabilities {
        call_hierarchy_provider: Some(lsp::CallHierarchyServerCapability::Simple(true)),
        references_provider: Some(lsp::OneOf::Left(true)),
        ..Default::default()
    }
}

fn references_capabilities() -> lsp::ServerCapabilities {
    lsp::ServerCapabilities {
        call_hierarchy_provider: None,
        references_provider: Some(lsp::OneOf::Left(true)),
        ..Default::default()
    }
}

fn symbols(candidates: &Candidates) -> Vec<Option<String>> {
    candidates
        .items
        .iter()
        .map(|item| item.binding.as_ref().and_then(|b| b.symbol.clone()))
        .collect()
}

#[gpui::test]
async fn calls_become_candidates(cx: &mut TestAppContext) {
    let candidates = run(
        hierarchy_capabilities(),
        Vec::new(),
        with_call_hierarchy,
        cx,
    )
    .await;
    assert_eq!(candidates.origin, CandidateOrigin::CallHierarchy);
    assert_eq!(
        symbols(&candidates),
        vec![Some("helper".to_string()), Some("caller".to_string())]
    );
    let helper = candidates.items[0].binding.as_ref().unwrap();
    assert_eq!(
        (helper.path.as_str(), helper.start_line, helper.end_line),
        ("src/lib.rs", 5, 7)
    );
}

#[gpui::test]
async fn references_stand_in_without_call_hierarchy(cx: &mut TestAppContext) {
    let candidates = run(
        references_capabilities(),
        Vec::new(),
        |server| {
            server.set_request_handler::<lsp::request::References, _, _>(|_, _| async {
                Ok(Some(vec![lsp::Location::new(
                    lsp::Uri::from_file_path("/dir/src/lib.rs").unwrap(),
                    lsp::Range::new(lsp::Position::new(7, 4), lsp::Position::new(7, 8)),
                )]))
            });
        },
        cx,
    )
    .await;
    assert_eq!(candidates.origin, CandidateOrigin::References);
    let found = candidates.items[0].binding.as_ref().unwrap();
    assert_eq!((found.path.as_str(), found.start_line), ("src/lib.rs", 8));
}

#[gpui::test]
async fn nothing_from_the_server_is_model_only(cx: &mut TestAppContext) {
    let candidates = run(
        hierarchy_capabilities(),
        Vec::new(),
        |server| {
            server.set_request_handler::<lsp::request::CallHierarchyPrepare, _, _>(|_, _| async {
                Ok(None)
            });
            server.set_request_handler::<lsp::request::References, _, _>(|_, _| async {
                Ok(Some(Vec::new()))
            });
        },
        cx,
    )
    .await;
    assert_eq!(candidates.origin, CandidateOrigin::ModelOnly);
    assert!(candidates.items.is_empty());
}

#[gpui::test]
async fn no_capabilities_is_model_only(cx: &mut TestAppContext) {
    let candidates = run(lsp::ServerCapabilities::default(), Vec::new(), |_| {}, cx).await;
    assert_eq!(candidates.origin, CandidateOrigin::ModelOnly);
    assert!(candidates.items.is_empty());
}

#[gpui::test]
async fn bound_symbols_are_removed(cx: &mut TestAppContext) {
    let bound = vec![binding("src/lib.rs", 5, 7, Some("helper"))];
    let candidates = run(hierarchy_capabilities(), bound, with_call_hierarchy, cx).await;
    assert_eq!(candidates.origin, CandidateOrigin::CallHierarchy);
    assert_eq!(symbols(&candidates), vec![Some("caller".to_string())]);
}

#[test]
fn symbol_position_finds_the_name_in_the_lines() {
    let at = |b: &CodeBinding| symbol_position(SOURCE, b);
    assert_eq!(
        at(&binding("a", 5, 5, Some("helper"))),
        lsp::Position::new(4, 3)
    );
    assert_eq!(
        at(&binding("a", 1, 3, Some("helper"))),
        lsp::Position::new(1, 4)
    );
    assert_eq!(
        at(&binding("a", 7, 9, Some("nope"))),
        lsp::Position::new(6, 0)
    );
    assert_eq!(at(&binding("a", 7, 9, None)), lsp::Position::new(6, 0));
}

#[test]
fn remove_bound_and_dedupe() {
    let make = |name: &str, line: u32| CandidateRef {
        title: name.into(),
        binding: Some(binding("a.rs", line, line + 1, Some(name))),
        label: None,
    };
    let items = vec![make("x", 1), make("x", 1), make("y", 4), make("origin", 8)];
    let kept = remove_bound(
        items,
        &[binding("a.rs", 4, 5, Some("y"))],
        &binding("a.rs", 8, 9, Some("origin")),
    );
    let kept = dedupe(kept);
    assert_eq!(kept, vec![make("x", 1)]);
}
