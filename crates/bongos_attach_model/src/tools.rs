use bongos_mcp_model::{Callers, Catalog, ToolSpec, tool};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// The names of the attach tools.
pub const ATTACH_TOOLS: &[&str] = &[
    "attach_windows",
    "attach_describe",
    "attach_screenshot",
    "attach_commands",
    "attach_run_command",
    "attach_press_keys",
    "attach_type_text",
    "attach_click",
    "attach_scroll",
    "attach_wait_settled",
];

/// The name the attach server gives in `initialize`, distinct from the MCP server's `bongos`.
pub const ATTACH_SERVER_NAME: &str = "bongos-app";

/// The attach tools, in listing order (the order of [`ATTACH_TOOLS`]). Any session of the attach
/// server may call each; the ones that send input or run a command change the app.
pub static ATTACH_TOOL_SPECS: [ToolSpec; 10] = [
    tool::<AttachWindowsInput>(
        "attach_windows",
        "List the open windows with their id, title, size in logical pixels, scale, focus and \
         visibility.",
        Callers::Any,
        false,
    ),
    tool::<AttachDescribeInput>(
        "attach_describe",
        "Describe a window (default: the focused one): its panes and tabs, the focused editor's \
         visible lines and cursors, the minibuffer and the status bar.",
        Callers::Any,
        false,
    ),
    tool::<AttachScreenshotInput>(
        "attach_screenshot",
        "Take a PNG picture of a window, or of a region of it in logical pixels, scaled so its \
         long side is at most max_side.",
        Callers::Any,
        false,
    ),
    tool::<AttachCommandsInput>(
        "attach_commands",
        "List the commands attach_run_command may run, with their command palette text.",
        Callers::Any,
        false,
    ),
    tool::<AttachRunCommandInput>(
        "attach_run_command",
        "Run one command of attach_commands by its action name in a window.",
        Callers::Any,
        true,
    ),
    tool::<AttachPressKeysInput>(
        "attach_press_keys",
        "Press space-separated keystrokes, such as `ctrl-x ctrl-f`, in a window.",
        Callers::Any,
        true,
    ),
    tool::<AttachTypeTextInput>(
        "attach_type_text",
        "Type text into the focused input of a window, one character at a time.",
        Callers::Any,
        true,
    ),
    tool::<AttachClickInput>(
        "attach_click",
        "Click at a point of a window in logical pixels.",
        Callers::Any,
        true,
    ),
    tool::<AttachScrollInput>(
        "attach_scroll",
        "Scroll by lines at a point of a window in logical pixels. A negative dy scrolls down \
         (toward the end), a positive dy up; a negative dx scrolls right, a positive dx left.",
        Callers::Any,
        true,
    ),
    tool::<AttachWaitSettledInput>(
        "attach_wait_settled",
        "Wait until a window stops redrawing and the work started by attach calls is done, or \
         until timeout_ms passes.",
        Callers::Any,
        false,
    ),
];

/// The attach server's catalog.
pub static ATTACH_CATALOG: Catalog = Catalog {
    server_name: ATTACH_SERVER_NAME,
    tools: &ATTACH_TOOL_SPECS,
};

#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
pub struct AttachWindowsInput {}

#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
pub struct AttachDescribeInput {
    pub window: Option<u64>,
}

/// A region of the window in logical pixels.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Region {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
pub struct AttachScreenshotInput {
    pub window: Option<u64>,
    pub region: Option<Region>,
    pub max_side: Option<u32>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
pub struct AttachCommandsInput {}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct AttachRunCommandInput {
    pub name: String,
    pub window: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct AttachPressKeysInput {
    pub keys: String,
    pub window: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct AttachTypeTextInput {
    pub text: String,
    pub window: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct AttachClickInput {
    pub x: f32,
    pub y: f32,
    pub button: Option<String>,
    pub count: Option<u32>,
    pub window: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct AttachScrollInput {
    pub x: f32,
    pub y: f32,
    pub dx: f32,
    pub dy: f32,
    pub window: Option<u64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
pub struct AttachWaitSettledInput {
    pub window: Option<u64>,
    pub timeout_ms: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct WindowEntry {
    pub id: u64,
    pub title: String,
    pub width: f32,
    pub height: f32,
    pub scale: f32,
    pub focused: bool,
    pub visible: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
pub struct AttachWindowsOutput {
    pub windows: Vec<WindowEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct PaneItem {
    pub text: String,
    pub path: Option<String>,
    pub kind: String,
    pub major_mode: Option<String>,
    pub minor_modes: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct PaneDescription {
    pub items: Vec<PaneItem>,
    pub active: bool,
    pub focused: bool,
}

/// A 1-based cursor position.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct CursorPosition {
    pub row: u32,
    pub column: u32,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
pub struct EditorDescription {
    pub visible_lines: Vec<String>,
    pub cursors: Vec<CursorPosition>,
    pub selection: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
pub struct MinibufferDescription {
    pub prompt: Option<String>,
    pub input: Option<String>,
    pub echo: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct StatusSlot {
    pub slot: String,
    pub text: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
pub struct AttachDescribeOutput {
    pub panes: Vec<PaneDescription>,
    pub editor: Option<EditorDescription>,
    pub minibuffer: MinibufferDescription,
    pub status_bar: Vec<StatusSlot>,
    pub native_dialog_open: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct AttachScreenshotMeta {
    pub window: u64,
    pub width: u32,
    pub height: u32,
    pub scale: f32,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct AttachSettleOutput {
    pub settled: bool,
    pub waited_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct CommandEntry {
    pub name: String,
    pub text: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
pub struct AttachCommandsOutput {
    pub commands: Vec<CommandEntry>,
}
