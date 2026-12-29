//! The keybinding page `docs/keybindings.md`: rendered from the keymaps every profile loads, it
//! must match the checked-in file; and the checks behind it: every bongos command resolves under
//! all three profiles on both platforms, is a registered action that the command palette does not
//! hide, and is bound the same way on Linux and macOS under VS Code, bar the listed exceptions.

use std::collections::BTreeMap;
use std::path::PathBuf;

use gpui::{KeyBinding, Keymap, Keystroke, TestAppContext};
use settings::{BaseKeymap, KeybindSource, KeymapFile, KeymapFileLoadResult, Leader};

use super::keybinding_profile_tests::{
    EDITOR, PANE_TERMINAL, PROMPTS_EDITOR, REVIEW_INPUT, REVIEW_SUBMIT_DIALOG, TERMINAL,
    VIM_NORMAL, WORKSPACE, command_rows, context_of, first, is_panel_key, keys_of, load_profile,
    resolve, stack,
};
use super::tests::init_keymap_test;

/// Set this variable to rewrite the checked-in page from the keymaps.
const UPDATE_VARIABLE: &str = "BONGOS_UPDATE_KEYBINDINGS_PAGE";

/// The prompt editor in vim's normal mode, where the `space` leader of the prompts rows binds.
const PROMPTS_VIM_NORMAL: [&str; 3] = [
    "Workspace",
    "Pane",
    "Editor mode=full prompts vim_mode=normal vim_operator=none VimControl",
];

/// A waited editor, and in vim's normal mode.
const WAIT_EDITOR: [&str; 3] = ["Workspace", "Pane", "Editor mode=full wait_buffer"];
const WAIT_VIM_NORMAL: [&str; 3] = [
    "Workspace",
    "Pane",
    "Editor mode=full wait_buffer vim_mode=normal vim_operator=none VimControl",
];

/// The review note editor in vim's normal mode.
const REVIEW_INPUT_VIM_NORMAL: [&str; 5] = [
    "Workspace",
    "Pane",
    "ReviewDiff",
    "Editor mode=full",
    "Editor mode=auto_height ReviewInput vim_mode=normal vim_operator=none VimControl",
];

/// The summary editor of the submit dialog in vim's normal mode.
const REVIEW_SUBMIT_DIALOG_VIM_NORMAL: [&str; 4] = [
    "Workspace",
    "Modal",
    "ReviewSubmitDialog",
    "Editor mode=full vim_mode=normal vim_operator=none VimControl",
];

/// A freeform diagram canvas, where the align and distribute rows live.
const FREEFORM_CANVAS: [&str; 3] = ["Workspace", "Pane", "DiagramCanvas freeform"];

/// The same canvas with the context the Vim `space` leader row names; the canvas is no editor, so
/// the model has it carry `VimControl` itself.
const FREEFORM_CANVAS_VIM: [&str; 3] = ["Workspace", "Pane", "DiagramCanvas freeform VimControl"];

/// The contexts a derived row is resolved in: the plain stack, and the stack in vim's normal mode.
fn stacks_of(context: &str) -> Option<(&'static [&'static str], &'static [&'static str])> {
    match context {
        "Workspace" => Some((&WORKSPACE, &VIM_NORMAL)),
        "Editor" => Some((&EDITOR, &VIM_NORMAL)),
        "Editor && prompts" => Some((&PROMPTS_EDITOR, &PROMPTS_VIM_NORMAL)),
        "Editor && wait_buffer" => Some((&WAIT_EDITOR, &WAIT_VIM_NORMAL)),
        "DiagramCanvas && freeform" => Some((&FREEFORM_CANVAS, &FREEFORM_CANVAS_VIM)),
        "ReviewInput" => Some((&REVIEW_INPUT, &REVIEW_INPUT_VIM_NORMAL)),
        "ReviewSubmitDialog > Editor" => {
            Some((&REVIEW_SUBMIT_DIALOG, &REVIEW_SUBMIT_DIALOG_VIM_NORMAL))
        }
        _ => None,
    }
}

/// The VS Code keys the profile promises on both platforms: the key as spelled on Linux (a
/// leading `ctrl` reads as `cmd` on macOS), the contexts it resolves in and the command it runs.
const VSCODE_KEYS: &[(&str, &[&str], &str)] = &[
    ("ctrl-p", &WORKSPACE, "file_finder::Toggle"),
    ("ctrl-d", &EDITOR, "editor::SelectNext"),
    ("alt-up", &EDITOR, "editor::MoveLineUp"),
    ("alt-down", &EDITOR, "editor::MoveLineDown"),
    ("ctrl-/", &EDITOR, "editor::ToggleComments"),
];

/// Where the VS Code profile's Linux and macOS keys differ in command or in key, and why. Every
/// entry is checked in both directions, and the page lists them.
struct Exception {
    /// What the exception is about, as the page words it.
    what: &'static str,
    linux_key: &'static str,
    macos_key: &'static str,
    linux_action: &'static str,
    macos_action: &'static str,
    why: &'static str,
}

const EXCEPTIONS: &[Exception] = &[
    Exception {
        what: "Terminal: leave for the first editor pane",
        linux_key: "alt-1",
        macos_key: "cmd-1",
        linux_action: "workspace::ActivatePane",
        macos_action: "workspace::ActivatePane",
        why: "the Linux `Pane` context binds `alt-1` to its own item, so the terminal row \
              restores the way out; macOS already has `cmd-1`",
    },
    Exception {
        what: "Command palette: `ctrl-shift-p` / `cmd-shift-p`",
        linux_key: "ctrl-shift-p",
        macos_key: "cmd-shift-p",
        linux_action: "minibuffer::Open",
        macos_action: "command_palette::Toggle",
        why: "Linux and Windows open the minibuffer, which opens the same command palette and \
              also replaces a dialog that is open; macOS keeps the stock palette key",
    },
    Exception {
        what: "Terminal: `ctrl-k` / `cmd-k`",
        linux_key: "ctrl-k",
        macos_key: "cmd-k",
        linux_action: "terminal::SendKeystroke",
        macos_action: "terminal::Clear",
        why: "Linux terminals forward `ctrl-k` (readline's kill-line) to the shell instead of \
              holding the `ctrl-k b` leader; on macOS `cmd-k` clears the terminal, as it does in \
              VS Code, and `ctrl-k` is no chord prefix",
    },
];

/// A command bound outside the `ctrl-c` rows (in a profile's own keymap or the overrides files):
/// the page lists it and the render checks that every listed key resolves to it.
struct OtherKey {
    name: &'static str,
    /// The context the keys work in, as the page words it.
    context: &'static str,
    /// The contexts each profile (Emacs, Vim, VS Code) resolves the keys in.
    stacks: [&'static [&'static str]; 3],
    /// The keys per profile, Linux first.
    keys: [[&'static str; 2]; 3],
}

const SWITCHER_STACK: [&str; 5] = [
    "Workspace",
    "Minibuffer",
    "NavSwitcher",
    "Picker",
    "Editor mode=full",
];

const OTHER_KEYS: &[OtherKey] = &[
    OtherKey {
        name: "buffer_list::Open",
        context: "Workspace",
        stacks: [&WORKSPACE, &VIM_NORMAL, &WORKSPACE],
        keys: [
            ["ctrl-x ctrl-b", "ctrl-x ctrl-b"],
            ["space b l", "space b l"],
            ["ctrl-k ctrl-b", "cmd-k cmd-b"],
        ],
    },
    OtherKey {
        name: "buffer_list::OpenFromSwitcher",
        context: "NavSwitcher > Editor",
        stacks: [&SWITCHER_STACK, &SWITCHER_STACK, &SWITCHER_STACK],
        keys: [["ctrl-c ctrl-b", "ctrl-c ctrl-b"]; 3],
    },
    OtherKey {
        name: "project_search::Quick",
        context: "Workspace",
        stacks: [&WORKSPACE, &VIM_NORMAL, &WORKSPACE],
        keys: [
            ["alt-?", "alt-?"],
            ["space s p p", "space s p p"],
            ["ctrl-k ctrl-f", "cmd-k cmd-f"],
        ],
    },
    OtherKey {
        name: "project_search::QuickRegex",
        context: "Editor",
        stacks: [&EDITOR, &VIM_NORMAL, &EDITOR],
        keys: [
            ["alt-s p r", "alt-s p r"],
            ["space s p r", "space s p r"],
            ["ctrl-k ctrl-shift-r", "cmd-k cmd-shift-r"],
        ],
    },
    OtherKey {
        name: "project_search::QuickCaseSensitive",
        context: "Editor",
        stacks: [&EDITOR, &VIM_NORMAL, &EDITOR],
        keys: [
            ["alt-s p c", "alt-s p c"],
            ["space s p c", "space s p c"],
            ["ctrl-k ctrl-shift-c", "cmd-k cmd-shift-c"],
        ],
    },
    OtherKey {
        name: "project_search::QuickWholeWord",
        context: "Editor",
        stacks: [&EDITOR, &VIM_NORMAL, &EDITOR],
        keys: [
            ["alt-s p w", "alt-s p w"],
            ["space s p w", "space s p w"],
            ["ctrl-k ctrl-shift-w", "cmd-k cmd-shift-w"],
        ],
    },
    OtherKey {
        name: "project_search::QuickInclude",
        context: "Editor",
        stacks: [&EDITOR, &VIM_NORMAL, &EDITOR],
        keys: [
            ["alt-s p i", "alt-s p i"],
            ["space s p i", "space s p i"],
            ["ctrl-k ctrl-shift-i", "cmd-k cmd-shift-i"],
        ],
    },
    OtherKey {
        name: "project_search::QuickExclude",
        context: "Editor",
        stacks: [&EDITOR, &VIM_NORMAL, &EDITOR],
        keys: [
            ["alt-s p x", "alt-s p x"],
            ["space s p x", "space s p x"],
            ["ctrl-k ctrl-shift-x", "cmd-k cmd-shift-x"],
        ],
    },
];

/// The terminal contexts the exceptions are checked in.
const TERMINAL_STACKS: [&[&str]; 2] = [&TERMINAL, &PANE_TERMINAL];

/// The macOS spelling of a Linux key: a leading `ctrl` reads as `cmd`.
fn macos_spelling(key: &str) -> String {
    match key.strip_prefix("ctrl-") {
        Some(rest) => format!("cmd-{rest}"),
        None => key.to_string(),
    }
}

/// The leader of the VS Code profile.
fn vscode_leader(macos: bool) -> &'static str {
    if macos { "cmd-k b" } else { "ctrl-k b" }
}

/// One bongos command row of the Emacs keymap.
struct Row {
    context: String,
    action: Box<dyn gpui::Action>,
    /// The keys after `ctrl-c`.
    tail: String,
}

/// What a profile binds a row to, per platform (Linux first): the inputs that run the row's
/// command.
type Cells = [Vec<String>; 2];

fn load_text(json: &str, cx: &TestAppContext) -> Vec<KeyBinding> {
    cx.update(|cx| match KeymapFile::load(json, cx) {
        KeymapFileLoadResult::Success { mut key_bindings } => {
            for binding in &mut key_bindings {
                binding.set_meta(KeybindSource::Base.meta());
            }
            key_bindings
        }
        _ => panic!("the keymap text does not load"),
    })
}

fn asset_text(path: &str) -> String {
    util::asset_str::<settings::SettingsAssets>(path).to_string()
}

/// A copy of an Emacs keymap's text with a section of bindings added at its end.
fn with_section(source: &str, section: &str) -> String {
    let end = source.rfind(']').expect("the keymap is a JSON array");
    format!("{}{section},\n]", &source[..end])
}

/// The page and the problems found while rendering it.
struct Rendered {
    page: String,
    problems: Vec<String>,
}

fn input_resolves(keymap: &Keymap, input: &str, contexts: &[&str], row: &Row) -> bool {
    let keystrokes: Vec<Keystroke> = input
        .split(' ')
        .map(|key| Keystroke::parse(key).unwrap())
        .collect();
    let (bindings, pending) = keymap.bindings_for_input(&keystrokes, &stack(contexts));
    !pending
        && bindings
            .first()
            .is_some_and(|binding| binding.action().partial_eq(row.action.as_ref()))
}

/// Renders the page from an Emacs keymap's text on each platform (Linux first). Each profile
/// loads its parts, and the rows of `emacs_sources` are bound on top the way the loader binds
/// them: as they are under Emacs, behind the derived leaders under VS Code and Vim.
fn render_page(emacs_sources: [&str; 2], cx: &TestAppContext) -> Rendered {
    let mut problems = Vec::new();
    // (family, command name, context, tail) -> cells per profile (Emacs, Vim, VS Code).
    let mut table: BTreeMap<(String, String, String, String), [Cells; 3]> = BTreeMap::new();
    let mut platform_keymaps: Vec<[Keymap; 3]> = Vec::new();

    for (index, macos) in [false, true].into_iter().enumerate() {
        let source = emacs_sources[index];
        let platform = if macos { "macOS" } else { "Linux" };
        let rows: Vec<Row> = command_rows(load_text(source, cx))
            .into_iter()
            .map(|binding| Row {
                context: context_of(&binding),
                tail: keys_of(&binding)[1..].join(" "),
                action: binding.action().boxed_clone(),
            })
            .collect();
        assert!(!rows.is_empty(), "{platform}: no bongos command rows");

        let leader_rows = |leader| {
            load_text(
                &settings::leader_bindings(source, leader, macos).unwrap(),
                cx,
            )
        };
        let vscode_rows = leader_rows(Leader::VsCode);
        let mut vim_rows = vscode_rows.clone();
        vim_rows.extend(leader_rows(Leader::VimSpace));
        let mut emacs_bindings = load_profile(BaseKeymap::Emacs, false, macos, cx);
        emacs_bindings.extend(load_text(source, cx));
        let mut vscode_bindings = load_profile(BaseKeymap::VSCode, false, macos, cx);
        vscode_bindings.extend(vscode_rows);
        let mut vim_bindings = load_profile(BaseKeymap::Vim, true, macos, cx);
        vim_bindings.extend(vim_rows);
        let keymaps = [
            Keymap::new(emacs_bindings),
            Keymap::new(vim_bindings),
            Keymap::new(vscode_bindings),
        ];

        for row in &rows {
            let name = row.action.name();
            let Some((plain, vim)) = stacks_of(&row.context) else {
                problems.push(format!(
                    "{platform}: no context stack for `{}` rows ({name}): add one to `stacks_of`",
                    row.context
                ));
                continue;
            };
            let leader = vscode_leader(macos);
            let inputs: [Vec<(String, &[&str])>; 3] = [
                vec![(format!("ctrl-c {}", row.tail), plain)],
                vec![
                    (format!("{leader} {}", row.tail), plain),
                    (format!("space {}", row.tail), vim),
                ],
                vec![(format!("{leader} {}", row.tail), plain)],
            ];
            let family = name.split("::").next().unwrap_or(name).to_string();
            let cells = table
                .entry((
                    family,
                    name.to_string(),
                    row.context.clone(),
                    row.tail.clone(),
                ))
                .or_default();
            for (profile, (keymap, inputs)) in keymaps.iter().zip(inputs).enumerate() {
                for (input, contexts) in inputs {
                    if input_resolves(keymap, &input, contexts, row) {
                        cells[profile][index].push(input);
                    } else {
                        problems.push(format!(
                            "{platform}: `{input}` does not resolve to {name} in {contexts:?} \
                             under {}",
                            ["Emacs", "Vim", "VS Code"][profile]
                        ));
                    }
                }
            }
        }
        platform_keymaps.push(keymaps);
    }
    let mut other_rows = String::new();
    for other in OTHER_KEYS {
        let mut cells = Vec::new();
        for profile in 0..3 {
            let mut keys = Vec::new();
            for index in 0..2 {
                let input = other.keys[profile][index];
                let keystrokes: Vec<Keystroke> = input
                    .split(' ')
                    .map(|key| Keystroke::parse(key).unwrap())
                    .collect();
                let (bindings, pending) = platform_keymaps[index][profile]
                    .bindings_for_input(&keystrokes, &stack(other.stacks[profile]));
                if pending || bindings.first().map(|b| b.action().name()) != Some(other.name) {
                    problems.push(format!(
                        "`{input}` does not resolve to {} under {}",
                        other.name,
                        ["Emacs", "Vim", "VS Code"][profile]
                    ));
                }
                keys.push(format!("`{input}`"));
            }
            cells.push(keys.join(" / "));
        }
        other_rows.push_str(&format!(
            "| `{}` (in `{}`) | {} | {} | {} |\n",
            other.name, other.context, cells[0], cells[1], cells[2]
        ));
    }
    for ((_, name, _, tail), cells) in &table {
        for (profile, cells) in cells.iter().enumerate() {
            if cells[0].is_empty() != cells[1].is_empty() {
                problems.push(format!(
                    "{name} `{tail}` is bound on one platform only under {}",
                    ["Emacs", "Vim", "VS Code"][profile]
                ));
            }
        }
    }
    Rendered {
        page: page_text(&table, &other_rows, cx),
        problems,
    }
}

fn cell(cells: &Cells) -> String {
    let platform = |inputs: &Vec<String>| {
        if inputs.is_empty() {
            "none".to_string()
        } else {
            inputs
                .iter()
                .map(|input| format!("`{input}`"))
                .collect::<Vec<_>>()
                .join(", ")
        }
    };
    format!("{} / {}", platform(&cells[0]), platform(&cells[1]))
}

fn page_text(
    table: &BTreeMap<(String, String, String, String), [Cells; 3]>,
    other_rows: &str,
    cx: &TestAppContext,
) -> String {
    let mut page = String::new();
    page.push_str(
        "# Keybindings\n\n\
         <!-- Generated by the test `keybinding_page_tests` in `crates/bongos/src/zed`. Do not \
         edit by hand: run that test with BONGOS_UPDATE_KEYBINDINGS_PAGE=1 to rewrite this file. \
         -->\n\n\
         bongos has three keybinding profiles: Emacs, Vim and VS Code (the `base_keymap` \
         setting, or the keybindings picker). Every bongos command is bound under all three. \
         The commands are bound once, in the Emacs keymaps under `ctrl-c`; the Vim and VS Code \
         keys are derived from those rows when the keymap loads, so a command added to the Emacs \
         keymap gets its Vim and VS Code keys with no further work.\n\n\
         Each cell reads `Linux / macOS`. Every command is also in the command palette and in \
         `M-x` under every profile.\n",
    );
    let mut family = "";
    for ((fam, name, context, tail), cells) in table {
        if fam != family {
            page.push_str(&format!(
                "\n## {fam}\n\n| Command | Emacs | Vim | VS Code |\n| --- | --- | --- | --- |\n"
            ));
            family = fam;
        }
        let command = if context == "Workspace" {
            format!("`{name}` (`{tail}`)")
        } else {
            format!("`{name}` (`{tail}`, in `{context}`)")
        };
        page.push_str(&format!(
            "| {command} | {} | {} | {} |\n",
            cell(&cells[0]),
            cell(&cells[1]),
            cell(&cells[2])
        ));
    }
    page.push_str(&format!(
        "\n## Keys outside the `ctrl-c` rows\n\n\
         These commands have their own keys in each profile's keymap, not derived from the \
         Emacs rows.\n\n\
         | Command | Emacs | Vim | VS Code |\n| --- | --- | --- | --- |\n{other_rows}"
    ));
    page.push_str(&rules_text(cx));
    page
}

/// Contexts of the overrides files that hold a session's own keys, not a panel's.
const SESSION_CONTEXTS: &[&str] = &["Minibuffer", "QueryReplace"];

/// How the page lists a panel key: a key with no modifier as it is, and a capital letter (`S`,
/// which parses as `shift-s` and so is not an [`is_panel_key`]) as the capital; `None` for a
/// binding that is not a panel key.
fn panel_key_text(binding: &KeyBinding) -> Option<String> {
    if is_panel_key(binding) {
        return Some(keys_of(binding).join(" "));
    }
    let context = context_of(binding);
    let bare = !context.is_empty()
        && context.chars().all(|c| c.is_alphanumeric() || c == '_')
        && !["Editor", "Workspace", "Pane", "Terminal", "Markdown"].contains(&context.as_str());
    let [keystroke] = binding.keystrokes() else {
        return None;
    };
    let keystroke = keystroke.inner();
    let modifiers = &keystroke.modifiers;
    let lone_shift = modifiers.shift
        && !modifiers.control
        && !modifiers.alt
        && !modifiers.platform
        && !modifiers.function;
    let letter = keystroke.key.len() == 1 && keystroke.key.as_bytes()[0].is_ascii_lowercase();
    (bare && lone_shift && letter).then(|| keystroke.key.to_ascii_uppercase())
}

/// The panel keys of the specific overrides files, as `(context, key, command)`, sorted; the
/// Linux and macOS files must hold the same ones.
fn panel_keys(cx: &TestAppContext) -> Vec<(String, String, String)> {
    let load = |path: &str| {
        let mut keys: Vec<(String, String, String)> = cx
            .update(|cx| KeymapFile::load_asset(path, Some(KeybindSource::Base), cx).unwrap())
            .iter()
            .filter(|binding| !SESSION_CONTEXTS.contains(&context_of(binding).as_str()))
            .filter_map(|binding| {
                Some((
                    context_of(binding),
                    panel_key_text(binding)?,
                    binding.action().name().to_string(),
                ))
            })
            .collect();
        keys.sort();
        keys
    };
    let linux = load("keymaps/specific-overrides.json");
    assert_eq!(
        linux,
        load("keymaps/specific-overrides-macos.json"),
        "the panel keys of the two overrides files differ"
    );
    linux
}

fn rules_text(cx: &TestAppContext) -> String {
    let mut text = String::new();
    text.push_str(
        "\n## Profile rules\n\n\
         - **The leaders.** Emacs binds the commands under `C-c`. VS Code binds them under \
         `ctrl-k b` (`cmd-k b` on macOS), in the same contexts. Vim binds both of those and \
         also `space` in normal and visual mode (and in the prompt editor's normal mode for \
         the prompts commands).\n\
         - **The `space` delay.** Vim's own `space` moves the cursor right. Because `space w w` \
         and the other chords start with `space`, a lone `space` waits for the chord timeout \
         before it moves; type the chord or wait.\n\
         - **Prompt editor.** The chat prompt editor is a full editor. Under Vim it opens in \
         normal mode: `i` enters insert, `Escape` returns to normal, and `ctrl-k b ctrl-c` \
         (`space ctrl-c` in normal mode) sends. Under VS Code the default editing keys apply, \
         so `ctrl-c` copies, and `ctrl-k b ctrl-c` sends.\n\
         - **Terminals.** Under VS Code and Vim a terminal forwards keys to the shell: the \
         bongos leaders are not bound there, and `ctrl-c`, `ctrl-d`, `ctrl-w`, `ctrl-r` and \
         `escape` reach the shell. The one way out is `alt-1` (`cmd-1` on macOS), which \
         focuses the first editor pane. Chat terminals follow the same rule. Commands from a \
         terminal go through the command palette (`ctrl-shift-p`, `cmd-shift-p`).\n\
         - **The minibuffer key.** `ctrl-shift-p` (`C-S-p`) opens the minibuffer under Emacs, \
         Vim and VS Code on Linux and Windows, in the workspace and in a terminal; macOS keeps \
         `cmd-shift-p` for the command palette. `alt-x` and `:` open it too where they are \
         bound. A dialog open in the `modal` minibuffer style is replaced by the palette; a \
         prompt in the strip answers that a command used the minibuffer while in it.\n\
         - **Panel keys.** The single keys of the bongos panels live in the specific overrides \
         files (`assets/keymaps/specific-overrides.json` and `specific-overrides-macos.json`), \
         which every profile loads after its base keymap, so they work under every profile. A \
         panel key added later goes in those files, not in the Emacs keymap. They are:\n\n\
         | Panel context | Key | Command |\n| --- | --- | --- |\n",
    );
    for (context, key, action) in panel_keys(cx) {
        text.push_str(&format!("| `{context}` | `{key}` | `{action}` |\n"));
    }
    text.push_str(
        "\n- **Your `keymap.json`.** It loads last, so a binding of yours wins over every \
         profile at the same context depth.\n\
         - **Linux exceptions.** Under VS Code the Linux and macOS keymaps bind the same \
         commands, with `ctrl` read as `cmd`; these are the differences, because Linux \
         terminals and window managers reserve some chords:\n\n\
         | Where | Linux | macOS | Why |\n| --- | --- | --- | --- |\n",
    );
    for exception in EXCEPTIONS {
        text.push_str(&format!(
            "| {} | `{}` runs `{}` | `{}` runs `{}` | {} |\n",
            exception.what,
            exception.linux_key,
            exception.linux_action,
            exception.macos_key,
            exception.macos_action,
            exception.why
        ));
    }
    text
}

fn page_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../docs/keybindings.md")
}

fn emacs_sources() -> [String; 2] {
    [
        asset_text("keymaps/linux/emacs.json"),
        asset_text("keymaps/macos/emacs.json"),
    ]
}

fn render_current(cx: &TestAppContext) -> Rendered {
    let sources = emacs_sources();
    render_page([&sources[0], &sources[1]], cx)
}

/// The page rendered from the keymaps and the checked-in file, for the tests of other keymaps.
pub(super) fn rendered_and_checked_in(cx: &TestAppContext) -> (String, String) {
    let rendered = render_current(cx);
    assert!(rendered.problems.is_empty(), "{:#?}", rendered.problems);
    let checked_in = std::fs::read_to_string(page_path()).unwrap_or_default();
    (rendered.page, checked_in)
}

#[gpui::test]
async fn the_checked_in_page_matches_the_keymaps(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    let rendered = render_current(cx);
    assert!(rendered.problems.is_empty(), "{:#?}", rendered.problems);
    let path = page_path();
    if std::env::var_os(UPDATE_VARIABLE).is_some() {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, &rendered.page).unwrap();
        return;
    }
    let checked_in = std::fs::read_to_string(&path).unwrap_or_default();
    assert!(
        checked_in == rendered.page,
        "docs/keybindings.md is out of date with the keymaps: rerun this test with \
         {UPDATE_VARIABLE}=1 to rewrite it, then commit the file"
    );
}

/// The actions the project tree, outline, git and debugger panels had as docked panels: they are
/// gone.
const REMOVED_PANEL_ACTIONS: [&str; 6] = [
    "project_panel::ToggleFocus",
    "outline_panel::ToggleFocus",
    "git_panel::ToggleFocus",
    "debugger::ToggleFocus",
    "debug_panel::ToggleFocus",
    "debug_panel::Toggle",
];

/// No keymap a profile loads binds an action of the removed panel docks.
#[test]
fn no_keymap_binds_a_removed_panel_action() {
    let files = keymap_asset_files();
    assert!(files.len() >= 6, "found only {files:?}");
    for file in files {
        let text = asset_text(&file);
        for action in REMOVED_PANEL_ACTIONS {
            assert!(
                !text.contains(&format!("\"{action}\"")),
                "{file} still binds {action}"
            );
        }
    }
}

/// Every `.json` file under `assets/keymaps/`, as an asset path (`keymaps/...`), found on disk.
fn keymap_asset_files() -> Vec<String> {
    fn walk(dir: &std::path::Path, prefix: &str, files: &mut Vec<String>) {
        for entry in std::fs::read_dir(dir).expect("the keymaps directory is readable") {
            let entry = entry.unwrap();
            let name = format!("{prefix}/{}", entry.file_name().to_string_lossy());
            if entry.file_type().unwrap().is_dir() {
                walk(&entry.path(), &name, files);
            } else if name.ends_with(".json") {
                files.push(name);
            }
        }
    }
    let mut files = Vec::new();
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../assets/keymaps");
    walk(&root, "keymaps", &mut files);
    files.sort();
    files
}

/// The show commands of the project tree, outline and git panels are bound in every default keymap.
#[test]
fn the_show_commands_are_bound_in_every_default_keymap() {
    for file in [
        "keymaps/default-linux.json",
        "keymaps/default-macos.json",
        "keymaps/default-windows.json",
    ] {
        let text = asset_text(file);
        for action in [
            "project_tree::Show",
            "outline::ShowOutline",
            "git::ShowPanel",
            "debugger::Show",
        ] {
            assert!(
                text.contains(&format!(": \"{action}\"")),
                "{file} does not bind {action}"
            );
        }
    }
}

/// The checked-in binding page is the rendering of the current keymaps and names no removed action.
#[gpui::test]
async fn the_binding_page_is_current_and_names_no_removed_panel_action(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    let rendered = render_current(cx);
    assert!(rendered.problems.is_empty(), "{:#?}", rendered.problems);
    let checked_in = std::fs::read_to_string(page_path()).unwrap_or_default();
    assert_eq!(checked_in, rendered.page, "docs/keybindings.md is stale");
    for action in REMOVED_PANEL_ACTIONS {
        assert!(!checked_in.contains(action), "the page names {action}");
    }
}

#[gpui::test]
async fn every_command_resolves_under_all_three_profiles(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    let rendered = render_current(cx);
    assert!(rendered.problems.is_empty(), "{:#?}", rendered.problems);
}

// The release and clear-pause keys resolve in the Emacs, Vim and VS Code profiles on both
// platforms (the render reports a row that does not).
#[gpui::test]
async fn release_and_clear_pause_keys_reach_every_profile(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    let rendered = render_current(cx);
    assert!(rendered.problems.is_empty(), "{:#?}", rendered.problems);
    for (name, tail) in [("github::ReleaseTask", "l"), ("github::ClearPause", "p")] {
        let line = rendered
            .page
            .lines()
            .find(|line| line.starts_with(&format!("| `{name}`")))
            .unwrap_or_else(|| panic!("{name} is not on the page"));
        for expected in [
            format!("`ctrl-c f shift-g {tail}` / `ctrl-c f shift-g {tail}`"),
            format!("`ctrl-k b f shift-g {tail}`, `space f shift-g {tail}`"),
            format!("`cmd-k b f shift-g {tail}`, `space f shift-g {tail}`"),
            format!("`ctrl-k b f shift-g {tail}` / `cmd-k b f shift-g {tail}`"),
        ] {
            assert!(line.contains(&expected), "{expected} is not in {line}");
        }
    }
}

#[gpui::test]
async fn a_row_added_to_the_emacs_file_reaches_every_profile(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    let fixture = r#"{"context": "Workspace", "bindings": {"ctrl-c z z": "chat::New"}}"#;
    let sources = emacs_sources().map(|source| with_section(&source, fixture));
    let rendered = render_page([&sources[0], &sources[1]], cx);
    assert!(rendered.problems.is_empty(), "{:#?}", rendered.problems);
    let line = rendered
        .page
        .lines()
        .find(|line| line.contains("(`z z`)"))
        .expect("the fixture row is on the page");
    for expected in [
        "`ctrl-c z z` / `ctrl-c z z`",
        "`ctrl-k b z z`, `space z z` / `cmd-k b z z`, `space z z`",
        "`ctrl-k b z z` / `cmd-k b z z`",
    ] {
        assert!(line.contains(expected), "{expected} is not in {line}");
    }
}

#[gpui::test]
async fn every_command_is_registered_and_not_hidden_by_the_palette_filter(cx: &mut TestAppContext) {
    use settings::Settings as _;

    init_keymap_test(cx);
    cx.update(|cx| {
        command_palette::init(cx);
        bongos_work::WorkSettings::register(cx);
        bongos_chat::ChatsSettings::register(cx);
        bongos_prompts::PromptsSettings::register(cx);
        bongos_builder::TaskBuilderSettings::register(cx);
        bongos_linear::LinearSettings::register(cx);
        bongos_workflow::WorkflowsSettings::register(cx);
        bongos_work::init_palette(cx);
        bongos_chat::init_palette(cx);
        bongos_prompts::init_palette(cx);
        bongos_builder::init_palette(cx);
        bongos_linear::init_palette(cx);
        bongos_workflow_ui::init_palette(cx);
    });
    for (index, source) in emacs_sources().iter().enumerate() {
        let rows = command_rows(load_text(source, cx));
        assert!(!rows.is_empty());
        cx.update(|cx| {
            let registered = cx.all_action_names().to_vec();
            let filter = command_palette_hooks::CommandPaletteFilter::try_global(cx)
                .expect("the command palette filter is set");
            let until_enabled = bongos_workflow_ui::unattended_action_types();
            for row in &rows {
                let name = row.action().name();
                assert!(
                    registered.contains(&name),
                    "platform {index}: {name} is not a registered action"
                );
                // Actions of unattended runs stay hidden until that setting is on.
                if until_enabled.contains(&row.action().type_id()) {
                    continue;
                }
                assert!(
                    !filter.is_hidden(row.action()),
                    "platform {index}: {name} is hidden from the command palette"
                );
            }
        });
    }
}

#[gpui::test]
async fn vscode_binds_the_same_commands_on_both_platforms(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    let linux = Keymap::new(load_profile(BaseKeymap::VSCode, false, false, cx));
    let macos = Keymap::new(load_profile(BaseKeymap::VSCode, false, true, cx));

    for (key, contexts, action) in VSCODE_KEYS {
        assert_eq!(first(&linux, key, contexts), Some(*action), "Linux: {key}");
        assert_eq!(
            first(&macos, &macos_spelling(key), contexts),
            Some(*action),
            "macOS: {key}"
        );
    }

    // The derived rows: the same commands behind `ctrl-k b` and `cmd-k b`.
    let sources = emacs_sources();
    let linux_rows = command_rows(load_text(&sources[0], cx));
    let macos_rows = command_rows(load_text(&sources[1], cx));
    assert_eq!(linux_rows.len(), macos_rows.len());
    for row in &linux_rows {
        let tail = keys_of(row)[1..].join(" ");
        let (plain, _) = stacks_of(&context_of(row)).expect("a context stack");
        let on_linux = first(&linux, &format!("ctrl-k b {tail}"), plain);
        let on_macos = first(&macos, &format!("cmd-k b {tail}"), plain);
        assert_eq!(on_linux, Some(row.action().name()), "Linux: {tail}");
        assert_eq!(on_macos, on_linux, "macOS: {tail}");
    }

    // The listed exceptions are exactly as listed.
    for exception in EXCEPTIONS {
        for contexts in TERMINAL_STACKS {
            assert_eq!(
                resolve(&linux, exception.linux_key, contexts).0.first(),
                Some(&exception.linux_action),
                "Linux: {}",
                exception.what
            );
            assert_eq!(
                resolve(&macos, exception.macos_key, contexts).0.first(),
                Some(&exception.macos_action),
                "macOS: {}",
                exception.what
            );
        }
    }
}

#[gpui::test]
async fn no_emacs_keymap_names_a_chat_or_terminal_panel_context(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    for path in ["keymaps/linux/emacs.json", "keymaps/macos/emacs.json"] {
        let text = asset_text(path);
        for name in ["ChatPanel", "TerminalPanel"] {
            assert!(!text.contains(name), "{path} still names {name}");
        }
    }
}

#[gpui::test]
async fn no_bundled_keymap_names_a_removed_action_or_context(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    // The agent panel, inline assist, agent diff, threads sidebar and ACP logs are gone, so no
    // bundled keymap may bind their actions or name their contexts.
    const REMOVED: &[&str] = &[
        "inline_assistant::",
        "acp::",
        concat!("Agent", "Panel"),
        "AcpThread",
        "ThreadsSidebar",
        "ThreadsArchiveView",
        "ThreadSwitcher",
        "ThreadHistory",
        "AgentDiff",
        "AgentConfiguration",
        "AgentFeedbackMessageEditor",
        concat!("Inline", "Assistant"),
        "MessageEditor",
        "agent_diff",
    ];
    for path in [
        "keymaps/default-linux.json",
        "keymaps/default-macos.json",
        "keymaps/default-windows.json",
        "keymaps/vim.json",
        "keymaps/linux/emacs.json",
        "keymaps/macos/emacs.json",
        "keymaps/macos/emacs-command-meta.json",
    ] {
        let text = asset_text(path);
        for name in REMOVED {
            assert!(!text.contains(name), "{path} still names {name}");
        }
    }
}

/// The terminal commands under `ctrl-c t`: the keys after `ctrl-c` and the command each runs.
const TERMINAL_ROWS: [(&str, &str); 12] = [
    ("t t", "terminal::Open"),
    ("t w", "terminal::OpenInWorktree"),
    ("t d", "terminal::OpenInDirectory"),
    ("t ~", "terminal::OpenAtHome"),
    ("t o", "terminal::OutputToKillRingStdout"),
    ("t e", "terminal::OutputToKillRingStderr"),
    ("t b", "terminal::OutputToKillRingBoth"),
    ("t O", "terminal::OutputToScratchStdout"),
    ("t E", "terminal::OutputToScratchStderr"),
    ("t B", "terminal::OutputToScratchBoth"),
    ("t h", "terminal::History"),
    ("t k", "terminal::ClearCapturedOutput"),
];

#[gpui::test]
async fn every_terminal_row_resolves_under_every_profile_on_both_platforms(
    cx: &mut TestAppContext,
) {
    init_keymap_test(cx);
    for macos in [false, true] {
        let leader = vscode_leader(macos);
        for (base, vim_enabled) in [
            (BaseKeymap::Emacs, false),
            (BaseKeymap::VSCode, false),
            (BaseKeymap::Vim, true),
        ] {
            let mut bindings = load_profile(base, vim_enabled, macos, cx);
            bindings.extend(match base {
                BaseKeymap::Emacs => load_text(&emacs_sources()[usize::from(macos)], cx),
                _ => {
                    let source = &emacs_sources()[usize::from(macos)];
                    let mut rows = load_text(
                        &settings::leader_bindings(source, Leader::VsCode, macos).unwrap(),
                        cx,
                    );
                    if vim_enabled {
                        rows.extend(load_text(
                            &settings::leader_bindings(source, Leader::VimSpace, macos).unwrap(),
                            cx,
                        ));
                    }
                    rows
                }
            });
            let keymap = Keymap::new(bindings);
            for (tail, action) in TERMINAL_ROWS {
                let mut inputs = vec![match base {
                    BaseKeymap::Emacs => format!("ctrl-c {tail}"),
                    _ => format!("{leader} {tail}"),
                }];
                if vim_enabled {
                    inputs.push(format!("space {tail}"));
                }
                for input in inputs {
                    let contexts = if input.starts_with("space") {
                        &VIM_NORMAL[..]
                    } else {
                        &WORKSPACE[..]
                    };
                    let (names, pending) = resolve(&keymap, &input, contexts);
                    assert_eq!(
                        names.first(),
                        Some(&action),
                        "{base:?} macos={macos}: {input}"
                    );
                    assert!(!pending, "{base:?} macos={macos}: {input}");
                }
            }
        }
    }
}

#[gpui::test]
async fn no_terminal_row_is_in_a_terminal_context(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    for source in emacs_sources() {
        let mut found = 0;
        for binding in load_text(&source, cx) {
            let name = binding.action().name();
            if !settings::TERMINAL_COMMAND_ACTIONS.contains(&name) {
                continue;
            }
            found += 1;
            assert_eq!(context_of(&binding), "Workspace", "{name}");
            assert_eq!(keys_of(&binding)[..2], ["ctrl-c", "t"], "{name}");
        }
        assert_eq!(found, TERMINAL_ROWS.len());
    }
}

#[gpui::test]
async fn ctrl_c_in_a_terminal_pane_still_goes_to_the_shell(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    for macos in [false, true] {
        let mut bindings = load_profile(BaseKeymap::Emacs, false, macos, cx);
        bindings.extend(load_text(&emacs_sources()[usize::from(macos)], cx));
        let keymap = Keymap::new(bindings);
        // The workspace holds the `ctrl-c t` chords, so `ctrl-c` waits there but not in a terminal.
        assert!(resolve(&keymap, "ctrl-c", &WORKSPACE).1, "macos={macos}");
        for contexts in [&TERMINAL[..], &PANE_TERMINAL[..]] {
            let (names, pending) = resolve(&keymap, "ctrl-c", contexts);
            assert_eq!(
                names.first(),
                Some(&"terminal::SendKeystroke"),
                "macos={macos}: {contexts:?}"
            );
            assert!(!pending, "macos={macos}: {contexts:?}");
            let (names, _) = resolve(&keymap, "ctrl-c t", contexts);
            assert!(
                !names
                    .first()
                    .is_some_and(|name| settings::TERMINAL_COMMAND_ACTIONS.contains(name)),
                "macos={macos}: {names:?}"
            );
        }
    }
}

#[gpui::test]
async fn the_page_lists_every_terminal_row_and_no_derived_chord_collides(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    let rendered = render_current(cx);
    assert!(rendered.problems.is_empty(), "{:#?}", rendered.problems);
    for (_, action) in TERMINAL_ROWS {
        assert!(rendered.page.contains(&format!("`{action}`")), "{action}");
    }
    for (index, source) in emacs_sources().iter().enumerate() {
        for leader in [Leader::VsCode, Leader::VimSpace] {
            let derived = settings::leader_bindings(source, leader, index == 1).unwrap();
            let rows = load_text(&derived, cx);
            let mut seen = std::collections::BTreeSet::new();
            for binding in &rows {
                let chord = (context_of(binding), keys_of(binding));
                assert!(seen.insert(chord.clone()), "{leader:?}: {chord:?} twice");
            }
            // No chord is the start of another one in the same context.
            for (context, keys) in &seen {
                for (other_context, other) in &seen {
                    assert!(
                        context != other_context
                            || keys == other
                            || !other.starts_with(keys.as_slice()),
                        "{leader:?}: {keys:?} is a prefix of {other:?}"
                    );
                }
            }
        }
    }
}
