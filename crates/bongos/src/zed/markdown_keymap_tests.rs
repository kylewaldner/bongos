//! The keys of the markdown editor: the five `C-c M` chords under Emacs, their leader forms under
//! Vim and VS Code, `tab` on a table row and what keeps it elsewhere, the commands in the command
//! palette, and a new markdown buffer opening in the live view.

use std::sync::Arc;

use gpui::{Keymap, TestAppContext, VisualTestContext};
use language::{Buffer, Language, LanguageConfig, LanguageMatcher};
use settings::BaseKeymap;

use super::keybinding_profile_tests::{VIM_NORMAL, first, load_profile, resolve};
use super::tests::init_keymap_test;

/// The five chords of the Emacs profile and the command each one runs.
const MARKDOWN_KEYS: &[(&str, &str)] = &[
    ("ctrl-c M v", "markdown::ToggleLiveView"),
    ("ctrl-c M i", "markdown::InsertBlock"),
    ("ctrl-c M p", "markdown::MoveBlockUp"),
    ("ctrl-c M n", "markdown::MoveBlockDown"),
    ("ctrl-c M x", "markdown::ToggleCheckbox"),
];

/// A markdown editor, with the key contexts the addon adds.
const MARKDOWN_EDITOR: [&str; 3] = ["Workspace", "Pane", "Editor mode=full markdown_mode"];

/// The profiles `tab` is checked under: the base keymap and whether vim mode is on.
const PROFILES: [(BaseKeymap, bool); 3] = [
    (BaseKeymap::Emacs, false),
    (BaseKeymap::VSCode, false),
    (BaseKeymap::Vim, true),
];

/// The editor contexts of a profile with the extra key contexts of a state, in insert mode under
/// Vim.
fn editor_in(base: BaseKeymap, extra: &str) -> [String; 3] {
    let vim = if base == BaseKeymap::Vim {
        " vim_mode=insert"
    } else {
        ""
    };
    [
        "Workspace".to_string(),
        "Pane".to_string(),
        format!("Editor mode=full markdown_mode{vim} {extra}"),
    ]
}

fn first_in(keymap: &Keymap, input: &str, contexts: &[String]) -> Option<&'static str> {
    let contexts: Vec<&str> = contexts.iter().map(String::as_str).collect();
    first(keymap, input, &contexts)
}

#[gpui::test]
async fn emacs_binds_the_five_markdown_chords_on_both_platforms(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    for macos in [false, true] {
        let keymap = Keymap::new(load_profile(BaseKeymap::Emacs, false, macos, cx));
        for (input, action) in MARKDOWN_KEYS {
            let (names, pending) = resolve(&keymap, input, &MARKDOWN_EDITOR);
            assert_eq!(names.first(), Some(action), "macos={macos}: {input}");
            assert!(!pending, "macos={macos}: {input}");
        }
        // Nothing is bound on the prefix itself: it waits for the next key.
        let (names, pending) = resolve(&keymap, "ctrl-c M", &MARKDOWN_EDITOR);
        assert!(names.is_empty() && pending, "macos={macos}");
    }
}

#[gpui::test]
async fn vim_and_vscode_reach_the_chords_through_their_leaders(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    for macos in [false, true] {
        let vscode_leader = if macos { "cmd-k b" } else { "ctrl-k b" };
        let vscode = Keymap::new(load_profile(BaseKeymap::VSCode, false, macos, cx));
        let vim = Keymap::new(load_profile(BaseKeymap::Vim, true, macos, cx));
        let visual = [
            "Workspace",
            "Pane",
            "Editor mode=full vim_mode=visual vim_operator=none VimControl",
        ];
        for (input, action) in MARKDOWN_KEYS {
            let tail = input.strip_prefix("ctrl-c").unwrap();
            let label = format!("macos={macos}: {input}");

            // VS Code: the leader form, as the first and only match.
            let derived = format!("{vscode_leader}{tail}");
            let (names, pending) = resolve(&vscode, &derived, &MARKDOWN_EDITOR);
            assert_eq!(names, [*action], "{label}: {derived}");
            assert!(!pending, "{label}: {derived}");

            // Vim: the leader form in normal and visual mode, and the VS Code form besides.
            let space = format!("space{tail}");
            for contexts in [&VIM_NORMAL, &visual] {
                let (names, pending) = resolve(&vim, &space, contexts);
                assert_eq!(names.first(), Some(action), "{label}: {space}");
                assert!(!pending, "{label}: {space}");
            }
            assert_eq!(
                first(&vim, &derived, &MARKDOWN_EDITOR),
                Some(*action),
                "{label}: {derived} under vim"
            );
            // The PRD's own `C-c M` is an Emacs chord only.
            assert_eq!(first(&vim, input, &MARKDOWN_EDITOR), None, "{label}");
            assert_eq!(first(&vscode, input, &MARKDOWN_EDITOR), None, "{label}");
        }
    }
}

#[gpui::test]
async fn tab_moves_between_cells_only_on_a_table_row_and_yields_to_snippets(
    cx: &mut TestAppContext,
) {
    init_keymap_test(cx);
    for macos in [false, true] {
        for (base, vim) in PROFILES {
            let keymap = Keymap::new(load_profile(base, vim, macos, cx));
            let label = format!("macos={macos} {base:?}");
            let next = Some("markdown::NextTableCell");
            let previous = Some("markdown::PreviousTableCell");

            // On a table row, `tab` and `shift-tab` move between cells.
            let table = editor_in(base, "markdown_table");
            assert_eq!(first_in(&keymap, "tab", &table), next, "{label}");
            assert_eq!(first_in(&keymap, "shift-tab", &table), previous, "{label}");

            // Off a table row, and in an editor that is not markdown at all, they do not.
            let plain = editor_in(base, "");
            assert_ne!(first_in(&keymap, "tab", &plain), next, "{label}: off a row");
            assert_ne!(
                first_in(&keymap, "shift-tab", &plain),
                previous,
                "{label}: off a row"
            );
            let other = [
                "Workspace".to_string(),
                "Pane".to_string(),
                "Editor mode=full".to_string(),
            ];
            assert_ne!(
                first_in(&keymap, "tab", &other),
                next,
                "{label}: not markdown"
            );

            // A snippet tabstop keeps `tab`, as in code, even on a table row.
            let snippet = editor_in(base, "markdown_table in_snippet has_next_tabstop");
            assert_eq!(
                first_in(&keymap, "tab", &snippet),
                Some("editor::NextSnippetTabstop"),
                "{label}: in a snippet"
            );
            let snippet_back = editor_in(base, "markdown_table in_snippet has_previous_tabstop");
            assert_eq!(
                first_in(&keymap, "shift-tab", &snippet_back),
                Some("editor::PreviousSnippetTabstop"),
                "{label}: in a snippet"
            );

            // So do a completion menu and a shown edit prediction.
            let completions = editor_in(base, "markdown_table showing_completions");
            assert_eq!(
                first_in(&keymap, "tab", &completions),
                Some("editor::ComposeCompletion"),
                "{label}: completions"
            );
            let prediction = editor_in(
                base,
                "markdown_table edit_prediction edit_prediction_mode=eager",
            );
            assert_eq!(
                first_in(&keymap, "tab", &prediction),
                Some("editor::AcceptEditPrediction"),
                "{label}: edit prediction"
            );
        }
    }
}

#[gpui::test]
async fn the_binding_page_is_current_and_lists_the_markdown_chords(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    let (rendered, checked_in) = super::keybinding_page_tests::rendered_and_checked_in(cx);
    assert!(
        rendered == checked_in,
        "docs/keybindings.md is out of date with the keymaps: rerun the keybindings page test \
         with BONGOS_UPDATE_KEYBINDINGS_PAGE=1 to rewrite it, then commit the file"
    );
    // The page spells the capital as `shift-m`.
    for (input, action) in MARKDOWN_KEYS {
        let letter = input.strip_prefix("ctrl-c M ").unwrap();
        let row = checked_in
            .lines()
            .find(|line| line.starts_with(&format!("| `{action}`")))
            .unwrap_or_else(|| panic!("the page has no row for {action}"));
        for chord in [
            format!("`ctrl-c shift-m {letter}`"),
            format!("`ctrl-k b shift-m {letter}`"),
            format!("`cmd-k b shift-m {letter}`"),
            format!("`space shift-m {letter}`"),
        ] {
            assert!(row.contains(&chord), "{chord} is not in {row}");
        }
    }
}

#[gpui::test]
async fn the_commands_show_in_the_palette_with_their_bindings(cx: &mut TestAppContext) {
    use gpui::Action as _;

    init_keymap_test(cx);
    cx.update(|cx| command_palette_hooks::init(cx));
    let actions = cx.update(|_| {
        [
            bongos_markdown::markdown::ToggleLiveView::name_for_type(),
            bongos_markdown::markdown::InsertBlock::name_for_type(),
            bongos_markdown::markdown::MoveBlockUp::name_for_type(),
            bongos_markdown::markdown::MoveBlockDown::name_for_type(),
            bongos_markdown::markdown::ToggleCheckbox::name_for_type(),
            bongos_markdown::markdown::NextTableCell::name_for_type(),
            bongos_markdown::markdown::PreviousTableCell::name_for_type(),
        ]
    });
    assert_eq!(actions.len(), bongos_markdown::action_types().len());
    for macos in [false, true] {
        let keymap = Keymap::new(load_profile(BaseKeymap::Emacs, false, macos, cx));
        cx.update(|cx| {
            let filter = command_palette_hooks::CommandPaletteFilter::try_global(cx)
                .expect("the command palette filter is set");
            for name in actions {
                let action = cx.build_action(name, None).expect("a registered action");
                assert!(
                    !filter.is_hidden(action.as_ref()),
                    "macos={macos}: {name} is hidden from the command palette"
                );
                assert!(
                    keymap.bindings_for_action(action.as_ref()).next().is_some(),
                    "macos={macos}: {name} has no binding to show"
                );
            }
        });
    }
}

fn markdown_language() -> Arc<Language> {
    Arc::new(Language::new(
        LanguageConfig {
            name: "Markdown".into(),
            matcher: LanguageMatcher {
                path_suffixes: vec!["md".to_string()],
                ..Default::default()
            },
            ..Default::default()
        },
        None,
    ))
}

#[gpui::test]
async fn a_new_markdown_buffer_opens_live(cx: &mut TestAppContext) {
    use bongos_markdown::{Mode, is_attached, mode_for_buffer};
    use gpui::AppContext as _;

    init_keymap_test(cx);
    cx.update(|cx| {
        editor::init(cx);
        command_palette_hooks::init(cx);
        bongos_prompts::init(cx);
        bongos_markdown::init(cx);
    });
    let buffer = cx.new(|cx| {
        let mut buffer = Buffer::local("# Title\n\nSome **bold** text.\n", cx);
        buffer.set_language(Some(markdown_language()), cx);
        buffer
    });
    let (editor, cx): (_, &mut VisualTestContext) =
        cx.add_window_view(|window, cx| editor::Editor::for_buffer(buffer, None, window, cx));
    cx.run_until_parked();
    editor.read_with(cx, |editor, cx| {
        assert!(is_attached(editor));
        assert!(
            editor.text_style_refinement().is_some(),
            "the live typography is on"
        );
        assert!(!editor.show_gutter());
        assert_eq!(
            editor
                .buffer()
                .read(cx)
                .as_singleton()
                .and_then(|buffer| mode_for_buffer(&buffer, cx)),
            Some(Mode::Live)
        );
    });
}
