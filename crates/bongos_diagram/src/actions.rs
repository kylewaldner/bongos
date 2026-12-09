//! The `diagram` actions, hidden from the command palette while `diagram.enabled` is false. While it
//! is false each handler only says that diagrams are off and nothing else runs. The two actions
//! other features offer for diagrams, `review: set node click` and `review: show in diagram`, are
//! declared here too, so the review crate never depends on this one.

use std::any::TypeId;

use command_palette_hooks::CommandPaletteFilter;
#[cfg(test)]
use gpui::Global;
use gpui::{App, Context, Window};
use settings::{Settings as _, SettingsStore};
use workspace::notifications::NotificationId;
use workspace::{Toast, Workspace};

use crate::DiagramSettings;

/// Declares every action of the `diagram` namespace in three groups: `ignored` ones have no use for
/// a prefix argument, `reads` ones take it themselves, and `counted` ones carry a `count` field the
/// prefix argument fills. Also generates the lists of names, the palette types and the handlers.
macro_rules! define_actions {
    (
        ignored: [$($ignored:ident),* $(,)?],
        reads: [$($reads:ident),* $(,)?],
        counted: [$($counted:ident),* $(,)?] $(,)?
    ) => {
        gpui::actions!(diagram, [$($ignored,)* $($reads,)*]);

        $(
            #[derive(
                PartialEq, Clone, Default, serde::Deserialize, schemars::JsonSchema, gpui::Action,
            )]
            #[action(namespace = diagram)]
            #[serde(deny_unknown_fields)]
            pub struct $counted {
                /// How many to move; 1 when absent. The prefix argument fills it.
                #[serde(default)]
                pub count: Option<u32>,
            }
        )*

        /// Names of the actions that have no use for a prefix argument.
        pub const IGNORED: &[&str] = &[$(concat!("diagram::", stringify!($ignored))),*];

        /// Names of the actions that read the prefix argument themselves.
        pub const READS: &[&str] = &[$(concat!("diagram::", stringify!($reads))),*];

        /// Names of the actions with a `count` field.
        pub const COUNTED: &[&str] = &[$(concat!("diagram::", stringify!($counted))),*];

        fn diagram_types() -> Vec<TypeId> {
            vec![
                $(TypeId::of::<$ignored>(),)*
                $(TypeId::of::<$reads>(),)*
                $(TypeId::of::<$counted>(),)*
            ]
        }

        fn register_diagram_handlers(workspace: &mut Workspace) {
            $(register_action::<$ignored>(workspace);)*
            $(register_action::<$reads>(workspace);)*
            $(register_action::<$counted>(workspace);)*
        }
    };
}

define_actions!(
    ignored: [
        Regenerate,
        Open,
        List,
        SendToChat,
        RevealFiles,
        ToggleHumanOnly,
        Expand,
        Collapse,
        ExpandAll,
        CollapseAll,
        OpenCode,
        OpenDiff,
        Focus,
        AddNote,
        ShowNotes,
        Fit,
        FitSelection,
        SearchBoxes,
        ToggleMinimap,
        ToggleDirection,
        ListStale,
        RebindAllMoved,
        AcceptProposals,
        ClearSelection,
        Close,
        ToggleStrip,
        ExitFocus,
    ],
    reads: [Generate, AutoLayout, Rebind],
    counted: [
        SelectNextBox,
        SelectPreviousBox,
        SelectUp,
        SelectDown,
        SelectLeft,
        SelectRight,
        FollowEdgeOut,
        FollowEdgeIn,
        SelectParent,
        SelectFirstChild,
        FocusNext,
        FocusPrevious,
        FocusParent,
        FocusChild,
        PanUp,
        PanDown,
        PanLeft,
        PanRight,
        PanLargeUp,
        PanLargeDown,
        PanLargeLeft,
        PanLargeRight,
        ZoomIn,
        ZoomOut,
    ],
);

/// The actions of the `review` namespace that belong to diagrams.
pub mod review {
    gpui::actions!(
        review,
        [
            /// Review: set what clicking a box of a diagram opens.
            SetNodeClick,
            /// Review: show the file at the cursor in the diagram.
            ShowInDiagram,
        ]
    );

    /// Names of these actions.
    pub const NAMES: &[&str] = &["review::SetNodeClick", "review::ShowInDiagram"];
}

/// Every action of diagrams, for hiding them from the command palette.
pub fn action_types() -> Vec<TypeId> {
    let mut types = diagram_types();
    types.push(TypeId::of::<review::SetNodeClick>());
    types.push(TypeId::of::<review::ShowInDiagram>());
    types
}

/// Hides the actions of diagrams from the command palette while `diagram.enabled` is false and
/// shows them while it is true. Call after `command_palette_hooks::init`.
pub fn init_palette(cx: &mut App) {
    sync_palette(cx);
    cx.observe_global::<SettingsStore>(sync_palette).detach();
}

fn sync_palette(cx: &mut App) {
    let enabled = DiagramSettings::get_global(cx).enabled;
    let types = action_types();
    CommandPaletteFilter::update_global(cx, |filter, _| {
        if enabled {
            filter.show_action_types(&types);
        } else {
            filter.hide_action_types(&types);
        }
    });
}

/// A toast of the diagram commands.
pub struct DiagramToast;

/// The message of the last toast of the diagram commands, for tests.
#[cfg(test)]
pub(crate) struct LastToast(pub String);

#[cfg(test)]
impl Global for LastToast {}

/// The toast a command shows while `diagram.enabled` is false.
pub const OFF_MESSAGE: &str = "Diagrams are off (diagram.enabled)";

pub(crate) fn show_toast(workspace: &mut Workspace, message: String, cx: &mut Context<Workspace>) {
    #[cfg(test)]
    cx.set_global(LastToast(message.clone()));
    workspace.show_toast(
        Toast::new(NotificationId::unique::<DiagramToast>(), message),
        cx,
    );
}

/// Registers the handler of `A`: the off toast while `diagram.enabled` is false, else nothing yet.
fn register_action<A: gpui::Action>(workspace: &mut Workspace) {
    workspace.register_action(
        |workspace, _: &A, _: &mut Window, cx: &mut Context<Workspace>| {
            if !DiagramSettings::get_global(cx).enabled {
                show_toast(workspace, OFF_MESSAGE.to_string(), cx);
            }
        },
    );
}

/// Registers the handlers of the actions of diagrams on `workspace`.
pub fn register(workspace: &mut Workspace) {
    register_diagram_handlers(workspace);
    register_action::<review::SetNodeClick>(workspace);
    register_action::<review::ShowInDiagram>(workspace);
}
