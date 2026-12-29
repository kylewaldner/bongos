//! The project default of the unattended setting: what a run records when nothing nearer states
//! a value. The app sets the reader; with none set the default is on.

use std::rc::Rc;

use bongos_workflow_model::{UnattendedChoice, UnattendedSource};
use gpui::App;

use crate::extensions::EngineExtensions;

/// Reads the project default of the unattended setting for a project id, held by
/// [`EngineExtensions::project_unattended`].
pub struct ProjectUnattended;

impl ProjectUnattended {
    /// The default when no reader is set.
    pub const FALLBACK: UnattendedChoice = UnattendedChoice {
        value: true,
        source: UnattendedSource::Project,
    };

    /// Sets the reader of the project default, replacing an earlier one.
    pub fn set(read: impl Fn(&str, &App) -> bool + 'static, cx: &mut App) {
        EngineExtensions::update(cx, |extensions| {
            extensions.project_unattended.set(Rc::new(read))
        });
    }

    /// The project default of `project`, as a choice with source `Project`.
    pub fn choice(project: &str, cx: &App) -> UnattendedChoice {
        match EngineExtensions::try_read(cx)
            .and_then(|extensions| extensions.project_unattended.get())
        {
            Some(reader) => UnattendedChoice {
                value: reader(project, cx),
                source: UnattendedSource::Project,
            },
            None => Self::FALLBACK,
        }
    }
}
