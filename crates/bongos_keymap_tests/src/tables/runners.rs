//! The keys of the runners view resolve to its actions in every profile.

use settings::{BaseKeymap, MetaModifier};

use crate::harness::{Expect, Load, Platform, Row};

const EMACS: Load = profile(BaseKeymap::Emacs, false);
const VSCODE: Load = profile(BaseKeymap::VSCode, false);
const VIM: Load = profile(BaseKeymap::Vim, true);

const fn profile(base: BaseKeymap, vim: bool) -> Load {
    Load::Profile {
        base,
        vim,
        platform: Platform::Both,
        meta: MetaModifier::Alt,
    }
}

const VIEW: &[&str] = &["Workspace", "Pane", "RunnersView", "Editor mode=full"];
const OUTSIDE: &[&str] = &["Workspace", "Pane", "Editor mode=full"];
const VIM_VIEW: &[&str] = &[
    "Workspace",
    "Pane",
    "RunnersView",
    "Editor mode=full vim_mode=normal",
];
const VIM_OUTSIDE: &[&str] = &["Workspace", "Pane", "Editor mode=full vim_mode=normal"];

/// Each key resolves to its action in the view, and outside the view it binds nothing of the view.
pub const ROWS: &[Row] = &[
    Row {
        load: EMACS,
        contexts: VIEW,
        keys: "n",
        expect: Expect::First("runners::NextRow"),
    },
    Row {
        load: EMACS,
        contexts: OUTSIDE,
        keys: "n",
        expect: Expect::NotFirst(&["runners::NextRow"]),
    },
    Row {
        load: EMACS,
        contexts: VIEW,
        keys: "p",
        expect: Expect::First("runners::PreviousRow"),
    },
    Row {
        load: EMACS,
        contexts: OUTSIDE,
        keys: "p",
        expect: Expect::NotFirst(&["runners::PreviousRow"]),
    },
    Row {
        load: EMACS,
        contexts: VIEW,
        keys: "N",
        expect: Expect::First("runners::NextGroup"),
    },
    Row {
        load: EMACS,
        contexts: OUTSIDE,
        keys: "N",
        expect: Expect::NotFirst(&["runners::NextGroup"]),
    },
    Row {
        load: EMACS,
        contexts: VIEW,
        keys: "P",
        expect: Expect::First("runners::PreviousGroup"),
    },
    Row {
        load: EMACS,
        contexts: OUTSIDE,
        keys: "P",
        expect: Expect::NotFirst(&["runners::PreviousGroup"]),
    },
    Row {
        load: EMACS,
        contexts: VIEW,
        keys: "alt-n",
        expect: Expect::First("runners::NextGroup"),
    },
    Row {
        load: EMACS,
        contexts: OUTSIDE,
        keys: "alt-n",
        expect: Expect::NotFirst(&["runners::NextGroup"]),
    },
    Row {
        load: EMACS,
        contexts: VIEW,
        keys: "alt-p",
        expect: Expect::First("runners::PreviousGroup"),
    },
    Row {
        load: EMACS,
        contexts: OUTSIDE,
        keys: "alt-p",
        expect: Expect::NotFirst(&["runners::PreviousGroup"]),
    },
    Row {
        load: EMACS,
        contexts: VIEW,
        keys: "<",
        expect: Expect::First("runners::FirstRow"),
    },
    Row {
        load: EMACS,
        contexts: OUTSIDE,
        keys: "<",
        expect: Expect::NotFirst(&["runners::FirstRow"]),
    },
    Row {
        load: EMACS,
        contexts: VIEW,
        keys: ">",
        expect: Expect::First("runners::LastRow"),
    },
    Row {
        load: EMACS,
        contexts: OUTSIDE,
        keys: ">",
        expect: Expect::NotFirst(&["runners::LastRow"]),
    },
    Row {
        load: EMACS,
        contexts: VIEW,
        keys: "tab",
        expect: Expect::First("runners::ToggleGroup"),
    },
    Row {
        load: EMACS,
        contexts: OUTSIDE,
        keys: "tab",
        expect: Expect::NotFirst(&["runners::ToggleGroup"]),
    },
    Row {
        load: EMACS,
        contexts: VIEW,
        keys: "shift-tab",
        expect: Expect::First("runners::CycleGroups"),
    },
    Row {
        load: EMACS,
        contexts: OUTSIDE,
        keys: "shift-tab",
        expect: Expect::NotFirst(&["runners::CycleGroups"]),
    },
    Row {
        load: EMACS,
        contexts: VIEW,
        keys: "+",
        expect: Expect::First("runners::ZoomIn"),
    },
    Row {
        load: EMACS,
        contexts: OUTSIDE,
        keys: "+",
        expect: Expect::NotFirst(&["runners::ZoomIn"]),
    },
    Row {
        load: EMACS,
        contexts: VIEW,
        keys: "-",
        expect: Expect::First("runners::ZoomOut"),
    },
    Row {
        load: EMACS,
        contexts: OUTSIDE,
        keys: "-",
        expect: Expect::NotFirst(&["runners::ZoomOut"]),
    },
    Row {
        load: EMACS,
        contexts: VIEW,
        keys: "[",
        expect: Expect::First("runners::ScrollBack"),
    },
    Row {
        load: EMACS,
        contexts: OUTSIDE,
        keys: "[",
        expect: Expect::NotFirst(&["runners::ScrollBack"]),
    },
    Row {
        load: EMACS,
        contexts: VIEW,
        keys: "]",
        expect: Expect::First("runners::ScrollForward"),
    },
    Row {
        load: EMACS,
        contexts: OUTSIDE,
        keys: "]",
        expect: Expect::NotFirst(&["runners::ScrollForward"]),
    },
    Row {
        load: EMACS,
        contexts: VIEW,
        keys: ".",
        expect: Expect::First("runners::FollowNow"),
    },
    Row {
        load: EMACS,
        contexts: OUTSIDE,
        keys: ".",
        expect: Expect::NotFirst(&["runners::FollowNow"]),
    },
    Row {
        load: EMACS,
        contexts: VIEW,
        keys: "q",
        expect: Expect::First("runners::Bury"),
    },
    Row {
        load: EMACS,
        contexts: OUTSIDE,
        keys: "q",
        expect: Expect::NotFirst(&["runners::Bury"]),
    },
    Row {
        load: EMACS,
        contexts: VIEW,
        keys: "enter",
        expect: Expect::First("runners::OpenRun"),
    },
    Row {
        load: EMACS,
        contexts: OUTSIDE,
        keys: "enter",
        expect: Expect::NotFirst(&["runners::OpenRun"]),
    },
    Row {
        load: EMACS,
        contexts: VIEW,
        keys: "t",
        expect: Expect::First("runners::JumpToTask"),
    },
    Row {
        load: EMACS,
        contexts: OUTSIDE,
        keys: "t",
        expect: Expect::NotFirst(&["runners::JumpToTask"]),
    },
    Row {
        load: EMACS,
        contexts: VIEW,
        keys: "b",
        expect: Expect::First("runners::OpenInBrowser"),
    },
    Row {
        load: EMACS,
        contexts: OUTSIDE,
        keys: "b",
        expect: Expect::NotFirst(&["runners::OpenInBrowser"]),
    },
    Row {
        load: EMACS,
        contexts: VIEW,
        keys: "k",
        expect: Expect::First("runners::CancelRun"),
    },
    Row {
        load: EMACS,
        contexts: OUTSIDE,
        keys: "k",
        expect: Expect::NotFirst(&["runners::CancelRun"]),
    },
    Row {
        load: EMACS,
        contexts: VIEW,
        keys: "g",
        expect: Expect::First("runners::Refresh"),
    },
    Row {
        load: EMACS,
        contexts: OUTSIDE,
        keys: "g",
        expect: Expect::NotFirst(&["runners::Refresh"]),
    },
    Row {
        load: VSCODE,
        contexts: VIEW,
        keys: "n",
        expect: Expect::First("runners::NextRow"),
    },
    Row {
        load: VSCODE,
        contexts: OUTSIDE,
        keys: "n",
        expect: Expect::NotFirst(&["runners::NextRow"]),
    },
    Row {
        load: VSCODE,
        contexts: VIEW,
        keys: "p",
        expect: Expect::First("runners::PreviousRow"),
    },
    Row {
        load: VSCODE,
        contexts: OUTSIDE,
        keys: "p",
        expect: Expect::NotFirst(&["runners::PreviousRow"]),
    },
    Row {
        load: VSCODE,
        contexts: VIEW,
        keys: "N",
        expect: Expect::First("runners::NextGroup"),
    },
    Row {
        load: VSCODE,
        contexts: OUTSIDE,
        keys: "N",
        expect: Expect::NotFirst(&["runners::NextGroup"]),
    },
    Row {
        load: VSCODE,
        contexts: VIEW,
        keys: "P",
        expect: Expect::First("runners::PreviousGroup"),
    },
    Row {
        load: VSCODE,
        contexts: OUTSIDE,
        keys: "P",
        expect: Expect::NotFirst(&["runners::PreviousGroup"]),
    },
    Row {
        load: VSCODE,
        contexts: VIEW,
        keys: "alt-n",
        expect: Expect::First("runners::NextGroup"),
    },
    Row {
        load: VSCODE,
        contexts: OUTSIDE,
        keys: "alt-n",
        expect: Expect::NotFirst(&["runners::NextGroup"]),
    },
    Row {
        load: VSCODE,
        contexts: VIEW,
        keys: "alt-p",
        expect: Expect::First("runners::PreviousGroup"),
    },
    Row {
        load: VSCODE,
        contexts: OUTSIDE,
        keys: "alt-p",
        expect: Expect::NotFirst(&["runners::PreviousGroup"]),
    },
    Row {
        load: VSCODE,
        contexts: VIEW,
        keys: "<",
        expect: Expect::First("runners::FirstRow"),
    },
    Row {
        load: VSCODE,
        contexts: OUTSIDE,
        keys: "<",
        expect: Expect::NotFirst(&["runners::FirstRow"]),
    },
    Row {
        load: VSCODE,
        contexts: VIEW,
        keys: ">",
        expect: Expect::First("runners::LastRow"),
    },
    Row {
        load: VSCODE,
        contexts: OUTSIDE,
        keys: ">",
        expect: Expect::NotFirst(&["runners::LastRow"]),
    },
    Row {
        load: VSCODE,
        contexts: VIEW,
        keys: "tab",
        expect: Expect::First("runners::ToggleGroup"),
    },
    Row {
        load: VSCODE,
        contexts: OUTSIDE,
        keys: "tab",
        expect: Expect::NotFirst(&["runners::ToggleGroup"]),
    },
    Row {
        load: VSCODE,
        contexts: VIEW,
        keys: "shift-tab",
        expect: Expect::First("runners::CycleGroups"),
    },
    Row {
        load: VSCODE,
        contexts: OUTSIDE,
        keys: "shift-tab",
        expect: Expect::NotFirst(&["runners::CycleGroups"]),
    },
    Row {
        load: VSCODE,
        contexts: VIEW,
        keys: "+",
        expect: Expect::First("runners::ZoomIn"),
    },
    Row {
        load: VSCODE,
        contexts: OUTSIDE,
        keys: "+",
        expect: Expect::NotFirst(&["runners::ZoomIn"]),
    },
    Row {
        load: VSCODE,
        contexts: VIEW,
        keys: "-",
        expect: Expect::First("runners::ZoomOut"),
    },
    Row {
        load: VSCODE,
        contexts: OUTSIDE,
        keys: "-",
        expect: Expect::NotFirst(&["runners::ZoomOut"]),
    },
    Row {
        load: VSCODE,
        contexts: VIEW,
        keys: "[",
        expect: Expect::First("runners::ScrollBack"),
    },
    Row {
        load: VSCODE,
        contexts: OUTSIDE,
        keys: "[",
        expect: Expect::NotFirst(&["runners::ScrollBack"]),
    },
    Row {
        load: VSCODE,
        contexts: VIEW,
        keys: "]",
        expect: Expect::First("runners::ScrollForward"),
    },
    Row {
        load: VSCODE,
        contexts: OUTSIDE,
        keys: "]",
        expect: Expect::NotFirst(&["runners::ScrollForward"]),
    },
    Row {
        load: VSCODE,
        contexts: VIEW,
        keys: ".",
        expect: Expect::First("runners::FollowNow"),
    },
    Row {
        load: VSCODE,
        contexts: OUTSIDE,
        keys: ".",
        expect: Expect::NotFirst(&["runners::FollowNow"]),
    },
    Row {
        load: VSCODE,
        contexts: VIEW,
        keys: "q",
        expect: Expect::First("runners::Bury"),
    },
    Row {
        load: VSCODE,
        contexts: OUTSIDE,
        keys: "q",
        expect: Expect::NotFirst(&["runners::Bury"]),
    },
    Row {
        load: VSCODE,
        contexts: VIEW,
        keys: "enter",
        expect: Expect::First("runners::OpenRun"),
    },
    Row {
        load: VSCODE,
        contexts: OUTSIDE,
        keys: "enter",
        expect: Expect::NotFirst(&["runners::OpenRun"]),
    },
    Row {
        load: VSCODE,
        contexts: VIEW,
        keys: "t",
        expect: Expect::First("runners::JumpToTask"),
    },
    Row {
        load: VSCODE,
        contexts: OUTSIDE,
        keys: "t",
        expect: Expect::NotFirst(&["runners::JumpToTask"]),
    },
    Row {
        load: VSCODE,
        contexts: VIEW,
        keys: "b",
        expect: Expect::First("runners::OpenInBrowser"),
    },
    Row {
        load: VSCODE,
        contexts: OUTSIDE,
        keys: "b",
        expect: Expect::NotFirst(&["runners::OpenInBrowser"]),
    },
    Row {
        load: VSCODE,
        contexts: VIEW,
        keys: "k",
        expect: Expect::First("runners::CancelRun"),
    },
    Row {
        load: VSCODE,
        contexts: OUTSIDE,
        keys: "k",
        expect: Expect::NotFirst(&["runners::CancelRun"]),
    },
    Row {
        load: VSCODE,
        contexts: VIEW,
        keys: "g",
        expect: Expect::First("runners::Refresh"),
    },
    Row {
        load: VSCODE,
        contexts: OUTSIDE,
        keys: "g",
        expect: Expect::NotFirst(&["runners::Refresh"]),
    },
    Row {
        load: VIM,
        contexts: VIM_VIEW,
        keys: "n",
        expect: Expect::First("runners::NextRow"),
    },
    Row {
        load: VIM,
        contexts: VIM_OUTSIDE,
        keys: "n",
        expect: Expect::NotFirst(&["runners::NextRow"]),
    },
    Row {
        load: VIM,
        contexts: VIM_VIEW,
        keys: "p",
        expect: Expect::First("runners::PreviousRow"),
    },
    Row {
        load: VIM,
        contexts: VIM_OUTSIDE,
        keys: "p",
        expect: Expect::NotFirst(&["runners::PreviousRow"]),
    },
    Row {
        load: VIM,
        contexts: VIM_VIEW,
        keys: "N",
        expect: Expect::First("runners::NextGroup"),
    },
    Row {
        load: VIM,
        contexts: VIM_OUTSIDE,
        keys: "N",
        expect: Expect::NotFirst(&["runners::NextGroup"]),
    },
    Row {
        load: VIM,
        contexts: VIM_VIEW,
        keys: "P",
        expect: Expect::First("runners::PreviousGroup"),
    },
    Row {
        load: VIM,
        contexts: VIM_OUTSIDE,
        keys: "P",
        expect: Expect::NotFirst(&["runners::PreviousGroup"]),
    },
    Row {
        load: VIM,
        contexts: VIM_VIEW,
        keys: "alt-n",
        expect: Expect::First("runners::NextGroup"),
    },
    Row {
        load: VIM,
        contexts: VIM_OUTSIDE,
        keys: "alt-n",
        expect: Expect::NotFirst(&["runners::NextGroup"]),
    },
    Row {
        load: VIM,
        contexts: VIM_VIEW,
        keys: "alt-p",
        expect: Expect::First("runners::PreviousGroup"),
    },
    Row {
        load: VIM,
        contexts: VIM_OUTSIDE,
        keys: "alt-p",
        expect: Expect::NotFirst(&["runners::PreviousGroup"]),
    },
    Row {
        load: VIM,
        contexts: VIM_VIEW,
        keys: "<",
        expect: Expect::First("runners::FirstRow"),
    },
    Row {
        load: VIM,
        contexts: VIM_OUTSIDE,
        keys: "<",
        expect: Expect::NotFirst(&["runners::FirstRow"]),
    },
    Row {
        load: VIM,
        contexts: VIM_VIEW,
        keys: ">",
        expect: Expect::First("runners::LastRow"),
    },
    Row {
        load: VIM,
        contexts: VIM_OUTSIDE,
        keys: ">",
        expect: Expect::NotFirst(&["runners::LastRow"]),
    },
    Row {
        load: VIM,
        contexts: VIM_VIEW,
        keys: "tab",
        expect: Expect::First("runners::ToggleGroup"),
    },
    Row {
        load: VIM,
        contexts: VIM_OUTSIDE,
        keys: "tab",
        expect: Expect::NotFirst(&["runners::ToggleGroup"]),
    },
    Row {
        load: VIM,
        contexts: VIM_VIEW,
        keys: "shift-tab",
        expect: Expect::First("runners::CycleGroups"),
    },
    Row {
        load: VIM,
        contexts: VIM_OUTSIDE,
        keys: "shift-tab",
        expect: Expect::NotFirst(&["runners::CycleGroups"]),
    },
    Row {
        load: VIM,
        contexts: VIM_VIEW,
        keys: "+",
        expect: Expect::First("runners::ZoomIn"),
    },
    Row {
        load: VIM,
        contexts: VIM_OUTSIDE,
        keys: "+",
        expect: Expect::NotFirst(&["runners::ZoomIn"]),
    },
    Row {
        load: VIM,
        contexts: VIM_VIEW,
        keys: "-",
        expect: Expect::First("runners::ZoomOut"),
    },
    Row {
        load: VIM,
        contexts: VIM_OUTSIDE,
        keys: "-",
        expect: Expect::NotFirst(&["runners::ZoomOut"]),
    },
    Row {
        load: VIM,
        contexts: VIM_VIEW,
        keys: "[",
        expect: Expect::First("runners::ScrollBack"),
    },
    Row {
        load: VIM,
        contexts: VIM_OUTSIDE,
        keys: "[",
        expect: Expect::NotFirst(&["runners::ScrollBack"]),
    },
    Row {
        load: VIM,
        contexts: VIM_VIEW,
        keys: "]",
        expect: Expect::First("runners::ScrollForward"),
    },
    Row {
        load: VIM,
        contexts: VIM_OUTSIDE,
        keys: "]",
        expect: Expect::NotFirst(&["runners::ScrollForward"]),
    },
    Row {
        load: VIM,
        contexts: VIM_VIEW,
        keys: ".",
        expect: Expect::First("runners::FollowNow"),
    },
    Row {
        load: VIM,
        contexts: VIM_OUTSIDE,
        keys: ".",
        expect: Expect::NotFirst(&["runners::FollowNow"]),
    },
    Row {
        load: VIM,
        contexts: VIM_VIEW,
        keys: "q",
        expect: Expect::First("runners::Bury"),
    },
    Row {
        load: VIM,
        contexts: VIM_OUTSIDE,
        keys: "q",
        expect: Expect::NotFirst(&["runners::Bury"]),
    },
    Row {
        load: VIM,
        contexts: VIM_VIEW,
        keys: "enter",
        expect: Expect::First("runners::OpenRun"),
    },
    Row {
        load: VIM,
        contexts: VIM_OUTSIDE,
        keys: "enter",
        expect: Expect::NotFirst(&["runners::OpenRun"]),
    },
    Row {
        load: VIM,
        contexts: VIM_VIEW,
        keys: "t",
        expect: Expect::First("runners::JumpToTask"),
    },
    Row {
        load: VIM,
        contexts: VIM_OUTSIDE,
        keys: "t",
        expect: Expect::NotFirst(&["runners::JumpToTask"]),
    },
    Row {
        load: VIM,
        contexts: VIM_VIEW,
        keys: "b",
        expect: Expect::First("runners::OpenInBrowser"),
    },
    Row {
        load: VIM,
        contexts: VIM_OUTSIDE,
        keys: "b",
        expect: Expect::NotFirst(&["runners::OpenInBrowser"]),
    },
    Row {
        load: VIM,
        contexts: VIM_VIEW,
        keys: "k",
        expect: Expect::First("runners::CancelRun"),
    },
    Row {
        load: VIM,
        contexts: VIM_OUTSIDE,
        keys: "k",
        expect: Expect::NotFirst(&["runners::CancelRun"]),
    },
    Row {
        load: VIM,
        contexts: VIM_VIEW,
        keys: "g",
        expect: Expect::First("runners::Refresh"),
    },
    Row {
        load: VIM,
        contexts: VIM_OUTSIDE,
        keys: "g",
        expect: Expect::NotFirst(&["runners::Refresh"]),
    },
];

#[cfg(test)]
mod tests {
    use gpui::TestAppContext;

    use super::ROWS;
    use crate::harness::{check, check_census, init};

    #[gpui::test]
    fn runners_view_keys_resolve_in_every_profile(cx: &mut TestAppContext) {
        init(cx);
        check(cx, "runners_keymap_tests", ROWS);
        check_census(cx, "runners_keymap_tests", ROWS);
    }
}
