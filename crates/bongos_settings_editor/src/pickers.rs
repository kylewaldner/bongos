//! Path rows: a text field and a Browse button that opens the system file dialog. Where the
//! session has no dialog (Linux without a display, or without a portal), Browse is absent and a
//! note says to type a path.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};

use bongos_settings_model::{SettingPath, Staged};
use gpui::{
    AnyElement, App, Entity, FILE_PICKER_PORTAL_MISSING, PathPromptOptions, SharedString, Window,
};
use serde_json::Value;
use ui::{Button, Clickable as _, Color, Label, LabelCommon as _, LabelSize, prelude::*};

use crate::controls::{self, input_editor};
use crate::editor_file::EditorFile;
use crate::view::RowDisplay;

/// The note shown in place of Browse when the session has no system file dialog.
pub const NO_DIALOG_NOTE: &str = "No system file dialog in this session; type a path";

/// The text of the Browse button.
pub const BROWSE_TEXT: &str = "Browse";

/// Whether this process learned that the file dialog portal is missing. Cloning shares the flag.
#[derive(Clone, Debug, Default)]
pub struct PortalState(Arc<AtomicBool>);

impl PortalState {
    pub fn new() -> Self {
        Self::default()
    }

    /// The flag of this process, shared by every settings editor.
    pub fn session() -> Self {
        static SESSION: std::sync::LazyLock<PortalState> =
            std::sync::LazyLock::new(PortalState::new);
        SESSION.clone()
    }

    pub fn is_missing(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }

    pub fn mark_missing(&self) {
        self.0.store(true, Ordering::Relaxed);
    }

    /// Records the error of a failed prompt: only the missing-portal error hides Browse.
    pub fn record_error(&self, error: &anyhow::Error) {
        if is_portal_missing(error) {
            self.mark_missing();
        }
    }
}

/// Whether `error` is the platform's "no file dialog portal" error.
pub fn is_portal_missing(error: &anyhow::Error) -> bool {
    error.to_string() == FILE_PICKER_PORTAL_MISSING
}

/// Reads an environment variable of the real process.
pub fn process_env(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

/// Whether Browse is offered. A platform with its own dialogs (`native_dialogs`: macOS, Windows)
/// always offers it. Elsewhere it needs a display (`WAYLAND_DISPLAY` or `DISPLAY`) and a portal
/// that has not been found missing.
pub fn browse_available(
    native_dialogs: bool,
    env: &dyn Fn(&str) -> Option<String>,
    portal_missing: bool,
) -> bool {
    if native_dialogs {
        return true;
    }
    let has_display = ["WAYLAND_DISPLAY", "DISPLAY"]
        .iter()
        .any(|name| env(name).is_some_and(|value| !value.is_empty()));
    has_display && !portal_missing
}

/// Whether the platform this build runs on has its own file dialogs.
pub fn native_dialogs() -> bool {
    !cfg!(any(target_os = "linux", target_os = "freebsd"))
}

/// What the dialog of a path row asks for: one folder, or one file.
pub fn prompt_options(folder: bool) -> PathPromptOptions {
    PathPromptOptions {
        files: !folder,
        directories: folder,
        multiple: false,
        prompt: None,
    }
}

/// Opens the dialog and stages the first path it returns for `path`. A prompt that fails with
/// the missing-portal error marks `portal` so Browse goes away.
pub fn browse(
    file: &Entity<EditorFile>,
    path: &SettingPath,
    folder: bool,
    portal: PortalState,
    cx: &mut App,
) {
    let receiver = cx.prompt_for_paths(prompt_options(folder));
    let file = file.clone();
    let path = path.clone();
    cx.spawn(async move |cx| match receiver.await {
        Ok(Ok(Some(paths))) => {
            if let Some(first) = paths.into_iter().next() {
                cx.update(|cx| stage_path(&file, &path, first, cx));
            }
        }
        Ok(Err(error)) => {
            log::warn!("settings editor: the file dialog failed: {error:#}");
            portal.record_error(&error);
            // Redraw the page, so a missing portal takes Browse away at once.
            cx.update(|cx| file.update(cx, |_, cx| cx.notify()));
        }
        _ => {}
    })
    .detach();
}

fn stage_path(file: &Entity<EditorFile>, path: &SettingPath, picked: PathBuf, cx: &mut App) {
    let text = picked.to_string_lossy().into_owned();
    controls::stage(file, path, Staged::Set(Value::String(text)), cx);
}

/// A path row: the text field, then Browse or the note.
pub fn render_path(
    folder: bool,
    row: &RowDisplay,
    file: &Entity<EditorFile>,
    id: SharedString,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let editor = input_editor(&row.control, row, file, &id, window, cx);
    let portal = PortalState::session();
    let mut block = v_flex().gap_1().child(editor);
    let offered = browse_available(native_dialogs(), &process_env, portal.is_missing());
    // One line each time the answer changes, not one for every frame.
    static LAST_OFFERED: AtomicU8 = AtomicU8::new(0);
    if LAST_OFFERED.swap(offered as u8 + 1, Ordering::Relaxed) != offered as u8 + 1 {
        log::info!(
            "settings editor: path row: {}",
            if offered {
                "Browse offered"
            } else {
                "Browse absent, note shown"
            }
        );
    }
    if offered {
        let file = file.clone();
        let path = row.path.clone();
        block = block.child(
            Button::new(SharedString::from(format!("{id}-browse")), BROWSE_TEXT)
                .label_size(LabelSize::Small)
                .on_click(move |_, _, cx| browse(&file, &path, folder, portal.clone(), cx)),
        );
    } else {
        block = block.child(
            Label::new(NO_DIALOG_NOTE)
                .size(LabelSize::Small)
                .color(Color::Muted),
        );
    }
    block.into_any_element()
}
