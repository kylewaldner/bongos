//! Helpers shared by the bongos crates that need no UI: atomic file writes, ids and slugs,
//! data-directory paths and a cancel token, plus the modules for time, process identity, lock
//! files and JSON lines that later changes fill. It names no UI, settings or bongos crate.

pub mod cancel;
pub mod fs;
pub mod ids;
pub mod jsonl;
pub mod lock;
pub mod paths;
pub mod process;
pub mod time;

#[cfg(test)]
mod cancel_tests;
#[cfg(test)]
mod fs_tests;
#[cfg(test)]
mod ids_tests;
#[cfg(test)]
mod paths_tests;
