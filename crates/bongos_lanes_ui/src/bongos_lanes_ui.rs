//! The views of lanes: the `lanes` actions and their palette filter, the lanes view with its
//! sections, the last window close and the summary and dry run buffers. The engine,
//! `bongos_lanes`, knows none of them; [`init`] registers what they need against it.

pub mod actions;
pub mod lanes_view;
pub mod last_window;
mod notification_window;
mod settings_rows;
pub mod surfaces;

pub use actions::{
    AdoptArgs, AdoptPrompt, DROP_CHOICES, ENGINE_HOST_MESSAGE, LanesToast,
    NOTHING_TO_ADOPT_MESSAGE, ONE_PROJECT_MESSAGE, action_types, adopt_as_person, adopt_prompt,
    adoptable_tasks, init_palette, lanes, open_gate_notification, open_lanes_notification,
    open_run_notification, register, start_lanes_headless, task,
};
pub use lanes_view::{
    LanesSource, LanesView, LanesViewCommand, LanesViewSection, LanesViewSections, PointRow,
    SectionActions, SectionCommand, StoreLanes, show_lanes_view,
};
pub use last_window::{
    CloseFirst, CloseOutcome, LAST_WINDOW_CHOICES, LAST_WINDOW_DETAIL, LAST_WINDOW_QUESTION,
    LastWindowAnswer, LastWindowChoice, LastWindowClose, answer_of, close_first, close_last_window,
    close_window_after_lanes, live_runs_at_quit, settle_live_runs_at_quit,
};
pub use surfaces::{
    DRY_RUN_TITLE, START_CHOICES, SUMMARY_TITLE, SummaryContext, open_text_buffer,
    open_text_buffer_with, startable_workflows, summarize_then_start, summary_inputs,
    ungated_steps,
};

/// Registers `lanes-mode`, the major mode of the lanes view, and the opener of lane gate
/// notifications. Call after `Part::Lanes` started by
/// `engine_parts::init` (`bongos_lanes::init`).
pub fn init(cx: &mut gpui::App) {
    lanes_view::register_mode(cx);
    bongos_notify::TargetOpeners::register(actions::open_gate_notification, cx);
    bongos_notify::TargetOpeners::register(actions::open_lanes_notification, cx);
    bongos_notify::TargetOpeners::register(actions::open_run_notification, cx);
    init_palette(cx);
    settings_rows::register(cx);
}

#[cfg(test)]
mod actions_tests;
#[cfg(test)]
mod area_exemption_view_tests;
#[cfg(test)]
mod lanes_view_surface_tests;
#[cfg(test)]
mod lanes_view_tests;
#[cfg(test)]
mod last_window_tests;
#[cfg(test)]
mod palette_gate_tests;
#[cfg(test)]
mod settings_rows_tests;
