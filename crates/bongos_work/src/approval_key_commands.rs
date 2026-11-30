//! `project: show approval key` and `project: trust approval key`: a person at a window shows the
//! line naming this machine's approval key, and pastes another machine's line to trust its key.
//! `project: confirm pairing` signs, on this machine, an approval another machine without a key
//! store asked for. All are unbound; the work lives in `bongos_approvals::window` and
//! `bongos_approvals::pairing`.

use std::any::TypeId;
use std::rc::Rc;

use bongos_approvals::pairing::{self, ConfirmScreen};
use bongos_approvals::window::{self as approval_keys, Trusted};
use bongos_approvals_model::ApprovalStatement;
use gpui::{App, ClipboardItem, Context, Window};
use util::ResultExt as _;
use workspace::Workspace;

use crate::actions::project;
use crate::commands::{keyboard_author, show_toast};
use crate::modals;
use crate::project_repos::open_repos;

pub fn register(workspace: &mut Workspace) {
    workspace
        .register_action(|w, _: &project::ShowApprovalKey, window, cx| {
            show_approval_key(w, window, cx)
        })
        .register_action(|w, _: &project::TrustApprovalKey, window, cx| {
            trust_approval_key(w, window, cx)
        })
        .register_action(|w, _: &project::ConfirmPairing, window, cx| {
            confirm_pairing(w, window, cx)
        });
}

/// The actions of this module, shown in the palette only while project repositories are.
pub fn action_types() -> Vec<TypeId> {
    vec![
        TypeId::of::<project::ShowApprovalKey>(),
        TypeId::of::<project::TrustApprovalKey>(),
        TypeId::of::<project::ConfirmPairing>(),
    ]
}

/// The name of the change a pairing request names, when a project open here has it.
fn known_subject(request: &ApprovalStatement, cx: &App) -> Option<String> {
    open_repos(cx)
        .into_iter()
        .find(|loaded| loaded.repo().location().id == request.project_id)
        .and_then(|loaded| loaded.repo().change(&request.change_id).log_err().flatten())
        .map(|row| row.name)
}

/// `project: confirm pairing`: on the machine with the person's key, signs the approval another
/// machine asked for once the person at the keyboard, who must be its approver, says yes.
fn confirm_pairing(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    let check: modals::Check = Rc::new(|text: &str| {
        pairing::read_request(text)
            .map(|request| ConfirmScreen::new(&request, None).lines().join("  "))
    });
    modals::ask_checked(
        workspace,
        "Pairing request line (bap1...) from the machine without your approval key",
        "",
        check,
        Box::new(|line, workspace, window, cx| {
            let request = match pairing::read_request(&line) {
                Ok(request) => request,
                Err(error) => return show_toast(workspace, error, cx),
            };
            let person = keyboard_author(window, cx).name;
            if request.approver != person {
                let message = format!(
                    "The pairing request is for {}'s approval; only {} can confirm it",
                    request.approver, request.approver
                );
                return show_toast(workspace, message, cx);
            }
            let screen = ConfirmScreen::new(&request, known_subject(&request, cx));
            modals::pick(
                workspace,
                screen.question(),
                vec!["Yes, sign this approval".to_string(), "No".to_string()],
                1,
                Box::new(move |choice, _, window, cx| {
                    if choice != 0 {
                        return;
                    }
                    let signing = approval_keys::confirm_pairing(request, cx);
                    cx.spawn_in(window, async move |workspace, cx| {
                        let message = match signing.await {
                            Ok(line) => {
                                cx.update(|_, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(line.clone()))
                                })
                                .log_err();
                                format!(
                                    "Pairing response (copied), paste it on the other machine: {line}"
                                )
                            }
                            Err(error) => format!("Cannot confirm the pairing: {error}"),
                        };
                        workspace
                            .update(cx, |workspace, cx| show_toast(workspace, message, cx))
                            .log_err();
                    })
                    .detach();
                }),
                window,
                cx,
            );
        }),
        window,
        cx,
    );
}

fn show_approval_key(_: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    let approver = keyboard_author(window, cx).name;
    let showing = approval_keys::show_approval_key(approver, cx);
    cx.spawn_in(window, async move |workspace, cx| {
        let message = match showing.await {
            Ok(line) => {
                cx.update(|_, cx| cx.write_to_clipboard(ClipboardItem::new_string(line.clone())))
                    .log_err();
                format!("This machine's approval key (copied): {line}")
            }
            Err(error) => format!("Cannot show the approval key: {error}"),
        };
        workspace
            .update(cx, |workspace, cx| show_toast(workspace, message, cx))
            .log_err();
    })
    .detach();
}

fn trust_approval_key(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    let check: modals::Check = Rc::new(|text: &str| {
        approval_keys::parse_key_line(text).map(|line| {
            format!(
                "Trust the approval key {} of {}",
                line.key_id, line.approver
            )
        })
    });
    modals::ask_checked(
        workspace,
        "Approval key line from project: show approval key",
        "",
        check,
        Box::new(|line, _, window, cx| {
            let trusting = approval_keys::trust_approval_key(line, cx);
            cx.spawn_in(window, async move |workspace, cx| {
                let message = match trusting.await {
                    Ok(Trusted::Added(entry)) => format!(
                        "Trusted the approval key {} of {}",
                        entry.key_id, entry.approver
                    ),
                    Ok(Trusted::AlreadyTrusted { key_id }) => {
                        format!("The approval key {key_id} is already trusted")
                    }
                    Err(error) => format!("{error}"),
                };
                workspace
                    .update(cx, |workspace, cx| show_toast(workspace, message, cx))
                    .log_err();
            })
            .detach();
        }),
        window,
        cx,
    );
}
