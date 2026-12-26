//! The search backend: finds and lists matches of a compiled pattern in a multibuffer snapshot.
//! Every operation is a plain sync function over a cheap-to-clone snapshot, meant to run in
//! `cx.background_spawn`, and checks its [`Cancel`] between pieces of work.

mod engine;

#[cfg(test)]
mod backend_tests;

pub use bongos_isearch_model::Direction;
pub use engine::*;
