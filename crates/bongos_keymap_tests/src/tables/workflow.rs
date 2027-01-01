//! The workflow key table of the Emacs base keymap: bound in the Emacs base, absent from the
//! default keymaps, and the run view and runs panel keys.

use settings::KeybindSource;

use crate::harness::{Expect, Load, Row};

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

const PANE: &[&str] = &["Workspace", "Pane"];
const RUN_VIEW: &[&str] = &["Workspace", "RunView"];
const RUNS_MODE: &[&str] = &["Workspace", "major_mode=runs-mode"];

/// Every workflow action that has a key in the Emacs base.
const WORKFLOW_ACTIONS: &[&str] = &[
    "workflow::Run",
    "workflow::Pause",
    "workflow::Halt",
    "workflow::Resume",
    "workflow::RetryStep",
    "workflow::Restart",
    "workflow::Cancel",
    "workflow::Approve",
    "workflow::Revise",
    "workflow::OpenLogs",
    "workflow::ShowRuns",
    "workflow::ShowRun",
    "workflow::OpenRunWorktree",
    "workflow::ShowRunDiff",
    "workflow::ClearFinished",
    "workflow::Validate",
    "workflow::New",
    "workflow::EditDefinition",
];

/// The Emacs base binds every workflow key and `C-c f` waits for more, no default base keymap
/// resolves a workflow key to a workflow action, and the run view and the runs panel have their
/// keys. That no default base binds any `workflow::` action at all is `default_base_has_no_workflow_binding`.
pub const ROWS: &[Row] = &[
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c f r",
        expect: Expect::First("workflow::Run"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c f p",
        expect: Expect::First("workflow::Pause"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c f h",
        expect: Expect::First("workflow::Halt"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c f c",
        expect: Expect::First("workflow::Resume"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c f t",
        expect: Expect::First("workflow::RetryStep"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c f R",
        expect: Expect::First("workflow::Restart"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c f k",
        expect: Expect::First("workflow::Cancel"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c f a",
        expect: Expect::First("workflow::Approve"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c f v",
        expect: Expect::First("workflow::Revise"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c f l",
        expect: Expect::First("workflow::OpenLogs"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c f w",
        expect: Expect::First("workflow::ShowRuns"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c f s",
        expect: Expect::First("workflow::ShowRun"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c f o",
        expect: Expect::First("workflow::OpenRunWorktree"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c f d",
        expect: Expect::First("workflow::ShowRunDiff"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c f x",
        expect: Expect::First("workflow::ClearFinished"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c f V",
        expect: Expect::First("workflow::Validate"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c f n",
        expect: Expect::First("workflow::New"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c f e",
        expect: Expect::First("workflow::EditDefinition"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c f",
        expect: Expect::Pending,
    },
    Row {
        load: LINUX_DEFAULT,
        contexts: PANE,
        keys: "ctrl-c f r",
        expect: Expect::NotFirst(WORKFLOW_ACTIONS),
    },
    Row {
        load: LINUX_DEFAULT,
        contexts: PANE,
        keys: "ctrl-c f p",
        expect: Expect::NotFirst(WORKFLOW_ACTIONS),
    },
    Row {
        load: LINUX_DEFAULT,
        contexts: PANE,
        keys: "ctrl-c f h",
        expect: Expect::NotFirst(WORKFLOW_ACTIONS),
    },
    Row {
        load: LINUX_DEFAULT,
        contexts: PANE,
        keys: "ctrl-c f c",
        expect: Expect::NotFirst(WORKFLOW_ACTIONS),
    },
    Row {
        load: LINUX_DEFAULT,
        contexts: PANE,
        keys: "ctrl-c f t",
        expect: Expect::NotFirst(WORKFLOW_ACTIONS),
    },
    Row {
        load: LINUX_DEFAULT,
        contexts: PANE,
        keys: "ctrl-c f R",
        expect: Expect::NotFirst(WORKFLOW_ACTIONS),
    },
    Row {
        load: LINUX_DEFAULT,
        contexts: PANE,
        keys: "ctrl-c f k",
        expect: Expect::NotFirst(WORKFLOW_ACTIONS),
    },
    Row {
        load: LINUX_DEFAULT,
        contexts: PANE,
        keys: "ctrl-c f a",
        expect: Expect::NotFirst(WORKFLOW_ACTIONS),
    },
    Row {
        load: LINUX_DEFAULT,
        contexts: PANE,
        keys: "ctrl-c f v",
        expect: Expect::NotFirst(WORKFLOW_ACTIONS),
    },
    Row {
        load: LINUX_DEFAULT,
        contexts: PANE,
        keys: "ctrl-c f l",
        expect: Expect::NotFirst(WORKFLOW_ACTIONS),
    },
    Row {
        load: LINUX_DEFAULT,
        contexts: PANE,
        keys: "ctrl-c f w",
        expect: Expect::NotFirst(WORKFLOW_ACTIONS),
    },
    Row {
        load: LINUX_DEFAULT,
        contexts: PANE,
        keys: "ctrl-c f s",
        expect: Expect::NotFirst(WORKFLOW_ACTIONS),
    },
    Row {
        load: LINUX_DEFAULT,
        contexts: PANE,
        keys: "ctrl-c f o",
        expect: Expect::NotFirst(WORKFLOW_ACTIONS),
    },
    Row {
        load: LINUX_DEFAULT,
        contexts: PANE,
        keys: "ctrl-c f d",
        expect: Expect::NotFirst(WORKFLOW_ACTIONS),
    },
    Row {
        load: LINUX_DEFAULT,
        contexts: PANE,
        keys: "ctrl-c f x",
        expect: Expect::NotFirst(WORKFLOW_ACTIONS),
    },
    Row {
        load: LINUX_DEFAULT,
        contexts: PANE,
        keys: "ctrl-c f V",
        expect: Expect::NotFirst(WORKFLOW_ACTIONS),
    },
    Row {
        load: LINUX_DEFAULT,
        contexts: PANE,
        keys: "ctrl-c f n",
        expect: Expect::NotFirst(WORKFLOW_ACTIONS),
    },
    Row {
        load: LINUX_DEFAULT,
        contexts: PANE,
        keys: "ctrl-c f e",
        expect: Expect::NotFirst(WORKFLOW_ACTIONS),
    },
    Row {
        load: LINUX,
        contexts: RUN_VIEW,
        keys: "enter",
        expect: Expect::First("workflow::OpenLogs"),
    },
    Row {
        load: LINUX,
        contexts: RUN_VIEW,
        keys: "a",
        expect: Expect::First("workflow::Approve"),
    },
    Row {
        load: LINUX,
        contexts: RUN_VIEW,
        keys: "v",
        expect: Expect::First("workflow::Revise"),
    },
    Row {
        load: LINUX,
        contexts: RUN_VIEW,
        keys: "l",
        expect: Expect::First("workflow::OpenLogs"),
    },
    Row {
        load: LINUX,
        contexts: RUNS_MODE,
        keys: "enter",
        expect: Expect::First("workflow::OpenLogs"),
    },
    Row {
        load: LINUX,
        contexts: RUNS_MODE,
        keys: "a",
        expect: Expect::First("workflow::Approve"),
    },
    Row {
        load: LINUX,
        contexts: RUNS_MODE,
        keys: "v",
        expect: Expect::First("workflow::Revise"),
    },
    Row {
        load: LINUX,
        contexts: RUNS_MODE,
        keys: "l",
        expect: Expect::First("workflow::OpenLogs"),
    },
    Row {
        load: LINUX,
        contexts: RUN_VIEW,
        keys: "g",
        expect: Expect::First("workflow::ToggleGraph"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c f r",
        expect: Expect::First("workflow::Run"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c f p",
        expect: Expect::First("workflow::Pause"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c f h",
        expect: Expect::First("workflow::Halt"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c f c",
        expect: Expect::First("workflow::Resume"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c f t",
        expect: Expect::First("workflow::RetryStep"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c f R",
        expect: Expect::First("workflow::Restart"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c f k",
        expect: Expect::First("workflow::Cancel"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c f a",
        expect: Expect::First("workflow::Approve"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c f v",
        expect: Expect::First("workflow::Revise"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c f l",
        expect: Expect::First("workflow::OpenLogs"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c f w",
        expect: Expect::First("workflow::ShowRuns"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c f s",
        expect: Expect::First("workflow::ShowRun"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c f o",
        expect: Expect::First("workflow::OpenRunWorktree"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c f d",
        expect: Expect::First("workflow::ShowRunDiff"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c f x",
        expect: Expect::First("workflow::ClearFinished"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c f V",
        expect: Expect::First("workflow::Validate"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c f n",
        expect: Expect::First("workflow::New"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c f e",
        expect: Expect::First("workflow::EditDefinition"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c f",
        expect: Expect::Pending,
    },
    Row {
        load: MACOS_DEFAULT,
        contexts: PANE,
        keys: "ctrl-c f r",
        expect: Expect::NotFirst(WORKFLOW_ACTIONS),
    },
    Row {
        load: MACOS_DEFAULT,
        contexts: PANE,
        keys: "ctrl-c f p",
        expect: Expect::NotFirst(WORKFLOW_ACTIONS),
    },
    Row {
        load: MACOS_DEFAULT,
        contexts: PANE,
        keys: "ctrl-c f h",
        expect: Expect::NotFirst(WORKFLOW_ACTIONS),
    },
    Row {
        load: MACOS_DEFAULT,
        contexts: PANE,
        keys: "ctrl-c f c",
        expect: Expect::NotFirst(WORKFLOW_ACTIONS),
    },
    Row {
        load: MACOS_DEFAULT,
        contexts: PANE,
        keys: "ctrl-c f t",
        expect: Expect::NotFirst(WORKFLOW_ACTIONS),
    },
    Row {
        load: MACOS_DEFAULT,
        contexts: PANE,
        keys: "ctrl-c f R",
        expect: Expect::NotFirst(WORKFLOW_ACTIONS),
    },
    Row {
        load: MACOS_DEFAULT,
        contexts: PANE,
        keys: "ctrl-c f k",
        expect: Expect::NotFirst(WORKFLOW_ACTIONS),
    },
    Row {
        load: MACOS_DEFAULT,
        contexts: PANE,
        keys: "ctrl-c f a",
        expect: Expect::NotFirst(WORKFLOW_ACTIONS),
    },
    Row {
        load: MACOS_DEFAULT,
        contexts: PANE,
        keys: "ctrl-c f v",
        expect: Expect::NotFirst(WORKFLOW_ACTIONS),
    },
    Row {
        load: MACOS_DEFAULT,
        contexts: PANE,
        keys: "ctrl-c f l",
        expect: Expect::NotFirst(WORKFLOW_ACTIONS),
    },
    Row {
        load: MACOS_DEFAULT,
        contexts: PANE,
        keys: "ctrl-c f w",
        expect: Expect::NotFirst(WORKFLOW_ACTIONS),
    },
    Row {
        load: MACOS_DEFAULT,
        contexts: PANE,
        keys: "ctrl-c f s",
        expect: Expect::NotFirst(WORKFLOW_ACTIONS),
    },
    Row {
        load: MACOS_DEFAULT,
        contexts: PANE,
        keys: "ctrl-c f o",
        expect: Expect::NotFirst(WORKFLOW_ACTIONS),
    },
    Row {
        load: MACOS_DEFAULT,
        contexts: PANE,
        keys: "ctrl-c f d",
        expect: Expect::NotFirst(WORKFLOW_ACTIONS),
    },
    Row {
        load: MACOS_DEFAULT,
        contexts: PANE,
        keys: "ctrl-c f x",
        expect: Expect::NotFirst(WORKFLOW_ACTIONS),
    },
    Row {
        load: MACOS_DEFAULT,
        contexts: PANE,
        keys: "ctrl-c f V",
        expect: Expect::NotFirst(WORKFLOW_ACTIONS),
    },
    Row {
        load: MACOS_DEFAULT,
        contexts: PANE,
        keys: "ctrl-c f n",
        expect: Expect::NotFirst(WORKFLOW_ACTIONS),
    },
    Row {
        load: MACOS_DEFAULT,
        contexts: PANE,
        keys: "ctrl-c f e",
        expect: Expect::NotFirst(WORKFLOW_ACTIONS),
    },
    Row {
        load: MACOS,
        contexts: RUN_VIEW,
        keys: "enter",
        expect: Expect::First("workflow::OpenLogs"),
    },
    Row {
        load: MACOS,
        contexts: RUN_VIEW,
        keys: "a",
        expect: Expect::First("workflow::Approve"),
    },
    Row {
        load: MACOS,
        contexts: RUN_VIEW,
        keys: "v",
        expect: Expect::First("workflow::Revise"),
    },
    Row {
        load: MACOS,
        contexts: RUN_VIEW,
        keys: "l",
        expect: Expect::First("workflow::OpenLogs"),
    },
    Row {
        load: MACOS,
        contexts: RUNS_MODE,
        keys: "enter",
        expect: Expect::First("workflow::OpenLogs"),
    },
    Row {
        load: MACOS,
        contexts: RUNS_MODE,
        keys: "a",
        expect: Expect::First("workflow::Approve"),
    },
    Row {
        load: MACOS,
        contexts: RUNS_MODE,
        keys: "v",
        expect: Expect::First("workflow::Revise"),
    },
    Row {
        load: MACOS,
        contexts: RUNS_MODE,
        keys: "l",
        expect: Expect::First("workflow::OpenLogs"),
    },
    Row {
        load: MACOS,
        contexts: RUN_VIEW,
        keys: "g",
        expect: Expect::First("workflow::ToggleGraph"),
    },
];

#[cfg(test)]
mod tests {
    use gpui::TestAppContext;

    use super::ROWS;
    use crate::harness::{check, check_census, init};

    use settings::KeymapFile;

    /// Commands that stay in the palette with no key.
    const UNBOUND: &[&str] = &[
        "workflow::RetryStepFresh",
        "workflow::CancelGate",
        "workflow::CopyResumeCommand",
        "workflow::DumpRunView",
        "workflow::DumpEngine",
    ];

    const PROFILES: [[&str; 3]; 2] = [
        [
            "keymaps/default-linux.json",
            "keymaps/linux/emacs.json",
            "keymaps/specific-overrides.json",
        ],
        [
            "keymaps/default-macos.json",
            "keymaps/macos/emacs.json",
            "keymaps/specific-overrides-macos.json",
        ],
    ];

    const DEFAULTS: [&str; 2] = ["keymaps/default-linux.json", "keymaps/default-macos.json"];

    #[gpui::test]
    fn the_workflow_keys(cx: &mut TestAppContext) {
        init(cx);
        check(cx, "workflow_keymap_tests", ROWS);
        check_census(cx, "workflow_keymap_tests", ROWS);
    }

    fn load(paths: &[&str], cx: &TestAppContext) -> Vec<gpui::KeyBinding> {
        cx.update(|cx| {
            let mut all = Vec::new();
            for path in paths {
                all.extend(
                    KeymapFile::load_asset(path, None, cx)
                        .unwrap_or_else(|error| panic!("{path}: {error}")),
                );
            }
            all
        })
    }

    #[gpui::test]
    fn the_commands_that_stay_in_the_palette_have_no_key(cx: &mut TestAppContext) {
        init(cx);
        for paths in PROFILES {
            for binding in &load(&paths, cx) {
                let name = binding.action().name();
                assert!(!UNBOUND.contains(&name), "{}: {name} is bound", paths[1]);
            }
        }
    }

    #[gpui::test]
    fn default_base_has_no_workflow_binding(cx: &mut TestAppContext) {
        init(cx);
        for default in DEFAULTS {
            for binding in &load(&[default], cx) {
                let name = binding.action().name();
                assert!(
                    !name.starts_with("workflow::"),
                    "{default}: {name} is bound"
                );
            }
        }
    }
}
