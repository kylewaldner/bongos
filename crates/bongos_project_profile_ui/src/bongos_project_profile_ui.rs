//! The views of project profiles: the `project profile` actions and their palette filter, the
//! install and uninstall confirmation view, the list of installed profiles, the status view, the
//! problems view and the "Project profile" section of the Lanes view. The engine,
//! `bongos_project_profile`, knows none of them; [`init`] registers what they need.

pub mod actions;
pub mod check_report;
pub mod install_view;
pub mod installed_view;
pub mod problems_view;
pub mod switch_command;
pub mod view;

use gpui::App;

pub use actions::{
    ONE_PROJECT_MESSAGE, ProjectProfileToast, action_types, init_palette, project_profile, register,
};

/// Registers the windows' side of the project profiles: the prefix argument of `install`, the
/// notices of refused runs and missed timers in each window, and the Lanes view section. Call
/// after `Part::ProjectProfile` started by `engine_parts::init` ([`bongos_project_profile::init`]).
pub fn init(cx: &mut App) {
    actions::init(cx);
    view::init(cx);
    init_palette(cx);
}

#[cfg(test)]
mod actions_tests;
#[cfg(test)]
mod literal_scan_tests;
#[cfg(test)]
mod palette_tests;
#[cfg(test)]
mod view_tests;
