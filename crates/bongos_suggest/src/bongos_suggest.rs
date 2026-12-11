//! Diagram suggestions: sessions, processes and candidates.

pub mod context;
pub mod local;
pub mod lsp_candidates;
pub mod process;
pub mod session;
pub mod status_item;
pub mod symbols;

use std::rc::Rc;
use std::sync::Arc;

use bongos_diagram::suggest::{
    GlobalCandidateSource, GlobalContextSource, GlobalSuggester, GlobalTitleSource,
};
use bongos_diagram::{DiagramSettings, DiagramSuggestionSettings};
use fs::Fs;
use gpui::App;
use http_client::HttpClient;
use settings::Settings as _;

use crate::context::ProjectContextSource;
use crate::local::LocalSuggester;
use crate::lsp_candidates::LspCandidates;
use crate::process::ProcessHost;
use crate::session::{
    ClaudeSession, ExecutorTimer, Gate, SessionConfig, SessionTimer, claude_gate,
};
use crate::symbols::ProjectTitleSource;

/// How a Claude session starts its process and waits; the real ones in the app, fakes in tests.
pub struct SessionParts {
    /// Starts the process.
    pub host: Rc<dyn ProcessHost>,
    /// Sleeps.
    pub timer: Rc<dyn SessionTimer>,
    /// Decides whether Claude can be used.
    pub gate: Gate,
}

impl SessionParts {
    /// The real `claude` program, the executor's timer and the real login gate.
    pub fn claude(cx: &App) -> Self {
        Self {
            host: Rc::new(process::SmolProcessHost),
            timer: Rc::new(ExecutorTimer(cx.background_executor().clone())),
            gate: Rc::new(claude_gate),
        }
    }
}

/// Sets up the app's suggestion machinery when `diagram.suggestions.enabled` is on; with it off
/// nothing is registered and no process is ever started.
pub fn init(fs: Arc<dyn Fs>, cx: &mut App) {
    let settings = DiagramSettings::get_global(cx).suggestions.clone();
    if !settings.enabled {
        return;
    }
    let parts = SessionParts::claude(cx);
    let client = cx.http_client();
    let config = SessionConfig::from_settings(&settings);
    install(&settings, config, fs, client, parts, cx);
}

/// Registers the suggester, the candidate, context and title sources. Returns how many Claude
/// sessions it created: one, or none when `local_endpoint` is set (the local model has no session).
pub fn install(
    settings: &DiagramSuggestionSettings,
    config: SessionConfig,
    fs: Arc<dyn Fs>,
    client: Arc<dyn HttpClient>,
    parts: SessionParts,
    cx: &mut App,
) -> usize {
    let mut sessions = 0;
    // The suggesters hold `Rc` state and live on the main thread only; the trait objects are never
    // sent to another thread, so `Send + Sync` is not needed.
    #[allow(clippy::arc_with_non_send_sync)]
    let suggester: Arc<dyn bongos_diagram::suggest::Suggester> =
        match settings.local_endpoint.clone() {
            Some(endpoint) => Arc::new(LocalSuggester::new(
                client,
                endpoint,
                settings.model.clone(),
                settings.call_cap,
            )),
            None => {
                sessions = 1;
                Arc::new(ClaudeSession::new(
                    config,
                    parts.host,
                    parts.timer,
                    parts.gate,
                    cx,
                ))
            }
        };
    cx.set_global(GlobalSuggester(suggester));
    // The trait carries one binding and no list of the ones on the canvas, so the source starts
    // with none bound (it still leaves out the binding it is asked about); the scheduler drops
    // candidates already on its canvas.
    cx.set_global(GlobalCandidateSource(Arc::new(LspCandidates::default())));
    cx.set_global(GlobalContextSource(Arc::new(ProjectContextSource::new(fs))));
    cx.set_global(GlobalTitleSource(Arc::new(ProjectTitleSource::new())));
    sessions
}

#[cfg(test)]
#[path = "bongos_suggest_tests.rs"]
mod tests;
