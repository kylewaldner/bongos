//! The attach indicator: the companion text of the MCP status slot. It reads "attach ready" while
//! the server listens with no connection, "agent attached (N)" with N connections, and nothing
//! otherwise (never started, failed or detached). It follows the server's events, never polls.

use std::cell::Cell;
use std::rc::Rc;

use bongos_mcp_ui::status::McpSlotCompanion;
use gpui::{App, Entity, SharedString};

use crate::server::{AttachEvent, AttachServer, AttachState};

/// The text for a server that `listening` or not, with `connections` open connections.
pub fn indicator_text(listening: bool, connections: usize) -> Option<SharedString> {
    match (listening, connections) {
        (false, _) => None,
        (true, 0) => Some("attach ready".into()),
        (true, count) => Some(format!("agent attached ({count})").into()),
    }
}

/// Puts the indicator in the MCP slot now and keeps it current on every state and connection
/// change of `server`.
pub fn install(server: &Entity<AttachServer>, cx: &mut App) {
    let (listening, connections) = server.read_with(cx, |server, _| {
        (
            matches!(server.state(), AttachState::Listening { .. }),
            server.connection_count(),
        )
    });
    McpSlotCompanion::set(indicator_text(listening, connections), cx);
    // The handler tracks the values the events carry instead of reading the server, so each
    // update uses the event's own value and not whatever the server holds when the handler runs.
    let listening = Rc::new(Cell::new(listening));
    let connections = Rc::new(Cell::new(connections));
    cx.subscribe(server, move |_, event: &AttachEvent, cx| {
        match event {
            AttachEvent::State(state) => {
                listening.set(matches!(state, AttachState::Listening { .. }));
            }
            AttachEvent::Connections(count) => connections.set(*count),
        }
        McpSlotCompanion::set(indicator_text(listening.get(), connections.get()), cx);
    })
    .detach();
}

#[cfg(test)]
#[path = "indicator_tests.rs"]
mod tests;
