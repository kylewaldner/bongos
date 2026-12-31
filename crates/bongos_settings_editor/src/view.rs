//! The settings editor view: every setting as a row with its control. The text of each row comes from
//! [`view_model`], a pure function of the schema, the defaults and the staged file, so tests can
//! assert it without drawing anything.

use std::collections::BTreeMap;

use bongos_settings_model::{
    Control, DefaultShown, Draft, Problem, ProblemKind, RowSpec, SettingPath, Staged, problems,
    rows,
};
use std::sync::Arc;

use fs::Fs;
use gpui::{
    AnyElement, AnyView, App, AppContext as _, Context, Entity, EventEmitter, FocusHandle,
    Focusable, IntoElement, ListAlignment, ListOffset, ListState, ParentElement as _, Render,
    SharedString, Styled as _, Subscription, WeakEntity, Window, list, px,
};
use serde_json::Value;
use ui::{Button, Clickable as _, Color, Label, LabelCommon as _, LabelSize, prelude::*};
use workspace::Workspace;
use workspace::item::Item;

use crate::controls;
use crate::editor_file::EditorFile;
use crate::extras::{ExtraInfo, ExtraRows, Placement};
use crate::header;
use crate::row_notes::RowNotes;

/// The tab title.
pub const TITLE: &str = "Settings";

/// The text shown for a row the file does not set.
pub const DEFAULT_TEXT: &str = "default";

/// The title of the section of keys the schema does not know.
pub const UNKNOWN_KEYS_TITLE: &str = "Unknown keys";

/// What one row shows.
#[derive(Clone, Debug, PartialEq)]
pub struct RowDisplay {
    pub path: SettingPath,
    pub control: Control,
    /// The value the control shows: staged, else the file's, else none. A row with a problem
    /// holds the file's raw value here until the user changes it.
    pub current: Option<Value>,
    /// Whether an edit is staged for the row.
    pub modified: bool,
    /// Whether "Reset to default" is offered.
    pub can_reset: bool,
    /// Whether a change needs a restart to take effect.
    pub restart: bool,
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

#[derive(Clone, Debug, PartialEq)]
pub struct SectionDisplay {
    pub title: String,
    pub rows: Vec<RowDisplay>,
}

/// Everything the view shows.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ViewModel {
    pub sections: Vec<SectionDisplay>,
    /// Keys of the file the schema does not know, as `path: raw value`.
    pub unknown_keys: Vec<String>,
    /// The same keys with their paths, and whether a removal is staged.
    pub unknown_entries: Vec<UnknownKeyDisplay>,
    /// The extra rows that have a place on the page. Anchors and indices only; the render
    /// closures stay in [`ExtraRows`].
    pub extras: Vec<ExtraDisplay>,
    /// The titles of the sections of extra rows, after the sections of the schema.
    pub extra_sections: Vec<String>,
}

/// An extra row on the page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExtraDisplay {
    /// The index of the row in [`ExtraRows`].
    pub index: usize,
    pub anchor: String,
    pub label: String,
    pub place: ExtraPlace,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExtraPlace {
    /// After the row at this section index and row index.
    AfterRow(usize, usize),
    /// In the extra section at this index of [`ViewModel::extra_sections`].
    Section(usize),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnknownKeyDisplay {
    pub path: SettingPath,
    pub text: String,
    /// Whether the user clicked Remove and the removal waits to be written.
    pub removed: bool,
}

impl ViewModel {
    pub fn row(&self, label: &str) -> Option<&RowDisplay> {
        self.sections
            .iter()
            .flat_map(|section| &section.rows)
            .find(|row| row.label == label)
    }

    /// The items of the page's list, in order.
    pub fn entries(&self) -> Vec<Entry> {
        let mut entries = vec![Entry::Title, Entry::Header];
        for (section_index, section) in self.sections.iter().enumerate() {
            entries.push(Entry::SectionTitle(section_index));
            for row in 0..section.rows.len() {
                entries.push(Entry::Row(section_index, row));
                entries.extend(self.extras.iter().enumerate().filter_map(|(i, extra)| {
                    (extra.place == ExtraPlace::AfterRow(section_index, row))
                        .then_some(Entry::Extra(i))
                }));
            }
        }
        for section in 0..self.extra_sections.len() {
            entries.push(Entry::ExtraSectionTitle(section));
            entries.extend(self.extras.iter().enumerate().filter_map(|(i, extra)| {
                (extra.place == ExtraPlace::Section(section)).then_some(Entry::Extra(i))
            }));
        }
        if !self.unknown_entries.is_empty() {
            entries.push(Entry::UnknownTitle);
            entries.extend((0..self.unknown_entries.len()).map(Entry::Unknown));
        }
        entries
    }
}

/// One item of the page's list. Only the items in view are drawn: the page has a row for every
/// setting, and drawing all of them made each frame take seconds in a debug build.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Entry {
    Title,
    Header,
    SectionTitle(usize),
    /// A row, by the index of its section and its index in the section.
    Row(usize, usize),
    /// An extra row, by its index in [`ViewModel::extras`].
    Extra(usize),
    /// The title of a section of extra rows, by its index in [`ViewModel::extra_sections`].
    ExtraSectionTitle(usize),
    /// The line shown when the path given to [`open_at_path`] matched nothing.
    NoSetting,
    UnknownTitle,
    Unknown(usize),
}

/// Builds the rows of `schema` as `draft` shows them. `defaults` is the parsed default settings.
pub fn view_model(schema: &Value, defaults: &Value, draft: &Draft) -> ViewModel {
    view_model_with_extras(schema, defaults, draft, &[])
}

/// [`view_model`] with the extra rows placed on the page.
pub fn view_model_with_extras(
    schema: &Value,
    defaults: &Value,
    draft: &Draft,
    extras: &[ExtraInfo],
) -> ViewModel {
    let specs = rows(schema, defaults);
    let found = problems(&draft.base, schema);
    view_model_of(&specs, &found, draft, extras)
}

/// [`view_model`] with the rows of the schema and the problems of the file already worked out.
/// Both are slow to compute for the real schema, so the view keeps them between draws.
fn view_model_of(
    specs: &[RowSpec],
    found: &[Problem],
    draft: &Draft,
    extras: &[ExtraInfo],
) -> ViewModel {
    let labels: BTreeMap<&SettingPath, &str> = specs
        .iter()
        .map(|spec| (&spec.path, spec.label.as_str()))
        .collect();

    let parsed = draft.parsed_base();
    let mut sections: Vec<SectionDisplay> = Vec::new();
    for spec in specs {
        let row = row_display(spec, draft, parsed.as_ref(), found, &labels);
        match sections.iter_mut().find(|s| s.title == spec.section) {
            Some(section) => section.rows.push(row),
            None => sections.push(SectionDisplay {
                title: spec.section.clone(),
                rows: vec![row],
            }),
        }
    }
    let unknown_entries: Vec<UnknownKeyDisplay> = found
        .iter()
        .filter(|problem| problem.kind == ProblemKind::UnknownKey)
        .map(|problem| UnknownKeyDisplay {
            path: problem.path.clone(),
            text: format!("{}: {}", problem.path, problem.raw),
            removed: draft.staged.get(&problem.path) == Some(&Staged::Remove),
        })
        .collect();
    let unknown_keys = unknown_entries.iter().map(|e| e.text.clone()).collect();
    let (extras, extra_sections) = place_extras(&sections, extras);
    ViewModel {
        sections,
        unknown_keys,
        unknown_entries,
        extras,
        extra_sections,
    }
}

/// Works out where each extra row goes. A row placed after a setting the schema lacks has no
/// place and is left out.
fn place_extras(
    sections: &[SectionDisplay],
    infos: &[ExtraInfo],
) -> (Vec<ExtraDisplay>, Vec<String>) {
    let mut extras = Vec::new();
    let mut extra_sections: Vec<String> = Vec::new();
    for (index, info) in infos.iter().enumerate() {
        let place = match &info.placement {
            Placement::AfterRow(path) => sections.iter().enumerate().find_map(|(s, section)| {
                section
                    .rows
                    .iter()
                    .position(|row| row.path.to_string() == *path)
                    .map(|r| ExtraPlace::AfterRow(s, r))
            }),
            Placement::Section(title) => {
                let section = extra_sections
                    .iter()
                    .position(|existing| existing == title)
                    .unwrap_or_else(|| {
                        extra_sections.push(title.to_string());
                        extra_sections.len() - 1
                    });
                Some(ExtraPlace::Section(section))
            }
        };
        if let Some(place) = place {
            extras.push(ExtraDisplay {
                index,
                anchor: info.anchor.to_string(),
                label: info.label.clone(),
                place,
            });
        }
    }
    (extras, extra_sections)
}

fn row_display(
    spec: &RowSpec,
    draft: &Draft,
    parsed: Option<&Value>,
    found: &[Problem],
    labels: &BTreeMap<&SettingPath, &str>,
) -> RowDisplay {
    let value = draft.effective_in(parsed, &spec.path, None);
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
        path: spec.path.clone(),
        control: spec.control.clone(),
        modified: controls::is_modified(draft, &spec.path),
        // What `controls::can_reset` asks, without parsing the file again.
        can_reset: value.is_some(),
        restart: spec.meta.restart,
        current: value.clone().or_else(|| match &spec.default {
            DefaultShown::Value(default) => Some(default.clone()),
            DefaultShown::Follows(_) | DefaultShown::Missing => None,
        }),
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
pub(crate) fn real_schema() -> Value {
    // Building the schema of every setting takes tens of seconds in a debug build, so tests
    // use a small one.
    #[cfg(any(test, feature = "test-support"))]
    return serde_json::json!({
        "type": "object",
        "properties": {
            "ui_font_size": {
                "type": "integer", "x-label": "UI font size", "x-section": "Appearance"
            },
            "window_decorations": {
                "type": "string", "enum": ["client", "server"],
                "x-label": "Window decorations", "x-section": "Appearance", "x-restart": true
            },
            "work": {
                "type": "object",
                "properties": {
                    "repositories": {
                        "type": "array",
                        "x-label": "Repositories", "x-section": "General",
                        "items": {
                            "type": "object",
                            "properties": {
                                "name": { "type": "string", "x-label": "Name" },
                                "path": { "type": "string", "x-label": "Path" }
                            }
                        }
                    }
                }
            }
        }
    });
    #[cfg(not(any(test, feature = "test-support")))]
    settings::SettingsStore::json_schema(&settings::SettingsJsonSchemaParams {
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

/// A schema a test gives the page in place of the small test schema.
#[cfg(any(test, feature = "test-support"))]
pub(crate) struct TestSchema(pub Value);

#[cfg(any(test, feature = "test-support"))]
impl gpui::Global for TestSchema {}

/// Gives every editor opened after this call `schema` in place of the small test schema.
#[cfg(any(test, feature = "test-support"))]
pub fn set_test_schema(schema: Value, cx: &mut App) {
    cx.set_global(TestSchema(schema));
}

fn page_schema(_cx: &App) -> Value {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(schema) = _cx.try_global::<TestSchema>() {
        return schema.0.clone();
    }
    real_schema()
}

/// The settings editor, a center-pane item. There is one per workspace.
pub struct SettingsEditorView {
    focus_handle: FocusHandle,
    file: Entity<EditorFile>,
    fs: Arc<dyn Fs>,
    workspace: WeakEntity<Workspace>,
    schema: Value,
    /// The rows of the schema, worked out once.
    specs: Vec<RowSpec>,
    /// What the file at the given text does not match in the schema, worked out once per text.
    found: std::cell::RefCell<Option<(String, Vec<Problem>)>>,
    restart: Vec<(bongos_settings_model::SettingPath, String)>,
    list: ListState,
    /// What the last draw showed, and its list items.
    model: ViewModel,
    entries: Vec<Entry>,
    /// The focus handle of each item of `entries` that is a row.
    entry_focus: Vec<Option<FocusHandle>>,
    /// Whether the file changed since `model` was built. Building it walks every setting, and
    /// most draws (a cursor moving, a hover) change no row.
    model_stale: bool,
    /// The list items the current frame drew.
    #[cfg(test)]
    drawn: Vec<usize>,
    /// The section the page was last asked to show.
    section: Option<String>,
    /// Whether that section still has to be scrolled to.
    scroll_pending: bool,
    /// A path the page was asked to open at, until the next draw finds its row.
    path_pending: Option<String>,
    /// The path that matched no setting, shown as a line at the top.
    missing_path: Option<String>,
    /// The sub page that replaces the list, while one is open.
    sub_page: Option<SubPage>,
    _file_changed: Subscription,
    _notes_changed: Subscription,
    _extras_changed: Subscription,
    _providers_changed: Vec<Subscription>,
}

/// A page opened over the list by [`SettingsEditorView::open_sub_page`].
struct SubPage {
    title: SharedString,
    view: AnyView,
    focus: FocusHandle,
    /// What had the focus in the list when the page opened.
    return_focus: Option<FocusHandle>,
}

impl SettingsEditorView {
    pub(crate) fn new(
        file: Entity<EditorFile>,
        workspace: &Workspace,
        cx: &mut Context<Self>,
    ) -> Self {
        let fs = workspace.project().read(cx).fs().clone();
        let reload = file.update(cx, |file, cx| file.reload(fs.clone(), cx));
        reload.detach();
        let languages = workspace.project().read(cx).languages().clone();
        let choices = crate::choices::RuntimeChoices::gather(&languages, cx);
        cx.set_global(choices);
        let defaults =
            serde_json_lenient::from_str(&settings::default_settings()).unwrap_or(Value::Null);
        let schema = page_schema(cx);
        let restart = header::restart_settings(&schema, &defaults);
        let specs = rows(&schema, &defaults);
        let focus_handle = cx.focus_handle();
        cx.set_global(controls::PageFocus(focus_handle.clone()));
        let providers_changed = crate::providers::subscribe(cx);
        Self {
            _providers_changed: providers_changed,
            specs,
            found: Default::default(),
            focus_handle,
            _file_changed: cx.observe(&file, |this, _, cx| {
                this.model_stale = true;
                cx.notify()
            }),
            _notes_changed: cx.observe_global::<RowNotes>(|_, cx| cx.notify()),
            _extras_changed: cx.observe_global::<ExtraRows>(|this, cx| {
                this.model_stale = true;
                cx.notify()
            }),
            list: ListState::new(0, ListAlignment::Top, px(400.)),
            model: ViewModel::default(),
            entries: Vec::new(),
            entry_focus: Vec::new(),
            model_stale: true,
            #[cfg(test)]
            drawn: Vec::new(),
            section: None,
            scroll_pending: false,
            path_pending: None,
            missing_path: None,
            sub_page: None,
            file,
            fs,
            workspace: workspace.weak_handle(),
            schema,
            restart,
        }
    }

    /// Scrolls the page to the section titled `title` the next time it draws.
    pub fn show_section(&mut self, title: &str, cx: &mut Context<Self>) {
        self.missing_path = None;
        self.sub_page = None;
        self.section = Some(title.to_string());
        self.scroll_pending = true;
        cx.notify();
    }

    /// Scrolls the page to the row whose path text is `path`, or to the extra row anchored there,
    /// and focuses it, the next time it draws. A path that matches nothing leaves the page at the
    /// top with a line saying so.
    pub fn show_path(&mut self, path: &str, cx: &mut Context<Self>) {
        self.missing_path = None;
        self.sub_page = None;
        self.path_pending = Some(path.to_string());
        cx.notify();
    }

    /// Replaces the list with `view` under a "Back" button. `menu::Cancel` or Back closes it and
    /// puts the focus back on the row that opened it.
    pub fn open_sub_page(
        &mut self,
        title: impl Into<SharedString>,
        view: AnyView,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let return_focus = self
            .entry_focus
            .iter()
            .flatten()
            .find(|handle| handle.contains_focused(window, cx))
            .cloned()
            .or_else(|| window.focused(cx));
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        self.sub_page = Some(SubPage {
            title: title.into(),
            view,
            focus,
            return_focus,
        });
        cx.notify();
    }

    /// Closes the sub page and returns the focus to the row that opened it.
    pub fn close_sub_page(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(page) = self.sub_page.take() {
            let target = page
                .return_focus
                .unwrap_or_else(|| self.focus_handle.clone());
            window.focus(&target, cx);
            cx.notify();
        }
    }

    /// Builds the page again on the next draw, for extra rows that came or went.
    pub(crate) fn extras_changed(&mut self, cx: &mut Context<Self>) {
        self.model_stale = true;
        cx.notify();
    }

    /// Focuses the extra row anchored at `anchor`, when the last draw placed it.
    pub(crate) fn focus_extra(&self, anchor: &str, window: &mut Window, cx: &mut App) {
        let handle = self
            .entries
            .iter()
            .zip(&self.entry_focus)
            .find_map(|(entry, handle)| {
                let Entry::Extra(extra) = *entry else {
                    return None;
                };
                self.model
                    .extras
                    .get(extra)
                    .is_some_and(|extra| extra.anchor == anchor)
                    .then(|| handle.clone())
                    .flatten()
            });
        if let Some(handle) = handle
            && !handle.contains_focused(window, cx)
        {
            window.focus(&handle, cx);
        }
    }

    /// Whether a sub page replaces the list.
    pub fn has_sub_page(&self) -> bool {
        self.sub_page.is_some()
    }

    /// The section the page was last asked to show.
    pub fn requested_section(&self) -> Option<&str> {
        self.section.as_deref()
    }

    /// The file this editor shows, shared with every editor of it.
    pub fn file(&self) -> &Entity<EditorFile> {
        &self.file
    }

    /// The settings whose change takes effect after a restart.
    pub(crate) fn restart_settings(&self) -> Vec<(bongos_settings_model::SettingPath, String)> {
        self.restart.clone()
    }

    /// What the header shows now.
    pub fn header(&self, cx: &App) -> header::HeaderModel {
        header::HeaderModel::of(self.file.read(cx), cx)
    }

    /// What the view shows now.
    pub fn view_model(&self, cx: &App) -> ViewModel {
        let draft = &self.file.read(cx).draft;
        let mut found = self.found.borrow_mut();
        if found.as_ref().is_none_or(|(base, _)| base != &draft.base) {
            *found = Some((draft.base.clone(), problems(&draft.base, &self.schema)));
        }
        let (_, found) = found.as_ref().expect("filled above");
        view_model_of(&self.specs, found, draft, &ExtraRows::infos(cx))
    }
}

impl EventEmitter<()> for SettingsEditorView {}

impl Focusable for SettingsEditorView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl SettingsEditorView {
    /// The path text of the row that has the focus, or the anchor of the extra row that has it,
    /// in the last frame.
    pub fn focused_row_path(&self, window: &Window) -> Option<String> {
        self.entries
            .iter()
            .zip(&self.entry_focus)
            .find_map(|(entry, handle)| {
                if !handle.as_ref()?.is_focused(window) {
                    return None;
                }
                match *entry {
                    Entry::Row(section, row) => self
                        .model
                        .sections
                        .get(section)?
                        .rows
                        .get(row)
                        .map(|row| row.path.to_string()),
                    Entry::Extra(extra) => self
                        .model
                        .extras
                        .get(extra)
                        .map(|extra| extra.anchor.clone()),
                    _ => None,
                }
            })
    }

    /// What the last frame drew.
    #[cfg(test)]
    pub(crate) fn drawn_model(&self) -> &ViewModel {
        &self.model
    }

    /// The focus handle of the item at `index`, when it is a row.
    #[cfg(test)]
    pub(crate) fn entry_focus(&self, index: usize) -> Option<FocusHandle> {
        self.entry_focus.get(index).cloned().flatten()
    }

    /// The list items of the last frame.
    #[cfg(test)]
    pub(crate) fn entries_now(&self) -> &[Entry] {
        &self.entries
    }

    /// The path the last request matched no setting with.
    #[cfg(test)]
    pub(crate) fn missing_path(&self) -> Option<&str> {
        self.missing_path.as_deref()
    }

    /// The page's list, for tests that scroll it.
    #[cfg(test)]
    pub(crate) fn list_state(&self) -> &ListState {
        &self.list
    }

    /// The number of items the page's list holds, and how many of them the last frame drew.
    #[cfg(test)]
    pub(crate) fn list_counts(&self) -> (usize, usize) {
        (self.list.item_count(), self.drawn.len())
    }

    /// The items the last frame drew, by index.
    #[cfg(test)]
    pub(crate) fn drawn_items(&self) -> &[usize] {
        &self.drawn
    }

    /// Scrolls to and focuses the row for `path`, as the draw that follows a request needs. The
    /// entries of the frame are already worked out.
    fn show_path_now(&mut self, path: &str, window: &mut Window, cx: &mut Context<Self>) {
        let target = self.entries.iter().position(|entry| match *entry {
            Entry::Row(section, row) => self
                .model
                .sections
                .get(section)
                .and_then(|section| section.rows.get(row))
                .is_some_and(|row| row.path.to_string() == path),
            Entry::Extra(extra) => self
                .model
                .extras
                .get(extra)
                .is_some_and(|extra| extra.anchor == path),
            _ => false,
        });
        match target {
            Some(item_ix) => {
                log::info!("settings editor: focus {path}");
                self.list.scroll_to(ListOffset {
                    item_ix,
                    offset_in_item: px(0.),
                });
                if let Some(Some(handle)) = self.entry_focus.get(item_ix) {
                    window.focus(handle, cx);
                }
            }
            None => {
                log::info!("settings editor: {}", no_setting_text(path));
                self.missing_path = Some(path.to_string());
                self.entries.insert(1, Entry::NoSetting);
                self.entry_focus.insert(1, None);
                self.list.splice_focusable(1..1, [None]);
                self.list.scroll_to(ListOffset {
                    item_ix: 0,
                    offset_in_item: px(0.),
                });
            }
        }
    }

    fn render_entry(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        #[cfg(test)]
        {
            self.drawn.push(index);
        }
        let Some(entry) = self.entries.get(index).copied() else {
            return gpui::Empty.into_any_element();
        };
        let mut item = div().px_4();
        if let Some(Some(handle)) = self.entry_focus.get(index) {
            item = item.track_focus(handle);
        }
        match entry {
            Entry::Title => item
                .pt_4()
                .child(Label::new(TITLE).size(LabelSize::Large))
                .into_any_element(),
            Entry::Header => item
                .pt_6()
                .child(header::render_header(
                    &self.file,
                    &self.fs,
                    &self.workspace,
                    &self.restart,
                    cx,
                ))
                .into_any_element(),
            Entry::SectionTitle(section) => {
                let title = self
                    .model
                    .sections
                    .get(section)
                    .map(|section| section.title.clone())
                    .unwrap_or_default();
                item.pt_6()
                    .pb_2()
                    .child(Label::new(title).size(LabelSize::Large))
                    .into_any_element()
            }
            Entry::Row(section, row) => {
                let Some(row) = self
                    .model
                    .sections
                    .get(section)
                    .and_then(|section| section.rows.get(row))
                    .cloned()
                else {
                    return gpui::Empty.into_any_element();
                };
                item.pb_2()
                    .child(render_row(row, &self.file, window, cx))
                    .into_any_element()
            }
            Entry::Extra(extra) => {
                let render = self
                    .model
                    .extras
                    .get(extra)
                    .and_then(|extra| ExtraRows::get(cx, extra.index));
                match render {
                    Some(row) => item
                        .pb_2()
                        .child((row.render)(window, cx))
                        .into_any_element(),
                    None => gpui::Empty.into_any_element(),
                }
            }
            Entry::ExtraSectionTitle(section) => {
                let title = self
                    .model
                    .extra_sections
                    .get(section)
                    .cloned()
                    .unwrap_or_default();
                item.pt_6()
                    .pb_2()
                    .child(Label::new(title).size(LabelSize::Large))
                    .into_any_element()
            }
            Entry::NoSetting => item
                .pt_2()
                .child(
                    Label::new(no_setting_text(
                        self.missing_path.as_deref().unwrap_or_default(),
                    ))
                    .color(Color::Error),
                )
                .into_any_element(),
            Entry::UnknownTitle => item
                .pt_6()
                .pb_2()
                .child(Label::new(UNKNOWN_KEYS_TITLE).size(LabelSize::Large))
                .into_any_element(),
            Entry::Unknown(unknown) => match self.model.unknown_entries.get(unknown).cloned() {
                Some(unknown) => item
                    .pb_2()
                    .child(render_unknown_key(unknown, &self.file))
                    .into_any_element(),
                None => gpui::Empty.into_any_element(),
            },
        }
    }
}

impl Render for SettingsEditorView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(test)]
        {
            self.drawn.clear();
        }
        let colors = cx.theme().colors().clone();
        if self.model_stale {
            self.model = self.view_model(cx);
            self.model_stale = false;
        }
        let mut entries = self.model.entries();
        if self.missing_path.is_some() {
            entries.insert(1, Entry::NoSetting);
        }
        // Only the unknown keys at the end come and go; splicing from the first change keeps the
        // scroll position and the measured heights of the rows above.
        let same = self
            .entries
            .iter()
            .zip(&entries)
            .take_while(|(old, new)| old == new)
            .count();
        if same != self.entries.len() || same != entries.len() {
            // A row's focus handle lets the list keep drawing a row whose text field has the
            // focus after it is scrolled out of view, so the field, the half-typed text in it
            // and the focus survive the scroll.
            let handles: Vec<Option<FocusHandle>> = entries[same..]
                .iter()
                .map(|entry| {
                    matches!(entry, Entry::Row(..) | Entry::Extra(_)).then(|| cx.focus_handle())
                })
                .collect();
            self.list
                .splice_focusable(same..self.entries.len(), handles.iter().cloned());
            self.entry_focus.truncate(same);
            self.entry_focus.extend(handles);
        }
        self.entries = entries;
        if self.scroll_pending
            && let Some(title) = &self.section
            && let Some(section) = self.model.sections.iter().position(|s| &s.title == title)
            && let Some(item_ix) = self
                .entries
                .iter()
                .position(|entry| *entry == Entry::SectionTitle(section))
        {
            self.list.scroll_to(ListOffset {
                item_ix,
                offset_in_item: px(0.),
            });
            self.scroll_pending = false;
        }
        if let Some(path) = self.path_pending.take() {
            self.show_path_now(&path, window, cx);
        }
        let body = match &self.sub_page {
            Some(page) => render_sub_page(page, cx).into_any_element(),
            None => list(self.list.clone(), cx.processor(Self::render_entry))
                .size_full()
                .flex_1()
                .into_any_element(),
        };
        v_flex()
            .key_context("SettingsEditor")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|_, _: &menu::SelectNext, window, cx| window.focus_next(cx)))
            .on_action(cx.listener(|_, _: &menu::SelectPrevious, window, cx| window.focus_prev(cx)))
            .size_full()
            .bg(colors.editor_background)
            .child(body)
    }
}

/// The line shown when `path` names no setting.
pub(crate) fn no_setting_text(path: &str) -> String {
    format!("No setting named `{path}`")
}

fn render_sub_page(page: &SubPage, cx: &mut Context<SettingsEditorView>) -> impl IntoElement {
    v_flex()
        .key_context("SettingsEditorSubPage")
        .track_focus(&page.focus)
        .on_action(cx.listener(|this, _: &menu::Cancel, window, cx| {
            this.close_sub_page(window, cx);
        }))
        .size_full()
        .flex_1()
        .child(
            h_flex()
                .gap_2()
                .px_4()
                .pt_4()
                .child(
                    div()
                        .debug_selector(|| SUB_PAGE_BACK_SELECTOR.to_string())
                        .child(Button::new("settings-sub-page-back", "Back").on_click(
                            cx.listener(|this, _, window, cx| this.close_sub_page(window, cx)),
                        )),
                )
                .child(Label::new(page.title.clone()).size(LabelSize::Large)),
        )
        .child(div().flex_1().px_4().pt_2().child(page.view.clone()))
}

pub(crate) const SUB_PAGE_BACK_SELECTOR: &str = "SETTINGS-SUB-PAGE-BACK";

fn render_unknown_key(entry: UnknownKeyDisplay, file: &Entity<EditorFile>) -> AnyElement {
    let file = file.clone();
    let path = entry.path.clone();
    let line = h_flex()
        .gap_2()
        .child(Label::new(entry.text).color(Color::Error));
    if entry.removed {
        line.child(
            Label::new("Removed when saved")
                .size(LabelSize::Small)
                .color(Color::Modified),
        )
        .child(
            Button::new(format!("undo-{}", entry.path), "Undo")
                .label_size(LabelSize::Small)
                .on_click(move |_, _, cx| controls::undo(&file, &path, cx)),
        )
        .into_any_element()
    } else {
        line.child(
            Button::new(format!("remove-{}", entry.path), controls::REMOVE_TEXT)
                .label_size(LabelSize::Small)
                .on_click(move |_, _, cx| controls::remove_unknown(&file, &path, cx)),
        )
        .into_any_element()
    }
}

fn render_row(
    row: RowDisplay,
    file: &Entity<EditorFile>,
    window: &mut Window,
    cx: &mut App,
) -> impl IntoElement {
    let mut line = h_flex().gap_2().child(Label::new(row.label.clone()));
    if row.modified {
        line = line.child(
            Label::new(controls::MODIFIED_TEXT)
                .size(LabelSize::Small)
                .color(Color::Modified),
        );
    }
    if row.value.is_none() {
        if let Some(text) = &row.default_text {
            line = line.child(Label::new(text.clone()).color(Color::Muted));
        }
        if let Some(value) = &row.default_value {
            line = line.child(Label::new(value.clone()).color(Color::Muted));
        }
    }
    if let Some(text) = row.follows_text.clone() {
        line = line.child(Label::new(text).color(Color::Muted));
    }
    if row.restart {
        line = line.child(
            Label::new("Needs a restart")
                .size(LabelSize::Small)
                .color(Color::Muted),
        );
    }
    let mut block = v_flex().gap_0p5().child(line);
    if !row.description.is_empty() {
        block = block.child(
            Label::new(row.description.clone())
                .size(LabelSize::Small)
                .color(Color::Muted),
        );
    }
    block = block.child(
        h_flex()
            .gap_2()
            .child(controls::render_control(&row, file, window, cx))
            .when(row.can_reset, |this| {
                this.child(controls::reset_button(&row, file))
            }),
    );
    if let Some(problem) = row.problem.clone() {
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

/// Opens the editor in the active pane, or focuses it where it is open, and scrolls it to the
/// section titled `title`. This does not look at `settings_editor.enabled`.
pub fn open_section(
    workspace: &mut Workspace,
    title: &str,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    open_or_focus(workspace, window, cx);
    if let Some(view) = workspace.item_of_type::<SettingsEditorView>(cx) {
        view.update(cx, |view, cx| view.show_section(title, cx));
    }
}

/// Opens the editor in the active pane, or focuses it where it is open, and scrolls to and
/// focuses the row whose path text (keys joined with `.`) is `path`, or the extra row anchored at
/// `path`. A path that matches nothing opens the page at the top with a line saying so, which the
/// next open clears. This does not look at `settings_editor.enabled`.
pub fn open_at_path(
    workspace: &mut Workspace,
    path: &str,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    open_or_focus(workspace, window, cx);
    if let Some(view) = workspace.item_of_type::<SettingsEditorView>(cx) {
        view.update(cx, |view, cx| view.show_path(path, cx));
    }
}

/// Opens the editor in the active pane, or focuses it where it is open.
pub(crate) fn open_or_focus(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    log::info!("settings editor: opened");
    if let Some(existing) = workspace.item_of_type::<SettingsEditorView>(cx) {
        workspace.activate_item(&existing, true, true, window, cx);
        return;
    }
    crate::providers::log_shown(cx);
    let file = EditorFile::shared(paths::settings_file(), cx);
    let view = cx.new(|cx| SettingsEditorView::new(file, workspace, cx));
    let pane = workspace.active_pane().clone();
    workspace.add_item(pane, Box::new(view), None, true, true, window, cx);
}
