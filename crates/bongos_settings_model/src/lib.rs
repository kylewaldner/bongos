//! The model behind the settings editor: rows, controls, staged edits and the metadata
//! keywords read from the settings schema. No UI code lives here.

mod meta;
mod types;

#[cfg(test)]
mod tests;

pub use meta::MetaError;
pub use types::*;
