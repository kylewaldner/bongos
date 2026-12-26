//! The data model of agent attach: tool input and output types, the opt-in switch, socket file
//! naming, screenshot size math, log redaction and the command allowlist. It has no UI
//! dependency.

pub mod allowlist;
#[cfg(unix)]
pub mod bridge;
mod image;
mod mode;
mod redact;
#[cfg(unix)]
mod socket;
mod texts;
mod tools;

pub use image::*;
pub use mode::*;
pub use redact::*;
#[cfg(unix)]
pub use socket::*;
pub use texts::*;
pub use tools::*;

#[cfg(test)]
mod tests;
