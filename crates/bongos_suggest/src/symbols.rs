//! Title completion for diagram boxes from the project's symbols, file names and diagram titles.

use std::path::PathBuf;

use bongos_diagram::suggest::TitleSource;
use bongos_suggest_model::titles::{TitleKind, rank_titles};
use bongos_suggest_model::types::TitleCandidate;
use gpui::{App, AppContext as _, Task, WeakEntity};
use project::Project;
use project::lsp_store::SymbolLocation;

use crate::context::ProjectContextSource;

/// The most candidates one lookup returns.
pub const MAX_CANDIDATES: usize = 20;
/// The most worktree entries one lookup looks at.
const MAX_FILES_SCANNED: usize = 20_000;
/// The most file candidates one lookup keeps before ranking.
const MAX_FILE_CANDIDATES: usize = 200;

/// The app's [`TitleSource`]: language server symbols, file names without extension and the
/// titles of the task's diagrams, ranked by [`rank_titles`]. When no language server answers,
/// the files and titles alone are offered. An empty prefix offers nothing.
#[derive(Clone, Default)]
pub struct ProjectTitleSource {
    diagram_titles: Option<(ProjectContextSource, PathBuf)>,
}

impl ProjectTitleSource {
    /// A source with symbols and file names only.
    pub fn new() -> Self {
        Self::default()
    }

    /// Also offers the diagram titles of the task in `task_dir`, from what `context` has cached
    /// for it; while nothing is cached, no titles are offered.
    pub fn with_diagram_titles(mut self, context: ProjectContextSource, task_dir: PathBuf) -> Self {
        self.diagram_titles = Some((context, task_dir));
        self
    }
}

/// File candidates: names without extension that continue `prefix`, with their paths.
fn file_candidates(project: &Project, prefix: &str, cx: &App) -> Vec<TitleCandidate> {
    let prefix = prefix.to_lowercase();
    let mut found = Vec::new();
    for worktree in project.visible_worktrees(cx) {
        let snapshot = worktree.read(cx).snapshot();
        for entry in snapshot.files(false, 0).take(MAX_FILES_SCANNED) {
            let Some(stem) = entry.path.file_stem() else {
                continue;
            };
            if stem.to_lowercase().starts_with(&prefix) {
                found.push(TitleCandidate {
                    title: stem.to_string(),
                    detail: Some(entry.path.as_unix_str().to_string()),
                });
                if found.len() >= MAX_FILE_CANDIDATES {
                    return found;
                }
            }
        }
    }
    found
}

fn symbol_candidate(symbol: &project::Symbol) -> TitleCandidate {
    let location = match &symbol.path {
        SymbolLocation::InProject(path) => path.path.as_unix_str().to_string(),
        SymbolLocation::OutsideProject { abs_path, .. } => abs_path.display().to_string(),
    };
    located_candidate(&symbol.name, &location, symbol.range.start.0.row)
}

/// A candidate titled `name`, with the detail `location:line` for the zero-based `row`.
fn located_candidate(name: &str, location: &str, row: u32) -> TitleCandidate {
    TitleCandidate {
        title: name.to_string(),
        detail: Some(format!("{location}:{}", row + 1)),
    }
}

/// Merges the candidates of every source and ranks them for `prefix`, keeping at most
/// [`MAX_CANDIDATES`].
fn merge_and_rank(
    prefix: &str,
    symbols: Vec<TitleCandidate>,
    files: Vec<TitleCandidate>,
    titles: Vec<String>,
) -> Vec<TitleCandidate> {
    let mut candidates: Vec<(TitleKind, TitleCandidate)> = symbols
        .into_iter()
        .map(|symbol| (TitleKind::Symbol, symbol))
        .collect();
    candidates.extend(files.into_iter().map(|file| (TitleKind::File, file)));
    candidates.extend(titles.into_iter().map(|title| {
        (
            TitleKind::Title,
            TitleCandidate {
                title,
                detail: None,
            },
        )
    }));
    rank_titles(prefix, candidates)
        .into_iter()
        .take(MAX_CANDIDATES)
        .map(|ranked| ranked.candidate)
        .collect()
}

impl TitleSource for ProjectTitleSource {
    fn complete(
        &self,
        project: WeakEntity<Project>,
        prefix: String,
        cx: &mut App,
    ) -> Task<Vec<TitleCandidate>> {
        if prefix.is_empty() {
            return Task::ready(Vec::new());
        }
        let titles = self
            .diagram_titles
            .as_ref()
            .and_then(|(context, task_dir)| context.cached(task_dir))
            .map(|context| context.diagram_titles.clone())
            .unwrap_or_default();
        let symbols = project
            .update(cx, |project, cx| project.symbols(&prefix, cx))
            .ok();
        let files = project
            .read_with(cx, |project, cx| file_candidates(project, &prefix, cx))
            .unwrap_or_default();
        cx.background_spawn(async move {
            let symbols = match symbols {
                Some(task) => task.await.unwrap_or_default(),
                None => Vec::new(),
            };
            let symbols = symbols.iter().map(symbol_candidate).collect();
            merge_and_rank(&prefix, symbols, files, titles)
        })
    }
}

#[cfg(test)]
#[path = "symbols_tests.rs"]
mod tests;
