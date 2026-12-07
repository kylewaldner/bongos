//! Supervision model for bongos: plain data and pure functions, no windows and no files.
//!
//! [`bounds`] settles the healing bounds of a run from four layers: the workflow definition's
//! `[heal]` table, the project's per-workflow table, the project's general table and the app
//! settings, which supply the built-in defaults.

pub mod bounds;
