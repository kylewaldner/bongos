//! `project profile: switch`: makes another profile of the project the active one on this
//! machine by setting the pointer, and nothing else.
//!
//! - It picks a slug among master's profiles and the ones installed here.
//! - It is refused while any lane of the project is running or waiting ("3 lanes are running;
//!   stop them first (lanes: stop)"): the active profile gives the lanes their values.
//! - It sets the pointer (one `write_atomic` file) and the `active` key the snapshot exporter
//!   reads, and says "not installed here" when the slug has no install record on this machine.
//!   It installs and uninstalls nothing.

use std::sync::Arc;

use bongos_project_repo::StateWriter;
use chrono::{DateTime, Utc};
use gpui::{App, AppContext as _, Task};

use crate::exporter::{ACTIVE_KEY, KV_NAMESPACE};
use crate::lane_source::ProfileLaneSource;
use crate::store::{Store, is_slug};
use crate::uninstall::LaneCheck;
use crate::uninstall_review::{location_of, uninstall_context};

/// What a switch to a slug with no install record on this machine says.
pub const NOT_INSTALLED: &str = "not installed here";

/// "3 lanes are running; stop them first (lanes: stop)"; `None` when no lane runs.
pub fn lanes_running_text(lanes: usize) -> Option<String> {
    match lanes {
        0 => None,
        1 => Some("1 lane is running; stop it first (lanes: stop)".to_string()),
        lanes => Some(format!(
            "{lanes} lanes are running; stop them first (lanes: stop)"
        )),
    }
}

/// What a switch runs with.
pub struct SwitchContext {
    pub store: Store,
    pub project: String,
    pub lanes: LaneCheck,
    /// The project's state writer, for the `active` key the snapshot exporter reads.
    pub writer: Option<Arc<StateWriter>>,
    pub now: DateTime<Utc>,
}

/// Makes `slug` the active profile of the project: refused for a name that is not a slug and
/// while a lane runs; otherwise sets the pointer and answers what to tell the person. Blocks on
/// the file system: callers run it off the main thread.
pub fn run(cx: &SwitchContext, slug: &str) -> Result<String, String> {
    if !is_slug(slug) {
        return Err(format!("`{slug}` is not a profile name"));
    }
    let busy = cx
        .lanes
        .busy_lanes()
        .map_err(|error| format!("the lanes' state cannot be read: {error:#}"))?;
    if let Some(refusal) = lanes_running_text(busy) {
        return Err(refusal);
    }
    let installed = cx
        .store
        .read_manifest(&cx.project, slug)
        .map_err(|error| format!("{error:#}"))?
        .is_some();
    cx.store
        .write_pointer(&cx.project, slug, cx.now)
        .map_err(|error| format!("{error:#}"))?;
    export_active(cx, slug);
    Ok(if installed {
        format!("Project profile {slug} is active")
    } else {
        format!("Project profile {slug} is active; {NOT_INSTALLED}")
    })
}

/// Writes the active slug to the key the snapshot exporter reads. Names only.
fn export_active(cx: &SwitchContext, slug: &str) {
    let Some(writer) = &cx.writer else {
        return;
    };
    let written = writer.transact(|tx| {
        tx.kv(KV_NAMESPACE)
            .put(ACTIVE_KEY, toml::Value::String(slug.to_string()))
    });
    if let Err(error) = written {
        log::warn!(
            "project profile: the active profile of {} could not be recorded: {error:#}",
            cx.project
        );
    }
}

/// The switch of `project` to `slug` in this process, run off the main thread.
pub fn switch_in(
    source: &ProfileLaneSource,
    project: &str,
    slug: String,
    cx: &App,
) -> Task<Result<String, String>> {
    let base = uninstall_context(source, project, project, "", location_of(project, cx), cx);
    let context = SwitchContext {
        store: base.store,
        project: base.project,
        lanes: base.lanes,
        writer: base.writer,
        now: source.profiles().now(),
    };
    cx.background_spawn(async move { run(&context, &slug) })
}

#[cfg(test)]
#[path = "switch_tests.rs"]
mod tests;
