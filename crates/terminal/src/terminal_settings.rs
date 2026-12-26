use collections::HashMap;
use gpui::{FontFallbacks, FontFeatures, FontWeight, Pixels};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

pub use crate::mappings::keys::TerminalMeta;
pub use settings::AlternateScroll;

use settings::{
    IntoGpui, PathHyperlinkRegex, RegisterSetting, ShowScrollbar, TerminalBell, TerminalBlink,
    TerminalLineHeight, TerminalPosition, VenvSettings, merge_from::MergeFrom,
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
    pub detect_venv: VenvSettings,
    pub max_scroll_history_lines: Option<usize>,
    pub scroll_multiplier: f32,
    pub toolbar: Toolbar,
    pub scrollbar: ScrollbarSettings,
    pub minimum_contrast: f32,
    pub path_hyperlink_regexes: Vec<String>,
    pub path_hyperlink_timeout_ms: u64,
    pub bell: TerminalBell,
    /// A changed value applies to terminals opened afterwards.
    pub shell_integration: bool,
    pub home_directory: Option<String>,
    pub default_position: TerminalPosition,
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
            bell: user_content.bell.unwrap(),
            shell_integration: user_content.shell_integration.unwrap(),
            home_directory: user_content.home_directory,
            default_position: user_content.default_position.unwrap(),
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

#[cfg(test)]
mod new_key_tests {
    use super::*;
    use settings::{Settings as _, SettingsContent};

    fn defaults() -> SettingsContent {
        settings::parse_json_with_comments::<SettingsContent>(settings::default_settings().as_ref())
            .unwrap()
    }

    #[test]
    fn defaults_give_the_new_terminal_settings() {
        let terminal = TerminalSettings::from_settings(&defaults());
        assert!(
            terminal.shell_integration,
            "shell integration is on by default"
        );
        assert_eq!(terminal.home_directory, None);
        assert_eq!(terminal.default_position, TerminalPosition::RightSideColumn);
    }

    #[test]
    fn shell_integration_is_on_by_default_and_the_user_can_turn_it_off() {
        assert!(TerminalSettings::from_settings(&defaults()).shell_integration);
        let user = settings::parse_json_with_comments::<SettingsContent>(
            r#"{ "terminal": { "shell_integration": false } }"#,
        )
        .unwrap();
        let mut content = defaults();
        content.merge_from(&user);
        assert!(!TerminalSettings::from_settings(&content).shell_integration);
    }

    #[test]
    fn each_position_name_round_trips() {
        let names = [
            ("bottom", TerminalPosition::Bottom),
            ("right_side_column", TerminalPosition::RightSideColumn),
            ("left_side_column", TerminalPosition::LeftSideColumn),
            ("right_side_full", TerminalPosition::RightSideFull),
            ("left_side_full", TerminalPosition::LeftSideFull),
            ("full_screen", TerminalPosition::FullScreen),
        ];
        for (name, position) in names {
            let json = format!("\"{name}\"");
            assert_eq!(
                serde_json::from_str::<TerminalPosition>(&json).unwrap(),
                position
            );
            assert_eq!(serde_json::to_string(&position).unwrap(), json);
        }
    }

    #[test]
    fn an_old_settings_file_loads_with_the_new_keys() {
        let user = settings::parse_json_with_comments::<SettingsContent>(
            r#"{
                "terminal": {
                    "dock": "bottom",
                    "button": false,
                    "default_width": 500,
                    "copy_on_select": true,
                    "shell_integration": true,
                    "home_directory": "/srv/home",
                    "default_position": "full_screen",
                    "working_directory": { "always": { "directory": "/srv/work" } }
                }
            }"#,
        )
        .unwrap();
        let mut content = defaults();
        content.merge_from(&user);
        let terminal = TerminalSettings::from_settings(&content);
        assert!(terminal.copy_on_select);
        assert!(terminal.shell_integration);
        assert_eq!(terminal.home_directory.as_deref(), Some("/srv/home"));
        assert_eq!(terminal.default_position, TerminalPosition::FullScreen);
    }
}
