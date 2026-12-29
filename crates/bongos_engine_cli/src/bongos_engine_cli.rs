//! The command line of the engine, shared by `bongos` and `bongos-headless`: the lanes' words
//! ([`lanes_cli`]) and what names a project's files on a machine, which `bongos_core` defines and
//! this crate re-exports ([`project_hex`], [`CHECKOUT_CACHES_DIR`] and [`checkout_cache_dir`]).
//! It names no UI crate, and no crate that names `bongos_engine_host`: the host takes them from
//! here, so the command line and the host agree on one definition.

pub mod git_credential;
pub mod lanes_cli;

pub use bongos_core::paths::{CHECKOUT_CACHES_DIR, checkout_cache_dir, project_hex};
