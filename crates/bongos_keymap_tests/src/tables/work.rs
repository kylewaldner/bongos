//! The Work key table of the Emacs base keymap and the `ctrl-c` re-declarations that keep it from
//! changing what `ctrl-c` does elsewhere. That the keybindings page names no panel contexts moves
//! verbatim to the app's `work_key_window_tests`, which read the docs next to the app crate.

use settings::{BaseKeymap, KeybindSource, MetaModifier};

use crate::harness::{Expect, Load, Platform, Row};

/// The Emacs profile files, then the specific overrides every profile loads after its base keymap
/// (the panel keys live there).
const LINUX: Load = Load::Files(&[
    ("keymaps/default-linux.json", KeybindSource::Default),
    ("keymaps/linux/emacs.json", KeybindSource::Base),
    ("keymaps/specific-overrides.json", KeybindSource::Default),
]);
const MACOS: Load = Load::Files(&[
    ("keymaps/default-macos.json", KeybindSource::Default),
    ("keymaps/macos/emacs.json", KeybindSource::Base),
    (
        "keymaps/specific-overrides-macos.json",
        KeybindSource::Default,
    ),
]);

const LINUX_DEFAULT: Load = Load::Files(&[("keymaps/default-linux.json", KeybindSource::Default)]);
const MACOS_DEFAULT: Load = Load::Files(&[("keymaps/default-macos.json", KeybindSource::Default)]);

const EMACS: Load = Load::Profile {
    base: BaseKeymap::Emacs,
    vim: false,
    platform: Platform::Both,
    meta: MetaModifier::Alt,
};
const EMACS_VIM: Load = Load::Profile {
    base: BaseKeymap::Emacs,
    vim: true,
    platform: Platform::Both,
    meta: MetaModifier::Alt,
};
const VSCODE: Load = Load::Profile {
    base: BaseKeymap::VSCode,
    vim: false,
    platform: Platform::Both,
    meta: MetaModifier::Alt,
};
const VSCODE_LINUX: Load = Load::Profile {
    base: BaseKeymap::VSCode,
    vim: false,
    platform: Platform::Linux,
    meta: MetaModifier::Alt,
};
const VSCODE_MACOS: Load = Load::Profile {
    base: BaseKeymap::VSCode,
    vim: false,
    platform: Platform::MacOs,
    meta: MetaModifier::Alt,
};
const VIM: Load = Load::Profile {
    base: BaseKeymap::Vim,
    vim: true,
    platform: Platform::Both,
    meta: MetaModifier::Alt,
};

const PANE: &[&str] = &["Workspace", "Pane"];
const WORKSPACE: &[&str] = &["Workspace", "Pane", "Editor mode=full"];
const TERMINAL: &[&str] = &["Workspace", "Pane", "Terminal"];
const MENU: &[&str] = &["Workspace", "menu"];
const PICKER: &[&str] = &["Workspace", "Picker"];
const PICKER_QUERY: &[&str] = &["Workspace", "Picker", "Editor mode=full"];
const PROJECT_PANEL: &[&str] = &["Workspace", "Pane", "ProjectPanel"];
const MARKDOWN: &[&str] = &["Workspace", "Pane", "Markdown"];
const VARIABLE_LIST: &[&str] = &["Workspace", "VariableList"];
const KEYMAP_EDITOR: &[&str] = &["Workspace", "KeymapEditor"];
const WORK_MODE: &[&str] = &["Workspace", "major_mode=work-mode"];
const WORK_MODE_PANE: &[&str] = &["Workspace", "Pane", "major_mode=work-mode"];
const RUNS_MODE_PANE: &[&str] = &["Workspace", "Pane", "major_mode=runs-mode"];
const LANDING_VIEW: &[&str] = &["Workspace", "LandingView"];
const TASK_DETAIL: &[&str] = &["Workspace", "Pane", "TaskDetailView"];
const FLAKY_VIEW: &[&str] = &["Workspace", "Pane", "FlakyTestsView"];
const VIM_NORMAL: &[&str] = &[
    "Workspace",
    "Pane",
    "Editor mode=full vim_mode=normal vim_operator=none VimControl",
];

/// Every key of the Work table binds its action and the prefixes wait; the checks keys are not in
/// the default keymaps; `ctrl-c` keeps what it did in the terminal, menus and panels; the panel,
/// landing view, task detail view and flaky tests view keys; and the VS Code leader forms of the
/// work keys, the group branch keys with Vim on, and the flaky tests key in the Vim profile. That no
/// other command and no unlisted key is bound is checked over the bindings below.
pub const ROWS: &[Row] = &[
    // LINUX: every key of the table, each prefix waiting, and the Editor under the Workspace.
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c w w",
        expect: Expect::First("work::Show"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c w G",
        expect: Expect::First("work::Graph"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c w n",
        expect: Expect::First("task::New"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c w N",
        expect: Expect::First("task::NewChild"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c w o",
        expect: Expect::First("task::NewOneOff"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c w s",
        expect: Expect::First("task::Start"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c w a",
        expect: Expect::First("task::Advance"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c w c",
        expect: Expect::First("task::Complete"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c w t",
        expect: Expect::First("task::Think"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c w m",
        expect: Expect::First("task::Mode"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c w f",
        expect: Expect::First("task::Focus"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c w e",
        expect: Expect::First("task::AddEdge"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c w E",
        expect: Expect::First("task::RemoveEdge"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c w W",
        expect: Expect::First("task::ShowBlockers"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c w d a",
        expect: Expect::First("todo::Add"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c w d k",
        expect: Expect::First("todo::Remove"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c w d s",
        expect: Expect::First("todo::Skip"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c w d r",
        expect: Expect::First("todo::Reopen"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c w d m",
        expect: Expect::First("todo::Move"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c w d w",
        expect: Expect::First("todo::SetWorkflow"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c w d o",
        expect: Expect::First("todo::SetRole"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c w d b",
        expect: Expect::First("todo::Start"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c w p n",
        expect: Expect::First("project::New"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c w P",
        expect: Expect::First("project::Focus"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c w g e",
        expect: Expect::First("project::Edit"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c w g w",
        expect: Expect::First("project::OpenWorkingCopy"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c w g k",
        expect: Expect::First("project::Abandon"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c w g o",
        expect: Expect::First("project::OpenRepository"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c w g l",
        expect: Expect::First("project::Land"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c w g c",
        expect: Expect::First("project::Check"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c w g A",
        expect: Expect::First("project::Approve"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c w g V",
        expect: Expect::First("project::VerifyApprovals"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c w g h",
        expect: Expect::First("project::ShowHistory"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c w g r",
        expect: Expect::First("project::Revert"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c w g v",
        expect: Expect::First("project::ShowChanges"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c w g s",
        expect: Expect::First("project::BackupStatus"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c w g b",
        expect: Expect::First("project::BackupNow"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c w g a",
        expect: Expect::First("project::AddExisting"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c w g R",
        expect: Expect::First("project::Restore"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c w g C",
        expect: Expect::First("project::Convert"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c w g m",
        expect: Expect::First("task::MoveToProject"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c w g p",
        expect: Expect::First("project::ShowAuthority"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c w g H",
        expect: Expect::First("project::HandOverAuthority"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c w g f",
        expect: Expect::First("project::RefreshFromRemote"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c w g u",
        expect: Expect::First("project::BreakLock"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c w g B o",
        expect: Expect::First("task::OwnBranch"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c w g B u",
        expect: Expect::First("task::UpdateGroupBranch"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c w g B s",
        expect: Expect::First("task::ShipGroup"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c w g B p",
        expect: Expect::First("task::OpenGroupPullRequest"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c w h",
        expect: Expect::First("artifact::Hide"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c w u",
        expect: Expect::First("artifact::Share"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c w H",
        expect: Expect::First("artifact::HideAll"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c w U",
        expect: Expect::First("artifact::ShareAll"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c w l",
        expect: Expect::First("artifact::Link"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c w i",
        expect: Expect::First("task::ShowDetails"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c w x s",
        expect: Expect::First("task::ShowChecks"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c w x o",
        expect: Expect::First("task::ShowCheckOutput"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c w x e",
        expect: Expect::First("task::EditChecks"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c w x x",
        expect: Expect::First("task::RunChecks"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c w x r",
        expect: Expect::First("task::RunCheck"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c w x k",
        expect: Expect::First("task::CancelChecks"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c w x f",
        expect: Expect::First("checks::FlakyTests"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c",
        expect: Expect::Pending,
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c w",
        expect: Expect::Pending,
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c w d",
        expect: Expect::Pending,
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c w p",
        expect: Expect::Pending,
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c w g",
        expect: Expect::Pending,
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c w g B",
        expect: Expect::Pending,
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c w x",
        expect: Expect::Pending,
    },
    Row {
        load: LINUX,
        contexts: WORKSPACE,
        keys: "ctrl-c",
        expect: Expect::Pending,
    },
    Row {
        load: LINUX,
        contexts: WORKSPACE,
        keys: "ctrl-c w n",
        expect: Expect::First("task::New"),
    },
    // LINUX: the checks keys are Emacs-only, so the default keymap alone binds none of them.
    Row {
        load: LINUX_DEFAULT,
        contexts: PANE,
        keys: "ctrl-c w x s",
        expect: Expect::NoneOf(&["task::ShowChecks"]),
    },
    Row {
        load: LINUX_DEFAULT,
        contexts: PANE,
        keys: "ctrl-c w x o",
        expect: Expect::NoneOf(&["task::ShowCheckOutput"]),
    },
    Row {
        load: LINUX_DEFAULT,
        contexts: PANE,
        keys: "ctrl-c w x e",
        expect: Expect::NoneOf(&["task::EditChecks"]),
    },
    Row {
        load: LINUX_DEFAULT,
        contexts: PANE,
        keys: "ctrl-c w x x",
        expect: Expect::NoneOf(&["task::RunChecks"]),
    },
    Row {
        load: LINUX_DEFAULT,
        contexts: PANE,
        keys: "ctrl-c w x r",
        expect: Expect::NoneOf(&["task::RunCheck"]),
    },
    Row {
        load: LINUX_DEFAULT,
        contexts: PANE,
        keys: "ctrl-c w x k",
        expect: Expect::NoneOf(&["task::CancelChecks"]),
    },
    Row {
        load: LINUX_DEFAULT,
        contexts: PANE,
        keys: "ctrl-c w x f",
        expect: Expect::NoneOf(&["checks::FlakyTests"]),
    },
    // LINUX: ctrl-c keeps its binding in the terminal and in menus.
    Row {
        load: LINUX,
        contexts: TERMINAL,
        keys: "ctrl-c",
        expect: Expect::First("terminal::SendKeystroke"),
    },
    Row {
        load: LINUX,
        contexts: MENU,
        keys: "ctrl-c",
        expect: Expect::First("menu::Cancel"),
    },
    Row {
        load: LINUX,
        contexts: PICKER,
        keys: "ctrl-c",
        expect: Expect::First("menu::Cancel"),
    },
    // LINUX: the work panel keys.
    Row {
        load: LINUX,
        contexts: WORK_MODE,
        keys: "tab",
        expect: Expect::First("work::ToggleRow"),
    },
    Row {
        load: LINUX,
        contexts: WORK_MODE,
        keys: "^",
        expect: Expect::First("work::Up"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "tab",
        expect: Expect::NotFirst(&["work::ToggleRow"]),
    },
    // LINUX: the repository keys under ctrl-c w g and the graph that moved.
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c w g o",
        expect: Expect::First("project::OpenRepository"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c w g a",
        expect: Expect::First("project::AddExisting"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c w g e",
        expect: Expect::First("project::Edit"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c w g w",
        expect: Expect::First("project::OpenWorkingCopy"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c w g l",
        expect: Expect::First("project::Land"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c w g c",
        expect: Expect::First("project::Check"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c w g v",
        expect: Expect::First("project::ShowChanges"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c w g A",
        expect: Expect::First("project::Approve"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c w g V",
        expect: Expect::First("project::VerifyApprovals"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c w g k",
        expect: Expect::First("project::Abandon"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c w g h",
        expect: Expect::First("project::ShowHistory"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c w g r",
        expect: Expect::First("project::Revert"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c w g s",
        expect: Expect::First("project::BackupStatus"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c w g b",
        expect: Expect::First("project::BackupNow"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c w g R",
        expect: Expect::First("project::Restore"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c w g C",
        expect: Expect::First("project::Convert"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c w g m",
        expect: Expect::First("task::MoveToProject"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c w g p",
        expect: Expect::First("project::ShowAuthority"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c w g H",
        expect: Expect::First("project::HandOverAuthority"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c w g f",
        expect: Expect::First("project::RefreshFromRemote"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c w g u",
        expect: Expect::First("project::BreakLock"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c w g",
        expect: Expect::PendingAlone,
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c w G",
        expect: Expect::First("work::Graph"),
    },
    // LINUX: resolve split is bound only in the landing view.
    Row {
        load: LINUX,
        contexts: LANDING_VIEW,
        keys: "r",
        expect: Expect::First("project::ResolveSplit"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "r",
        expect: Expect::NoneOf(&["project::ResolveSplit"]),
    },
    Row {
        load: LINUX,
        contexts: WORKSPACE,
        keys: "r",
        expect: Expect::NoneOf(&["project::ResolveSplit"]),
    },
    // LINUX: the task detail view keys.
    Row {
        load: LINUX,
        contexts: TASK_DETAIL,
        keys: "g",
        expect: Expect::First("task_detail::Refresh"),
    },
    Row {
        load: LINUX,
        contexts: TASK_DETAIL,
        keys: "s",
        expect: Expect::First("task_detail::ToggleSources"),
    },
    Row {
        load: LINUX,
        contexts: TASK_DETAIL,
        keys: "x",
        expect: Expect::First("task::RunChecks"),
    },
    Row {
        load: LINUX,
        contexts: TASK_DETAIL,
        keys: "r",
        expect: Expect::First("task::RunCheck"),
    },
    Row {
        load: LINUX,
        contexts: TASK_DETAIL,
        keys: "k",
        expect: Expect::First("task::CancelChecks"),
    },
    Row {
        load: LINUX,
        contexts: TASK_DETAIL,
        keys: "c",
        expect: Expect::First("task::Complete"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "x",
        expect: Expect::NotFirst(&["task::RunChecks"]),
    },
    // LINUX: the moved work and runs rows resolve in their buffers.
    Row {
        load: LINUX,
        contexts: WORK_MODE_PANE,
        keys: "tab",
        expect: Expect::First("work::ToggleRow"),
    },
    Row {
        load: LINUX,
        contexts: WORK_MODE_PANE,
        keys: "^",
        expect: Expect::First("work::Up"),
    },
    Row {
        load: LINUX,
        contexts: RUNS_MODE_PANE,
        keys: "a",
        expect: Expect::First("workflow::Approve"),
    },
    Row {
        load: LINUX,
        contexts: RUNS_MODE_PANE,
        keys: "enter",
        expect: Expect::First("workflow::OpenLogs"),
    },
    Row {
        load: LINUX,
        contexts: RUNS_MODE_PANE,
        keys: "l",
        expect: Expect::First("workflow::OpenLogs"),
    },
    Row {
        load: LINUX,
        contexts: RUNS_MODE_PANE,
        keys: "v",
        expect: Expect::First("workflow::Revise"),
    },
    // LINUX: the flaky tests key.
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c w x f",
        expect: Expect::First("checks::FlakyTests"),
    },
    // LINUX: the default keymap alone has no work keys.
    Row {
        load: LINUX_DEFAULT,
        contexts: PANE,
        keys: "ctrl-c",
        expect: Expect::First("menu::Cancel"),
    },
    Row {
        load: LINUX_DEFAULT,
        contexts: PANE,
        keys: "ctrl-c w",
        expect: Expect::Unbound,
    },
    // MACOS: every key of the table, each prefix waiting, and the Editor under the Workspace.
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c w w",
        expect: Expect::First("work::Show"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c w G",
        expect: Expect::First("work::Graph"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c w n",
        expect: Expect::First("task::New"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c w N",
        expect: Expect::First("task::NewChild"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c w o",
        expect: Expect::First("task::NewOneOff"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c w s",
        expect: Expect::First("task::Start"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c w a",
        expect: Expect::First("task::Advance"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c w c",
        expect: Expect::First("task::Complete"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c w t",
        expect: Expect::First("task::Think"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c w m",
        expect: Expect::First("task::Mode"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c w f",
        expect: Expect::First("task::Focus"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c w e",
        expect: Expect::First("task::AddEdge"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c w E",
        expect: Expect::First("task::RemoveEdge"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c w W",
        expect: Expect::First("task::ShowBlockers"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c w d a",
        expect: Expect::First("todo::Add"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c w d k",
        expect: Expect::First("todo::Remove"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c w d s",
        expect: Expect::First("todo::Skip"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c w d r",
        expect: Expect::First("todo::Reopen"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c w d m",
        expect: Expect::First("todo::Move"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c w d w",
        expect: Expect::First("todo::SetWorkflow"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c w d o",
        expect: Expect::First("todo::SetRole"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c w d b",
        expect: Expect::First("todo::Start"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c w p n",
        expect: Expect::First("project::New"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c w P",
        expect: Expect::First("project::Focus"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c w g e",
        expect: Expect::First("project::Edit"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c w g w",
        expect: Expect::First("project::OpenWorkingCopy"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c w g k",
        expect: Expect::First("project::Abandon"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c w g o",
        expect: Expect::First("project::OpenRepository"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c w g l",
        expect: Expect::First("project::Land"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c w g c",
        expect: Expect::First("project::Check"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c w g A",
        expect: Expect::First("project::Approve"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c w g V",
        expect: Expect::First("project::VerifyApprovals"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c w g h",
        expect: Expect::First("project::ShowHistory"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c w g r",
        expect: Expect::First("project::Revert"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c w g v",
        expect: Expect::First("project::ShowChanges"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c w g s",
        expect: Expect::First("project::BackupStatus"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c w g b",
        expect: Expect::First("project::BackupNow"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c w g a",
        expect: Expect::First("project::AddExisting"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c w g R",
        expect: Expect::First("project::Restore"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c w g C",
        expect: Expect::First("project::Convert"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c w g m",
        expect: Expect::First("task::MoveToProject"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c w g p",
        expect: Expect::First("project::ShowAuthority"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c w g H",
        expect: Expect::First("project::HandOverAuthority"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c w g f",
        expect: Expect::First("project::RefreshFromRemote"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c w g u",
        expect: Expect::First("project::BreakLock"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c w g B o",
        expect: Expect::First("task::OwnBranch"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c w g B u",
        expect: Expect::First("task::UpdateGroupBranch"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c w g B s",
        expect: Expect::First("task::ShipGroup"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c w g B p",
        expect: Expect::First("task::OpenGroupPullRequest"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c w h",
        expect: Expect::First("artifact::Hide"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c w u",
        expect: Expect::First("artifact::Share"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c w H",
        expect: Expect::First("artifact::HideAll"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c w U",
        expect: Expect::First("artifact::ShareAll"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c w l",
        expect: Expect::First("artifact::Link"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c w i",
        expect: Expect::First("task::ShowDetails"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c w x s",
        expect: Expect::First("task::ShowChecks"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c w x o",
        expect: Expect::First("task::ShowCheckOutput"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c w x e",
        expect: Expect::First("task::EditChecks"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c w x x",
        expect: Expect::First("task::RunChecks"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c w x r",
        expect: Expect::First("task::RunCheck"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c w x k",
        expect: Expect::First("task::CancelChecks"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c w x f",
        expect: Expect::First("checks::FlakyTests"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c",
        expect: Expect::Pending,
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c w",
        expect: Expect::Pending,
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c w d",
        expect: Expect::Pending,
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c w p",
        expect: Expect::Pending,
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c w g",
        expect: Expect::Pending,
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c w g B",
        expect: Expect::Pending,
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c w x",
        expect: Expect::Pending,
    },
    Row {
        load: MACOS,
        contexts: WORKSPACE,
        keys: "ctrl-c",
        expect: Expect::Pending,
    },
    Row {
        load: MACOS,
        contexts: WORKSPACE,
        keys: "ctrl-c w n",
        expect: Expect::First("task::New"),
    },
    // MACOS: the checks keys are Emacs-only, so the default keymap alone binds none of them.
    Row {
        load: MACOS_DEFAULT,
        contexts: PANE,
        keys: "ctrl-c w x s",
        expect: Expect::NoneOf(&["task::ShowChecks"]),
    },
    Row {
        load: MACOS_DEFAULT,
        contexts: PANE,
        keys: "ctrl-c w x o",
        expect: Expect::NoneOf(&["task::ShowCheckOutput"]),
    },
    Row {
        load: MACOS_DEFAULT,
        contexts: PANE,
        keys: "ctrl-c w x e",
        expect: Expect::NoneOf(&["task::EditChecks"]),
    },
    Row {
        load: MACOS_DEFAULT,
        contexts: PANE,
        keys: "ctrl-c w x x",
        expect: Expect::NoneOf(&["task::RunChecks"]),
    },
    Row {
        load: MACOS_DEFAULT,
        contexts: PANE,
        keys: "ctrl-c w x r",
        expect: Expect::NoneOf(&["task::RunCheck"]),
    },
    Row {
        load: MACOS_DEFAULT,
        contexts: PANE,
        keys: "ctrl-c w x k",
        expect: Expect::NoneOf(&["task::CancelChecks"]),
    },
    Row {
        load: MACOS_DEFAULT,
        contexts: PANE,
        keys: "ctrl-c w x f",
        expect: Expect::NoneOf(&["checks::FlakyTests"]),
    },
    // MACOS: ctrl-c keeps its binding in the terminal and in menus.
    Row {
        load: MACOS,
        contexts: TERMINAL,
        keys: "ctrl-c",
        expect: Expect::First("terminal::SendKeystroke"),
    },
    Row {
        load: MACOS,
        contexts: MENU,
        keys: "ctrl-c",
        expect: Expect::First("menu::Cancel"),
    },
    Row {
        load: MACOS,
        contexts: PICKER,
        keys: "ctrl-c",
        expect: Expect::First("menu::Cancel"),
    },
    // MACOS: the work panel keys.
    Row {
        load: MACOS,
        contexts: WORK_MODE,
        keys: "tab",
        expect: Expect::First("work::ToggleRow"),
    },
    Row {
        load: MACOS,
        contexts: WORK_MODE,
        keys: "^",
        expect: Expect::First("work::Up"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "tab",
        expect: Expect::NotFirst(&["work::ToggleRow"]),
    },
    // MACOS: the repository keys under ctrl-c w g and the graph that moved.
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c w g o",
        expect: Expect::First("project::OpenRepository"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c w g a",
        expect: Expect::First("project::AddExisting"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c w g e",
        expect: Expect::First("project::Edit"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c w g w",
        expect: Expect::First("project::OpenWorkingCopy"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c w g l",
        expect: Expect::First("project::Land"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c w g c",
        expect: Expect::First("project::Check"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c w g v",
        expect: Expect::First("project::ShowChanges"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c w g A",
        expect: Expect::First("project::Approve"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c w g V",
        expect: Expect::First("project::VerifyApprovals"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c w g k",
        expect: Expect::First("project::Abandon"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c w g h",
        expect: Expect::First("project::ShowHistory"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c w g r",
        expect: Expect::First("project::Revert"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c w g s",
        expect: Expect::First("project::BackupStatus"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c w g b",
        expect: Expect::First("project::BackupNow"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c w g R",
        expect: Expect::First("project::Restore"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c w g C",
        expect: Expect::First("project::Convert"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c w g m",
        expect: Expect::First("task::MoveToProject"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c w g p",
        expect: Expect::First("project::ShowAuthority"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c w g H",
        expect: Expect::First("project::HandOverAuthority"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c w g f",
        expect: Expect::First("project::RefreshFromRemote"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c w g u",
        expect: Expect::First("project::BreakLock"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c w g",
        expect: Expect::PendingAlone,
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c w G",
        expect: Expect::First("work::Graph"),
    },
    // MACOS: resolve split is bound only in the landing view.
    Row {
        load: MACOS,
        contexts: LANDING_VIEW,
        keys: "r",
        expect: Expect::First("project::ResolveSplit"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "r",
        expect: Expect::NoneOf(&["project::ResolveSplit"]),
    },
    Row {
        load: MACOS,
        contexts: WORKSPACE,
        keys: "r",
        expect: Expect::NoneOf(&["project::ResolveSplit"]),
    },
    // MACOS: the task detail view keys.
    Row {
        load: MACOS,
        contexts: TASK_DETAIL,
        keys: "g",
        expect: Expect::First("task_detail::Refresh"),
    },
    Row {
        load: MACOS,
        contexts: TASK_DETAIL,
        keys: "s",
        expect: Expect::First("task_detail::ToggleSources"),
    },
    Row {
        load: MACOS,
        contexts: TASK_DETAIL,
        keys: "x",
        expect: Expect::First("task::RunChecks"),
    },
    Row {
        load: MACOS,
        contexts: TASK_DETAIL,
        keys: "r",
        expect: Expect::First("task::RunCheck"),
    },
    Row {
        load: MACOS,
        contexts: TASK_DETAIL,
        keys: "k",
        expect: Expect::First("task::CancelChecks"),
    },
    Row {
        load: MACOS,
        contexts: TASK_DETAIL,
        keys: "c",
        expect: Expect::First("task::Complete"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "x",
        expect: Expect::NotFirst(&["task::RunChecks"]),
    },
    // MACOS: the moved work and runs rows resolve in their buffers.
    Row {
        load: MACOS,
        contexts: WORK_MODE_PANE,
        keys: "tab",
        expect: Expect::First("work::ToggleRow"),
    },
    Row {
        load: MACOS,
        contexts: WORK_MODE_PANE,
        keys: "^",
        expect: Expect::First("work::Up"),
    },
    Row {
        load: MACOS,
        contexts: RUNS_MODE_PANE,
        keys: "a",
        expect: Expect::First("workflow::Approve"),
    },
    Row {
        load: MACOS,
        contexts: RUNS_MODE_PANE,
        keys: "enter",
        expect: Expect::First("workflow::OpenLogs"),
    },
    Row {
        load: MACOS,
        contexts: RUNS_MODE_PANE,
        keys: "l",
        expect: Expect::First("workflow::OpenLogs"),
    },
    Row {
        load: MACOS,
        contexts: RUNS_MODE_PANE,
        keys: "v",
        expect: Expect::First("workflow::Revise"),
    },
    // MACOS: the flaky tests key.
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c w x f",
        expect: Expect::First("checks::FlakyTests"),
    },
    // MACOS: the default keymap alone has no work keys.
    Row {
        load: MACOS_DEFAULT,
        contexts: PANE,
        keys: "ctrl-c",
        expect: Expect::First("menu::Cancel"),
    },
    Row {
        load: MACOS_DEFAULT,
        contexts: PANE,
        keys: "ctrl-c w",
        expect: Expect::Unbound,
    },
    // The group branch keys under the Emacs profile with Vim on.
    Row {
        load: EMACS_VIM,
        contexts: PANE,
        keys: "ctrl-c w g B o",
        expect: Expect::First("task::OwnBranch"),
    },
    Row {
        load: EMACS_VIM,
        contexts: PANE,
        keys: "ctrl-c w g B u",
        expect: Expect::First("task::UpdateGroupBranch"),
    },
    Row {
        load: EMACS_VIM,
        contexts: PANE,
        keys: "ctrl-c w g B s",
        expect: Expect::First("task::ShipGroup"),
    },
    Row {
        load: EMACS_VIM,
        contexts: PANE,
        keys: "ctrl-c w g B p",
        expect: Expect::First("task::OpenGroupPullRequest"),
    },
    Row {
        load: EMACS_VIM,
        contexts: PANE,
        keys: "ctrl-c w g B",
        expect: Expect::Pending,
    },
    // VS Code on Linux: the work keys sit under its leader.
    Row {
        load: VSCODE_LINUX,
        contexts: WORKSPACE,
        keys: "ctrl-k b w w",
        expect: Expect::First("work::Show"),
    },
    Row {
        load: VSCODE_LINUX,
        contexts: WORKSPACE,
        keys: "ctrl-k b w G",
        expect: Expect::First("work::Graph"),
    },
    Row {
        load: VSCODE_LINUX,
        contexts: WORKSPACE,
        keys: "ctrl-k b w n",
        expect: Expect::First("task::New"),
    },
    Row {
        load: VSCODE_LINUX,
        contexts: WORKSPACE,
        keys: "ctrl-k b w N",
        expect: Expect::First("task::NewChild"),
    },
    Row {
        load: VSCODE_LINUX,
        contexts: WORKSPACE,
        keys: "ctrl-k b w o",
        expect: Expect::First("task::NewOneOff"),
    },
    Row {
        load: VSCODE_LINUX,
        contexts: WORKSPACE,
        keys: "ctrl-k b w s",
        expect: Expect::First("task::Start"),
    },
    Row {
        load: VSCODE_LINUX,
        contexts: WORKSPACE,
        keys: "ctrl-k b w a",
        expect: Expect::First("task::Advance"),
    },
    Row {
        load: VSCODE_LINUX,
        contexts: WORKSPACE,
        keys: "ctrl-k b w c",
        expect: Expect::First("task::Complete"),
    },
    Row {
        load: VSCODE_LINUX,
        contexts: WORKSPACE,
        keys: "ctrl-k b w t",
        expect: Expect::First("task::Think"),
    },
    Row {
        load: VSCODE_LINUX,
        contexts: WORKSPACE,
        keys: "ctrl-k b w m",
        expect: Expect::First("task::Mode"),
    },
    Row {
        load: VSCODE_LINUX,
        contexts: WORKSPACE,
        keys: "ctrl-k b w f",
        expect: Expect::First("task::Focus"),
    },
    Row {
        load: VSCODE_LINUX,
        contexts: WORKSPACE,
        keys: "ctrl-k b w e",
        expect: Expect::First("task::AddEdge"),
    },
    Row {
        load: VSCODE_LINUX,
        contexts: WORKSPACE,
        keys: "ctrl-k b w E",
        expect: Expect::First("task::RemoveEdge"),
    },
    Row {
        load: VSCODE_LINUX,
        contexts: WORKSPACE,
        keys: "ctrl-k b w W",
        expect: Expect::First("task::ShowBlockers"),
    },
    Row {
        load: VSCODE_LINUX,
        contexts: WORKSPACE,
        keys: "ctrl-k b w d a",
        expect: Expect::First("todo::Add"),
    },
    Row {
        load: VSCODE_LINUX,
        contexts: WORKSPACE,
        keys: "ctrl-k b w d k",
        expect: Expect::First("todo::Remove"),
    },
    Row {
        load: VSCODE_LINUX,
        contexts: WORKSPACE,
        keys: "ctrl-k b w d s",
        expect: Expect::First("todo::Skip"),
    },
    Row {
        load: VSCODE_LINUX,
        contexts: WORKSPACE,
        keys: "ctrl-k b w d r",
        expect: Expect::First("todo::Reopen"),
    },
    Row {
        load: VSCODE_LINUX,
        contexts: WORKSPACE,
        keys: "ctrl-k b w d m",
        expect: Expect::First("todo::Move"),
    },
    Row {
        load: VSCODE_LINUX,
        contexts: WORKSPACE,
        keys: "ctrl-k b w d w",
        expect: Expect::First("todo::SetWorkflow"),
    },
    Row {
        load: VSCODE_LINUX,
        contexts: WORKSPACE,
        keys: "ctrl-k b w d o",
        expect: Expect::First("todo::SetRole"),
    },
    Row {
        load: VSCODE_LINUX,
        contexts: WORKSPACE,
        keys: "ctrl-k b w d b",
        expect: Expect::First("todo::Start"),
    },
    Row {
        load: VSCODE_LINUX,
        contexts: WORKSPACE,
        keys: "ctrl-k b w p n",
        expect: Expect::First("project::New"),
    },
    Row {
        load: VSCODE_LINUX,
        contexts: WORKSPACE,
        keys: "ctrl-k b w P",
        expect: Expect::First("project::Focus"),
    },
    Row {
        load: VSCODE_LINUX,
        contexts: WORKSPACE,
        keys: "ctrl-k b w g e",
        expect: Expect::First("project::Edit"),
    },
    Row {
        load: VSCODE_LINUX,
        contexts: WORKSPACE,
        keys: "ctrl-k b w g w",
        expect: Expect::First("project::OpenWorkingCopy"),
    },
    Row {
        load: VSCODE_LINUX,
        contexts: WORKSPACE,
        keys: "ctrl-k b w g k",
        expect: Expect::First("project::Abandon"),
    },
    Row {
        load: VSCODE_LINUX,
        contexts: WORKSPACE,
        keys: "ctrl-k b w g o",
        expect: Expect::First("project::OpenRepository"),
    },
    Row {
        load: VSCODE_LINUX,
        contexts: WORKSPACE,
        keys: "ctrl-k b w g l",
        expect: Expect::First("project::Land"),
    },
    Row {
        load: VSCODE_LINUX,
        contexts: WORKSPACE,
        keys: "ctrl-k b w g c",
        expect: Expect::First("project::Check"),
    },
    Row {
        load: VSCODE_LINUX,
        contexts: WORKSPACE,
        keys: "ctrl-k b w g A",
        expect: Expect::First("project::Approve"),
    },
    Row {
        load: VSCODE_LINUX,
        contexts: WORKSPACE,
        keys: "ctrl-k b w g V",
        expect: Expect::First("project::VerifyApprovals"),
    },
    Row {
        load: VSCODE_LINUX,
        contexts: WORKSPACE,
        keys: "ctrl-k b w g h",
        expect: Expect::First("project::ShowHistory"),
    },
    Row {
        load: VSCODE_LINUX,
        contexts: WORKSPACE,
        keys: "ctrl-k b w g r",
        expect: Expect::First("project::Revert"),
    },
    Row {
        load: VSCODE_LINUX,
        contexts: WORKSPACE,
        keys: "ctrl-k b w g v",
        expect: Expect::First("project::ShowChanges"),
    },
    Row {
        load: VSCODE_LINUX,
        contexts: WORKSPACE,
        keys: "ctrl-k b w g s",
        expect: Expect::First("project::BackupStatus"),
    },
    Row {
        load: VSCODE_LINUX,
        contexts: WORKSPACE,
        keys: "ctrl-k b w g b",
        expect: Expect::First("project::BackupNow"),
    },
    Row {
        load: VSCODE_LINUX,
        contexts: WORKSPACE,
        keys: "ctrl-k b w g a",
        expect: Expect::First("project::AddExisting"),
    },
    Row {
        load: VSCODE_LINUX,
        contexts: WORKSPACE,
        keys: "ctrl-k b w g R",
        expect: Expect::First("project::Restore"),
    },
    Row {
        load: VSCODE_LINUX,
        contexts: WORKSPACE,
        keys: "ctrl-k b w g C",
        expect: Expect::First("project::Convert"),
    },
    Row {
        load: VSCODE_LINUX,
        contexts: WORKSPACE,
        keys: "ctrl-k b w g m",
        expect: Expect::First("task::MoveToProject"),
    },
    Row {
        load: VSCODE_LINUX,
        contexts: WORKSPACE,
        keys: "ctrl-k b w g p",
        expect: Expect::First("project::ShowAuthority"),
    },
    Row {
        load: VSCODE_LINUX,
        contexts: WORKSPACE,
        keys: "ctrl-k b w g H",
        expect: Expect::First("project::HandOverAuthority"),
    },
    Row {
        load: VSCODE_LINUX,
        contexts: WORKSPACE,
        keys: "ctrl-k b w g f",
        expect: Expect::First("project::RefreshFromRemote"),
    },
    Row {
        load: VSCODE_LINUX,
        contexts: WORKSPACE,
        keys: "ctrl-k b w g u",
        expect: Expect::First("project::BreakLock"),
    },
    Row {
        load: VSCODE_LINUX,
        contexts: WORKSPACE,
        keys: "ctrl-k b w g B o",
        expect: Expect::First("task::OwnBranch"),
    },
    Row {
        load: VSCODE_LINUX,
        contexts: WORKSPACE,
        keys: "ctrl-k b w g B u",
        expect: Expect::First("task::UpdateGroupBranch"),
    },
    Row {
        load: VSCODE_LINUX,
        contexts: WORKSPACE,
        keys: "ctrl-k b w g B s",
        expect: Expect::First("task::ShipGroup"),
    },
    Row {
        load: VSCODE_LINUX,
        contexts: WORKSPACE,
        keys: "ctrl-k b w g B p",
        expect: Expect::First("task::OpenGroupPullRequest"),
    },
    Row {
        load: VSCODE_LINUX,
        contexts: WORKSPACE,
        keys: "ctrl-k b w h",
        expect: Expect::First("artifact::Hide"),
    },
    Row {
        load: VSCODE_LINUX,
        contexts: WORKSPACE,
        keys: "ctrl-k b w u",
        expect: Expect::First("artifact::Share"),
    },
    Row {
        load: VSCODE_LINUX,
        contexts: WORKSPACE,
        keys: "ctrl-k b w H",
        expect: Expect::First("artifact::HideAll"),
    },
    Row {
        load: VSCODE_LINUX,
        contexts: WORKSPACE,
        keys: "ctrl-k b w U",
        expect: Expect::First("artifact::ShareAll"),
    },
    Row {
        load: VSCODE_LINUX,
        contexts: WORKSPACE,
        keys: "ctrl-k b w l",
        expect: Expect::First("artifact::Link"),
    },
    Row {
        load: VSCODE_LINUX,
        contexts: WORKSPACE,
        keys: "ctrl-k b w i",
        expect: Expect::First("task::ShowDetails"),
    },
    Row {
        load: VSCODE_LINUX,
        contexts: WORKSPACE,
        keys: "ctrl-k b w x s",
        expect: Expect::First("task::ShowChecks"),
    },
    Row {
        load: VSCODE_LINUX,
        contexts: WORKSPACE,
        keys: "ctrl-k b w x o",
        expect: Expect::First("task::ShowCheckOutput"),
    },
    Row {
        load: VSCODE_LINUX,
        contexts: WORKSPACE,
        keys: "ctrl-k b w x e",
        expect: Expect::First("task::EditChecks"),
    },
    Row {
        load: VSCODE_LINUX,
        contexts: WORKSPACE,
        keys: "ctrl-k b w x x",
        expect: Expect::First("task::RunChecks"),
    },
    Row {
        load: VSCODE_LINUX,
        contexts: WORKSPACE,
        keys: "ctrl-k b w x r",
        expect: Expect::First("task::RunCheck"),
    },
    Row {
        load: VSCODE_LINUX,
        contexts: WORKSPACE,
        keys: "ctrl-k b w x k",
        expect: Expect::First("task::CancelChecks"),
    },
    Row {
        load: VSCODE_LINUX,
        contexts: WORKSPACE,
        keys: "ctrl-k b w x f",
        expect: Expect::First("checks::FlakyTests"),
    },
    Row {
        load: VSCODE_LINUX,
        contexts: WORKSPACE,
        keys: "ctrl-c w",
        expect: Expect::Unbound,
    },
    // VS Code on MacOs: the work keys sit under its leader.
    Row {
        load: VSCODE_MACOS,
        contexts: WORKSPACE,
        keys: "cmd-k b w w",
        expect: Expect::First("work::Show"),
    },
    Row {
        load: VSCODE_MACOS,
        contexts: WORKSPACE,
        keys: "cmd-k b w G",
        expect: Expect::First("work::Graph"),
    },
    Row {
        load: VSCODE_MACOS,
        contexts: WORKSPACE,
        keys: "cmd-k b w n",
        expect: Expect::First("task::New"),
    },
    Row {
        load: VSCODE_MACOS,
        contexts: WORKSPACE,
        keys: "cmd-k b w N",
        expect: Expect::First("task::NewChild"),
    },
    Row {
        load: VSCODE_MACOS,
        contexts: WORKSPACE,
        keys: "cmd-k b w o",
        expect: Expect::First("task::NewOneOff"),
    },
    Row {
        load: VSCODE_MACOS,
        contexts: WORKSPACE,
        keys: "cmd-k b w s",
        expect: Expect::First("task::Start"),
    },
    Row {
        load: VSCODE_MACOS,
        contexts: WORKSPACE,
        keys: "cmd-k b w a",
        expect: Expect::First("task::Advance"),
    },
    Row {
        load: VSCODE_MACOS,
        contexts: WORKSPACE,
        keys: "cmd-k b w c",
        expect: Expect::First("task::Complete"),
    },
    Row {
        load: VSCODE_MACOS,
        contexts: WORKSPACE,
        keys: "cmd-k b w t",
        expect: Expect::First("task::Think"),
    },
    Row {
        load: VSCODE_MACOS,
        contexts: WORKSPACE,
        keys: "cmd-k b w m",
        expect: Expect::First("task::Mode"),
    },
    Row {
        load: VSCODE_MACOS,
        contexts: WORKSPACE,
        keys: "cmd-k b w f",
        expect: Expect::First("task::Focus"),
    },
    Row {
        load: VSCODE_MACOS,
        contexts: WORKSPACE,
        keys: "cmd-k b w e",
        expect: Expect::First("task::AddEdge"),
    },
    Row {
        load: VSCODE_MACOS,
        contexts: WORKSPACE,
        keys: "cmd-k b w E",
        expect: Expect::First("task::RemoveEdge"),
    },
    Row {
        load: VSCODE_MACOS,
        contexts: WORKSPACE,
        keys: "cmd-k b w W",
        expect: Expect::First("task::ShowBlockers"),
    },
    Row {
        load: VSCODE_MACOS,
        contexts: WORKSPACE,
        keys: "cmd-k b w d a",
        expect: Expect::First("todo::Add"),
    },
    Row {
        load: VSCODE_MACOS,
        contexts: WORKSPACE,
        keys: "cmd-k b w d k",
        expect: Expect::First("todo::Remove"),
    },
    Row {
        load: VSCODE_MACOS,
        contexts: WORKSPACE,
        keys: "cmd-k b w d s",
        expect: Expect::First("todo::Skip"),
    },
    Row {
        load: VSCODE_MACOS,
        contexts: WORKSPACE,
        keys: "cmd-k b w d r",
        expect: Expect::First("todo::Reopen"),
    },
    Row {
        load: VSCODE_MACOS,
        contexts: WORKSPACE,
        keys: "cmd-k b w d m",
        expect: Expect::First("todo::Move"),
    },
    Row {
        load: VSCODE_MACOS,
        contexts: WORKSPACE,
        keys: "cmd-k b w d w",
        expect: Expect::First("todo::SetWorkflow"),
    },
    Row {
        load: VSCODE_MACOS,
        contexts: WORKSPACE,
        keys: "cmd-k b w d o",
        expect: Expect::First("todo::SetRole"),
    },
    Row {
        load: VSCODE_MACOS,
        contexts: WORKSPACE,
        keys: "cmd-k b w d b",
        expect: Expect::First("todo::Start"),
    },
    Row {
        load: VSCODE_MACOS,
        contexts: WORKSPACE,
        keys: "cmd-k b w p n",
        expect: Expect::First("project::New"),
    },
    Row {
        load: VSCODE_MACOS,
        contexts: WORKSPACE,
        keys: "cmd-k b w P",
        expect: Expect::First("project::Focus"),
    },
    Row {
        load: VSCODE_MACOS,
        contexts: WORKSPACE,
        keys: "cmd-k b w g e",
        expect: Expect::First("project::Edit"),
    },
    Row {
        load: VSCODE_MACOS,
        contexts: WORKSPACE,
        keys: "cmd-k b w g w",
        expect: Expect::First("project::OpenWorkingCopy"),
    },
    Row {
        load: VSCODE_MACOS,
        contexts: WORKSPACE,
        keys: "cmd-k b w g k",
        expect: Expect::First("project::Abandon"),
    },
    Row {
        load: VSCODE_MACOS,
        contexts: WORKSPACE,
        keys: "cmd-k b w g o",
        expect: Expect::First("project::OpenRepository"),
    },
    Row {
        load: VSCODE_MACOS,
        contexts: WORKSPACE,
        keys: "cmd-k b w g l",
        expect: Expect::First("project::Land"),
    },
    Row {
        load: VSCODE_MACOS,
        contexts: WORKSPACE,
        keys: "cmd-k b w g c",
        expect: Expect::First("project::Check"),
    },
    Row {
        load: VSCODE_MACOS,
        contexts: WORKSPACE,
        keys: "cmd-k b w g A",
        expect: Expect::First("project::Approve"),
    },
    Row {
        load: VSCODE_MACOS,
        contexts: WORKSPACE,
        keys: "cmd-k b w g V",
        expect: Expect::First("project::VerifyApprovals"),
    },
    Row {
        load: VSCODE_MACOS,
        contexts: WORKSPACE,
        keys: "cmd-k b w g h",
        expect: Expect::First("project::ShowHistory"),
    },
    Row {
        load: VSCODE_MACOS,
        contexts: WORKSPACE,
        keys: "cmd-k b w g r",
        expect: Expect::First("project::Revert"),
    },
    Row {
        load: VSCODE_MACOS,
        contexts: WORKSPACE,
        keys: "cmd-k b w g v",
        expect: Expect::First("project::ShowChanges"),
    },
    Row {
        load: VSCODE_MACOS,
        contexts: WORKSPACE,
        keys: "cmd-k b w g s",
        expect: Expect::First("project::BackupStatus"),
    },
    Row {
        load: VSCODE_MACOS,
        contexts: WORKSPACE,
        keys: "cmd-k b w g b",
        expect: Expect::First("project::BackupNow"),
    },
    Row {
        load: VSCODE_MACOS,
        contexts: WORKSPACE,
        keys: "cmd-k b w g a",
        expect: Expect::First("project::AddExisting"),
    },
    Row {
        load: VSCODE_MACOS,
        contexts: WORKSPACE,
        keys: "cmd-k b w g R",
        expect: Expect::First("project::Restore"),
    },
    Row {
        load: VSCODE_MACOS,
        contexts: WORKSPACE,
        keys: "cmd-k b w g C",
        expect: Expect::First("project::Convert"),
    },
    Row {
        load: VSCODE_MACOS,
        contexts: WORKSPACE,
        keys: "cmd-k b w g m",
        expect: Expect::First("task::MoveToProject"),
    },
    Row {
        load: VSCODE_MACOS,
        contexts: WORKSPACE,
        keys: "cmd-k b w g p",
        expect: Expect::First("project::ShowAuthority"),
    },
    Row {
        load: VSCODE_MACOS,
        contexts: WORKSPACE,
        keys: "cmd-k b w g H",
        expect: Expect::First("project::HandOverAuthority"),
    },
    Row {
        load: VSCODE_MACOS,
        contexts: WORKSPACE,
        keys: "cmd-k b w g f",
        expect: Expect::First("project::RefreshFromRemote"),
    },
    Row {
        load: VSCODE_MACOS,
        contexts: WORKSPACE,
        keys: "cmd-k b w g u",
        expect: Expect::First("project::BreakLock"),
    },
    Row {
        load: VSCODE_MACOS,
        contexts: WORKSPACE,
        keys: "cmd-k b w g B o",
        expect: Expect::First("task::OwnBranch"),
    },
    Row {
        load: VSCODE_MACOS,
        contexts: WORKSPACE,
        keys: "cmd-k b w g B u",
        expect: Expect::First("task::UpdateGroupBranch"),
    },
    Row {
        load: VSCODE_MACOS,
        contexts: WORKSPACE,
        keys: "cmd-k b w g B s",
        expect: Expect::First("task::ShipGroup"),
    },
    Row {
        load: VSCODE_MACOS,
        contexts: WORKSPACE,
        keys: "cmd-k b w g B p",
        expect: Expect::First("task::OpenGroupPullRequest"),
    },
    Row {
        load: VSCODE_MACOS,
        contexts: WORKSPACE,
        keys: "cmd-k b w h",
        expect: Expect::First("artifact::Hide"),
    },
    Row {
        load: VSCODE_MACOS,
        contexts: WORKSPACE,
        keys: "cmd-k b w u",
        expect: Expect::First("artifact::Share"),
    },
    Row {
        load: VSCODE_MACOS,
        contexts: WORKSPACE,
        keys: "cmd-k b w H",
        expect: Expect::First("artifact::HideAll"),
    },
    Row {
        load: VSCODE_MACOS,
        contexts: WORKSPACE,
        keys: "cmd-k b w U",
        expect: Expect::First("artifact::ShareAll"),
    },
    Row {
        load: VSCODE_MACOS,
        contexts: WORKSPACE,
        keys: "cmd-k b w l",
        expect: Expect::First("artifact::Link"),
    },
    Row {
        load: VSCODE_MACOS,
        contexts: WORKSPACE,
        keys: "cmd-k b w i",
        expect: Expect::First("task::ShowDetails"),
    },
    Row {
        load: VSCODE_MACOS,
        contexts: WORKSPACE,
        keys: "cmd-k b w x s",
        expect: Expect::First("task::ShowChecks"),
    },
    Row {
        load: VSCODE_MACOS,
        contexts: WORKSPACE,
        keys: "cmd-k b w x o",
        expect: Expect::First("task::ShowCheckOutput"),
    },
    Row {
        load: VSCODE_MACOS,
        contexts: WORKSPACE,
        keys: "cmd-k b w x e",
        expect: Expect::First("task::EditChecks"),
    },
    Row {
        load: VSCODE_MACOS,
        contexts: WORKSPACE,
        keys: "cmd-k b w x x",
        expect: Expect::First("task::RunChecks"),
    },
    Row {
        load: VSCODE_MACOS,
        contexts: WORKSPACE,
        keys: "cmd-k b w x r",
        expect: Expect::First("task::RunCheck"),
    },
    Row {
        load: VSCODE_MACOS,
        contexts: WORKSPACE,
        keys: "cmd-k b w x k",
        expect: Expect::First("task::CancelChecks"),
    },
    Row {
        load: VSCODE_MACOS,
        contexts: WORKSPACE,
        keys: "cmd-k b w x f",
        expect: Expect::First("checks::FlakyTests"),
    },
    Row {
        load: VSCODE_MACOS,
        contexts: WORKSPACE,
        keys: "ctrl-c w",
        expect: Expect::Unbound,
    },
    // Vim: the flaky tests key under the space leader.
    Row {
        load: VIM,
        contexts: VIM_NORMAL,
        keys: "space w x f",
        expect: Expect::First("checks::FlakyTests"),
    },
    // The flaky tests view keys in every profile.
    Row {
        load: EMACS,
        contexts: FLAKY_VIEW,
        keys: "enter",
        expect: Expect::First("checks::FlakyOpenItem"),
    },
    Row {
        load: EMACS,
        contexts: FLAKY_VIEW,
        keys: "e",
        expect: Expect::First("checks::FlakyEvidence"),
    },
    Row {
        load: EMACS,
        contexts: FLAKY_VIEW,
        keys: "g",
        expect: Expect::First("checks::FlakyRefresh"),
    },
    Row {
        load: EMACS,
        contexts: FLAKY_VIEW,
        keys: "n",
        expect: Expect::First("menu::SelectNext"),
    },
    Row {
        load: EMACS,
        contexts: FLAKY_VIEW,
        keys: "p",
        expect: Expect::First("menu::SelectPrevious"),
    },
    Row {
        load: EMACS,
        contexts: PANE,
        keys: "e",
        expect: Expect::NoneOf(&["checks::FlakyEvidence"]),
    },
    Row {
        load: VSCODE,
        contexts: FLAKY_VIEW,
        keys: "enter",
        expect: Expect::First("checks::FlakyOpenItem"),
    },
    Row {
        load: VSCODE,
        contexts: FLAKY_VIEW,
        keys: "e",
        expect: Expect::First("checks::FlakyEvidence"),
    },
    Row {
        load: VSCODE,
        contexts: FLAKY_VIEW,
        keys: "g",
        expect: Expect::First("checks::FlakyRefresh"),
    },
    Row {
        load: VSCODE,
        contexts: FLAKY_VIEW,
        keys: "n",
        expect: Expect::First("menu::SelectNext"),
    },
    Row {
        load: VSCODE,
        contexts: FLAKY_VIEW,
        keys: "p",
        expect: Expect::First("menu::SelectPrevious"),
    },
    Row {
        load: VSCODE,
        contexts: PANE,
        keys: "e",
        expect: Expect::NoneOf(&["checks::FlakyEvidence"]),
    },
    Row {
        load: VIM,
        contexts: FLAKY_VIEW,
        keys: "enter",
        expect: Expect::First("checks::FlakyOpenItem"),
    },
    Row {
        load: VIM,
        contexts: FLAKY_VIEW,
        keys: "e",
        expect: Expect::First("checks::FlakyEvidence"),
    },
    Row {
        load: VIM,
        contexts: FLAKY_VIEW,
        keys: "g",
        expect: Expect::First("checks::FlakyRefresh"),
    },
    Row {
        load: VIM,
        contexts: FLAKY_VIEW,
        keys: "n",
        expect: Expect::First("menu::SelectNext"),
    },
    Row {
        load: VIM,
        contexts: FLAKY_VIEW,
        keys: "p",
        expect: Expect::First("menu::SelectPrevious"),
    },
    Row {
        load: VIM,
        contexts: PANE,
        keys: "e",
        expect: Expect::NoneOf(&["checks::FlakyEvidence"]),
    },
    // LINUX: ctrl-c keeps the copy bindings of the panels that had them.
    Row {
        load: LINUX,
        contexts: PROJECT_PANEL,
        keys: "ctrl-c",
        expect: Expect::First("project_panel::Copy"),
    },
    Row {
        load: LINUX,
        contexts: MARKDOWN,
        keys: "ctrl-c",
        expect: Expect::First("markdown::Copy"),
    },
    Row {
        load: LINUX,
        contexts: VARIABLE_LIST,
        keys: "ctrl-c",
        expect: Expect::First("variable_list::CopyVariableValue"),
    },
    Row {
        load: LINUX,
        contexts: KEYMAP_EDITOR,
        keys: "ctrl-c",
        expect: Expect::First("keymap_editor::CopyAction"),
    },
    // The picker query editor keeps ctrl-c pending; the exact match is what ctrl-c did before.
    Row {
        load: LINUX,
        contexts: PICKER_QUERY,
        keys: "ctrl-c",
        expect: Expect::FirstAndPending("editor::Copy"),
    },
    Row {
        load: MACOS,
        contexts: PICKER_QUERY,
        keys: "ctrl-c",
        expect: Expect::FirstAndPending("menu::Cancel"),
    },
];

#[cfg(test)]
mod tests {
    use gpui::{KeyBinding, Keymap, TestAppContext};
    use settings::{BaseKeymap, KeymapFile, MetaModifier};

    use super::ROWS;
    use crate::harness::{check, check_census, init, keys_of, resolve};

    const LINUX_FILES: [&str; 2] = ["keymaps/default-linux.json", "keymaps/linux/emacs.json"];
    const MACOS_FILES: [&str; 2] = ["keymaps/default-macos.json", "keymaps/macos/emacs.json"];

    /// Every key sequence of the table and the action it runs.
    const WORK_KEYS: &[(&str, &str)] = &[
        ("ctrl-c w w", "work::Show"),
        ("ctrl-c w G", "work::Graph"),
        ("ctrl-c w n", "task::New"),
        ("ctrl-c w N", "task::NewChild"),
        ("ctrl-c w o", "task::NewOneOff"),
        ("ctrl-c w s", "task::Start"),
        ("ctrl-c w a", "task::Advance"),
        ("ctrl-c w c", "task::Complete"),
        ("ctrl-c w t", "task::Think"),
        ("ctrl-c w m", "task::Mode"),
        ("ctrl-c w f", "task::Focus"),
        ("ctrl-c w e", "task::AddEdge"),
        ("ctrl-c w E", "task::RemoveEdge"),
        ("ctrl-c w W", "task::ShowBlockers"),
        ("ctrl-c w d a", "todo::Add"),
        ("ctrl-c w d k", "todo::Remove"),
        ("ctrl-c w d s", "todo::Skip"),
        ("ctrl-c w d r", "todo::Reopen"),
        ("ctrl-c w d m", "todo::Move"),
        ("ctrl-c w d w", "todo::SetWorkflow"),
        ("ctrl-c w d o", "todo::SetRole"),
        ("ctrl-c w d b", "todo::Start"),
        ("ctrl-c w p n", "project::New"),
        ("ctrl-c w P", "project::Focus"),
        ("ctrl-c w g e", "project::Edit"),
        ("ctrl-c w g w", "project::OpenWorkingCopy"),
        ("ctrl-c w g k", "project::Abandon"),
        ("ctrl-c w g o", "project::OpenRepository"),
        ("ctrl-c w g l", "project::Land"),
        ("ctrl-c w g c", "project::Check"),
        ("ctrl-c w g A", "project::Approve"),
        ("ctrl-c w g V", "project::VerifyApprovals"),
        ("ctrl-c w g h", "project::ShowHistory"),
        ("ctrl-c w g r", "project::Revert"),
        ("ctrl-c w g v", "project::ShowChanges"),
        ("ctrl-c w g s", "project::BackupStatus"),
        ("ctrl-c w g b", "project::BackupNow"),
        ("ctrl-c w g a", "project::AddExisting"),
        ("ctrl-c w g R", "project::Restore"),
        ("ctrl-c w g C", "project::Convert"),
        ("ctrl-c w g m", "task::MoveToProject"),
        ("ctrl-c w g p", "project::ShowAuthority"),
        ("ctrl-c w g H", "project::HandOverAuthority"),
        ("ctrl-c w g f", "project::RefreshFromRemote"),
        ("ctrl-c w g u", "project::BreakLock"),
        ("ctrl-c w g B o", "task::OwnBranch"),
        ("ctrl-c w g B u", "task::UpdateGroupBranch"),
        ("ctrl-c w g B s", "task::ShipGroup"),
        ("ctrl-c w g B p", "task::OpenGroupPullRequest"),
        ("ctrl-c w h", "artifact::Hide"),
        ("ctrl-c w u", "artifact::Share"),
        ("ctrl-c w H", "artifact::HideAll"),
        ("ctrl-c w U", "artifact::ShareAll"),
        ("ctrl-c w l", "artifact::Link"),
        ("ctrl-c w i", "task::ShowDetails"),
        ("ctrl-c w x s", "task::ShowChecks"),
        ("ctrl-c w x o", "task::ShowCheckOutput"),
        ("ctrl-c w x e", "task::EditChecks"),
        ("ctrl-c w x x", "task::RunChecks"),
        ("ctrl-c w x r", "task::RunCheck"),
        ("ctrl-c w x k", "task::CancelChecks"),
        ("ctrl-c w x f", "checks::FlakyTests"),
    ];

    /// The keys under `ctrl-c w g`, with the action each runs.
    const REPOSITORY_KEYS: &[(&str, &str)] = &[
        ("o", "project::OpenRepository"),
        ("a", "project::AddExisting"),
        ("e", "project::Edit"),
        ("w", "project::OpenWorkingCopy"),
        ("l", "project::Land"),
        ("c", "project::Check"),
        ("v", "project::ShowChanges"),
        ("A", "project::Approve"),
        ("V", "project::VerifyApprovals"),
        ("k", "project::Abandon"),
        ("h", "project::ShowHistory"),
        ("r", "project::Revert"),
        ("s", "project::BackupStatus"),
        ("b", "project::BackupNow"),
        ("R", "project::Restore"),
        ("C", "project::Convert"),
        ("m", "task::MoveToProject"),
        ("p", "project::ShowAuthority"),
        ("H", "project::HandOverAuthority"),
        ("f", "project::RefreshFromRemote"),
        ("u", "project::BreakLock"),
    ];

    /// The checks actions that stay in the palette with no key.
    const UNBOUND_CHECKS: &[&str] = &["task::RunChecksClean", "task::ShowCheckSources"];

    /// Commands that stay in the palette with no key.
    const UNBOUND: &[&str] = &[
        "work::FilterTodo",
        "work::FilterKind",
        "work::ShowStale",
        "work::ShowClosed",
        "work::AddRepository",
        "work::EditWorktreeRoot",
        "task::AdvanceOverride",
        "task::Drop",
        "task::Reopen",
        "task::Unfocus",
        "task::Split",
        "task::Edit",
        "task::Move",
        "task::MakeOneOff",
        "task::SetResult",
        "task::ClearResult",
        "task::Retarget",
        "task::SetUnblockPoint",
        "task::SetMergeShip",
        "task::ClearRebase",
        "task::SetDefaultVisibility",
        "task::OpenWorktree",
        "task::OpenPr",
        "task::CopyPath",
        "project::Archive",
        "project::Unarchive",
        "project::OpenFolder",
        "project::ResolveSplit",
        "project::RestoreFrom",
        "project::ConvertAll",
        "project::ShowApprovalKey",
        "project::TrustApprovalKey",
        "project::EnrollApprovalKey",
        "project::ReEnrollApprovalRoot",
        "project::RetireApprovalKey",
        "project::ConfirmPairing",
    ];

    #[gpui::test]
    fn the_work_keys(cx: &mut TestAppContext) {
        init(cx);
        check(cx, "work_keymap_tests", ROWS);
        check_census(cx, "work_keymap_tests", ROWS);
    }

    /// The bindings of a keymap file list, each profile file followed by the specific overrides
    /// every profile loads after its base keymap.
    fn load(paths: &[&str], cx: &TestAppContext) -> Vec<KeyBinding> {
        cx.update(|cx| {
            let mut all = Vec::new();
            for path in paths {
                all.extend(
                    KeymapFile::load_asset(path, None, cx)
                        .unwrap_or_else(|error| panic!("{path}: {error}")),
                );
                let overrides = match *path {
                    "keymaps/linux/emacs.json" => Some("keymaps/specific-overrides.json"),
                    "keymaps/macos/emacs.json" => Some("keymaps/specific-overrides-macos.json"),
                    _ => None,
                };
                if let Some(overrides) = overrides {
                    all.extend(
                        KeymapFile::load_asset(overrides, None, cx)
                            .unwrap_or_else(|error| panic!("{overrides}: {error}")),
                    );
                }
            }
            all
        })
    }

    #[gpui::test]
    fn show_blockers_has_its_own_key_under_ctrl_c_w(cx: &mut TestAppContext) {
        init(cx);
        for paths in [LINUX_FILES, MACOS_FILES] {
            let emacs = paths[1];
            let bindings = load(&paths, cx);
            // No other binding takes the same key sequence, and none sits below it.
            let on_key = bindings
                .iter()
                .filter(|binding| {
                    let strokes: Vec<String> =
                        binding.keystrokes().iter().map(|k| k.unparse()).collect();
                    strokes.starts_with(&[
                        "ctrl-c".to_string(),
                        "w".to_string(),
                        "shift-w".to_string(),
                    ])
                })
                .count();
            assert_eq!(on_key, 1, "{emacs}");
            let count = bindings
                .iter()
                .filter(|binding| binding.action().name() == "task::ShowBlockers")
                .count();
            assert_eq!(count, 1, "{emacs}");
        }
    }

    #[gpui::test]
    fn two_checks_actions_stay_unbound_and_there_are_seven_checks_keys(cx: &mut TestAppContext) {
        init(cx);
        for paths in [LINUX_FILES, MACOS_FILES] {
            let emacs = paths[1];
            let checks_keys = WORK_KEYS
                .iter()
                .filter(|(input, _)| input.starts_with("ctrl-c w x "))
                .count();
            assert_eq!(checks_keys, 7, "{emacs}");
            for binding in &load(&paths, cx) {
                let name = binding.action().name();
                assert!(!UNBOUND_CHECKS.contains(&name), "{emacs}: {name} is bound");
            }
        }
    }

    #[gpui::test]
    fn emacs_leaves_the_other_work_commands_unbound(cx: &mut TestAppContext) {
        init(cx);
        for paths in [LINUX_FILES, MACOS_FILES] {
            let emacs = paths[1];
            let bindings = load(&paths, cx);
            for binding in &bindings {
                let name = binding.action().name();
                // Resolve split is bound only inside the landing view; the table checks that.
                if name == "project::ResolveSplit" {
                    continue;
                }
                assert!(!UNBOUND.contains(&name), "{emacs}: {name} is bound");
            }
            for (_, action) in WORK_KEYS {
                assert!(
                    bindings
                        .iter()
                        .any(|binding| binding.action().name() == *action),
                    "{action}"
                );
            }
        }
    }

    #[gpui::test]
    fn vscode_binds_the_work_keys_only_under_its_leader(cx: &mut TestAppContext) {
        init(cx);
        for (macos, leader) in [(false, "ctrl-k b"), (true, "cmd-k b")] {
            let bindings = cx.update(|cx| {
                settings::profile_key_bindings(
                    BaseKeymap::VSCode,
                    false,
                    macos,
                    MetaModifier::Alt,
                    cx,
                )
            });
            for (input, action) in WORK_KEYS {
                let derived = format!("{leader}{}", input.strip_prefix("ctrl-c").unwrap());
                let expected = crate::harness::normalize_keys(&derived);
                // The work keys under VS Code are exactly the leader forms of the Emacs keys.
                let bound: Vec<String> = bindings
                    .iter()
                    .filter(|binding| binding.action().name() == *action)
                    // Single-key bindings are panel keys from the overrides every profile loads.
                    .filter(|binding| binding.keystrokes().len() > 1)
                    .map(|binding| keys_of(binding).join(" "))
                    .collect();
                assert_eq!(bound, vec![expected], "macos={macos}: {action}");
            }
            for binding in &bindings {
                // The panel keys are in the overrides every profile loads.
                if binding.action().name() == "project::ResolveSplit" {
                    continue;
                }
                assert!(
                    !UNBOUND.contains(&binding.action().name()),
                    "macos={macos}: {}",
                    binding.action().name()
                );
            }
        }
    }

    #[gpui::test]
    fn the_default_keymap_has_no_work_keys(cx: &mut TestAppContext) {
        init(cx);
        for default in ["keymaps/default-linux.json", "keymaps/default-macos.json"] {
            let bindings = load(&[default], cx);
            let keymap = Keymap::new(bindings.clone());
            let contexts = ["Workspace", "Pane"];
            assert!(!resolve(&keymap, "ctrl-c", &contexts).1, "{default}");
            assert!(
                resolve(&keymap, "ctrl-c w", &contexts).0.is_empty(),
                "{default}"
            );
            for binding in &bindings {
                let name = binding.action().name();
                assert!(
                    !["work::", "todo::", "project::", "artifact::", "task::New"]
                        .iter()
                        .any(|prefix| name.starts_with(prefix)),
                    "{default}: {name}"
                );
            }
        }
    }

    #[gpui::test]
    fn every_other_binding_under_ctrl_c_w_g_is_one_of_the_table(cx: &mut TestAppContext) {
        init(cx);
        for paths in [LINUX_FILES, MACOS_FILES] {
            let emacs = paths[1];
            let bindings = load(&paths, cx);
            let under_prefix = bindings
                .iter()
                .filter(|binding| {
                    let keystrokes = binding.keystrokes();
                    keystrokes.len() == 4
                        && keystrokes[..3]
                            .iter()
                            .map(|k| k.unparse())
                            .eq(["ctrl-c", "w", "g"])
                })
                .count();
            assert_eq!(under_prefix, REPOSITORY_KEYS.len(), "{emacs}");
        }
    }

    fn keymap_assets() -> Vec<std::path::PathBuf> {
        fn walk(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
            for entry in std::fs::read_dir(dir).expect("read the keymaps directory") {
                let path = entry.expect("directory entry").path();
                if path.is_dir() {
                    walk(&path, out);
                } else if path.extension().is_some_and(|ext| ext == "json") {
                    out.push(path);
                }
            }
        }
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/keymaps");
        let mut out = Vec::new();
        walk(&root, &mut out);
        out
    }

    #[test]
    fn no_keymap_names_the_work_or_runs_panel_context() {
        let files = keymap_assets();
        assert!(!files.is_empty());
        for path in files {
            let text = std::fs::read_to_string(&path).expect("read keymap");
            for name in ["WorkPanel", "RunsPanel"] {
                assert!(
                    !text.contains(name),
                    "{} still names the {name} context",
                    path.display()
                );
            }
        }
    }
}
