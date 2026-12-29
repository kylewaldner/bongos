//! The `task` and `proposal` actions of the task builder, hidden from the command palette while
//! `task_builder.enabled` is false, and their handlers. While it is false each handler only says
//! that the task builder is off. While it is true `task: plan` and `task: new without plan` work
//! (see [`crate::plan`]), `task: show proposal`, `task: edit proposal` and the proposal view's
//! actions work (see [`crate::view`] and [`crate::choose`]), `task: apply proposal` and `task:
//! reject proposal` work (see [`crate::apply`]), and `task: propose` and `task: toggle auto
//! apply` work (see [`crate::propose`] and [`crate::auto_apply`]). The keys are bound in the
//! Emacs keymaps, not here.

use std::any::TypeId;

use command_palette_hooks::{FeatureGate, register_gated_action};
use gpui::{App, Context, Window};
use settings::Settings as _;
use workspace::Toast;
use workspace::Workspace;
use workspace::notifications::NotificationId;

#[cfg(debug_assertions)]
use crate::dump;
use crate::{TaskBuilderSettings, apply, auto_apply, choose, plan, preview_view, propose, view};

/// New actions in the `task` namespace, shared with the work tree's and Zed's task runner; no
/// name collides.
pub mod task {
    use gpui::actions;

    actions!(
        task,
        [
            /// Starts or shows the plan chat of a task.
            Plan,
            /// Writes the next proposal file of a task and asks the chat to edit it.
            Propose,
            /// Shows the preview of the proposal of a task.
            ShowProposal,
            /// Opens the proposal file of a task.
            EditProposal,
            /// Applies the proposal of a task.
            ApplyProposal,
            /// Rejects the proposal of a task.
            RejectProposal,
            /// Creates a task without the plan todo.
            NewWithoutPlan,
            /// Turns the automatic apply of proposals on or off for a project.
            ToggleAutoApply,
        ]
    );
}

/// Actions in the `proposal` namespace: the keys of the proposal view and the debug dumps.
pub mod proposal {
    use gpui::actions;

    actions!(
        proposal,
        [
            /// Opens the task under the cursor in the proposal view.
            Descend,
            /// Goes up to the parent in the proposal view.
            Up,
        ]
    );

    #[cfg(debug_assertions)]
    actions!(
        proposal,
        [
            /// Debug builds only: writes the text of the proposal view to `proposal-view.txt` in
            /// the logs directory.
            DumpView,
            /// Debug builds only: writes the text of the proposal preview to
            /// `proposal-preview.txt` in the logs directory.
            DumpPreview,
        ]
    );
}

/// Actions in the `builder` namespace. None has a key binding.
pub mod builder {
    use gpui::actions;

    actions!(
        builder,
        [
            /// Adds the edge offered on the cursor's line of the preview to the proposal.
            AcceptEdgeOffer,
        ]
    );
}

/// Every action of the builder, for hiding them from the command palette.
pub fn action_types() -> Vec<TypeId> {
    #[allow(unused_mut)]
    let mut types = vec![
        TypeId::of::<task::Plan>(),
        TypeId::of::<task::Propose>(),
        TypeId::of::<task::ShowProposal>(),
        TypeId::of::<task::EditProposal>(),
        TypeId::of::<task::ApplyProposal>(),
        TypeId::of::<task::RejectProposal>(),
        TypeId::of::<task::NewWithoutPlan>(),
        TypeId::of::<task::ToggleAutoApply>(),
        TypeId::of::<proposal::Descend>(),
        TypeId::of::<proposal::Up>(),
        TypeId::of::<builder::AcceptEdgeOffer>(),
    ];
    #[cfg(debug_assertions)]
    {
        types.push(TypeId::of::<proposal::DumpView>());
        types.push(TypeId::of::<proposal::DumpPreview>());
    }
    types
}

/// The palette gate of the builder's actions: shown while `task_builder.enabled` is true.
fn palette_gate() -> FeatureGate {
    FeatureGate::new("task_builder", action_types(), builder_enabled)
}

/// Hides the builder's actions from the command palette while `task_builder.enabled` is false and
/// shows them while it is true. [`crate::init`] calls it; calling it again does nothing.
pub fn init_palette(cx: &mut App) {
    palette_gate().install(cx);
}

fn builder_enabled(cx: &App) -> bool {
    TaskBuilderSettings::get_global(cx).enabled
}

/// A toast of the builder's commands.
pub struct BuilderToast;

/// The message of the last toast of the builder, for tests.
#[cfg(test)]
pub(crate) struct LastToast(pub String);

#[cfg(test)]
impl gpui::Global for LastToast {}

/// The toast a command shows while `task_builder.enabled` is false.
pub(crate) const OFF_MESSAGE: &str = "The task builder is off (task_builder.enabled)";

pub(crate) fn show_toast(workspace: &mut Workspace, message: String, cx: &mut Context<Workspace>) {
    #[cfg(test)]
    cx.set_global(LastToast(message.clone()));
    workspace.show_toast(
        Toast::new(NotificationId::unique::<BuilderToast>(), message),
        cx,
    );
}

fn show_off_toast(workspace: &mut Workspace, _: &mut Window, cx: &mut Context<Workspace>) {
    show_toast(workspace, OFF_MESSAGE.to_string(), cx);
}

/// Registers the handler of `$action`: the off toast while `task_builder.enabled` is false,
/// `$run` while it is true.
macro_rules! register_with {
    ($workspace:expr, $action:ty, $run:path) => {
        register_gated_action::<$action>(
            $workspace,
            builder_enabled,
            show_off_toast,
            |workspace, _, window, cx| $run(workspace, window, cx),
        )
    };
}

/// Registers the handlers of the builder's actions on `workspace`.
pub fn register(workspace: &mut Workspace) {
    register_with!(workspace, task::Plan, plan::plan);
    register_with!(workspace, task::Propose, propose::propose);
    register_with!(workspace, task::ShowProposal, view::show_proposal);
    register_with!(workspace, task::EditProposal, choose::edit_proposal);
    register_with!(workspace, task::ApplyProposal, apply::apply_proposal);
    register_with!(workspace, task::RejectProposal, apply::reject_proposal);
    register_with!(workspace, task::NewWithoutPlan, plan::new_without_plan);
    register_with!(
        workspace,
        task::ToggleAutoApply,
        auto_apply::toggle_auto_apply
    );
    register_with!(workspace, proposal::Descend, view::descend_active);
    register_with!(workspace, proposal::Up, view::up_active);
    register_with!(
        workspace,
        builder::AcceptEdgeOffer,
        preview_view::accept_edge_offer
    );
    #[cfg(debug_assertions)]
    {
        register_with!(workspace, proposal::DumpView, dump::dump_view);
        register_with!(workspace, proposal::DumpPreview, dump::dump_preview);
    }
}
