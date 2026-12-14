//! The model behind the settings editor: rows, controls, staged edits and the metadata
//! keywords read from the settings schema. No UI code lives here.

mod meta;
mod rows;
mod types;

#[cfg(test)]
mod rows_tests;
#[cfg(test)]
mod tests;

pub use meta::MetaError;
pub use rows::rows;
pub use types::*;
