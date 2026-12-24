//! The data model of the IDE MCP server: session identity, tool catalog, handshake, call log and
//! the client configuration. It has no UI dependency.

#[cfg(unix)]
pub mod bridge;
mod children;
mod config;
mod dispatch;
mod handshake;
mod identity;
mod log;
mod project_writes;
pub mod propose;
mod records;
pub mod scope;
#[cfg(unix)]
mod socket;
mod tools;

pub use children::*;
pub use config::*;
pub use dispatch::*;
pub use handshake::*;
pub use identity::*;
pub use log::*;
pub use project_writes::*;
pub use propose::*;
pub use records::*;
pub use scope::ScopeTarget;
#[cfg(unix)]
pub use socket::*;
pub use tools::*;

#[cfg(test)]
mod tests;
