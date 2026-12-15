//! The model behind the settings editor: rows, controls, staged edits and the metadata
//! keywords read from the settings schema. No UI code lives here.

mod draft;
mod meta;
mod problems;
mod rows;
mod types;

#[cfg(test)]
mod coverage_tests;
#[cfg(test)]
mod draft_tests;
#[cfg(test)]
mod migration_editor_tests;
#[cfg(test)]
mod migration_project_tests;
#[cfg(test)]
mod migration_tests;
#[cfg(test)]
mod rows_tests;
#[cfg(test)]
mod tests;

pub use draft::{Draft, RenderError};
pub use meta::MetaError;
pub use problems::problems;
pub use rows::rows;
pub use types::*;
