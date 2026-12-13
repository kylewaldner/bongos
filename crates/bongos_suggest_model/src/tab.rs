//! The Tab overload: which action a Tab press takes in a diagram.

/// What a Tab press does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TabDecision {
    /// Accept the gray title completion after the caret.
    AcceptTitle,
    /// Accept the ghost box or edge proposed on the canvas.
    AcceptGhost,
    /// Nothing to accept; Tab keeps its normal behavior.
    Fallthrough,
}

/// Decides what Tab does. A showing title ghost wins, then a canvas ghost, else Tab falls through.
pub fn tab_decision(title_ghost: bool, canvas_ghost: bool) -> TabDecision {
    if title_ghost {
        TabDecision::AcceptTitle
    } else if canvas_ghost {
        TabDecision::AcceptGhost
    } else {
        TabDecision::Fallthrough
    }
}

#[cfg(test)]
#[path = "tab_tests.rs"]
mod tests;
