//! The header of the settings editor: what is staged, saved or applied, a notice when the file
//! changed outside the editor, and the Save, Apply and Revert buttons. The text comes from
//! [`HeaderModel`], a pure function of the shared file and the store, so tests can assert it.

use std::sync::Arc;

use bongos_settings_model::{SettingPath, rows};
use fs::Fs;
use gpui::{
    AnyElement, App, AppContext as _, Entity, IntoElement, ParentElement as _, Styled as _,
    WeakEntity, Window,
};
use serde_json::Value;
use settings::SettingsStore;
use ui::{Button, Clickable as _, Color, Label, LabelCommon as _, LabelSize, prelude::*};
use workspace::{OpenOptions, Workspace};

use crate::editor_file::EditorFile;

/// What the header says while the store holds a saved text it has not loaded.
pub const SAVED_NOT_APPLIED: &str = "Saved, not yet applied";

/// The notice shown when the file changed outside the editor.
pub const OUTSIDE_NOTICE: &str = "The settings file changed outside the editor";

pub const RELOAD_TEXT: &str = "Reload";
pub const KEEP_MINE_TEXT: &str = "Keep mine";
pub const SAVE_TEXT: &str = "Save";
pub const APPLY_TEXT: &str = "Apply";
pub const REVERT_TEXT: &str = "Revert";
pub const OPEN_FILE_TEXT: &str = "Open settings file";

/// What the header shows.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HeaderModel {
    /// The state lines: unsaved changes, "Saved, not yet applied", what Apply did.
    pub status: Vec<String>,
    /// The notice of an outside change, when staged edits wait for a choice.
    pub outside_notice: Option<String>,
    /// Why the file is read-only, with the "Open settings file" button.
    pub read_only: Option<String>,
    /// Why the last write failed.
    pub error: Option<String>,
}

impl HeaderModel {
    pub fn of(file: &EditorFile, cx: &App) -> HeaderModel {
        let mut status = Vec::new();
        let staged = file.draft.staged.len();
        if file.kept_mine {
            status.push(save_will_change(staged));
        } else if staged > 0 {
            status.push(match staged {
                1 => "1 unsaved change".to_string(),
                n => format!("{n} unsaved changes"),
            });
        }
        let held = cx
            .try_global::<SettingsStore>()
            .is_some_and(|store| store.held_user_text().is_some());
        if held {
            status.push(SAVED_NOT_APPLIED.to_string());
        }
        status.extend(file.note.clone());
        HeaderModel {
            status,
            outside_notice: file.outside.as_ref().map(|_| OUTSIDE_NOTICE.to_string()),
            read_only: file.read_only_problem(),
            error: file.write_error.clone(),
        }
    }
}

/// What the header says after Keep mine.
pub fn save_will_change(count: usize) -> String {
    match count {
        1 => "Save will change 1 setting".to_string(),
        n => format!("Save will change {n} settings"),
    }
}

/// The settings whose change takes effect after a restart, with their labels.
pub(crate) fn restart_settings(schema: &Value, defaults: &Value) -> Vec<(SettingPath, String)> {
    rows(schema, defaults)
        .into_iter()
        .filter(|spec| spec.meta.restart)
        .map(|spec| (spec.path, spec.label))
        .collect()
}

/// Saves the staged edits of `file`.
pub(crate) fn save(
    file: &Entity<EditorFile>,
    fs: Arc<dyn Fs>,
    restart: Vec<(SettingPath, String)>,
    cx: &mut App,
) {
    file.update(cx, |file, cx| file.save(fs, restart, cx).detach());
}

/// Applies the staged edits of `file`, or loads the file when none are staged.
pub(crate) fn apply(
    file: &Entity<EditorFile>,
    fs: Arc<dyn Fs>,
    restart: Vec<(SettingPath, String)>,
    cx: &mut App,
) {
    file.update(cx, |file, cx| file.apply(fs, restart, cx).detach());
}

/// Drops the staged edits of `file`.
pub(crate) fn revert(file: &Entity<EditorFile>, cx: &mut App) {
    file.update(cx, |file, cx| file.revert(cx));
}

/// Loads the settings file with nothing staged, for `settings: apply` with no editor open.
pub(crate) fn load_file(fs: Arc<dyn Fs>, cx: &mut App) {
    if cx.has_global::<SettingsStore>() {
        let loaded = cx.global::<SettingsStore>().apply_user_file(fs);
        cx.background_spawn(async move {
            loaded.await.ok();
        })
        .detach();
    }
}

/// Renders the header of the editor of `file`.
pub(crate) fn render_header(
    file: &Entity<EditorFile>,
    fs: &Arc<dyn Fs>,
    workspace: &WeakEntity<Workspace>,
    restart: &[(SettingPath, String)],
    cx: &mut App,
) -> AnyElement {
    let colors = cx.theme().colors().clone();
    let model = HeaderModel::of(file.read(cx), cx);
    let has_staged = !file.read(cx).draft.staged.is_empty();
    let busy = file.read(cx).is_busy();
    let read_only = model.read_only.is_some();
    let restart = restart.to_vec();

    let buttons = h_flex()
        .gap_2()
        .child(
            Button::new("settings-save", SAVE_TEXT)
                .disabled(!has_staged || read_only || busy)
                .on_click({
                    let (file, fs, restart) = (file.clone(), fs.clone(), restart.clone());
                    move |_, _, cx| save(&file, fs.clone(), restart.clone(), cx)
                }),
        )
        .child(
            Button::new("settings-apply", APPLY_TEXT)
                .disabled(read_only || busy)
                .on_click({
                    let (file, fs) = (file.clone(), fs.clone());
                    move |_, _, cx| apply(&file, fs.clone(), restart.clone(), cx)
                }),
        )
        .child(
            Button::new("settings-revert", REVERT_TEXT)
                .disabled(!has_staged || busy)
                .on_click({
                    let file = file.clone();
                    move |_, _, cx| revert(&file, cx)
                }),
        );

    let mut header = v_flex()
        .gap_2()
        .p_2()
        .border_b_1()
        .border_color(colors.border)
        .bg(colors.title_bar_background)
        .child(
            h_flex()
                .gap_4()
                .child(buttons)
                .children(model.status.iter().map(|line| {
                    Label::new(line.clone())
                        .size(LabelSize::Small)
                        .color(Color::Muted)
                })),
        );
    if let Some(problem) = model.read_only {
        let workspace = workspace.clone();
        header = header.child(
            h_flex()
                .gap_2()
                .child(Label::new(problem).color(Color::Error))
                .child(
                    Button::new("settings-open-file", OPEN_FILE_TEXT)
                        .on_click(move |_, window, cx| open_settings_file(&workspace, window, cx)),
                ),
        );
    }
    if let Some(error) = model.error {
        header = header.child(Label::new(error).color(Color::Error));
    }
    if let Some(notice) = model.outside_notice {
        header = header.child(
            h_flex()
                .gap_2()
                .child(Label::new(notice).color(Color::Warning))
                .child(
                    Button::new("settings-reload", RELOAD_TEXT)
                        .disabled(busy)
                        .on_click({
                            let file = file.clone();
                            move |_, _, cx| file.update(cx, |file, cx| file.reload_outside(cx))
                        }),
                )
                .child(
                    Button::new("settings-keep-mine", KEEP_MINE_TEXT)
                        .disabled(busy)
                        .on_click({
                            let file = file.clone();
                            move |_, _, cx| {
                                file.update(cx, |file, cx| {
                                    file.keep_mine(cx);
                                })
                            }
                        }),
                ),
        );
    }
    header.into_any_element()
}

/// Opens the settings file in a buffer tab.
fn open_settings_file(workspace: &WeakEntity<Workspace>, window: &mut Window, cx: &mut App) {
    workspace
        .update(cx, |workspace, cx| {
            workspace
                .open_abs_path(
                    paths::settings_file().clone(),
                    OpenOptions::default(),
                    window,
                    cx,
                )
                .detach_and_log_err(cx);
        })
        .ok();
}
