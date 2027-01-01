//! The `heal: promote` action: for the landed heal in front (the newest landed row of the heal
//! log), asks whether to copy the healed definition into the user-level workflows or to write a
//! patch for the shipped default, then runs [`bongos_supervision::heal::heal_promote::promote`].
//!
//! A copy is shown before it is written: the diff of what it changes in the user-level workflows
//! is written to a file and opened, and the person answers whether to copy it. A patch is written
//! and opened. The actions are hidden from the command palette while `supervision.enabled` is
//! false, like the other heal actions.

use std::fs;

use bongos_supervision_model::FileSet;
use bongos_workflow_model::LayerDirs;
use gpui::{Context, Window};
use workspace::{OpenOptions, Workspace};

use crate::supervision_commands::{Promote, show_toast, source_or_toast};
use bongos_supervision::heal::heal_promote::{
    CHOICE_QUESTION, PromoteChoice, PromoteHeal, offered,
};
#[cfg(test)]
pub use bongos_supervision::heal::heal_promote_engine::read_tree;
pub use bongos_supervision::heal::heal_promote_engine::{
    COPY_QUESTION, NO_LANDED_HEAL_MESSAGE, copy_diff, copy_diff_path, heal_in_front, parse_choice,
    parse_yes, promote_heal_of, run_promote,
};
use bongos_supervision::supervision_source::SupervisionSource;
use bongos_supervision::watch::supervision_participant::system_clock;

pub(crate) fn promote_action(
    workspace: &mut Workspace,
    _: &Promote,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some(source) = source_or_toast(workspace, cx) else {
        return;
    };
    let log = match source.input(system_clock()(), cx) {
        Ok(input) => input.rows.log,
        Err(error) => {
            show_toast(workspace, &format!("{error:#}"), cx);
            return;
        }
    };
    let Some(row) = heal_in_front(&log) else {
        show_toast(workspace, NO_LANDED_HEAL_MESSAGE, cx);
        return;
    };
    let dirs = cx
        .try_global::<bongos_workflow::WorkflowEngine>()
        .and_then(|engine| engine.wiring().resolver_dirs())
        .unwrap_or_default();
    let (heal, folder) = promote_heal_of(row, &dirs);
    if let Err(message) = offered(&heal) {
        show_toast(workspace, &message, cx);
        return;
    }
    let title = format!("{CHOICE_QUESTION} (copy or patch)");
    bongos_work::ask(
        workspace,
        title,
        "",
        false,
        Box::new(move |text, workspace, window, cx| {
            let Some(choice) = parse_choice(&text) else {
                show_toast(workspace, "Answer copy or patch", cx);
                return;
            };
            let project = source.workflow_files(&folder);
            if choice == PromoteChoice::Patch {
                finish_promote(&heal, project, &dirs, choice, true, workspace, window, cx);
                return;
            }
            // A copy is shown first: its diff is opened, then the person answers.
            let shown = copy_diff(&heal, &project, &dirs).and_then(|text| {
                let path = copy_diff_path(paths::data_dir(), &heal);
                if let Some(parent) = path.parent() {
                    fs::create_dir_all(parent)?;
                }
                fs::write(&path, text)?;
                Ok(path)
            });
            match shown {
                Ok(path) => {
                    workspace
                        .open_abs_path(path, OpenOptions::default(), window, cx)
                        .detach();
                }
                Err(error) => {
                    show_toast(workspace, &format!("{error:#}"), cx);
                    return;
                }
            }
            bongos_work::ask(
                workspace,
                COPY_QUESTION,
                "",
                false,
                Box::new(move |text, workspace, window, cx| {
                    let Some(yes) = parse_yes(&text) else {
                        show_toast(workspace, "Answer yes or no", cx);
                        return;
                    };
                    finish_promote(&heal, project, &dirs, choice, yes, workspace, window, cx);
                }),
                window,
                cx,
            );
        }),
        window,
        cx,
    );
}

/// Runs the promote the person chose and confirmed, and says what it did.
#[allow(clippy::too_many_arguments)]
fn finish_promote(
    heal: &PromoteHeal,
    project: FileSet,
    dirs: &LayerDirs,
    choice: PromoteChoice,
    confirmed: bool,
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    match run_promote(heal, project, dirs, paths::data_dir(), choice, confirmed) {
        Ok((outcome, opened)) => {
            show_toast(workspace, &outcome.message(), cx);
            if let Some(path) = opened {
                workspace
                    .open_abs_path(path, OpenOptions::default(), window, cx)
                    .detach();
            }
        }
        Err(error) => show_toast(workspace, &format!("{error:#}"), cx),
    }
}
