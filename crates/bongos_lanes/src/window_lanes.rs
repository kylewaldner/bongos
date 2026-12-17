//! What the engine side of lanes shares with the lane commands: the lanes a window reaches
//! ([`WindowLanes`]) and the messages the host answers a command with (lanes off, an accept, an
//! adopt).

use std::rc::Rc;

use anyhow::Result;
use gpui::Global;

use crate::accept_graph::Accepted;
use crate::adopt::Adopted;
use crate::dispatcher::Lanes;

/// The toast a command shows while `lanes.enabled` is false.
pub const OFF_MESSAGE: &str = "Lanes are off (lanes.enabled)";

/// The lanes this window reaches, when it reaches them. Without them (and without an engine host
/// to ask), `lanes: adopt` says the lanes run in the engine host.
#[derive(Default)]
pub struct WindowLanes(pub Option<Rc<Lanes>>);

impl Global for WindowLanes {}

/// The toast of an accept.
pub fn accepted_message(result: &Result<Accepted>) -> String {
    match result {
        Ok(Accepted::Landed { commit, .. }) => format!(
            "Task graph accepted: the stamp landed in {}",
            &commit[..commit.len().min(12)]
        ),
        Ok(Accepted::Unchanged { .. }) => "The task graph is already accepted".to_string(),
        Ok(Accepted::Landing { change_id, .. }) => format!(
            "Accepting the task graph: its landing runs on (change {change_id}); if it waits, \
             approve it with project: approve"
        ),
        Err(error) => format!("Could not accept the task graph: {error:#}"),
    }
}

/// The toast of an adopt: what moved, or the refusal.
pub fn adopted_message(result: &Result<Adopted>) -> String {
    match result {
        Ok(adopted) => {
            let mut message = match &adopted.from {
                Some(from) => format!("{} adopted by {} from {from}", adopted.task, adopted.lane),
                None => format!("{} adopted by {}", adopted.task, adopted.lane),
            };
            if adopted.dropped_work {
                message.push_str("; the unreadable old work was dropped");
            }
            message
        }
        Err(error) => format!("{error:#}"),
    }
}
