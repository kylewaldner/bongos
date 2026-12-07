//! The data model of the IDE MCP server: session identity, tool catalog, handshake, call log and
//! the client configuration. It has no UI dependency.

mod config;
mod handshake;
mod identity;
mod log;
mod tools;

pub use config::*;
pub use handshake::*;
pub use identity::*;
pub use log::*;
pub use tools::*;

#[cfg(test)]
mod tests;
