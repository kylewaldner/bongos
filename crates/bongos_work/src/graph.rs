//! Seams for reading the Work view from another crate: the lines of a group drawn as a graph, the
//! drawing of one line, and what RET does on a task.

use gpui::{
    AnyElement, App, ClickEvent, ElementId, Entity, InteractiveElement as _, IntoElement as _,
    ParentElement as _, StatefulInteractiveElement as _, Styled as _, Window, div,
};
use ui::{
    Color, Label, LabelCommon as _, LabelSize, ListItem, ListItemSpacing, Tooltip, h_flex,
    prelude::*,
};
use workspace::Workspace;

use crate::focus::focus_task;
use crate::panel::{detail_text, title_row};
use crate::view::{self, Inputs};
pub use crate::view::{Key, Level, Line, LineKind};

/// The level of the group `top_id` drawn as a graph: what the Work panel shows after drilling
/// into the group with the graph view on. `inputs.graph` is ignored (it is taken as true).
pub fn level_lines(top_id: &str, inputs: &Inputs) -> Level {
    let inputs = Inputs {
        graph: true,
        ..*inputs
    };
    view::build(&[Key::Task(top_id.to_string())], &inputs)
}

/// The graph lines of the task group `top_id` read from the global store at `now`, with the
/// panel's fade and stale thresholds and no filters. `None` while the store has no snapshot or
/// has no such group.
pub fn project_level(top_id: &str, now: chrono::DateTime<chrono::Utc>, cx: &App) -> Option<Level> {
    use std::collections::{BTreeMap, HashSet};

    use settings::Settings as _;

    use crate::detail::TaskSectionsRegistry;
    use crate::filters::Filters;
    use crate::registry::{GroupRecordCache, LiveModesRegistry, RowChipsRegistry};
    use crate::{WorkSettings, WorkStore};
    use bongos_work_engine::group_settings::TaskGroupsSettings;

    let store = WorkStore::global(cx)?;
    let store = store.read(cx);
    let tree = store.snapshot()?;
    tree.task_by_id(top_id)?;
    let settings = WorkSettings::get_global(cx);
    let days = |days: f64| {
        chrono::TimeDelta::try_milliseconds((days * 86_400_000.0) as i64)
            .unwrap_or(chrono::TimeDelta::MAX)
    };
    let live = |id: &str| LiveModesRegistry::live_modes(id, cx);
    let changed = |id: &str| store.changed_files(id);
    let chips = |id: &str| RowChipsRegistry::chips(id, cx);
    let branches_on = TaskGroupsSettings::get_global(cx).branches;
    let group_records = |id: &str| branches_on.then(|| GroupRecordCache::get(id, cx));
    let badges = |id: &str| RowChipsRegistry::badges(id, cx);
    let summaries = |id: &str| TaskSectionsRegistry::summaries(id, cx);
    let repositories: BTreeMap<String, _> = store
        .repository_overview()
        .iter()
        .map(|row| (row.name.clone(), row.checkout.clone()))
        .collect();
    let expanded = HashSet::new();
    let filters = Filters::default();
    let inputs = Inputs {
        tree: &tree,
        needs_you: store.needs_you(),
        rebase: store.rebase_states(),
        live_modes: &live,
        row_chips: &chips,
        group_records: &group_records,
        row_badges: &badges,
        task_summaries: &summaries,
        changed_files: &changed,
        now,
        expanded: &expanded,
        filters: &filters,
        fade: days(settings.fade_after_days),
        stale: days(settings.stale_after_days),
        graph: true,
        repositories: &repositories,
    };
    Some(level_lines(top_id, &inputs))
}

/// What RET does on the task `id`: switches the window to it, like `task: focus`. Deferred by
/// the caller when the workspace may be busy.
pub fn activate_task(id: &str, workspace: &Entity<Workspace>, window: &mut Window, cx: &mut App) {
    workspace.update(cx, |workspace, cx| focus_task(id, workspace, window, cx));
}

/// One line of a level as a list row. `on_click` is the row's click handler, none for a line with
/// no key.
pub fn render_line(
    index: usize,
    line: &Line,
    selected: bool,
    graph: bool,
    on_click: Option<Box<dyn Fn(&ClickEvent, &mut Window, &mut App)>>,
    cx: &mut App,
) -> AnyElement {
    let id = ElementId::NamedInteger("work-line".into(), index as u64);
    let title_color = if line.faded {
        Color::Disabled
    } else {
        Color::Default
    };
    let quiet_color = if line.faded {
        Color::Disabled
    } else {
        Color::Muted
    };
    let content = match line.kind {
        LineKind::Title if graph => div()
            .w_full()
            .child(
                Label::new(line.text.clone())
                    .size(LabelSize::Small)
                    .buffer_font(cx)
                    .color(title_color),
            )
            .into_any_element(),
        LineKind::Title => title_row(index, line, selected, quiet_color, cx),
        LineKind::Detail => h_flex()
            .pl_3()
            .w_full()
            .min_h(LIST_ROW_HEIGHT)
            .child(detail_text(line, quiet_color))
            .into_any_element(),
        LineKind::Graph => div()
            .w_full()
            .child(
                Label::new(line.text.clone())
                    .size(LabelSize::Small)
                    .buffer_font(cx)
                    .color(quiet_color),
            )
            .into_any_element(),
        LineKind::Edge => div()
            .pl_2()
            .w_full()
            .child(
                Label::new(line.text.clone())
                    .size(LabelSize::XSmall)
                    .color(Color::Muted)
                    .italic()
                    .truncate(),
            )
            .into_any_element(),
        LineKind::Extra => {
            let label = Label::new(line.text.clone())
                .size(LabelSize::Small)
                .truncate();
            let element = div().pl_6().w_full().child(label);
            match line.full.clone() {
                Some(full) => element
                    .id(ElementId::NamedInteger("work-full".into(), index as u64))
                    .tooltip(Tooltip::text(full))
                    .into_any_element(),
                None => element.into_any_element(),
            }
        }
    };
    let item = ListItem::new(id)
        .inset(true)
        .spacing(ListItemSpacing::Dense)
        .toggle_state(selected)
        .child(content);
    match on_click {
        Some(on_click) => item
            .on_click(move |event, window, cx| on_click(event, window, cx))
            .into_any_element(),
        None => item.into_any_element(),
    }
}
