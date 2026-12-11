//! First-run setup: the actions that run it, the palette gate, and the building blocks of its
//! screens.

mod actions;
pub mod apply;
mod controls;
<<<<<<< HEAD
mod general;
=======
mod flow;
>>>>>>> origin/topic/43-first-run-setup
mod settings;

pub use actions::{ENABLED_ACTIONS, OFF_MESSAGE, SetupPage, SetupToast, action_types, setup};
pub use apply::{
    ApplyEnv, ApplyReport, Failed, FailedStep, Skipped, Written, add_repository_with, apply,
    apply_with, resume, resume_with,
};
pub use controls::{
    ChoiceRow, ChoiceValue, EMACS_LINE, PROMPT_LINE, keymap_choices, keymap_from_content,
    keymap_to_content, problem_text, prompt_style_choices, repository_row, style_from_content,
    style_preview, style_to_content,
};
<<<<<<< HEAD
pub use general::{GeneralSettingsSections, GeneralSettingsView, SectionBuilder};
=======
pub use flow::{
    EMPTY_PATH_MESSAGE, FlowState, ListedRepository, PATH_PROMPT, PATH_PROMPT_HOST, Page,
    SetupFlowView, Summary, TITLE, show, show_with_env,
};
>>>>>>> origin/topic/43-first-run-setup
pub use settings::SetupSettings;

use gpui::App;

/// Registers the setup actions on every workspace and keeps the palette gate in step with
/// `setup.enabled`.
pub fn init(cx: &mut App) {
    actions::init(cx);
}

#[cfg(test)]
mod apply_tests;
#[cfg(test)]
<<<<<<< HEAD
mod general_tests;
=======
mod flow_tests;
>>>>>>> origin/topic/43-first-run-setup
#[cfg(test)]
mod tests;
