//! Which `[[install]]` steps a warm run performs: those `[warm] install` names, in that order,
//! or with it absent every `run_command`, `make_directory` and `write_file` step in profile
//! order. Pure.

use crate::format::{Install, Profile};

/// The steps a warm run performs and the steps it leaves out, for the job's log.
#[derive(Debug, Clone, PartialEq)]
pub struct Selection<'a> {
    pub steps: Vec<&'a Install>,
    /// The ids of the steps not selected, in profile order, each with why.
    pub skipped: Vec<Skipped>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Skipped {
    pub id: String,
    pub reason: &'static str,
}

fn runnable(step: &Install) -> bool {
    step.run_command.is_some() || step.make_directory.is_some() || step.write_file.is_some()
}

pub fn select(profile: &Profile) -> Selection<'_> {
    let named = profile.warm.as_ref().and_then(|warm| warm.install.as_ref());
    let steps: Vec<&Install> = match named {
        Some(ids) => ids
            .iter()
            .filter_map(|id| profile.install.iter().find(|step| step.id == *id))
            .collect(),
        None => profile
            .install
            .iter()
            .filter(|step| runnable(step))
            .collect(),
    };
    let skipped = profile
        .install
        .iter()
        .filter(|step| !steps.iter().any(|chosen| chosen.id == step.id))
        .map(|step| Skipped {
            id: step.id.clone(),
            reason: if named.is_some() {
                "not named in warm install"
            } else {
                "not a run_command, make_directory or write_file step"
            },
        })
        .collect();
    Selection { steps, skipped }
}
