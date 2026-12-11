//! The remote authority systems of a project: the shared state kept as refs on a git remote
//! ([`store::RemoteStore`]), its local cache with the age and source of what it shows
//! ([`cache::Cache`]), whether the remote can be used now and how fast it may be written
//! ([`connection::ConnectionControl`]), the locks shared between engines on that remote
//! ([`locks::RemoteLocks`]) and the id of this machine's engine ([`engine_id`]).

pub mod cache;
pub mod connection;
pub mod engine_id;
pub mod locks;
pub mod store;

#[cfg(test)]
mod cache_tests;
#[cfg(test)]
mod connection_tests;
#[cfg(test)]
mod engine_id_tests;
#[cfg(test)]
mod locks_tests;
#[cfg(test)]
mod store_tests;
