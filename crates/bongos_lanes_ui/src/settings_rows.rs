//! Rows lanes adds to the settings editor: the step pipelining switch after `lanes.pipelining`
//! and the effective values of the focused project after the first row of Pools, Queues and
//! Triggers. The rows only read the project and run `lanes: toggle pipelining`; they never write
//! the settings file.

use std::rc::Rc;

use bongos_pools::EffectiveLines;
use bongos_settings_editor::{ExtraRow, ExtraRows, Placement, register_extra_source};
use gpui::{AnyElement, App, BorrowAppContext as _, SharedString, Window};
use settings::SettingsStore;
use ui::{Button, ButtonStyle, Color, Label, LabelSize, prelude::*};

/// Anchor of the step pipelining row.
pub(crate) const PIPELINING_ANCHOR: &str = "lanes.step_pipelining";
/// Anchor of the pools effective lines.
pub(crate) const POOLS_ANCHOR: &str = "pools.effective";
/// Anchor of the queues effective lines.
pub(crate) const QUEUES_ANCHOR: &str = "queues.effective";
/// Anchor of the triggers effective lines.
pub(crate) const TRIGGERS_ANCHOR: &str = "triggers.effective";

/// The row after which the pipelining switch draws.
const PIPELINING_ROW: &str = "lanes.pipelining";
/// The first row of each of the three sections.
const POOLS_FIRST_ROW: &str = "pools.enabled";
const QUEUES_FIRST_ROW: &str = "queues.max_attempts";
const TRIGGERS_FIRST_ROW: &str = "triggers.keep_host_alive";

pub(crate) const NO_PROJECT_TEXT: &str = "Focused project: none open";
pub(crate) const POOLS_NOTHING: &str = "No pool is declared; nothing waits.";
pub(crate) const QUEUES_NOTHING: &str = "No queue is declared.";
pub(crate) const TRIGGERS_NOTHING: &str = "No trigger is declared; none fires.";
pub(crate) const BUTTON_SELECTOR: &str = "step-pipelining-switch";

/// The three sections that list effective values.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Section {
    Pools,
    Queues,
    Triggers,
}

impl Section {
    fn anchor(self) -> &'static str {
        match self {
            Section::Pools => POOLS_ANCHOR,
            Section::Queues => QUEUES_ANCHOR,
            Section::Triggers => TRIGGERS_ANCHOR,
        }
    }

    fn first_row(self) -> &'static str {
        match self {
            Section::Pools => POOLS_FIRST_ROW,
            Section::Queues => QUEUES_FIRST_ROW,
            Section::Triggers => TRIGGERS_FIRST_ROW,
        }
    }

    fn nothing(self) -> &'static str {
        match self {
            Section::Pools => POOLS_NOTHING,
            Section::Queues => QUEUES_NOTHING,
            Section::Triggers => TRIGGERS_NOTHING,
        }
    }

    fn lines(self, effective: &EffectiveLines) -> &[String] {
        match self {
            Section::Pools => &effective.pools,
            Section::Queues => &effective.queues,
            Section::Triggers => &effective.triggers,
        }
    }
}

/// What the pipelining row shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PipelineRow {
    /// No single project is focused.
    NoProject,
    Switch {
        label: &'static str,
        description: String,
    },
}

/// The pipelining row for the focused project's state.
pub(crate) fn pipeline_row(effective: Option<&EffectiveLines>) -> PipelineRow {
    let Some(effective) = effective else {
        return PipelineRow::NoProject;
    };
    let ignored = if effective.pipelining_ignored {
        " The user setting lanes.pipelining is off, so the table is ignored and no task works ahead."
    } else {
        ""
    };
    PipelineRow::Switch {
        label: if effective.pipeline {
            "Turn Off"
        } else {
            "Turn On"
        },
        description: format!(
            "Project {}: a child task works ahead while its parent is in review. The table says {}; the switch writes [pipeline] enabled in the project's lanes.toml as your own change.{}",
            effective.project,
            if effective.pipeline { "on" } else { "off" },
            ignored
        ),
    }
}

/// The lines under a section's first row.
pub(crate) fn effective_texts(section: Section, effective: Option<&EffectiveLines>) -> Vec<String> {
    let Some(effective) = effective else {
        return vec![NO_PROJECT_TEXT.to_string()];
    };
    let mut texts = vec![format!(
        "Effective for project {} (read-only here; its definitions set them):",
        effective.project
    )];
    let lines = section.lines(effective);
    if lines.is_empty() {
        texts.push(section.nothing().to_string());
    }
    texts.extend(lines.iter().cloned());
    texts
}

/// The body of the pipelining row: a button that runs `lanes: toggle pipelining`, or the text that
/// no project is open.
pub(crate) fn pipeline_body(row: &PipelineRow) -> AnyElement {
    match row {
        PipelineRow::NoProject => muted(NO_PROJECT_TEXT.to_string()).into_any_element(),
        PipelineRow::Switch { label, description } => v_flex()
            .gap_1()
            .child(
                h_flex().child(
                    div().debug_selector(|| BUTTON_SELECTOR.to_string()).child(
                        Button::new("step-pipelining", *label)
                            .style(ButtonStyle::Filled)
                            .label_size(LabelSize::Small)
                            .on_click(|_, window, cx| toggle(window, cx)),
                    ),
                ),
            )
            .child(muted(description.clone()))
            .into_any_element(),
    }
}

/// The body of an effective section row.
pub(crate) fn effective_body(texts: &[String]) -> AnyElement {
    v_flex()
        .gap_1()
        .children(texts.iter().cloned().map(muted))
        .into_any_element()
}

fn muted(text: String) -> Label {
    Label::new(text).size(LabelSize::Small).color(Color::Muted)
}

/// Runs the toggle action, then has the open editors read the project again.
fn toggle(window: &mut Window, cx: &mut App) {
    if let Ok(action) = cx.build_action("lanes::TogglePipelining", None) {
        window.dispatch_action(action, cx);
    }
    cx.defer(refresh);
}

fn refresh(cx: &mut App) {
    cx.update_default_global::<ExtraRows, _>(|_, _| {});
}

/// The rows for what `effective` says of the focused project.
pub(crate) fn rows(effective: Option<EffectiveLines>) -> Vec<ExtraRow> {
    let pipeline = pipeline_row(effective.as_ref());
    let mut rows = vec![ExtraRow {
        anchor: PIPELINING_ANCHOR,
        placement: Placement::AfterRow(PIPELINING_ROW),
        label: SharedString::from(match &pipeline {
            PipelineRow::NoProject => NO_PROJECT_TEXT,
            PipelineRow::Switch { label, .. } => *label,
        }),
        render: Rc::new(move |_, _| pipeline_body(&pipeline)),
    }];
    for section in [Section::Pools, Section::Queues, Section::Triggers] {
        let texts = effective_texts(section, effective.as_ref());
        rows.push(ExtraRow {
            anchor: section.anchor(),
            placement: Placement::AfterRow(section.first_row()),
            label: SharedString::from(texts[0].clone()),
            render: Rc::new(move |_, _| effective_body(&texts)),
        });
    }
    rows
}

/// The focused project's effective values, with whether the user setting `lanes.pipelining`
/// switches the table off.
fn focused_effective(cx: &App) -> Option<EffectiveLines> {
    bongos_pools::effective_settings(cx).map(|mut effective| {
        effective.pipelining_ignored = !cx
            .global::<SettingsStore>()
            .merged_settings()
            .lanes
            .as_ref()
            .and_then(|lanes| lanes.pipelining)
            .unwrap_or(true);
        effective
    })
}

/// Registers the rows, worked out again each time the page is built.
pub(crate) fn register(cx: &mut App) {
    register_with(Rc::new(focused_effective), cx);
}

/// [`register`] over any reader of the focused project.
pub(crate) fn register_with(read: Rc<dyn Fn(&App) -> Option<EffectiveLines>>, cx: &mut App) {
    register_extra_source(Rc::new(move |cx| rows(read(cx))), cx);
}
