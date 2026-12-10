//! Publishing a diagram as a web page: `diagram: publish`, `diagram: open published` and
//! `diagram: unpublish`. The commands are hidden and only say that publishing is off while
//! `diagram.publish` is false (see [`crate::actions`]); while it is true they route to
//! [`commands`]: `diagram: publish` runs [`flow`]; the other two are not built yet.

pub mod commands;
pub mod flow;
pub mod html_export;
pub mod skill_run;
pub mod snapshot;

#[cfg(test)]
#[path = "publish_tests.rs"]
mod tests;
