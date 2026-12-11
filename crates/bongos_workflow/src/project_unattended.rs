//! The project default of the unattended setting: what a run records when nothing nearer states
//! a value. The app sets the reader; with none set the default is on.

use std::rc::Rc;

use bongos_workflow_model::{UnattendedChoice, UnattendedSource};
use gpui::{App, Global};

type Reader = Rc<dyn Fn(&str, &App) -> bool>;

/// Reads the project default of the unattended setting for a project id.
#[derive(Clone)]
pub struct ProjectUnattended {
    read: Reader,
}

impl Global for ProjectUnattended {}

impl ProjectUnattended {
    /// The default when no reader is set.
    pub const FALLBACK: UnattendedChoice = UnattendedChoice {
        value: true,
        source: UnattendedSource::Project,
    };

    /// Sets the reader of the project default, replacing an earlier one.
    pub fn set(read: impl Fn(&str, &App) -> bool + 'static, cx: &mut App) {
        cx.set_global(Self {
            read: Rc::new(read),
        });
    }

    /// The project default of `project`, as a choice with source `Project`.
    pub fn choice(project: &str, cx: &App) -> UnattendedChoice {
        match cx.try_global::<Self>() {
            Some(reader) => UnattendedChoice {
                value: (reader.read)(project, cx),
                source: UnattendedSource::Project,
            },
            None => Self::FALLBACK,
        }
    }
}
