//! The views of lanes: the `lanes` actions, the lanes view with its sections, the last window
//! close and the summary and dry run buffers. Callers outside the engine name them here, not
//! through `bongos_lanes`.

pub use bongos_lanes::{actions, lanes_view, last_window, surfaces};

pub use bongos_lanes::actions::{
    AdoptArgs, AdoptPrompt, DROP_CHOICES, ENGINE_HOST_MESSAGE, LanesToast,
    NOTHING_TO_ADOPT_MESSAGE, ONE_PROJECT_MESSAGE, action_types, adopt_as_person, adopt_prompt,
    adoptable_tasks, init_palette, lanes, register, start_lanes_headless, task,
};
pub use bongos_lanes::lanes_view::{
    LanesSource, LanesView, LanesViewCommand, LanesViewSection, LanesViewSections, PointRow,
    SectionActions, SectionCommand, StoreLanes, show_lanes_view,
};
pub use bongos_lanes::last_window::{
    CloseFirst, CloseOutcome, LAST_WINDOW_CHOICES, LAST_WINDOW_DETAIL, LAST_WINDOW_QUESTION,
    LastWindowAnswer, LastWindowChoice, LastWindowClose, answer_of, close_first, close_last_window,
    close_window_after_lanes, live_runs_at_quit, settle_live_runs_at_quit,
};
pub use bongos_lanes::surfaces::{
    DRY_RUN_TITLE, START_CHOICES, SUMMARY_TITLE, SummaryContext, open_text_buffer,
    startable_workflows, summarize_then_start, summary_inputs, ungated_steps,
};
