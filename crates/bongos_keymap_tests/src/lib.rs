//! Tests only. The keymap table harness (`harness`), the action crates and app-only stand-ins the
//! shipped keymaps need (`link`), the tables (`tables`) and the window-driven keymap tests
//! (`window`). Outside `cfg(test)` the library is empty, so a normal build builds nothing of it.

#[cfg(test)]
pub mod harness;
#[cfg(test)]
pub mod link;
#[cfg(test)]
pub mod tables;
#[cfg(test)]
pub mod window;
