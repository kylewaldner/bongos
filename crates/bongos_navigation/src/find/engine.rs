//! The request behind find in files, and its scope. The search itself is the quick project
//! search engine: [`search`] turns a [`FindRequest`] into an [`EngineRequest`] and streams its
//! rows.

use bongos_minibuffer::Candidate;
use bongos_minibuffer_model::Cancel;
use bongos_navigation_model::flags::Flags;
use bongos_navigation_model::quick;
use bongos_navigation_model::scope::{self, ScopeToken};
use futures::channel::mpsc;
use gpui::{App, Entity, SharedString};
use language::Buffer;
use project::Project;
use project::search::SearchQuery;
use util::paths::PathStyle;

use crate::quick::engine::{self, EngineRequest, QuickStatus};

/// What to search for, and where.
#[derive(Clone, Debug, Default)]
pub struct FindRequest {
    /// The text (or pattern, with `flags.regex`) to find. Empty finds nothing.
    pub text: String,
    pub flags: Flags,
    /// Directories, globs and negated globs from after ` -- `.
    pub scope: Vec<ScopeToken>,
    /// A directory the whole search stays in (`M-d`), as a project path.
    pub base_dir: Option<String>,
    /// The buffers searched when `flags.open_buffers` is set: those of every editor in the panes,
    /// as the caller collects them.
    pub buffers: Vec<Entity<Buffer>>,
}

impl FindRequest {
    /// Parses `input` as `text -- scope tokens`.
    pub fn new(input: &str, flags: Flags) -> Self {
        let parts = scope::parse(input);
        Self {
            text: parts.text,
            flags,
            scope: parts.scope,
            base_dir: None,
            buffers: Vec::new(),
        }
    }

    pub fn base_dir(mut self, dir: impl Into<String>) -> Self {
        self.base_dir = Some(dir.into());
        self
    }

    pub fn buffers(mut self, buffers: Vec<Entity<Buffer>>) -> Self {
        self.buffers = buffers;
        self
    }

    /// The include globs. Directory tokens and globs narrow together (`src/main *.kt` is the
    /// Kotlin files under `src/main`), and the base directory narrows every one of them.
    pub(crate) fn include_globs(&self) -> Vec<String> {
        let dirs: Vec<&str> = self
            .scope
            .iter()
            .filter_map(|token| match token {
                ScopeToken::Directory(dir) => Some(dir.as_str()),
                _ => None,
            })
            .collect();
        let globs: Vec<&str> = self
            .scope
            .iter()
            .filter_map(|token| match token {
                ScopeToken::Include(glob) => Some(glob.as_str()),
                _ => None,
            })
            .collect();
        quick::dir_globs(self.base_dir.as_deref(), &dirs, &globs)
    }

    fn exclude_globs(&self) -> Vec<String> {
        self.scope
            .iter()
            .filter(|token| token.is_exclude())
            .map(ScopeToken::glob)
            .collect()
    }

    /// The project search for this request, or the reason there is none.
    pub(crate) fn query(
        &self,
        full_paths: bool,
        path_style: PathStyle,
    ) -> Result<SearchQuery, SharedString> {
        EngineRequest::from(self.clone()).query(full_paths, path_style)
    }
}

impl From<FindRequest> for EngineRequest {
    fn from(request: FindRequest) -> Self {
        Self {
            case_sensitive: request.flags.case_sensitive(&request.text),
            regex: request.flags.regex,
            whole_word: request.flags.whole_word,
            include: request.include_globs(),
            exclude: request.exclude_globs(),
            buffers: request.flags.open_buffers.then_some(request.buffers),
            text: request.text,
        }
    }
}

/// Starts the search for `request` and returns its rows as they are found; see
/// [`engine::search`]. Find in files shows rows only, so the collector of the matches is dropped
/// and the search lives as long as the row stream.
pub fn search(
    project: &Entity<Project>,
    request: FindRequest,
    cancel: Cancel,
    on_status: impl Fn(QuickStatus, &mut App) + 'static,
    cx: &mut App,
) -> mpsc::Receiver<Vec<Candidate>> {
    let (rows, _collector) = engine::search(project, request.into(), cancel, on_status, cx);
    rows
}
