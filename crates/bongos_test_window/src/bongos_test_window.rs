//! A window and editor bootstrap for tests: one call builds the app state, a fake file system with
//! the given files, a project and a painted workspace window. [`FakeItem`] is a workspace item
//! with knobs and counters for tests of pane and close behavior.

#![cfg(any(test, feature = "test-support"))]

mod fake_item;
mod world;

pub use fake_item::{FakeItem, SaveOutcome};
pub use world::{Options, World, app_with_window, open, paint};

#[cfg(test)]
mod tests;
