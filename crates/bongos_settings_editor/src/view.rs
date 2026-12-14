//! The settings editor view: every setting as a row, read-only. The text of each row comes from
//! [`view_model`], a pure function of the schema, the defaults and the staged file, so tests can
//! assert it without drawing anything.

use std::collections::BTreeMap;

use bongos_settings_model::{
    DefaultShown, Draft, Problem, ProblemKind, RowSpec, SettingPath, problems, rows,
};
use gpui::{
    App, AppContext as _, Context, Entity, EventEmitter, FocusHandle, Focusable, IntoElement,
    ParentElement as _, Render, SharedString, Styled as _, Subscription, Window,
};
use serde_json::Value;
use settings::{SettingsJsonSchemaParams, SettingsStore};
use ui::{Color, Label, LabelCommon as _, LabelSize, prelude::*};
use workspace::Workspace;
use workspace::item::Item;

use crate::editor_file::EditorFile;

/// The tab title.
pub const TITLE: &str = "Settings";

/// The text shown for a row the file does not set.
pub const DEFAULT_TEXT: &str = "default";

/// The title of the section of keys the schema does not know.
pub const UNKNOWN_KEYS_TITLE: &str = "Unknown keys";

/// What one row shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RowDisplay {
    pub label: String,
    pub description: String,
    /// The value in the file as JSON text, or none when the file does not set the row.
    pub value: Option<String>,
    /// "default" when the file does not set the row.
    pub default_text: Option<String>,
    /// The default the row falls back to, as JSON text.
    pub default_value: Option<String>,
    /// "follows <label>" when the row follows another setting.
    pub follows_text: Option<String>,
    /// What the schema rejects in the value, with the raw value.
    pub problem: Option<String>,
}

impl RowDisplay {
    /// Every line of text the row shows, in order.
    pub fn lines(&self) -> Vec<String> {
        let mut lines = vec![self.label.clone()];
        if !self.description.is_empty() {
            lines.push(self.description.clone());
        }
        lines.extend(self.value.clone());
        lines.extend(self.default_text.clone());
        lines.extend(self.default_value.clone());
        lines.extend(self.follows_text.clone());
        lines.extend(self.problem.clone());
        lines
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SectionDisplay {
    pub title: String,
    pub rows: Vec<RowDisplay>,
}

/// Everything the view shows.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ViewModel {
    pub sections: Vec<SectionDisplay>,
    /// Keys of the file the schema does not know, as `path: raw value`.
    pub unknown_keys: Vec<String>,
}

impl ViewModel {
    pub fn row(&self, label: &str) -> Option<&RowDisplay> {
        self.sections
            .iter()
            .flat_map(|section| &section.rows)
            .find(|row| row.label == label)
    }
}

/// Builds the rows of `schema` as `draft` shows them. `defaults` is the parsed default settings.
pub fn view_model(schema: &Value, defaults: &Value, draft: &Draft) -> ViewModel {
    let specs = rows(schema, defaults);
    let found = problems(&draft.base, schema);
    let labels: BTreeMap<&SettingPath, &str> = specs
        .iter()
        .map(|spec| (&spec.path, spec.label.as_str()))
        .collect();

    let mut sections: Vec<SectionDisplay> = Vec::new();
    for spec in &specs {
        let row = row_display(spec, draft, &found, &labels);
        match sections.iter_mut().find(|s| s.title == spec.section) {
            Some(section) => section.rows.push(row),
            None => sections.push(SectionDisplay {
                title: spec.section.clone(),
                rows: vec![row],
            }),
        }
    }
    let unknown_keys = found
        .iter()
        .filter(|problem| problem.kind == ProblemKind::UnknownKey)
        .map(|problem| format!("{}: {}", problem.path, problem.raw))
        .collect();
    ViewModel {
        sections,
        unknown_keys,
    }
}

fn row_display(
    spec: &RowSpec,
    draft: &Draft,
    found: &[Problem],
    labels: &BTreeMap<&SettingPath, &str>,
) -> RowDisplay {
    let value = draft.effective(&spec.path, None);
    let default_value = match &spec.default {
        DefaultShown::Value(value) => Some(json_text(value)),
        DefaultShown::Follows(_) | DefaultShown::Missing => None,
    };
    let follows_text = spec.meta.follows.as_ref().map(|path| {
        let label = labels
            .get(path)
            .map(|label| label.to_string())
            .unwrap_or_else(|| path.to_string());
        format!("follows {label}")
    });
    let problem = found
        .iter()
        .find(|problem| {
            problem.kind != ProblemKind::UnknownKey && problem.path.0.starts_with(&spec.path.0)
        })
        .map(|problem| format!("{}: {}", problem_name(problem.kind), problem.raw));
    RowDisplay {
        label: spec.label.clone(),
        description: spec.description.clone(),
        default_text: value.is_none().then(|| DEFAULT_TEXT.to_string()),
        value: value.as_ref().map(json_text),
        default_value,
        follows_text,
        problem,
    }
}

fn problem_name(kind: ProblemKind) -> &'static str {
    match kind {
        ProblemKind::UnknownKey => "unknown key",
        ProblemKind::WrongType => "wrong type",
        ProblemKind::NotAChoice => "not one of the choices",
        ProblemKind::OutOfRange => "out of range",
    }
}

fn json_text(value: &Value) -> String {
    serde_json::to_string(value).unwrap_or_default()
}

/// The schema of the user settings file, with the runtime lists (themes, fonts, languages) left
/// open.
fn real_schema() -> Value {
    SettingsStore::json_schema(&SettingsJsonSchemaParams {
        language_names: &[],
        font_names: &[],
        theme_names: &[],
        lsp_adapter_names: &[],
        action_names: &[],
        action_documentation: &Default::default(),
        deprecations: &Default::default(),
        deprecation_messages: &Default::default(),
    })
}

/// The settings editor, a center-pane item. There is one per workspace.
pub struct SettingsEditorView {
    focus_handle: FocusHandle,
    file: Entity<EditorFile>,
    schema: Value,
    defaults: Value,
    _file_changed: Subscription,
}

impl SettingsEditorView {
    fn new(file: Entity<EditorFile>, workspace: &Workspace, cx: &mut Context<Self>) -> Self {
        let fs = workspace.project().read(cx).fs().clone();
        let reload = file.update(cx, |file, cx| file.reload(fs, cx));
        reload.detach();
        let defaults =
            serde_json_lenient::from_str(&settings::default_settings()).unwrap_or(Value::Null);
        Self {
            focus_handle: cx.focus_handle(),
            _file_changed: cx.observe(&file, |_, _, cx| cx.notify()),
            file,
            schema: real_schema(),
            defaults,
        }
    }

    /// What the view shows now.
    pub fn view_model(&self, cx: &App) -> ViewModel {
        view_model(&self.schema, &self.defaults, &self.file.read(cx).draft)
    }
}

impl EventEmitter<()> for SettingsEditorView {}

impl Focusable for SettingsEditorView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for SettingsEditorView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.theme().colors().clone();
        let model = self.view_model(cx);

        let mut page = v_flex()
            .id("settings-editor")
            .track_focus(&self.focus_handle)
            .size_full()
            .overflow_y_scroll()
            .p_4()
            .gap_6()
            .bg(colors.editor_background)
            .child(Label::new(TITLE).size(LabelSize::Large));
        for section in model.sections {
            let mut block = v_flex()
                .gap_2()
                .child(Label::new(section.title).size(LabelSize::Large));
            for row in section.rows {
                block = block.child(render_row(row));
            }
            page = page.child(block);
        }
        if !model.unknown_keys.is_empty() {
            let mut block = v_flex()
                .gap_2()
                .child(Label::new(UNKNOWN_KEYS_TITLE).size(LabelSize::Large));
            for key in model.unknown_keys {
                block = block.child(Label::new(key).color(Color::Error));
            }
            page = page.child(block);
        }
        page
    }
}

fn render_row(row: RowDisplay) -> impl IntoElement {
    let mut line = h_flex().gap_2().child(Label::new(row.label));
    match &row.value {
        Some(value) => line = line.child(Label::new(value.clone())),
        None => {
            if let Some(text) = &row.default_text {
                line = line.child(Label::new(text.clone()).color(Color::Muted));
            }
            if let Some(value) = &row.default_value {
                line = line.child(Label::new(value.clone()).color(Color::Muted));
            }
        }
    }
    if let Some(text) = row.follows_text {
        line = line.child(Label::new(text).color(Color::Muted));
    }
    let mut block = v_flex().gap_0p5().child(line);
    if !row.description.is_empty() {
        block = block.child(
            Label::new(row.description)
                .size(LabelSize::Small)
                .color(Color::Muted),
        );
    }
    if let Some(problem) = row.problem {
        block = block.child(
            Label::new(problem)
                .size(LabelSize::Small)
                .color(Color::Error),
        );
    }
    block
}

impl Item for SettingsEditorView {
    type Event = ();

    fn tab_content_text(&self, _: usize, _: &App) -> SharedString {
        TITLE.into()
    }
}

/// Opens the editor in the active pane, or focuses it where it is open.
pub(crate) fn open_or_focus(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    if let Some(existing) = workspace.item_of_type::<SettingsEditorView>(cx) {
        workspace.activate_item(&existing, true, true, window, cx);
        return;
    }
    let file = EditorFile::shared(paths::settings_file(), cx);
    let view = cx.new(|cx| SettingsEditorView::new(file, workspace, cx));
    let pane = workspace.active_pane().clone();
    workspace.add_item(pane, Box::new(view), None, true, true, window, cx);
}
