//! What the user sees of the shell environment: a notice when reading the login shell's
//! environment failed, and `shell environment: show`, which opens a read-only report.

mod notice;
mod show;

#[cfg(test)]
mod tests;

use gpui::App;
use workspace::Workspace;

pub use show::report;

/// Registers the failure notice and the `shell environment: show` command. Call once at startup.
pub fn init(cx: &mut App) {
    notice::observe(cx);
    cx.observe_new(|workspace: &mut Workspace, _, _| show::register(workspace))
        .detach();
}
