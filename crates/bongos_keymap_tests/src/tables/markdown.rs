//! The keys of the markdown editor: the five `C-c M` chords under Emacs, their leader forms under
//! Vim and VS Code, and `tab` on a table row and what keeps it elsewhere.

use gpui::TestAppContext;
use settings::{BaseKeymap, MetaModifier};

use crate::harness::{self, Expect, Load, Platform, Row};

const fn profile(base: BaseKeymap, vim: bool, platform: Platform) -> Load {
    Load::Profile {
        base,
        vim,
        platform,
        meta: MetaModifier::Alt,
    }
}

/// The five chords of the Emacs profile and the command each one runs, with the VS Code leader
/// form on Linux and on macOS and the Vim leader form.
const MARKDOWN_KEYS: &[(&str, &str, &str, &str, &str)] = &[
    (
        "ctrl-c M v",
        "ctrl-k b M v",
        "cmd-k b M v",
        "space M v",
        "markdown::ToggleLiveView",
    ),
    (
        "ctrl-c M i",
        "ctrl-k b M i",
        "cmd-k b M i",
        "space M i",
        "markdown::InsertBlock",
    ),
    (
        "ctrl-c M p",
        "ctrl-k b M p",
        "cmd-k b M p",
        "space M p",
        "markdown::MoveBlockUp",
    ),
    (
        "ctrl-c M n",
        "ctrl-k b M n",
        "cmd-k b M n",
        "space M n",
        "markdown::MoveBlockDown",
    ),
    (
        "ctrl-c M x",
        "ctrl-k b M x",
        "cmd-k b M x",
        "space M x",
        "markdown::ToggleCheckbox",
    ),
];

/// A markdown editor, with the key contexts the addon adds.
const MARKDOWN_EDITOR: &[&str] = &["Workspace", "Pane", "Editor mode=full markdown_mode"];

const VIM_NORMAL: &[&str] = &[
    "Workspace",
    "Pane",
    "Editor mode=full vim_mode=normal vim_operator=none VimControl",
];
const VIM_VISUAL: &[&str] = &[
    "Workspace",
    "Pane",
    "Editor mode=full vim_mode=visual vim_operator=none VimControl",
];

/// The profiles `tab` is checked under: the base keymap and whether vim mode is on.
const PROFILES: [(BaseKeymap, bool); 3] = [
    (BaseKeymap::Emacs, false),
    (BaseKeymap::VSCode, false),
    (BaseKeymap::Vim, true),
];

/// The editor contexts of a profile with the extra key contexts of a state; Vim is in insert mode.
struct Editors {
    table: &'static [&'static str],
    plain: &'static [&'static str],
    snippet: &'static [&'static str],
    snippet_back: &'static [&'static str],
    completions: &'static [&'static str],
    prediction: &'static [&'static str],
}

const NOT_VIM: Editors = Editors {
    table: &[
        "Workspace",
        "Pane",
        "Editor mode=full markdown_mode markdown_table",
    ],
    plain: &["Workspace", "Pane", "Editor mode=full markdown_mode"],
    snippet: &[
        "Workspace",
        "Pane",
        "Editor mode=full markdown_mode markdown_table in_snippet has_next_tabstop",
    ],
    snippet_back: &[
        "Workspace",
        "Pane",
        "Editor mode=full markdown_mode markdown_table in_snippet has_previous_tabstop",
    ],
    completions: &[
        "Workspace",
        "Pane",
        "Editor mode=full markdown_mode markdown_table showing_completions",
    ],
    prediction: &[
        "Workspace",
        "Pane",
        "Editor mode=full markdown_mode markdown_table edit_prediction edit_prediction_mode=eager",
    ],
};

const VIM: Editors = Editors {
    table: &[
        "Workspace",
        "Pane",
        "Editor mode=full markdown_mode vim_mode=insert markdown_table",
    ],
    plain: &[
        "Workspace",
        "Pane",
        "Editor mode=full markdown_mode vim_mode=insert",
    ],
    snippet: &[
        "Workspace",
        "Pane",
        "Editor mode=full markdown_mode vim_mode=insert markdown_table in_snippet has_next_tabstop",
    ],
    snippet_back: &[
        "Workspace",
        "Pane",
        "Editor mode=full markdown_mode vim_mode=insert markdown_table in_snippet has_previous_tabstop",
    ],
    completions: &[
        "Workspace",
        "Pane",
        "Editor mode=full markdown_mode vim_mode=insert markdown_table showing_completions",
    ],
    prediction: &[
        "Workspace",
        "Pane",
        "Editor mode=full markdown_mode vim_mode=insert markdown_table edit_prediction edit_prediction_mode=eager",
    ],
};

const NEXT: &[&str] = &["markdown::NextTableCell"];
const PREVIOUS: &[&str] = &["markdown::PreviousTableCell"];

/// An editor that is not markdown at all.
const OTHER: &[&str] = &["Workspace", "Pane", "Editor mode=full"];

fn rows() -> Vec<Row> {
    let mut rows = Vec::new();
    let mut add = |load, contexts, keys, expect| {
        rows.push(Row {
            load,
            contexts,
            keys,
            expect,
        });
    };
    let emacs = profile(BaseKeymap::Emacs, false, Platform::Both);
    let vscode_linux = profile(BaseKeymap::VSCode, false, Platform::Linux);
    let vscode_macos = profile(BaseKeymap::VSCode, false, Platform::MacOs);
    let vim = profile(BaseKeymap::Vim, true, Platform::Both);
    let vim_linux = profile(BaseKeymap::Vim, true, Platform::Linux);
    let vim_macos = profile(BaseKeymap::Vim, true, Platform::MacOs);

    // Emacs binds the five chords on both platforms; nothing is bound on the prefix itself.
    for &(keys, _, _, _, action) in MARKDOWN_KEYS {
        add(emacs, MARKDOWN_EDITOR, keys, Expect::First(action));
    }
    add(emacs, MARKDOWN_EDITOR, "ctrl-c M", Expect::PendingAlone);

    // Every markdown command has a binding to show in the command palette.
    for (action, keys) in [
        ("markdown::ToggleLiveView", "ctrl-c M v"),
        ("markdown::InsertBlock", "ctrl-c M i"),
        ("markdown::MoveBlockUp", "ctrl-c M p"),
        ("markdown::MoveBlockDown", "ctrl-c M n"),
        ("markdown::ToggleCheckbox", "ctrl-c M x"),
        (NEXT[0], "tab"),
        (PREVIOUS[0], "shift-tab"),
    ] {
        add(
            emacs,
            MARKDOWN_EDITOR,
            keys,
            Expect::KeyFor { action, keys },
        );
    }

    // Vim and VS Code reach the chords through their leaders.
    for &(keys, linux, macos, space, action) in MARKDOWN_KEYS {
        // VS Code: the leader form, as the first and only match.
        add(vscode_linux, MARKDOWN_EDITOR, linux, Expect::Only(action));
        add(vscode_macos, MARKDOWN_EDITOR, macos, Expect::Only(action));
        // Vim: the leader form in normal and visual mode, and the VS Code form besides.
        for contexts in [VIM_NORMAL, VIM_VISUAL] {
            add(vim, contexts, space, Expect::First(action));
        }
        add(vim_linux, MARKDOWN_EDITOR, linux, Expect::First(action));
        add(vim_macos, MARKDOWN_EDITOR, macos, Expect::First(action));
        // The PRD's own `C-c M` is an Emacs chord only.
        add(vim, MARKDOWN_EDITOR, keys, Expect::Unbound);
        add(
            profile(BaseKeymap::VSCode, false, Platform::Both),
            MARKDOWN_EDITOR,
            keys,
            Expect::Unbound,
        );
    }

    // `tab` moves between cells only on a table row and yields to snippets.
    for (base, vim_on) in PROFILES {
        let load = profile(base, vim_on, Platform::Both);
        let editors = if vim_on { &VIM } else { &NOT_VIM };
        // On a table row, `tab` and `shift-tab` move between cells.
        add(load, editors.table, "tab", Expect::First(NEXT[0]));
        add(load, editors.table, "shift-tab", Expect::First(PREVIOUS[0]));
        // Off a table row, and in an editor that is not markdown at all, they do not.
        add(load, editors.plain, "tab", Expect::NotFirst(NEXT));
        add(load, editors.plain, "shift-tab", Expect::NotFirst(PREVIOUS));
        add(load, OTHER, "tab", Expect::NotFirst(NEXT));
        // A snippet tabstop keeps `tab`, as in code, even on a table row.
        add(
            load,
            editors.snippet,
            "tab",
            Expect::First("editor::NextSnippetTabstop"),
        );
        add(
            load,
            editors.snippet_back,
            "shift-tab",
            Expect::First("editor::PreviousSnippetTabstop"),
        );
        // So do a completion menu and a shown edit prediction.
        add(
            load,
            editors.completions,
            "tab",
            Expect::First("editor::ComposeCompletion"),
        );
        add(
            load,
            editors.prediction,
            "tab",
            Expect::First("editor::AcceptEditPrediction"),
        );
    }
    rows
}

#[gpui::test]
fn the_markdown_keys_hold(cx: &mut TestAppContext) {
    harness::init(cx);
    let rows = rows();
    harness::check(cx, "markdown_keymap_tests", &rows);
    harness::check_census(cx, "markdown_keymap_tests", &rows);
}
