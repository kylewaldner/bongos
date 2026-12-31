//! The views of pools, queues and triggers: the `pool`, `queue`, `trigger` and `hook` actions and
//! their palette filter, the queue view and the Pools, Queues and Triggers sections of the Lanes
//! view. The engine, `bongos_pools`, knows none of them; [`init`] registers what they need
//! against it.

pub mod actions;
pub mod lanes_sections;
pub mod queue_view;

use bongos_lanes_ui::LanesViewSections;
use bongos_pools::{LanesStarter, view_source};
use gpui::App;

pub use actions::{
    ActionsClock, DUMP_FILE, OFF_MESSAGE, ONE_PROJECT_MESSAGE, PoolsToast, RELEASE_CHOICES,
    action_types, dump_path, hook, init_palette, pool, queue, register, show_queue_item,
    show_queue_item_from, trigger,
};
pub use lanes_sections::{FactsSection, register_sections, target_command};

/// Registers the views' side of the pools: the way a trigger starts lanes, and, once
/// `pools.enabled` has registered the pools, the Lanes view's sections and their actions. Call
/// after `Part::Pools` started by `engine_parts::init` ([`bongos_pools::init`]).
pub fn init(cx: &mut App) {
    LanesStarter::install(
        |project, unattended, cx| bongos_lanes_ui::start_lanes_headless(project, unattended, cx),
        cx,
    );
    bongos_pools::on_facts_changed(LanesViewSections::changed, cx);
    bongos_pools::on_registered(
        |cx| {
            if let Some(source) = view_source(cx) {
                register_sections(source, cx);
            }
            actions::register_section_actions(cx);
        },
        cx,
    );
    init_palette(cx);
}

#[cfg(test)]
mod actions_tests;
#[cfg(test)]
mod lanes_sections_tests;
#[cfg(test)]
mod palette_gate_tests;
#[cfg(test)]
mod queue_view_tests;
