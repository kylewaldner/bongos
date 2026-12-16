//! The engine side of the bongos Slack integration, with no window or view code: the `slack`
//! settings (`settings`), the HTTP client of the Slack Web API (`client`), the connection and its
//! secret store (`connection`) and the service every request goes through (`service`).

pub mod client;
pub mod connection;
pub mod service;
pub mod settings;

pub use service::{SlackError, SlackService, SlackState};
pub use settings::SlackSettings;

#[cfg(test)]
mod client_tests;
