//! The first-run setup model: the user's answers, the on-disk marker that records how far setup
//! got, and the pure decision of what a start does about setup.

mod answers;
mod marker;
mod probe;
mod repository;

pub use answers::{KeymapChoice, PickedRepository, PromptStyleChoice, SetupAnswers};
pub use marker::{
    MARKER_FILE_NAME, Marker, MarkerRead, MarkerState, marker_path, read_marker, write_marker,
};
pub use probe::{FirstRun, ProbeInputs, exists, probe};
pub use repository::{
    AddRefusal, ExistingEntry, NewEntry, PathProblem, RepositoryHealth, git_check, health,
    normalize, plan_add,
};

#[cfg(test)]
mod repository_tests;
#[cfg(test)]
mod tests;
