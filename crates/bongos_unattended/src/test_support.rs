//! Fixtures of the engine's tests that the tests of the views (`bongos_unattended_ui`) use too: a
//! decision, a project's writer, and the world of a step parked on a prerequisite.

pub use crate::decisions_tests::decision;
pub use crate::env_tests::{PROJECT, run_id};
pub use crate::ledger_tests::writer as ledger_writer;
pub use crate::prereq_waits_tests::{Fake, NOBODY, SESSION, World, work, world};
