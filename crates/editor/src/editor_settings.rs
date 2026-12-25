use core::num;

use gpui::{App, Global};
use language::CursorShape;
use project::project_settings::DiagnosticSeverity;
use settings::{BaseKeymap, EmacsCursorStyle, RegisterSetting, RelativeLineNumbers, Settings};
pub use settings::{
    CodeLens, CompletionDetailAlignment, CompletionMenuItemKind, CurrentLineHighlight, DelayMs,
    DiffViewStyle, DisplayIn, DocumentColorsRenderMode, DoubleClickInMultibuffer,
    GoToDefinitionFallback, GoToDefinitionScrollStrategy, MinimapThumb, MinimapThumbBorder,
    MultiCursorModifier, ScrollBeyondLastLine, ScrollbarDiagnostics, SeedQuerySetting, ShowMinimap,
    SnippetSortOrder,
};
use std::time::Duration;
use ui::scrollbars::ShowScrollbar;

/// Imports from the VSCode settings at
/// https://code.visualstudio.com/docs/reference/default-settings
#[derive(Clone, RegisterSetting)]
pub struct EditorSettings {
    pub cursor_blink: bool,
    /// The shape the settings give: `emacs.cursor_style` when set to `emacs` or `modern`, else a
    /// block under the Emacs base keymap, else `cursor_shape`.
    pub cursor_shape: Option<CursorShape>,
    /// The shape `emacs.cursor_style` forces when the user set it to `emacs` (block) or `modern`
    /// (bar); `None` for `auto` or unset. It beats a mode's shape, such as vim's.
    pub explicit_cursor_style: Option<CursorShape>,
    /// Whether typing over a non-empty selection replaces it; false under the Emacs base keymap
    /// unless `emacs.delete_selection` is set.
    pub typing_replaces_selection: bool,
    /// Whether the kill ring is saved to the app database and restored at launch
    /// (`emacs.save_kill_ring`).
    pub save_kill_ring: bool,
    /// Whether terminal copies and pastes use the kill ring (`emacs.terminal_uses_kill_ring`).
    pub terminal_uses_kill_ring: bool,
    /// How long the Avy jump waits for another key (`emacs.avy_timeout`).
    pub avy_timeout: Duration,
    pub current_line_highlight: CurrentLineHighlight,
    pub selection_highlight: bool,
    pub rounded_selection: bool,
    pub lsp_highlight_debounce: DelayMs,
    pub hover_popover_enabled: bool,
    pub hover_popover_delay: DelayMs,
    pub hover_popover_sticky: bool,
    pub hover_popover_hiding_delay: DelayMs,
    pub toolbar: Toolbar,
    pub navigation_history: NavigationHistory,
    pub scrollbar: Scrollbar,
    pub minimap: Minimap,
    pub gutter: Gutter,
    pub scroll_beyond_last_line: ScrollBeyondLastLine,
    pub vertical_scroll_margin: f64,
    pub autoscroll_on_clicks: bool,
    pub horizontal_scroll_margin: f32,
    pub scroll_sensitivity: f32,
    pub mouse_wheel_zoom: bool,
    pub fast_scroll_sensitivity: f32,
    pub sticky_scroll: StickyScroll,
    pub relative_line_numbers: RelativeLineNumbers,
    pub seed_search_query_from_cursor: SeedQuerySetting,
    pub use_smartcase_search: bool,
    pub multi_cursor_modifier: MultiCursorModifier,
    pub redact_private_values: bool,
    pub expand_excerpt_lines: u32,
    pub excerpt_context_lines: u32,
    pub middle_click_paste: bool,
    pub double_click_in_multibuffer: DoubleClickInMultibuffer,
    pub search_wrap: bool,
    pub search: SearchSettings,
    pub auto_signature_help: bool,
    pub show_signature_help_after_edits: bool,
    pub go_to_definition_fallback: GoToDefinitionFallback,
    pub go_to_definition_scroll_strategy: GoToDefinitionScrollStrategy,
    pub snippet_sort_order: SnippetSortOrder,
    pub diagnostics_max_severity: Option<DiagnosticSeverity>,
    pub inline_code_actions: bool,
    pub drag_and_drop_selection: DragAndDropSelection,
    pub code_lens: CodeLens,
    pub lsp_document_colors: DocumentColorsRenderMode,
    pub lsp_document_links: bool,
    pub minimum_contrast_for_highlights: f32,
    pub completion_menu_scrollbar: ShowScrollbar,
    pub completion_detail_alignment: CompletionDetailAlignment,
    pub completion_menu_item_kind: CompletionMenuItemKind,
    pub diff_view_style: DiffViewStyle,
    pub minimum_split_diff_width: f32,
}
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct StickyScroll {
    pub enabled: bool,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct NavigationHistory {
    pub record_large_moves: bool,
    pub record_item_switches: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Toolbar {
    pub breadcrumbs: bool,
    pub quick_actions: bool,
    pub agent_review: bool,
    pub code_actions: bool,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct Scrollbar {
    pub show: ShowScrollbar,
    pub git_diff: bool,
    pub selected_text: bool,
    pub selected_symbol: bool,
    pub search_results: bool,
    pub diagnostics: ScrollbarDiagnostics,
    pub cursors: bool,
    pub axes: ScrollbarAxes,
}

#[derive(Copy, Clone, Debug, PartialEq)]
pub struct Minimap {
    pub show: ShowMinimap,
    pub display_in: DisplayIn,
    pub thumb: MinimapThumb,
    pub thumb_border: MinimapThumbBorder,
    pub current_line_highlight: Option<CurrentLineHighlight>,
    pub max_width_columns: num::NonZeroU32,
}

impl Minimap {
    pub fn minimap_enabled(&self) -> bool {
        self.show != ShowMinimap::Never
    }

    #[inline]
    pub fn on_active_editor(&self) -> bool {
        self.display_in == DisplayIn::ActiveEditor
    }

    pub fn with_show_override(self) -> Self {
        Self {
            show: ShowMinimap::Always,
            ..self
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct Gutter {
    pub min_line_number_digits: usize,
    pub line_numbers: bool,
    pub runnables: bool,
    pub breakpoints: bool,
    pub bookmarks: bool,
    pub folds: bool,
}

/// Forcefully enable or disable the scrollbar for each axis
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct ScrollbarAxes {
    /// When false, forcefully disables the horizontal scrollbar. Otherwise, obey other settings.
    ///
    /// Default: true
    pub horizontal: bool,

    /// When false, forcefully disables the vertical scrollbar. Otherwise, obey other settings.
    ///
    /// Default: true
    pub vertical: bool,
}

/// Whether to allow drag and drop text selection in buffer.
#[derive(Copy, Clone, Default, Debug, PartialEq, Eq)]
pub struct DragAndDropSelection {
    /// When true, enables drag and drop text selection in buffer.
    ///
    /// Default: true
    pub enabled: bool,

    /// The delay in milliseconds that must elapse before drag and drop is allowed. Otherwise, a new text selection is created.
    ///
    /// Default: 300
    pub delay: DelayMs,
}

/// Default options for buffer and project search items.
#[derive(Copy, Clone, Default, Debug, PartialEq, Eq)]
pub struct SearchSettings {
    /// Whether to show the project search button in the status bar.
    pub button: bool,
    /// Whether to only match on whole words.
    pub whole_word: bool,
    /// Whether to match case sensitively.
    pub case_sensitive: bool,
    /// Whether to include gitignored files in search results.
    pub include_ignored: bool,
    /// Whether to interpret the search query as a regular expression.
    pub regex: bool,
    /// Whether to center the cursor on each search match when navigating.
    pub center_on_match: bool,
}

/// The cursor shape the session toggle (`cursor: toggle style`) forces on every editor, or
/// `None` while the settings decide. It lives for the session and is never written to disk;
/// every editor observes it. A shape set on one editor with
/// `Editor::set_cursor_shape_override` beats it; it beats `emacs.cursor_style` and a mode's
/// shape.
#[derive(Default)]
pub struct CursorStyleOverride(pub Option<CursorShape>);

impl Global for CursorStyleOverride {}

impl CursorStyleOverride {
    /// The shape the toggle forces, if it has been used.
    pub fn get(cx: &App) -> Option<CursorShape> {
        cx.try_global::<Self>().and_then(|style| style.0)
    }

    /// Makes the shape the editors draw now (the previous toggle, else the settings) the other
    /// of block and bar.
    pub fn toggle(cx: &mut App) {
        let next = if effective_cursor_shape(None, None, cx) == CursorShape::Block {
            CursorShape::Bar
        } else {
            CursorShape::Block
        };
        Self::set(next, cx);
    }

    /// Forces `shape` on every editor that has no override of its own.
    pub fn set(shape: CursorShape, cx: &mut App) {
        cx.set_global(Self(Some(shape)));
    }
}

/// The shape an editor draws, highest first: its own override, the session toggle, an explicit
/// `emacs.cursor_style`, the shape of its current mode (such as a vim mode), then the settings.
pub(crate) fn effective_cursor_shape(
    own: Option<CursorShape>,
    mode: Option<CursorShape>,
    cx: &App,
) -> CursorShape {
    let settings = EditorSettings::get_global(cx);
    own.or_else(|| CursorStyleOverride::get(cx))
        .or(settings.explicit_cursor_style)
        .or(mode)
        .or(settings.cursor_shape)
        .unwrap_or_default()
}

impl Settings for EditorSettings {
    fn from_settings(content: &settings::SettingsContent) -> Self {
        let editor = content.editor.clone();
        let scrollbar = editor.scrollbar.unwrap();
        let minimap = editor.minimap.unwrap();
        let gutter = editor.gutter.unwrap();
        let axes = scrollbar.axes.unwrap();
        let toolbar = editor.toolbar.unwrap();
        let navigation_history = editor.navigation_history.unwrap();
        let search = editor.search.unwrap();
        let drag_and_drop_selection = editor.drag_and_drop_selection.unwrap();
        let sticky_scroll = editor.sticky_scroll.unwrap();
        let explicit_cursor_style =
            match content.emacs.as_ref().and_then(|emacs| emacs.cursor_style) {
                Some(EmacsCursorStyle::Emacs) => Some(CursorShape::Block),
                Some(EmacsCursorStyle::Modern) => Some(CursorShape::Bar),
                Some(EmacsCursorStyle::Auto) | None => None,
            };
        // Under the Emacs profile only explicit gotos are recorded, unless a modal keymap
        // (vim or helix) is on, whose jump list expects Zed's implicit pushes.
        let records_navigation_by_default = content.base_keymap.map(BaseKeymap::from)
            != Some(BaseKeymap::Emacs)
            || content.vim_mode.unwrap_or(false)
            || content.helix_mode.unwrap_or(false);
        Self {
            cursor_blink: editor.cursor_blink.unwrap(),
            cursor_shape: explicit_cursor_style.or_else(|| {
                if content.base_keymap.map(BaseKeymap::from) == Some(BaseKeymap::Emacs) {
                    Some(CursorShape::Block)
                } else {
                    editor.cursor_shape.map(Into::into)
                }
            }),
            explicit_cursor_style,
            typing_replaces_selection: content.base_keymap.map(BaseKeymap::from)
                != Some(BaseKeymap::Emacs)
                || content
                    .emacs
                    .as_ref()
                    .and_then(|emacs| emacs.delete_selection)
                    .unwrap_or(false),
            save_kill_ring: content
                .emacs
                .as_ref()
                .and_then(|emacs| emacs.save_kill_ring)
                .unwrap_or(true),
            terminal_uses_kill_ring: content
                .emacs
                .as_ref()
                .and_then(|emacs| emacs.terminal_uses_kill_ring)
                .unwrap_or(false),
            avy_timeout: Duration::from_millis(
                content
                    .emacs
                    .as_ref()
                    .and_then(|emacs| emacs.avy_timeout)
                    .map_or(500, |delay| delay.0),
            ),
            current_line_highlight: editor.current_line_highlight.unwrap(),
            selection_highlight: editor.selection_highlight.unwrap(),
            rounded_selection: editor.rounded_selection.unwrap(),
            lsp_highlight_debounce: editor.lsp_highlight_debounce.unwrap(),
            hover_popover_enabled: editor.hover_popover_enabled.unwrap(),
            hover_popover_delay: editor.hover_popover_delay.unwrap(),
            hover_popover_sticky: editor.hover_popover_sticky.unwrap(),
            hover_popover_hiding_delay: editor.hover_popover_hiding_delay.unwrap(),
            toolbar: Toolbar {
                breadcrumbs: toolbar.breadcrumbs.unwrap(),
                quick_actions: toolbar.quick_actions.unwrap(),
                agent_review: toolbar.agent_review.unwrap(),
                code_actions: toolbar.code_actions.unwrap(),
            },
            navigation_history: NavigationHistory {
                record_large_moves: navigation_history
                    .record_large_moves
                    .unwrap_or(records_navigation_by_default),
                record_item_switches: navigation_history
                    .record_item_switches
                    .unwrap_or(records_navigation_by_default),
            },
            scrollbar: Scrollbar {
                show: scrollbar.show.map(ui_scrollbar_settings_from_raw).unwrap(),
                git_diff: scrollbar.git_diff.unwrap()
                    && content
                        .git
                        .as_ref()
                        .unwrap()
                        .enabled
                        .unwrap()
                        .is_git_diff_enabled(),
                selected_text: scrollbar.selected_text.unwrap(),
                selected_symbol: scrollbar.selected_symbol.unwrap(),
                search_results: scrollbar.search_results.unwrap(),
                diagnostics: scrollbar.diagnostics.unwrap(),
                cursors: scrollbar.cursors.unwrap(),
                axes: ScrollbarAxes {
                    horizontal: axes.horizontal.unwrap(),
                    vertical: axes.vertical.unwrap(),
                },
            },
            minimap: Minimap {
                show: minimap.show.unwrap(),
                display_in: minimap.display_in.unwrap(),
                thumb: minimap.thumb.unwrap(),
                thumb_border: minimap.thumb_border.unwrap(),
                current_line_highlight: minimap.current_line_highlight,
                max_width_columns: minimap.max_width_columns.unwrap(),
            },
            gutter: Gutter {
                min_line_number_digits: gutter.min_line_number_digits.unwrap(),
                line_numbers: gutter.line_numbers.unwrap(),
                runnables: gutter.runnables.unwrap(),
                bookmarks: gutter.bookmarks.unwrap(),
                breakpoints: gutter.breakpoints.unwrap(),
                folds: gutter.folds.unwrap(),
            },
            scroll_beyond_last_line: editor.scroll_beyond_last_line.unwrap(),
            vertical_scroll_margin: editor.vertical_scroll_margin.unwrap() as f64,
            autoscroll_on_clicks: editor.autoscroll_on_clicks.unwrap(),
            horizontal_scroll_margin: editor.horizontal_scroll_margin.unwrap(),
            scroll_sensitivity: editor.scroll_sensitivity.unwrap(),
            mouse_wheel_zoom: editor.mouse_wheel_zoom.unwrap(),
            fast_scroll_sensitivity: editor.fast_scroll_sensitivity.unwrap(),
            sticky_scroll: StickyScroll {
                enabled: sticky_scroll.enabled.unwrap(),
            },
            relative_line_numbers: editor.relative_line_numbers.unwrap(),
            seed_search_query_from_cursor: editor.seed_search_query_from_cursor.unwrap(),
            use_smartcase_search: editor.use_smartcase_search.unwrap(),
            multi_cursor_modifier: editor.multi_cursor_modifier.unwrap(),
            redact_private_values: editor.redact_private_values.unwrap(),
            expand_excerpt_lines: editor.expand_excerpt_lines.unwrap(),
            excerpt_context_lines: editor.excerpt_context_lines.unwrap(),
            middle_click_paste: editor.middle_click_paste.unwrap(),
            double_click_in_multibuffer: editor.double_click_in_multibuffer.unwrap(),
            search_wrap: editor.search_wrap.unwrap(),
            search: SearchSettings {
                button: search.button.unwrap(),
                whole_word: search.whole_word.unwrap(),
                case_sensitive: search.case_sensitive.unwrap(),
                include_ignored: search.include_ignored.unwrap(),
                regex: search.regex.unwrap(),
                center_on_match: search.center_on_match.unwrap(),
            },
            auto_signature_help: editor.auto_signature_help.unwrap(),
            show_signature_help_after_edits: editor.show_signature_help_after_edits.unwrap(),
            go_to_definition_fallback: editor.go_to_definition_fallback.unwrap(),
            go_to_definition_scroll_strategy: editor.go_to_definition_scroll_strategy.unwrap(),
            snippet_sort_order: editor.snippet_sort_order.unwrap(),
            diagnostics_max_severity: editor.diagnostics_max_severity.map(Into::into),
            inline_code_actions: editor.inline_code_actions.unwrap(),
            drag_and_drop_selection: DragAndDropSelection {
                enabled: drag_and_drop_selection.enabled.unwrap(),
                delay: drag_and_drop_selection.delay.unwrap(),
            },
            code_lens: editor.code_lens.unwrap(),
            lsp_document_colors: editor.lsp_document_colors.unwrap(),
            lsp_document_links: editor.lsp_document_links.unwrap(),
            minimum_contrast_for_highlights: editor.minimum_contrast_for_highlights.unwrap().0,
            completion_menu_scrollbar: editor
                .completion_menu_scrollbar
                .map(ui_scrollbar_settings_from_raw)
                .unwrap(),
            completion_detail_alignment: editor.completion_detail_alignment.unwrap(),
            completion_menu_item_kind: editor.completion_menu_item_kind.unwrap(),
            diff_view_style: editor.diff_view_style.unwrap(),
            minimum_split_diff_width: editor.minimum_split_diff_width.unwrap(),
        }
    }
}

#[derive(Default)]
pub struct EditorSettingsScrollbarProxy;

impl ui::scrollbars::ScrollbarVisibility for EditorSettingsScrollbarProxy {
    fn visibility(&self, cx: &App) -> ShowScrollbar {
        EditorSettings::get_global(cx).scrollbar.show
    }
}

pub fn ui_scrollbar_settings_from_raw(
    value: settings::ShowScrollbar,
) -> ui::scrollbars::ShowScrollbar {
    match value {
        settings::ShowScrollbar::Auto => ShowScrollbar::Auto,
        settings::ShowScrollbar::System => ShowScrollbar::System,
        settings::ShowScrollbar::Always => ShowScrollbar::Always,
        settings::ShowScrollbar::Never => ShowScrollbar::Never,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{BorrowAppContext as _, TestAppContext};
    use settings::SettingsStore;

    fn init_settings(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let store = SettingsStore::test(cx);
            cx.set_global(store);
        });
    }

    #[gpui::test]
    fn test_avy_timeout_defaults_to_500_ms(cx: &mut TestAppContext) {
        init_settings(cx);
        cx.update(|cx| {
            assert_eq!(
                EditorSettings::get_global(cx).avy_timeout,
                Duration::from_millis(500)
            );
        });
    }

    #[gpui::test]
    fn test_avy_timeout_reads_the_user_value(cx: &mut TestAppContext) {
        init_settings(cx);
        cx.update(|cx| {
            cx.update_global::<SettingsStore, _>(|store, cx| {
                store.update_user_settings(cx, |content| {
                    content.emacs.get_or_insert_default().avy_timeout =
                        Some(settings::DelayMs(250));
                })
            });
            assert_eq!(
                EditorSettings::get_global(cx).avy_timeout,
                Duration::from_millis(250)
            );
        });
    }

    fn load_user_text(cx: &mut TestAppContext, text: &str) {
        init_settings(cx);
        let default_toolbar = cx.update(|cx| EditorSettings::get_global(cx).toolbar.clone());
        cx.update(|cx| {
            let result =
                cx.update_global::<SettingsStore, _>(|store, cx| store.set_user_settings(text, cx));
            assert_eq!(result.parse_status, settings::ParseStatus::Success);
            assert_eq!(
                result.migration_status,
                settings::MigrationStatus::NotNeeded
            );
            assert_eq!(EditorSettings::get_global(cx).toolbar, default_toolbar);
        });
    }

    #[gpui::test]
    fn test_removed_selections_menu_false_still_loads(cx: &mut TestAppContext) {
        load_user_text(cx, r#"{ "toolbar": { "selections_menu": false } }"#);
    }

    #[gpui::test]
    fn test_removed_selections_menu_true_still_loads(cx: &mut TestAppContext) {
        load_user_text(cx, r#"{ "toolbar": { "selections_menu": true } }"#);
    }
}
