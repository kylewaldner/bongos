use std::fs;
use std::io;
use std::path::Path;

use crate::answers::SetupAnswers;
use crate::marker::{MarkerRead, MarkerState};

/// What a start found on disk. Each boolean says whether that path exists (see [`exists`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProbeInputs {
    pub marker: MarkerRead,
    pub settings_file: bool,
    pub global_settings_file: bool,
    pub keymap_file: bool,
    pub bongos_dir: bool,
    pub active_profile: bool,
    pub repositories_dir: bool,
}

/// What a start does about first-run setup.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FirstRun {
    /// Show the setup screen.
    Show,
    /// Setup is done; do nothing.
    SetUp,
    /// No marker, but the user already has configuration: treat as set up and leave it alone.
    SetUpExisting,
    /// A start stopped while applying these answers; apply them again.
    Resume(SetupAnswers),
}

/// Whether something exists at `path`, without following a final symlink. Any error other than
/// not-found (permission denied, a parent that is a regular file) counts as existing, so a path
/// that cannot be checked never makes a user with configuration see the setup screen.
pub fn exists(path: &Path) -> bool {
    match fs::symlink_metadata(path) {
        Ok(_) => true,
        Err(error) => error.kind() != io::ErrorKind::NotFound,
    }
}

pub fn probe(inputs: &ProbeInputs) -> FirstRun {
    match &inputs.marker {
        MarkerRead::Unreadable => FirstRun::SetUp,
        MarkerRead::Valid(marker) => match marker.state() {
            MarkerState::Done => FirstRun::SetUp,
            // An applying marker without answers cannot be resumed; showing the screen again
            // could overwrite configuration already applied, so it counts as set up.
            MarkerState::Applying => match marker.answers() {
                Some(answers) => FirstRun::Resume(answers.clone()),
                None => FirstRun::SetUp,
            },
            MarkerState::Pending => FirstRun::Show,
        },
        MarkerRead::Missing => {
            let has_existing_configuration = inputs.settings_file
                || inputs.global_settings_file
                || inputs.keymap_file
                || inputs.bongos_dir
                || inputs.active_profile
                || inputs.repositories_dir;
            if has_existing_configuration {
                FirstRun::SetUpExisting
            } else {
                FirstRun::Show
            }
        }
    }
}
