//! Candidates for the next box from the language server: call hierarchy first, references second.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use bongos_diagram::suggest::CandidateSource;
use bongos_diagram_model::CodeBinding;
use bongos_suggest_model::types::{CandidateOrigin, CandidateRef, Candidates};
use gpui::{App, Task, WeakEntity};
use lsp::LanguageServer;
use project::Project;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

/// Finds candidates through the language server of the file a binding points into.
#[derive(Default)]
pub struct LspCandidates {
    /// Bindings already on the canvas; none of them is offered again.
    bound: Vec<CodeBinding>,
}

impl LspCandidates {
    /// A source that leaves out the symbols in `bound`.
    pub fn new(bound: Vec<CodeBinding>) -> Self {
        Self { bound }
    }
}

impl CandidateSource for LspCandidates {
    fn candidates(
        &self,
        project: WeakEntity<Project>,
        binding: CodeBinding,
        cx: &mut App,
    ) -> Task<Candidates> {
        let bound = self.bound.clone();
        cx.spawn(async move |cx| {
            let found = find(&project, &binding, cx).await;
            let mut candidates = found.unwrap_or(Candidates {
                origin: CandidateOrigin::ModelOnly,
                items: Vec::new(),
            });
            candidates.items = dedupe(remove_bound(candidates.items, &bound, &binding));
            if candidates.items.is_empty() {
                candidates.origin = CandidateOrigin::ModelOnly;
            }
            candidates
        })
    }
}

/// Asks the server; `None` when there is no server or it has nothing.
async fn find(
    project: &WeakEntity<Project>,
    binding: &CodeBinding,
    cx: &mut gpui::AsyncApp,
) -> Option<Candidates> {
    let (buffer, _handle, abs_path, roots, server) = {
        let path = project
            .read_with(cx, |project, cx| {
                project.find_project_path(&binding.path, cx)
            })
            .ok()??;
        let buffer = project
            .update(cx, |project, cx| project.open_buffer(path.clone(), cx))
            .ok()?
            .await
            .ok()?;
        let handle = project
            .update(cx, |project, cx| {
                project.register_buffer_with_language_servers(&buffer, cx)
            })
            .ok()?;
        let (abs_path, roots, lsp_store) = project
            .read_with(cx, |project, cx| {
                let roots = project
                    .worktrees(cx)
                    .map(|worktree| worktree.read(cx).abs_path())
                    .collect::<Vec<_>>();
                (project.absolute_path(&path, cx), roots, project.lsp_store())
            })
            .ok()?;
        let server = buffer.update(cx, |buffer, cx| {
            lsp_store.update(cx, |store, cx| {
                let ids = store.language_servers_for_local_buffer(&*buffer, cx);
                ids.into_iter()
                    .find_map(|id| store.language_server_for_id(id))
            })
        });
        (buffer, handle, abs_path?, roots, server?)
    };
    let text = buffer.read_with(cx, |buffer, _| buffer.text());
    let position = symbol_position(&text, binding);
    let uri = lsp::Uri::from_file_path(&abs_path).ok()?;

    let capabilities = server.capabilities();
    if capabilities.call_hierarchy_provider.is_some() {
        let items = call_hierarchy(&server, &uri, position, &roots).await;
        if !items.is_empty() {
            return Some(Candidates {
                origin: CandidateOrigin::CallHierarchy,
                items,
            });
        }
    }
    let references_on = match capabilities.references_provider {
        Some(lsp::OneOf::Left(on)) => on,
        Some(lsp::OneOf::Right(_)) => true,
        None => false,
    };
    if references_on {
        let items = references(&server, &uri, position, &roots).await;
        if !items.is_empty() {
            return Some(Candidates {
                origin: CandidateOrigin::References,
                items,
            });
        }
    }
    None
}

async fn call_hierarchy(
    server: &Arc<LanguageServer>,
    uri: &lsp::Uri,
    position: lsp::Position,
    roots: &[Arc<Path>],
) -> Vec<CandidateRef> {
    let prepared = server
        .request::<lsp::request::CallHierarchyPrepare>(
            lsp::CallHierarchyPrepareParams {
                text_document_position_params: lsp::TextDocumentPositionParams::new(
                    lsp::TextDocumentIdentifier::new(uri.clone()),
                    position,
                ),
                work_done_progress_params: Default::default(),
            },
            REQUEST_TIMEOUT,
        )
        .await
        .into_response()
        .ok()
        .flatten()
        .unwrap_or_default();
    let mut items = Vec::new();
    for item in prepared.into_iter().take(1) {
        let outgoing = server
            .request::<lsp::request::CallHierarchyOutgoingCalls>(
                lsp::CallHierarchyOutgoingCallsParams {
                    item: item.clone(),
                    work_done_progress_params: Default::default(),
                    partial_result_params: Default::default(),
                },
                REQUEST_TIMEOUT,
            )
            .await
            .into_response()
            .ok()
            .flatten()
            .unwrap_or_default();
        let incoming = server
            .request::<lsp::request::CallHierarchyIncomingCalls>(
                lsp::CallHierarchyIncomingCallsParams {
                    item,
                    work_done_progress_params: Default::default(),
                    partial_result_params: Default::default(),
                },
                REQUEST_TIMEOUT,
            )
            .await
            .into_response()
            .ok()
            .flatten()
            .unwrap_or_default();
        items.extend(
            outgoing
                .into_iter()
                .filter_map(|call| item_candidate(&call.to, roots, "calls")),
        );
        items.extend(
            incoming
                .into_iter()
                .filter_map(|call| item_candidate(&call.from, roots, "called by")),
        );
    }
    items
}

async fn references(
    server: &Arc<LanguageServer>,
    uri: &lsp::Uri,
    position: lsp::Position,
    roots: &[Arc<Path>],
) -> Vec<CandidateRef> {
    let locations = server
        .request::<lsp::request::References>(
            lsp::ReferenceParams {
                text_document_position: lsp::TextDocumentPositionParams::new(
                    lsp::TextDocumentIdentifier::new(uri.clone()),
                    position,
                ),
                work_done_progress_params: Default::default(),
                partial_result_params: Default::default(),
                context: lsp::ReferenceContext {
                    include_declaration: false,
                },
            },
            REQUEST_TIMEOUT,
        )
        .await
        .into_response()
        .ok()
        .flatten()
        .unwrap_or_default();
    locations
        .iter()
        .filter_map(|location| location_candidate(location, roots))
        .collect()
}

/// A candidate for a call hierarchy item.
pub fn item_candidate(
    item: &lsp::CallHierarchyItem,
    roots: &[Arc<Path>],
    label: &str,
) -> Option<CandidateRef> {
    let path = relative_path(&item.uri, roots)?;
    let binding = CodeBinding {
        path,
        start_line: item.range.start.line + 1,
        end_line: item.range.end.line.max(item.range.start.line) + 1,
        symbol: Some(item.name.clone()),
        snippet: None,
        state: None,
        proposal: None,
        extra: Default::default(),
    };
    Some(CandidateRef {
        title: item.name.clone(),
        binding: Some(binding),
        label: Some(label.to_string()),
    })
}

/// A candidate for a reference location.
pub fn location_candidate(location: &lsp::Location, roots: &[Arc<Path>]) -> Option<CandidateRef> {
    let path = relative_path(&location.uri, roots)?;
    let start_line = location.range.start.line + 1;
    let binding = CodeBinding {
        path: path.clone(),
        start_line,
        end_line: location.range.end.line.max(location.range.start.line) + 1,
        symbol: None,
        snippet: None,
        state: None,
        proposal: None,
        extra: Default::default(),
    };
    Some(CandidateRef {
        title: format!("{path}:{start_line}"),
        binding: Some(binding),
        label: Some("references".to_string()),
    })
}

/// The path of `uri` relative to the first root that holds it, with forward slashes.
pub fn relative_path(uri: &lsp::Uri, roots: &[Arc<Path>]) -> Option<String> {
    let file = uri.to_file_path().ok()?;
    roots.iter().find_map(|root| {
        let relative = file.strip_prefix(root.as_ref()).ok()?;
        Some(
            relative
                .components()
                .map(|part| part.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("/"),
        )
    })
}

/// Where in `text` to ask the server about the binding: the symbol's name within the binding's
/// lines, else the start of the first line. Columns count UTF-16 units.
pub fn symbol_position(text: &str, binding: &CodeBinding) -> lsp::Position {
    let first = binding.start_line.saturating_sub(1);
    let last = binding.end_line.saturating_sub(1).max(first);
    if let Some(symbol) = binding
        .symbol
        .as_deref()
        .filter(|symbol| !symbol.is_empty())
    {
        for (row, line) in text.lines().enumerate() {
            let row = row as u32;
            if row < first {
                continue;
            }
            if row > last {
                break;
            }
            if let Some(byte) = line.find(symbol) {
                let column = line[..byte].encode_utf16().count() as u32;
                return lsp::Position::new(row, column);
            }
        }
    }
    lsp::Position::new(first, 0)
}

/// Drops candidates whose symbol or lines are already bound, and the binding the lookup started
/// from.
pub fn remove_bound(
    items: Vec<CandidateRef>,
    bound: &[CodeBinding],
    origin: &CodeBinding,
) -> Vec<CandidateRef> {
    items
        .into_iter()
        .filter(|item| match &item.binding {
            Some(binding) => {
                !same_code(binding, origin) && !bound.iter().any(|other| same_code(binding, other))
            }
            None => true,
        })
        .collect()
}

/// Whether two bindings name the same code: same file and symbol, or same file and lines.
fn same_code(a: &CodeBinding, b: &CodeBinding) -> bool {
    a.path == b.path
        && match (&a.symbol, &b.symbol) {
            (Some(x), Some(y)) => x == y,
            _ => a.start_line == b.start_line && a.end_line == b.end_line,
        }
}

/// Keeps the first of candidates that bind the same code.
pub fn dedupe(items: Vec<CandidateRef>) -> Vec<CandidateRef> {
    let mut kept: Vec<CandidateRef> = Vec::new();
    for item in items {
        let duplicate = kept
            .iter()
            .any(|other| match (&item.binding, &other.binding) {
                (Some(a), Some(b)) => {
                    a.path == b.path && a.start_line == b.start_line && a.symbol == b.symbol
                }
                _ => false,
            });
        if !duplicate {
            kept.push(item);
        }
    }
    kept
}

#[cfg(test)]
#[path = "lsp_candidates_tests.rs"]
mod tests;
