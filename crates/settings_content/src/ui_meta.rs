//! Keywords that describe how a setting shows up in the settings editor.
//!
//! They are written next to a field as schema extensions, the same way other
//! schema extensions are, for example `#[schemars(extend("x-kind" = "folder"))]`.

/// Section title of a setting. Default: the top-level key, humanized.
pub const X_SECTION: &str = "x-section";
/// Row label of a setting. Default: the last key of the setting path, humanized.
pub const X_LABEL: &str = "x-label";
/// What a string setting holds (see [`ValueKind`]). Absent means free text.
pub const X_KIND: &str = "x-kind";
/// The setting is a dropdown whose choices are known only at run time (see [`ChoicesFrom`]).
pub const X_CHOICES_FROM: &str = "x-choices-from";
/// `true` when a change takes effect only after a restart.
pub const X_RESTART: &str = "x-restart";
/// A non-empty reason the setting is not shown in the editor on purpose.
pub const X_HIDDEN: &str = "x-hidden";
/// A setting path. The setting is unset by design and its row shows "follows <setting>".
pub const X_FOLLOWS: &str = "x-follows";

/// Every keyword above. A schema key that starts with `x-` and is not listed here is an error.
pub const ALL_KEYWORDS: &[&str] = &[
    X_SECTION,
    X_LABEL,
    X_KIND,
    X_CHOICES_FROM,
    X_RESTART,
    X_HIDDEN,
    X_FOLLOWS,
];

/// What a string setting holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ValueKind {
    File,
    Folder,
    Command,
    Template,
    Name,
}

impl ValueKind {
    pub fn as_str(self) -> &'static str {
        match self {
            ValueKind::File => "file",
            ValueKind::Folder => "folder",
            ValueKind::Command => "command",
            ValueKind::Template => "template",
            ValueKind::Name => "name",
        }
    }

    pub fn from_str(text: &str) -> Option<ValueKind> {
        match text {
            "file" => Some(ValueKind::File),
            "folder" => Some(ValueKind::Folder),
            "command" => Some(ValueKind::Command),
            "template" => Some(ValueKind::Template),
            "name" => Some(ValueKind::Name),
            _ => None,
        }
    }
}

/// Where the choices of a run-time dropdown come from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ChoicesFrom {
    Themes,
    Fonts,
    Languages,
    LspAdapters,
    Profiles,
    Models,
}

impl ChoicesFrom {
    pub fn as_str(self) -> &'static str {
        match self {
            ChoicesFrom::Themes => "themes",
            ChoicesFrom::Fonts => "fonts",
            ChoicesFrom::Languages => "languages",
            ChoicesFrom::LspAdapters => "lsp_adapters",
            ChoicesFrom::Profiles => "profiles",
            ChoicesFrom::Models => "models",
        }
    }

    pub fn from_str(text: &str) -> Option<ChoicesFrom> {
        match text {
            "themes" => Some(ChoicesFrom::Themes),
            "fonts" => Some(ChoicesFrom::Fonts),
            "languages" => Some(ChoicesFrom::Languages),
            "lsp_adapters" => Some(ChoicesFrom::LspAdapters),
            "profiles" => Some(ChoicesFrom::Profiles),
            "models" => Some(ChoicesFrom::Models),
            _ => None,
        }
    }
}

/// The minibuffer route names the settings schema refers to.
pub const MINIBUFFER_ROUTES: &[&str] = &[
    "command_palette",
    "file_finder",
    "work",
    "messages",
    "key_hint",
    "goto_line",
    "zap",
    "isearch",
    "kill_ring",
    "query_replace",
    "set_keybindings",
    "outline",
    "project_symbols",
    "xref_history",
    "string_rectangle",
    "language_extensions",
    "switch_buffer",
    "go_to_file",
    "find_in_files",
    "search_buffer_lines",
    "find_directory",
    "project_search_quick",
    "project_search_pattern",
    "project_search_directory",
    "markdown_block",
    "set_style",
    "scratch_sort",
    "scratch_delete",
    "scratch_rename",
    "scratch_buffer_name",
    "scratch_write_file",
    "scratch_save_where",
    "scratch_save_name",
    "scratch_save_project",
    "scratch_overwrite",
    "notes_list",
    "notes_title",
    "notes_url",
    "notes_scope",
    "notes_default",
    "notes_delete",
    "docs_home_kind",
    "docs_home_path",
    "docs_home_root",
    "notion_pull",
    "notion_push",
    "notion_confirm",
    "notion_new_page",
    "setup_repository_path",
    "project_open",
    "projects_list_filter",
    "buffer_list_filter",
    "buffer_list_choose",
];
