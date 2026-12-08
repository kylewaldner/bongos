//! The roll actions: `workflow: roll` opens the Supervision view at Rolling changes,
//! `roll: mark safe` marks a change safe to run beside the old version, `roll: apply` classifies
//! now and applies, and `workflow: run tests` is the action the test workflow is run with.
//!
//! None writes state here. `roll: mark safe` lands the person's own open working copy with the
//! mark, or sends the host command `supervision` (`RollMark`) to the writer for a landed change;
//! `roll: apply` agrees as the person at this keyboard when this window is the writer, else sends
//! `RollApply` naming the person, which the writer trusts only from a window's peer. Neither reads
//! the person from a setting. The actions are hidden from the command palette while
//! `supervision.enabled` is false.

use std::any::TypeId;
use std::rc::Rc;

use bongos_project_repo::ChangeState;
use bongos_project_repo_model::CompatibilityMark;
use bongos_unattended::decision_command::keyboard_context;
use bongos_work_model::AuthorKind;
use gpui::{Context, Window};
use workspace::Workspace;

use crate::heal_command::HealCommand;
use crate::roll_mark::{RecordedAuthor, decide_open_mark};
use crate::supervision_commands::{send_and_say, show_toast, source_or_toast};
use crate::supervision_source::{StoreSupervision, SupervisionSource};
use crate::supervision_view::{Section, SupervisionView, show_supervision_view};

/// Actions in the `workflow` namespace that belong to supervision.
pub mod workflow {
    use gpui::actions;

    actions!(
        workflow,
        [
            /// Opens the Supervision view at the changes that are still rolling to the lanes.
            Roll,
            /// Runs the tests of the workflow of the project.
            RunTests,
        ]
    );
}

/// Actions in the `roll` namespace.
pub mod roll {
    use gpui::actions;

    actions!(
        roll,
        [
            /// Marks the change at point safe to run beside the old version, with a reason: the
            /// author's own open working copy lands with the mark, a landed change that no lane
            /// has taken gets the mark.
            MarkSafe,
            /// Classifies the landed changes now and applies them; agrees to every ask to stop
            /// every lane first.
            Apply,
        ]
    );
}

/// What `roll: mark safe` says when the point is on no change.
pub const NO_CHANGE_MESSAGE: &str =
    "Put the point on a rolling change in the Supervision view, or open the working copy to mark";
/// What `workflow: run tests` says.
pub const RUN_TESTS_MESSAGE: &str = "Open a workflow's tests folder to run its tests";

/// The actions of this module, for hiding them from the command palette.
pub fn action_types() -> Vec<TypeId> {
    vec![
        TypeId::of::<workflow::Roll>(),
        TypeId::of::<workflow::RunTests>(),
        TypeId::of::<roll::MarkSafe>(),
        TypeId::of::<roll::Apply>(),
    ]
}

/// Opens the Supervision view of `source` at Rolling changes.
pub fn show_rolling(
    source: Rc<dyn SupervisionSource>,
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> gpui::Entity<SupervisionView> {
    let view = show_supervision_view(source, workspace, window, cx);
    view.update(cx, |view, cx| view.show_section(Section::Rolling, cx));
    view
}

fn roll_action(
    workspace: &mut Workspace,
    _: &workflow::Roll,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    if let Some(source) = source_or_toast(workspace, cx) {
        show_rolling(source, workspace, window, cx);
    }
}

fn run_tests_action(
    workspace: &mut Workspace,
    _: &workflow::RunTests,
    _window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    if source_or_toast(workspace, cx).is_some() {
        show_toast(workspace, RUN_TESTS_MESSAGE, cx);
    }
}

fn apply_action(
    workspace: &mut Workspace,
    _: &roll::Apply,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some(source) = source_or_toast(workspace, cx) else {
        return;
    };
    let ctx = keyboard_context(window, cx);
    let agreeing = source.agree(ctx, cx);
    cx.spawn_in(window, async move |workspace, cx| {
        let message = match agreeing.await {
            Ok(message) => message,
            Err(error) => format!("{error:#}"),
        };
        workspace
            .update(cx, |workspace, cx| show_toast(workspace, &message, cx))
            .ok();
    })
    .detach();
}

/// What `roll: mark safe` marks.
enum Target {
    /// The landed change `seq`, which the writer marks.
    Landed(u64),
    /// The open working copy at point.
    Open(
        bongos_project_repo::ProjectRepo,
        bongos_project_repo::ChangeRow,
    ),
}

fn mark_safe_action(
    workspace: &mut Workspace,
    _: &roll::MarkSafe,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some(source) = source_or_toast(workspace, cx) else {
        return;
    };
    let landed = workspace
        .active_item_as::<SupervisionView>(cx)
        .and_then(|view| view.read(cx).change_at_point());
    let target = match landed {
        Some(seq) => Target::Landed(seq),
        None => match bongos_work::change_at_point(workspace, cx) {
            Some((repo, row)) => Target::Open(repo, row),
            None => {
                show_toast(workspace, NO_CHANGE_MESSAGE, cx);
                return;
            }
        },
    };
    bongos_work::ask(
        workspace,
        "Why is it safe to run beside the old version?",
        "",
        false,
        Box::new(move |reason, workspace, window, cx| {
            mark_with_reason(source, target, reason, workspace, window, cx)
        }),
        window,
        cx,
    );
}

fn mark_with_reason(
    source: Rc<StoreSupervision>,
    target: Target,
    reason: String,
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let person = keyboard_context(window, cx).author;
    if person.kind() != AuthorKind::Person {
        show_toast(workspace, "marking a change needs a person at a window", cx);
        return;
    }
    match target {
        Target::Landed(seq) => send_and_say(
            source.as_ref(),
            HealCommand::RollMark {
                seq,
                reason,
                person: person.name,
            },
            |_, _, _, _| {},
            window,
            cx,
        ),
        Target::Open(repo, row) => {
            let author = RecordedAuthor {
                kind: row.author.kind(),
                name: row.author.name.clone(),
            };
            match decide_open_mark(
                &author,
                row.state == ChangeState::Open,
                &person.name,
                &reason,
            ) {
                Ok(CompatibilityMark { safe, reason }) => bongos_work::land_with_mark(
                    repo,
                    row,
                    CompatibilityMark { safe, reason },
                    workspace,
                    window,
                    cx,
                ),
                Err(message) => show_toast(workspace, &message, cx),
            }
        }
    }
}

/// Registers the actions on a workspace.
pub fn register(workspace: &mut Workspace) {
    workspace.register_action(roll_action);
    workspace.register_action(run_tests_action);
    workspace.register_action(apply_action);
    workspace.register_action(mark_safe_action);
}
