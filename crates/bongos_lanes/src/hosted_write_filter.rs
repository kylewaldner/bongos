//! The write filter of a hosted job: what a workflow's writes to the project land and log, scrubbed
//! with the job's [`Scrub`] (its secrets and private repository names), the same scrub its
//! evidence is built with.
//!
//! `github prepare` sets it ([`install`]), so it is set on the hosted job only: on the desktop no
//! filter is set and a write lands and reads as it is. A document's content keeps its text but
//! never a secret (`<secret>` in its place); the text of logs, results and refusals is scrubbed
//! of secrets and private repository names too, so none reaches the public workflow host.

use std::sync::Arc;

use bongos_hosted::scrub::Scrub;
use bongos_workflow::project_writes::{HostedWriteFilter, set_write_filter};
use gpui::App;

/// Scrubs a hosted job's writes with the job's scrub.
pub struct ScrubWriteFilter {
    scrub: Scrub,
}

impl ScrubWriteFilter {
    pub fn new(scrub: Scrub) -> Self {
        Self { scrub }
    }
}

impl HostedWriteFilter for ScrubWriteFilter {
    fn document_content(&self, content: String) -> String {
        self.scrub.secrets(&content)
    }

    fn text(&self, text: &str) -> String {
        self.scrub.text(text)
    }
}

/// Scrubs this process's writes with `scrub` from now on.
pub fn install(scrub: Scrub, cx: &mut App) {
    set_write_filter(Arc::new(ScrubWriteFilter::new(scrub)), cx);
}
