//! The General settings page: the keymap and the prompt style as one-click choices, the
//! repositories with their health, and an area later features add sections to.
//!
//! A click on a choice writes exactly the field the matching command writes (`base_keymap` for
//! `settings: set keybindings`, `minibuffer.style` for `minibuffer: set style`), and the page
//! re-renders from the settings store, so a change from anywhere shows at once. Locate and Remove
//! edit only their own entry of `work.repositories`, as text, so the rest of the file stays as it
//! was, except what leaves with the entry: Remove deletes the entry, its comma, the line it stands
//! alone on and a `//` comment on that line, and, for the last entry, the comma of the entry
//! before it. Neither touches a folder or a project. Add goes through
//! [`crate::apply::add_repository_with`], which writes no keymap, style or setup marker.

use std::ops::Range;
use std::path::{Path, PathBuf};

use bongos_minibuffer::yes_or_no;
use bongos_setup_model::{
    KeymapChoice, PromptStyleChoice, RepositoryHealth, git_check, health, normalize,
};
use bongos_work::WorkSettings;
use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, EventEmitter, FocusHandle, Focusable,
    Global, IntoElement, ParentElement as _, PathPromptOptions, Render, SharedString, Styled as _,
    Subscription, Task, WeakEntity, Window,
};
use serde_json::Value;
use settings::{
    Settings as _, SettingsStore, update_settings_file, update_settings_text_with_completion,
};
use ui::{Button, ButtonStyle, Color, Label, LabelCommon as _, LabelSize, prelude::*};
use workspace::item::Item;
use workspace::notifications::NotificationId;
use workspace::{Toast, Workspace};

use crate::apply::{ApplyEnv, ApplyReport, add_repository_with};
use crate::controls::{
    ChoiceRow, ChoiceValue, keymap_choices, keymap_to_content, problem_text, prompt_style_choices,
    repository_row, style_preview, style_to_content,
};

/// The host name of the Remove question.
const HOST: &str = "bongos_setup";

/// What the repositories section says while the list is empty.
pub(crate) const EMPTY_TEXT: &str = "No repositories yet";

/// What a row says until its health is known.
pub(crate) const CHECKING_TEXT: &str = "Checking...";

/// A toast of the General settings page.
struct GeneralSettingsToast;

/// Builds one section of the page's "More" area.
pub type SectionBuilder = fn(&mut Window, &mut App) -> AnyElement;

/// The sections later features add below the built-in ones.
#[derive(Default)]
pub struct GeneralSettingsSections(Vec<SectionBuilder>);

impl Global for GeneralSettingsSections {}

impl GeneralSettingsSections {
    /// Adds a section builder; its section renders below the built-in ones, in the order the
    /// builders were registered.
    pub fn register(builder: SectionBuilder, cx: &mut App) {
        cx.default_global::<Self>().0.push(builder);
    }
}

/// One `work.repositories` entry as the page shows it. `health` is `None` until it is checked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RepositoryRow {
    pub name: String,
    pub path: String,
    pub health: Option<RepositoryHealth>,
}

impl RepositoryRow {
    /// Locate is offered on a row with a problem once its health is known; Remove is offered on
    /// every row.
    pub(crate) fn offers_locate(&self) -> bool {
        matches!(&self.health, Some(health) if problem_text(health).is_some())
    }

    #[cfg(test)]
    pub(crate) fn problem(&self) -> Option<String> {
        self.health.as_ref().and_then(problem_text)
    }
}

/// The center-pane "General settings" page.
pub struct GeneralSettingsView {
    focus_handle: FocusHandle,
    workspace: WeakEntity<Workspace>,
    env: ApplyEnv,
    keymap: KeymapChoice,
    style: PromptStyleChoice,
    rows: Vec<RepositoryRow>,
    health_task: Option<Task<()>>,
    _settings_subscription: Subscription,
}

impl GeneralSettingsView {
    /// A page that reads and writes through `env`: the app's ([`ApplyEnv::from_app`]) or a test's.
    pub fn new(workspace: WeakEntity<Workspace>, env: ApplyEnv, cx: &mut Context<Self>) -> Self {
        let mut view = Self {
            focus_handle: cx.focus_handle(),
            workspace,
            env,
            keymap: KeymapChoice::Emacs,
            style: PromptStyleChoice::Modal,
            rows: Vec::new(),
            health_task: None,
            _settings_subscription: cx.observe_global::<SettingsStore>(|this, cx| this.refresh(cx)),
        };
        view.refresh(cx);
        view
    }

    /// Reads the keymap, the style and the repositories from the settings, and checks the health
    /// of the repositories on the background executor.
    fn refresh(&mut self, cx: &mut Context<Self>) {
        self.keymap = crate::apply::current_keymap(cx);
        self.style = crate::apply::current_style(cx);
        let previous = std::mem::take(&mut self.rows);
        self.rows = WorkSettings::get_global(cx)
            .repositories
            .iter()
            .map(|repository| RepositoryRow {
                name: repository.name.clone(),
                path: repository.path.clone(),
                health: previous
                    .iter()
                    .find(|row| row.name == repository.name && row.path == repository.path)
                    .and_then(|row| row.health.clone()),
            })
            .collect();

        let checked: Vec<(String, String)> = self
            .rows
            .iter()
            .map(|row| (row.name.clone(), row.path.clone()))
            .collect();
        let home = self.env.home.clone();
        self.health_task = Some(cx.spawn(async move |this, cx| {
            let results = cx
                .background_spawn(async move {
                    checked
                        .into_iter()
                        .map(|(name, path)| {
                            let state = health(&path, &home);
                            (name, path, state)
                        })
                        .collect::<Vec<_>>()
                })
                .await;
            this.update(cx, |this, cx| {
                for (name, path, state) in results {
                    if let Some(row) = this
                        .rows
                        .iter_mut()
                        .find(|row| row.name == name && row.path == path)
                    {
                        row.health = Some(state);
                    }
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    #[cfg(test)]
    pub(crate) fn selected(&self) -> (KeymapChoice, PromptStyleChoice) {
        (self.keymap, self.style)
    }

    #[cfg(test)]
    pub(crate) fn rows(&self) -> &[RepositoryRow] {
        &self.rows
    }

    /// Writes `base_keymap`, as `settings: set keybindings` does.
    pub(crate) fn click_keymap(&mut self, choice: KeymapChoice, cx: &mut Context<Self>) {
        let content = keymap_to_content(choice);
        update_settings_file(self.env.fs.clone(), cx, move |settings, _| {
            settings.base_keymap = Some(content);
        });
    }

    /// Writes `minibuffer.style`, as `minibuffer: set style` does.
    pub(crate) fn click_style(&mut self, choice: PromptStyleChoice, cx: &mut Context<Self>) {
        let style = style_to_content(choice);
        update_settings_file(self.env.fs.clone(), cx, move |content, _| {
            content.minibuffer.get_or_insert_default().style = Some(style);
        });
    }

    fn toast(&self, message: impl Into<String>, cx: &mut App) {
        let message = message.into();
        #[cfg(test)]
        cx.set_global(crate::actions::LastToast(message.clone()));
        self.workspace
            .update(cx, |workspace, cx| {
                workspace.show_toast(
                    Toast::new(NotificationId::unique::<GeneralSettingsToast>(), message),
                    cx,
                );
            })
            .ok();
    }

    /// Asks for a folder, then adds it.
    fn pick_to_add(&mut self, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Add".into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = picked.await else {
                return;
            };
            if let Some(path) = paths.into_iter().next() {
                this.update(cx, |this, cx| this.add(path, cx)).ok();
            }
        })
        .detach();
    }

    /// Adds the repository in `picked` after checking it, with the project the setup makes for
    /// it, through the setup's apply restricted to this repository: no keymap, no style and no
    /// setup marker is written.
    pub(crate) fn add(&mut self, picked: PathBuf, cx: &mut Context<Self>) {
        let home = self.env.home.clone();
        let env = self.env.clone();
        cx.spawn(async move |this, cx| {
            let checked = cx
                .background_spawn(async move { check_folder(&picked, &home) })
                .await;
            let canonical = match checked {
                Ok(canonical) => canonical,
                Err(message) => {
                    this.update(cx, |this, cx| this.toast(message, cx)).ok();
                    return;
                }
            };
            let report = cx
                .update(|cx| add_repository_with(env, canonical, cx))
                .await;
            this.update(cx, |this, cx| {
                if let Some(message) = report_message(&report) {
                    this.toast(message, cx);
                }
                this.refresh(cx);
            })
            .ok();
        })
        .detach();
    }

    /// Asks for a folder, then points the row at it.
    fn pick_to_locate(&mut self, key: RowKey, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Locate".into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = picked.await else {
                return;
            };
            if let Some(path) = paths.into_iter().next() {
                this.update(cx, |this, cx| this.locate_row(key, path, cx))
                    .ok();
            }
        })
        .detach();
    }

    #[cfg(test)]
    /// Points the row at `index` at `picked`.
    pub(crate) fn locate(&mut self, index: usize, picked: PathBuf, cx: &mut Context<Self>) {
        if let Some(key) = self.key(index) {
            self.locate_row(key, picked, cx);
        }
    }

    /// Rewrites only the `path` of the entry `key` names, after the pick is checked.
    pub(crate) fn locate_row(&mut self, key: RowKey, picked: PathBuf, cx: &mut Context<Self>) {
        let home = self.env.home.clone();
        cx.spawn(async move |this, cx| {
            let checked = cx
                .background_spawn(async move { check_folder(&picked, &home) })
                .await;
            let canonical = match checked {
                Ok(canonical) => canonical,
                Err(message) => {
                    this.update(cx, |this, cx| this.toast(message, cx)).ok();
                    return;
                }
            };
            let Some(new_path) = canonical.to_str().map(str::to_string) else {
                let message = format!("{} is not a UTF-8 path", canonical.display());
                this.update(cx, |this, cx| this.toast(message, cx)).ok();
                return;
            };
            let write = this.update(cx, |this, cx| {
                this.write_change(key, Change::Locate(new_path), cx)
            });
            if let Ok(write) = write {
                write.await;
            }
        })
        .detach();
    }

    #[cfg(test)]
    /// Asks whether to drop the row at `index`.
    pub(crate) fn remove(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(key) = self.key(index) {
            self.remove_row(key, window, cx);
        }
    }

    /// Asks whether to drop the entry `key` names, then drops only that entry.
    pub(crate) fn remove_row(&mut self, key: RowKey, window: &mut Window, cx: &mut Context<Self>) {
        let prompt = format!(
            "Remove {} from the list? Its projects and its folder are not touched.",
            key.name
        );
        let view = cx.entity().downgrade();
        self.workspace
            .update(cx, |workspace, workspace_cx| {
                yes_or_no(
                    workspace,
                    HOST,
                    prompt,
                    false,
                    move |yes, _, cx| {
                        if yes {
                            view.update(cx, |this, cx| {
                                this.write_change(key, Change::Remove, cx).detach();
                            })
                            .ok();
                        }
                    },
                    window,
                    workspace_cx,
                );
            })
            .ok();
    }

    #[cfg(test)]
    fn key(&self, index: usize) -> Option<RowKey> {
        self.rows.get(index).map(|row| RowKey {
            name: row.name.clone(),
            path: row.path.clone(),
        })
    }

    /// The one settings write of a Locate or a Remove. The entry is matched by name and old path
    /// inside the write, against the file as it is then; one that changed meanwhile is left alone
    /// and reported. The page re-reads the settings afterwards, whatever happened.
    fn write_change(&mut self, key: RowKey, change: Change, cx: &mut Context<Self>) -> Task<()> {
        let home = self.env.home.clone();
        let written =
            update_settings_text_with_completion(self.env.fs.clone(), cx, move |text, _, _| {
                edit_entry(&text, &key, &change, &home).map_err(|message| anyhow::anyhow!(message))
            });
        cx.spawn(async move |this, cx| {
            let message = match written.await {
                Ok(Ok(())) => None,
                Ok(Err(error)) => Some(format!("{error:#}")),
                Err(_) => Some("The settings write was cancelled".to_string()),
            };
            this.update(cx, |this, cx| {
                if let Some(message) = message {
                    this.toast(message, cx);
                }
                this.refresh(cx);
            })
            .ok();
        })
    }

    fn render_choice(
        &self,
        id: impl Into<ElementId>,
        row: ChoiceRow,
        preview: Option<AnyElement>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let colors = cx.theme().colors().clone();
        let value = row.value;
        h_flex()
            .id(id)
            .w_full()
            .gap_3()
            .p_2()
            .rounded_sm()
            .border_1()
            .border_color(if row.selected {
                colors.border_focused
            } else {
                colors.border
            })
            .cursor_pointer()
            .hover(|style| style.bg(colors.element_hover))
            .on_click(cx.listener(move |this, _, _, cx| match value {
                ChoiceValue::Keymap(choice) => this.click_keymap(choice, cx),
                ChoiceValue::PromptStyle(choice) => this.click_style(choice, cx),
            }))
            .children(preview)
            .child(row.render())
            .into_any_element()
    }

    fn render_repository(
        &self,
        index: usize,
        row: &RepositoryRow,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let key = RowKey {
            name: row.name.clone(),
            path: row.path.clone(),
        };
        let mut actions = Vec::new();
        if row.offers_locate() {
            let key = key.clone();
            actions.push(
                Button::new(("locate", index), "Locate")
                    .style(ButtonStyle::Subtle)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.pick_to_locate(key.clone(), cx);
                    }))
                    .into_any_element(),
            );
        }
        actions.push(
            Button::new(("remove", index), "Remove")
                .style(ButtonStyle::Subtle)
                .on_click(
                    cx.listener(move |this, _, window, cx| {
                        this.remove_row(key.clone(), window, cx)
                    }),
                )
                .into_any_element(),
        );
        let line = match &row.health {
            Some(health) => repository_row(Path::new(&row.path), health, actions),
            None => h_flex()
                .w_full()
                .gap_2()
                .child(
                    v_flex().flex_1().child(Label::new(row.path.clone())).child(
                        Label::new(CHECKING_TEXT)
                            .size(LabelSize::Small)
                            .color(Color::Muted),
                    ),
                )
                .children(actions)
                .into_any_element(),
        };
        v_flex()
            .w_full()
            .gap_0p5()
            .child(Label::new(row.name.clone()))
            .child(line)
            .into_any_element()
    }
}

fn heading(text: &'static str) -> Label {
    Label::new(text).size(LabelSize::Large)
}

impl EventEmitter<()> for GeneralSettingsView {}

impl Focusable for GeneralSettingsView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for GeneralSettingsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.theme().colors().clone();

        let mut keymap_section = v_flex().gap_2().child(heading("Keybinding mode"));
        for (index, row) in keymap_choices(self.keymap).into_iter().enumerate() {
            keymap_section =
                keymap_section.child(self.render_choice(("keymap", index), row, None, cx));
        }

        let mut style_section = v_flex().gap_2().child(heading("Prompt style"));
        for (index, mut row) in prompt_style_choices().into_iter().enumerate() {
            let ChoiceValue::PromptStyle(choice) = row.value else {
                continue;
            };
            row.selected = choice == self.style;
            let preview = style_preview(choice, cx);
            style_section =
                style_section.child(self.render_choice(("style", index), row, Some(preview), cx));
        }

        let mut repositories = v_flex()
            .debug_selector(|| "section-repositories".into())
            .gap_2()
            .child(heading("Repositories"));
        if self.rows.is_empty() {
            repositories = repositories.child(
                div()
                    .debug_selector(|| "empty-state".into())
                    .child(Label::new(EMPTY_TEXT).color(Color::Muted)),
            );
        }
        for (index, row) in self.rows.iter().enumerate() {
            repositories = repositories.child(self.render_repository(index, row, cx));
        }
        repositories = repositories.child(
            h_flex().debug_selector(|| "add-repository".into()).child(
                Button::new("add-repository", "Add")
                    .style(ButtonStyle::Filled)
                    .on_click(cx.listener(|this, _, _, cx| this.pick_to_add(cx))),
            ),
        );

        let builders = cx
            .try_global::<GeneralSettingsSections>()
            .map(|sections| sections.0.clone())
            .unwrap_or_default();
        let mut more = v_flex()
            .debug_selector(|| "section-more".into())
            .gap_2()
            .child(heading("More"));
        for builder in builders {
            more = more.child(builder(window, cx));
        }

        v_flex()
            .id("general-settings")
            .track_focus(&self.focus_handle)
            .size_full()
            .overflow_y_scroll()
            .p_4()
            .gap_6()
            .bg(colors.editor_background)
            .child(Label::new("General settings").size(LabelSize::Large))
            .child(keymap_section)
            .child(style_section)
            .child(repositories)
            .child(more)
    }
}

impl Item for GeneralSettingsView {
    type Event = ();

    fn tab_content_text(&self, _: usize, _: &App) -> SharedString {
        "General settings".into()
    }
}

/// An entry of `work.repositories` by name and path as written.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RowKey {
    pub name: String,
    pub path: String,
}

pub(crate) enum Change {
    /// Set the entry's `path` to this text.
    Locate(String),
    Remove,
}

/// A picked folder as the canonical path to write, or what is wrong with it.
fn check_folder(picked: &Path, home: &Path) -> Result<PathBuf, String> {
    let Some(text) = picked.to_str() else {
        return Err(format!("{} is not a UTF-8 path", picked.display()));
    };
    if text.trim().is_empty() || !picked.is_absolute() {
        return Err(format!("{text} is not an absolute path"));
    }
    let canonical = normalize(text, home, home).map_err(|problem| problem.to_string())?;
    git_check(&canonical).map_err(|problem| problem.to_string())?;
    if canonical.to_str().is_none() {
        return Err(format!("{} is not a UTF-8 path", canonical.display()));
    }
    Ok(canonical)
}

/// What to tell the owner about an apply, `None` when it added the repository without a problem.
fn report_message(report: &ApplyReport) -> Option<String> {
    if let Some(failed) = report.failed.first() {
        return Some(failed.message.clone());
    }
    report.skipped.first().map(ToString::to_string)
}

/// The settings text with the entry `key` names changed, or why it was left as it is. The entry
/// is found in `text` as it is now, by name and path; the edit touches only that entry's text and
/// must read back as the old settings with only that change, or nothing is written.
fn edit_entry(text: &str, key: &RowKey, change: &Change, home: &Path) -> Result<String, String> {
    let changed_meanwhile = || {
        format!(
            "{} changed in the settings file meanwhile; it was left as it was",
            key.name
        )
    };
    let unsafe_edit = || {
        "work.repositories could not be edited safely in the settings file, so nothing was written"
            .to_string()
    };
    let document: Value = settings::parse_json_with_comments(text)
        .map_err(|error| format!("The settings file could not be parsed: {error:#}"))?;
    let Some(entries) = document
        .pointer("/work/repositories")
        .and_then(Value::as_array)
    else {
        return Err(changed_meanwhile());
    };
    let index = entries
        .iter()
        .position(|entry| {
            entry.get("name").and_then(Value::as_str) == Some(key.name.as_str())
                && entry.get("path").and_then(Value::as_str) == Some(key.path.as_str())
        })
        .ok_or_else(changed_meanwhile)?;
    if let Change::Locate(new_path) = change {
        let new_path = PathBuf::from(new_path);
        for (other, entry) in entries.iter().enumerate() {
            let (Some(name), Some(path)) = (
                entry.get("name").and_then(Value::as_str),
                entry.get("path").and_then(Value::as_str),
            ) else {
                continue;
            };
            if other != index && same_folder(path, &new_path, home) {
                return Err(format!("Already listed as {name}"));
            }
        }
    }
    let settings::ValueLocation::Found(list_range) =
        settings::locate_value_in_json_text(text, &["work", "repositories"])
    else {
        return Err(unsafe_edit());
    };
    let list = text.get(list_range.clone()).ok_or_else(unsafe_edit)?;
    let elements = scan_elements(list).ok_or_else(unsafe_edit)?;
    if elements.len() != entries.len() {
        return Err(unsafe_edit());
    }
    let element = elements.get(index).ok_or_else(unsafe_edit)?;

    let mut expected = document.clone();
    let expected_entries = expected
        .pointer_mut("/work/repositories")
        .and_then(Value::as_array_mut)
        .ok_or_else(unsafe_edit)?;
    let mut new_text = text.to_string();
    match change {
        Change::Locate(new_path) => {
            let entry_range = element.range.clone();
            let entry_text = &list[entry_range.clone()];
            let (range, replacement) = settings::replace_value_in_json_text(
                entry_text,
                &["path"],
                settings::infer_json_indent_size(text),
                Some(&Value::String(new_path.clone())),
                None,
            );
            let offset = list_range.start + entry_range.start;
            new_text.replace_range(offset + range.start..offset + range.end, &replacement);
            if let Some(entry) = expected_entries
                .get_mut(index)
                .and_then(Value::as_object_mut)
            {
                entry.insert("path".into(), Value::String(new_path.clone()));
            }
        }
        Change::Remove => {
            let mut deletions = removal_ranges(list, &elements, index).ok_or_else(unsafe_edit)?;
            deletions.sort_by_key(|range| std::cmp::Reverse(range.start));
            for range in deletions {
                new_text.replace_range(
                    list_range.start + range.start..list_range.start + range.end,
                    "",
                );
            }
            expected_entries.remove(index);
        }
    }
    let reread: Option<Value> = settings::parse_json_with_comments(&new_text).ok();
    if reread.as_ref() != Some(&expected) {
        return Err(unsafe_edit());
    }
    Ok(new_text)
}

/// Whether the saved path `saved` stands for the canonical folder `canonical`.
fn same_folder(saved: &str, canonical: &Path, home: &Path) -> bool {
    let resolved = if saved.trim().is_empty() {
        PathBuf::from(saved)
    } else {
        normalize(saved, home, home).unwrap_or_else(|_| PathBuf::from(saved))
    };
    resolved == canonical
}

/// One element of a JSON array in text.
struct Element {
    /// From the first to after the last character of the element.
    range: Range<usize>,
    /// Where the comma after the element is, when there is one.
    comma: Option<usize>,
}

/// The elements of the array text `list` (which starts with `[`), skipping strings and comments.
fn scan_elements(list: &str) -> Option<Vec<Element>> {
    let bytes = list.as_bytes();
    if bytes.first() != Some(&b'[') {
        return None;
    }
    let mut elements: Vec<Element> = Vec::new();
    let mut start: Option<usize> = None;
    let mut last_end = 0;
    let mut depth = 0usize;
    let mut index = 1;
    while index < bytes.len() {
        let byte = bytes[index];
        match byte {
            b'"' => {
                start.get_or_insert(index);
                index = skip_string(bytes, index)?;
                last_end = index;
            }
            b'/' if bytes.get(index + 1) == Some(&b'/') => {
                index = list[index..]
                    .find('\n')
                    .map_or(bytes.len(), |end| index + end);
            }
            b'/' if bytes.get(index + 1) == Some(&b'*') => {
                index += 2 + list[index + 2..].find("*/")? + 2;
            }
            b'{' | b'[' => {
                start.get_or_insert(index);
                depth += 1;
                index += 1;
                last_end = index;
            }
            b'}' | b']' if depth > 0 => {
                depth -= 1;
                index += 1;
                last_end = index;
            }
            b']' => {
                if let Some(first) = start.take() {
                    elements.push(Element {
                        range: first..last_end,
                        comma: None,
                    });
                }
                return Some(elements);
            }
            b',' if depth == 0 => {
                let first = start.take()?;
                elements.push(Element {
                    range: first..last_end,
                    comma: Some(index),
                });
                index += 1;
            }
            b' ' | b'\t' | b'\r' | b'\n' => index += 1,
            _ => {
                start.get_or_insert(index);
                index += 1;
                last_end = index;
            }
        }
    }
    None
}

/// The index after the string whose opening quote is at `open`.
fn skip_string(bytes: &[u8], open: usize) -> Option<usize> {
    let mut index = open + 1;
    while index < bytes.len() {
        match bytes[index] {
            b'\\' => index += 2,
            b'"' => return Some(index + 1),
            _ => index += 1,
        }
    }
    None
}

/// The ranges of `list` to delete to drop the element at `index`: its text, its comma, the line
/// it stands alone on, and, for the last element, the comma before it.
fn removal_ranges(list: &str, elements: &[Element], index: usize) -> Option<Vec<Range<usize>>> {
    let element = elements.get(index)?;
    let after = element.comma.map_or(element.range.end, |comma| comma + 1);
    let line_start = list[..element.range.start]
        .rfind('\n')
        .map(|newline| newline + 1)
        .filter(|start| {
            list[*start..element.range.start]
                .chars()
                .all(|c| c == ' ' || c == '\t')
        });
    let rest = &list[after..];
    let blank = rest.len() - rest.trim_start_matches([' ', '\t']).len();
    let tail = &rest[blank..];
    let line_rest = tail.split('\n').next().unwrap_or("");
    let ends_line = tail.contains('\n')
        && (line_rest.trim().is_empty() || line_rest.trim_start().starts_with("//"));
    let range = match line_start {
        Some(start) if ends_line => start..after + blank + line_rest.len() + 1,
        _ if element.comma.is_none() && index > 0 => {
            // The last entry on a line shared with the one before: take the blank before it too.
            let before = &list[..element.range.start];
            before.trim_end_matches([' ', '\t']).len()..after + blank
        }
        _ => element.range.start..after + blank,
    };
    let mut ranges = vec![range];
    if element.comma.is_none() && index > 0 {
        let comma = elements.get(index - 1)?.comma?;
        ranges.push(comma..comma + 1);
    }
    Some(ranges)
}

#[cfg(test)]
#[path = "general_text_tests.rs"]
mod text_tests;

/// Opens the page in the active pane, or focuses it where it is open.
pub(crate) fn open_or_focus(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    if let Some(existing) = workspace.item_of_type::<GeneralSettingsView>(cx) {
        workspace.activate_item(&existing, true, true, window, cx);
        return;
    }
    let weak = cx.entity().downgrade();
    let env = ApplyEnv::from_app(cx);
    let view: Entity<GeneralSettingsView> = cx.new(|cx| GeneralSettingsView::new(weak, env, cx));
    let pane = workspace.active_pane().clone();
    workspace.add_item(pane, Box::new(view), None, true, true, window, cx);
}
