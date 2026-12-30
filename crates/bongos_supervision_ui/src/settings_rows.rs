//! Text rows of the settings editor for the unattended runs and supervision settings: the layers
//! each `unattended_runs` setting is stated in (a note after its row), the read-only line for the
//! project's `[graph] require_review`, and one line per supervision value after
//! `supervision.enabled`, each with the layer it comes from. The rows write nothing; the settings
//! themselves are schema rows.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;
use std::sync::Mutex;

use bongos_settings_editor::{
    ExtraRow, ExtraRows, Placement, register_extra, register_extra_source,
};
use bongos_supervision_model::settings_rows::SettingsRows;
use bongos_unattended_model::layers::{LAYERS, layer_note};
use gpui::{App, BorrowAppContext as _, SharedString};
use settings::SettingsStore;
use ui::{Color, Label, LabelCommon as _, LabelSize, prelude::*};

/// The path text of an `unattended_runs` setting row, given its key under `unattended_runs`.
pub(crate) fn unattended_path(key: &str) -> String {
    format!("unattended_runs.{key}")
}

/// The row the read-only graph line follows: the last of the unattended settings the old page
/// showed before it.
pub(crate) const GRAPH_AFTER_ROW: &str = "unattended_runs.unattended.stop_list.drop";
pub(crate) const GRAPH_ANCHOR: &str = "unattended_runs.graph.require_review";
pub(crate) const GRAPH_TITLE: &str = "Graph: require review";
pub(crate) const GRAPH_DESCRIPTION: &str = "The project's `[graph] require_review` in project.toml: while true, a change a workflow wrote starts the project's review workflow. Read-only here; set it in project.toml. Stated in: project.";

/// The row the supervision lines follow.
pub(crate) const ENABLED_ROW: &str = "supervision.enabled";

/// The anchor text `prefix` and `suffix` make, kept for the life of the app (anchors are
/// `'static`, and the same text is asked for again at every redraw).
fn anchor(prefix: &str, suffix: &str) -> &'static str {
    static ANCHORS: Mutex<BTreeMap<String, &'static str>> = Mutex::new(BTreeMap::new());
    let text = format!("{prefix}{suffix}");
    let mut anchors = ANCHORS.lock().unwrap_or_else(|error| error.into_inner());
    if let Some(known) = anchors.get(&text) {
        return known;
    }
    let leaked: &'static str = Box::leak(text.clone().into_boxed_str());
    anchors.insert(text, leaked);
    leaked
}

fn line_row(
    anchor: &'static str,
    placement: Placement,
    title: Option<SharedString>,
    text: SharedString,
) -> ExtraRow {
    let label = text.clone();
    ExtraRow {
        anchor,
        placement,
        label,
        render: Rc::new(move |_, _| {
            v_flex()
                .id(anchor)
                .min_w_0()
                .gap_1()
                .children(title.clone().map(Label::new))
                .child(
                    Label::new(text.clone())
                        .size(LabelSize::Small)
                        .color(Color::Muted),
                )
                .into_any_element()
        }),
    }
}

/// One note per `unattended_runs` key of the layer table, after the row of that key.
pub(crate) fn layer_rows() -> Vec<ExtraRow> {
    LAYERS
        .iter()
        .map(|(key, _)| {
            let path = anchor("", &unattended_path(key));
            line_row(
                anchor(path, ".layers"),
                Placement::AfterRow(path),
                None,
                layer_note(key).into(),
            )
        })
        .collect()
}

/// The read-only line for `[graph] require_review`.
pub(crate) fn graph_row() -> ExtraRow {
    let mut row = line_row(
        GRAPH_ANCHOR,
        Placement::AfterRow(GRAPH_AFTER_ROW),
        Some(GRAPH_TITLE.into()),
        GRAPH_DESCRIPTION.into(),
    );
    row.label = GRAPH_TITLE.into();
    row
}

/// The heading line and one line per supervision value, after `supervision.enabled`.
pub(crate) fn value_rows(shown: &SettingsRows) -> Vec<ExtraRow> {
    let heading = match &shown.project {
        Some(project) => format!(
            "Values for project {project} (read-only here), each with its layer: default, user, project or workflow:"
        ),
        None => "Values of the user's settings and the defaults (no single project is open or supervision is off), each with its layer:".to_string(),
    };
    let mut rows = vec![line_row(
        anchor("supervision.values.", "heading"),
        Placement::AfterRow(ENABLED_ROW),
        None,
        heading.into(),
    )];
    rows.extend(shown.rows.iter().enumerate().map(|(index, row)| {
        line_row(
            anchor("supervision.values.", &index.to_string()),
            Placement::AfterRow(ENABLED_ROW),
            None,
            row.line().into(),
        )
    }));
    rows
}

/// Adds the rows to the editor and redraws open editors when a supervision line changes.
pub(crate) fn register(cx: &mut App) {
    for row in layer_rows() {
        register_extra(row, cx);
    }
    register_extra(graph_row(), cx);
    register_extra_source(
        Rc::new(|cx| {
            if cx.has_global::<SettingsStore>() {
                value_rows(&bongos_supervision::settings_rows::settings_rows(cx))
            } else {
                Vec::new()
            }
        }),
        cx,
    );
    if cx.has_global::<SettingsStore>() {
        let last = RefCell::new(current_lines(cx));
        cx.observe_global::<SettingsStore>(move |cx| {
            let now = current_lines(cx);
            if *last.borrow() != now {
                *last.borrow_mut() = now;
                cx.update_default_global::<ExtraRows, _>(|_, _| {});
            }
        })
        .detach();
    }
}

fn current_lines(cx: &App) -> Vec<String> {
    value_rows(&bongos_supervision::settings_rows::settings_rows(cx))
        .iter()
        .map(|row| row.label.to_string())
        .collect()
}
