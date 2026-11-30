use collections::HashMap;
use gpui::{FontFallbacks, FontFeatures, FontWeight, Pixels, px};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

pub use crate::mappings::keys::TerminalMeta;
pub use settings::AlternateScroll;

use settings::{
    IntoGpui, PathHyperlinkRegex, RegisterSetting, ShowScrollbar, TerminalBell, TerminalBlink,
    TerminalDockPosition, TerminalLineHeight, VenvSettings, WorkingDirectory,
    merge_from::MergeFrom,
};
use task::Shell;
use theme_settings::FontFamilyName;

#[derive(Copy, Clone, Debug, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct Toolbar {
    pub breadcrumbs: bool,
}

#[derive(Clone, Debug, Deserialize, RegisterSetting)]
pub struct TerminalSettings {
    pub shell: Shell,
    pub working_directory: WorkingDirectory,
    pub font_size: Option<Pixels>, // todo(settings_refactor) can be non-optional...
    pub font_family: Option<FontFamilyName>,
    pub font_fallbacks: Option<FontFallbacks>,
    pub font_features: Option<FontFeatures>,
    pub font_weight: Option<FontWeight>,
    pub line_height: TerminalLineHeight,
    pub env: HashMap<String, String>,
    pub cursor_shape: CursorShape,
    pub blinking: TerminalBlink,
    pub alternate_scroll: AlternateScroll,
    pub option_as_meta: Option<bool>,
    pub copy_on_select: bool,
    pub keep_selection_on_copy: bool,
    pub button: bool,
    pub dock: TerminalDockPosition,
    pub flexible: bool,
    pub default_width: Pixels,
    pub default_height: Pixels,
    pub detect_venv: VenvSettings,
    pub max_scroll_history_lines: Option<usize>,
    pub scroll_multiplier: f32,
    pub toolbar: Toolbar,
    pub scrollbar: ScrollbarSettings,
    pub minimum_contrast: f32,
    pub path_hyperlink_regexes: Vec<String>,
    pub path_hyperlink_timeout_ms: u64,
    pub show_count_badge: bool,
    pub bell: TerminalBell,
}

#[derive(Copy, Clone, Debug, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct ScrollbarSettings {
    /// When to show the scrollbar in the terminal.
    ///
    /// Default: inherits editor scrollbar settings
    pub show: Option<ShowScrollbar>,
}

fn settings_shell_to_task_shell(shell: settings::Shell) -> Shell {
    match shell {
        settings::Shell::System => Shell::System,
        settings::Shell::Program(program) => Shell::Program(program),
        settings::Shell::WithArguments {
            program,
            args,
            title_override,
        } => Shell::WithArguments {
            program,
            args,
            title_override,
        },
    }
}

impl settings::Settings for TerminalSettings {
    fn from_settings(content: &settings::SettingsContent) -> Self {
        let user_content = content.terminal.clone().unwrap();
        // Note: we allow a subset of "terminal" settings in the project files.
        let mut project_content = user_content.project.clone();
        project_content.merge_from_option(content.project.terminal.as_ref());
        TerminalSettings {
            shell: settings_shell_to_task_shell(project_content.shell.unwrap()),
            working_directory: project_content.working_directory.unwrap(),
            font_size: user_content.font_size.map(|s| s.into_gpui()),
            font_family: user_content.font_family,
            font_fallbacks: user_content.font_fallbacks.map(|fallbacks| {
                FontFallbacks::from_fonts(
                    fallbacks
                        .into_iter()
                        .map(|family| family.0.to_string())
                        .collect(),
                )
            }),
            font_features: user_content.font_features.map(|f| f.into_gpui()),
            font_weight: user_content.font_weight.map(|w| w.into_gpui()),
            line_height: user_content.line_height.unwrap(),
            env: project_content.env.unwrap(),
            cursor_shape: user_content.cursor_shape.unwrap().into(),
            blinking: user_content.blinking.unwrap(),
            alternate_scroll: user_content.alternate_scroll.unwrap(),
            option_as_meta: user_content.option_as_meta,
            copy_on_select: user_content.copy_on_select.unwrap(),
            keep_selection_on_copy: user_content.keep_selection_on_copy.unwrap(),
            button: user_content.button.unwrap(),
            dock: user_content.dock.unwrap(),
            default_width: px(user_content.default_width.unwrap()),
            default_height: px(user_content.default_height.unwrap()),
            flexible: user_content.flexible.unwrap(),
            detect_venv: project_content.detect_venv.unwrap(),
            scroll_multiplier: user_content.scroll_multiplier.unwrap(),
            max_scroll_history_lines: user_content.max_scroll_history_lines,
            toolbar: Toolbar {
                breadcrumbs: user_content.toolbar.unwrap().breadcrumbs.unwrap(),
            },
            scrollbar: ScrollbarSettings {
                show: user_content.scrollbar.unwrap().show,
            },
            minimum_contrast: user_content.minimum_contrast.unwrap(),
            path_hyperlink_regexes: project_content
                .path_hyperlink_regexes
                .unwrap()
                .into_iter()
                .map(|regex| match regex {
                    PathHyperlinkRegex::SingleLine(regex) => regex,
                    PathHyperlinkRegex::MultiLine(regex) => regex.join("\n"),
                })
                .collect(),
            path_hyperlink_timeout_ms: project_content.path_hyperlink_timeout_ms.unwrap(),
            show_count_badge: user_content.show_count_badge.unwrap(),
            bell: user_content.bell.unwrap(),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CursorShape {
    /// Cursor is a block like `█`.
    #[default]
    Block,
    /// Cursor is an underscore like `_`.
    Underline,
    /// Cursor is a vertical bar like `⎸`.
    Bar,
    /// Cursor is a hollow box like `▯`.
    Hollow,
}

impl From<settings::CursorShapeContent> for CursorShape {
    fn from(value: settings::CursorShapeContent) -> Self {
        match value {
            settings::CursorShapeContent::Block => CursorShape::Block,
            settings::CursorShapeContent::Underline => CursorShape::Underline,
            settings::CursorShapeContent::Bar => CursorShape::Bar,
            settings::CursorShapeContent::Hollow => CursorShape::Hollow,
        }
    }
}

/// Which chord the terminal sends as Meta. Off macOS it is always `Alt`; on
/// macOS an explicit `option_as_meta` wins; unset follows the Meta key under the
/// Emacs base keymap and leaves Option typing characters under every other one.
pub fn effective_terminal_meta(
    macos: bool,
    emacs: bool,
    option_as_meta: Option<bool>,
    meta: settings::MetaModifier,
) -> TerminalMeta {
    if !macos {
        return TerminalMeta::Alt;
    }
    match (option_as_meta, meta) {
        (Some(true), _) => TerminalMeta::Option,
        (Some(false), _) => TerminalMeta::None,
        (None, _) if !emacs => TerminalMeta::None,
        (None, settings::MetaModifier::Command) => TerminalMeta::Command,
        (None, settings::MetaModifier::Alt) => TerminalMeta::Option,
    }
}

pub fn terminal_meta(cx: &gpui::App) -> TerminalMeta {
    effective_terminal_meta(
        cfg!(target_os = "macos"),
        *<settings::BaseKeymap as settings::Settings>::get_global(cx)
            == settings::BaseKeymap::Emacs,
        <TerminalSettings as settings::Settings>::get_global(cx).option_as_meta,
        settings::effective_meta_modifier(cx),
    )
}

#[cfg(test)]
mod meta_tests {
    use super::*;
    use settings::MetaModifier::{Alt, Command};

    #[test]
    fn explicit_true_wins() {
        assert_eq!(
            effective_terminal_meta(true, true, Some(true), Command),
            TerminalMeta::Option
        );
    }

    #[test]
    fn explicit_false_wins() {
        assert_eq!(
            effective_terminal_meta(true, true, Some(false), Command),
            TerminalMeta::None
        );
        assert_eq!(
            effective_terminal_meta(true, true, Some(false), Alt),
            TerminalMeta::None
        );
    }

    #[test]
    fn unset_follows_meta() {
        assert_eq!(
            effective_terminal_meta(true, true, None, Command),
            TerminalMeta::Command
        );
        assert_eq!(
            effective_terminal_meta(true, true, None, Alt),
            TerminalMeta::Option
        );
    }

    #[test]
    fn unset_outside_emacs_types_characters() {
        for meta in [Alt, Command] {
            assert_eq!(
                effective_terminal_meta(true, false, None, meta),
                TerminalMeta::None
            );
        }
        assert_eq!(
            effective_terminal_meta(true, false, Some(true), Alt),
            TerminalMeta::Option
        );
    }

    #[test]
    fn linux_is_alt() {
        for opt in [None, Some(true), Some(false)] {
            for meta in [Alt, Command] {
                assert_eq!(
                    effective_terminal_meta(false, true, opt, meta),
                    TerminalMeta::Alt
                );
            }
        }
    }
}
