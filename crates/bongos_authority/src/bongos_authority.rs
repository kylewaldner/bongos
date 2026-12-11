//! The remote authority systems of a project: the shared state kept as refs on a git remote
//! ([`store::RemoteStore`]), the locks shared between engines on that remote
//! ([`locks::RemoteLocks`]) and the id of this machine's engine ([`engine_id`]).

pub mod engine_id;
pub mod locks;
pub mod store;

#[cfg(test)]
mod engine_id_tests;
#[cfg(test)]
mod locks_tests;
#[cfg(test)]
mod store_tests;
