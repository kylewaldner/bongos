//! The pre-run summary's `unattended` choice: the line `unattended: on (project setting)` and a
//! toggle that writes the person's value into the start request with source `Start`. It shows
//! only while `unattended_runs.enabled` is on.

use bongos_workflow::StartRequest;
use bongos_workflow::present::summary::{StartChoice, StartPreview, SummaryChoices};
use bongos_workflow_model::{UnattendedChoice, UnattendedSource};
use gpui::App;

use crate::is_enabled;
use crate::project_default::project_unattended;

/// The name the choice is registered under.
pub const NAME: &str = "unattended";

/// The choice of a start: the toggled value, else the project default.
pub fn read(preview: &StartPreview, cx: &App) -> Option<StartChoice> {
    if !is_enabled(cx) {
        return None;
    }
    Some(match preview.toggled {
        Some(value) => StartChoice {
            label: NAME.to_string(),
            value,
            source_text: "your choice".to_string(),
        },
        None => StartChoice {
            label: NAME.to_string(),
            value: project_unattended(preview.project_id.as_deref().unwrap_or_default(), cx),
            source_text: "project setting".to_string(),
        },
    })
}

/// Writes the person's value into `request`, with source `Start`.
pub fn write(request: &mut StartRequest, value: bool) {
    request.unattended = Some(UnattendedChoice {
        value,
        source: UnattendedSource::Start,
    });
}

/// Registers the choice with the summary.
pub fn register(cx: &mut App) {
    SummaryChoices::register(NAME, read, write, cx);
}
