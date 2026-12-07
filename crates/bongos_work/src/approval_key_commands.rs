//! The approval key commands: a person at a window shows the line naming this machine's approval
//! key, pastes another machine's line to trust its key, enrolls this machine's key as the root,
//! re-enrolls the root, and retires a key. `project: confirm pairing` signs, on this machine, an
//! approval another machine without a key store asked for. `project: grant approval` and
//! `project: revoke approval grant` pick a scope, or a live grant, and sign or revoke it. The
//! work lives in `bongos_approvals::window`, `bongos_approvals::pairing` and
//! `bongos_approvals::grants`.

use std::any::TypeId;
use std::rc::Rc;

use bongos_approvals::grants::{
    self, GRANT_PAIRING_OFFER, GrantError, GrantRequest, OpenChange, RevokeMenu, SystemClock,
};
use bongos_approvals::pairing::{self, ConfirmScreen};
use bongos_approvals::window::{self as approval_keys, Enrollment, Retired, Trusted};
use bongos_approvals_model::ApprovalStatement;
use bongos_project_repo::ChangeFilter;
use gpui::{App, AppContext as _, ClipboardItem, Context, Task, Window};
use util::ResultExt as _;
use workspace::Workspace;

use crate::actions::project;
use crate::commands::{keyboard_author, keyboard_context, show_toast};
use crate::modals;
use crate::project_repos::open_repos;
use crate::working_copy_commands::with_repo;

pub fn register(workspace: &mut Workspace) {
    workspace
        .register_action(|w, _: &project::ShowApprovalKey, window, cx| {
            show_approval_key(w, window, cx)
        })
        .register_action(|w, _: &project::TrustApprovalKey, window, cx| {
            trust_approval_key(w, window, cx)
        })
        .register_action(|w, _: &project::EnrollApprovalKey, window, cx| {
            enroll_approval_key(w, window, cx)
        })
        .register_action(|w, _: &project::ReEnrollApprovalRoot, window, cx| {
            re_enroll_approval_root(w, window, cx)
        })
        .register_action(|w, _: &project::RetireApprovalKey, window, cx| {
            retire_approval_key(w, window, cx)
        })
        .register_action(|w, _: &project::ConfirmPairing, window, cx| {
            confirm_pairing(w, window, cx)
        })
        .register_action(|w, _: &project::GrantApproval, window, cx| {
            with_repo(w, window, cx, grant_approval)
        })
        .register_action(|w, _: &project::RevokeApprovalGrant, window, cx| {
            with_repo(w, window, cx, revoke_approval_grant)
        });
}

/// The actions of this module, shown in the palette only while project repositories are.
pub fn action_types() -> Vec<TypeId> {
    vec![
        TypeId::of::<project::ShowApprovalKey>(),
        TypeId::of::<project::TrustApprovalKey>(),
        TypeId::of::<project::EnrollApprovalKey>(),
        TypeId::of::<project::ReEnrollApprovalRoot>(),
        TypeId::of::<project::RetireApprovalKey>(),
        TypeId::of::<project::ConfirmPairing>(),
        TypeId::of::<project::GrantApproval>(),
        TypeId::of::<project::RevokeApprovalGrant>(),
    ]
}

/// Shows the message `task` ends with as a toast.
fn toast_when_done(task: Task<String>, window: &mut Window, cx: &mut Context<Workspace>) {
    cx.spawn_in(window, async move |workspace, cx| {
        let message = task.await;
        workspace
            .update(cx, |workspace, cx| show_toast(workspace, message, cx))
            .log_err();
    })
    .detach();
}

/// Says why a command did nothing when no person at the keyboard ran it.
fn no_person_at_keyboard(window: &mut Window, cx: &mut Context<Workspace>) {
    toast_when_done(
        Task::ready("Approval keys change only for a person at the keyboard".to_string()),
        window,
        cx,
    );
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
            let mut person = keyboard_context(window, cx);
            let approver = person.author.name.clone();
            let Some(marker) = person.take_attestation() else {
                no_person_at_keyboard(window, cx);
                return;
            };
            let trusting = approval_keys::trust_approval_key(marker, approver, line, cx);
            let message = cx.background_spawn(async move {
                match trusting.await {
                    Ok(Trusted::Added(entry)) => format!(
                        "Trusted the approval key {} of {}",
                        entry.key_id, entry.approver
                    ),
                    Ok(Trusted::AlreadyTrusted { key_id }) => {
                        format!("The approval key {key_id} is already trusted")
                    }
                    Err(error) => format!("{error}"),
                }
            });
            toast_when_done(message, window, cx);
        }),
        window,
        cx,
    );
}

fn enroll_approval_key(_: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    let mut person = keyboard_context(window, cx);
    let approver = person.author.name.clone();
    let Some(marker) = person.take_attestation() else {
        no_person_at_keyboard(window, cx);
        return;
    };
    let enrolling = approval_keys::enroll_approval_key(marker, approver, cx);
    let message = cx.background_spawn(async move {
        match enrolling.await {
            Ok(Enrollment::Enrolled(entry)) => format!(
                "Enrolled the approval key {} of {} as the root",
                entry.key_id, entry.approver
            ),
            Ok(Enrollment::Pinned) => "This machine's approval key is the pinned root".into(),
            Ok(Enrollment::AlreadyEnrolled) => "This machine's approval key is already trusted".into(),
            Ok(Enrollment::OtherRoot { root_key_id }) => format!(
                "The trusted approvers have another root {root_key_id}; trust this machine's key from a machine whose key is trusted"
            ),
            Err(error) => format!("{error}"),
        }
    });
    toast_when_done(message, window, cx);
}

fn re_enroll_approval_root(_: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    let mut person = keyboard_context(window, cx);
    let approver = person.author.name.clone();
    let Some(marker) = person.take_attestation() else {
        no_person_at_keyboard(window, cx);
        return;
    };
    let re_enrolling = approval_keys::re_enroll_approval_root(marker, approver, cx);
    // Each open project that pinned the previous root pins the new one too, in its own state;
    // one pinned to another root, or any when the previous root is not known, keeps its pin.
    let repos: Vec<_> = open_repos(cx)
        .iter()
        .map(|loaded| loaded.repo().clone())
        .collect();
    let message = cx.background_spawn(async move {
        match re_enrolling.await {
            Ok(re_enrolled) => {
                let mut message = format!(
                    "The approval root {} is enrolled as the trusted root",
                    re_enrolled.root_key_id
                );
                let Some(previous) = re_enrolled.previous.as_deref() else {
                    return message;
                };
                for repo in &repos {
                    let project = &repo.location().id;
                    match repo.repin_approval_root(previous, &re_enrolled.root_key_id) {
                        Ok(true) => message.push_str(&format!("; the project {project} pins it")),
                        Ok(false) => message.push_str(&format!(
                            "; the project {project} keeps its pinned root, which is not the previous one"
                        )),
                        Err(error) => message.push_str(&format!(
                            "; the project {project} keeps its pinned root: {error:#}"
                        )),
                    }
                }
                message
            }
            Err(error) => format!("{error}"),
        }
    });
    toast_when_done(message, window, cx);
}

fn retire_approval_key(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let check: modals::Check = Rc::new(|text: &str| {
        let id = text.trim();
        if id.len() == 16 && id.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            Ok(format!("Retire the approval key {id}"))
        } else {
            Err("an approval key id is 16 hex digits".to_string())
        }
    });
    modals::ask_checked(
        workspace,
        "Id of the approval key to retire",
        "",
        check,
        Box::new(|key_id, _, window, cx| {
            let mut person = keyboard_context(window, cx);
            let approver = person.author.name.clone();
            let Some(marker) = person.take_attestation() else {
                no_person_at_keyboard(window, cx);
                return;
            };
            let retiring = approval_keys::retire_approval_key(marker, approver, key_id, cx);
            let message = cx.background_spawn(async move {
                match retiring.await {
                    Ok(Retired::Retired(entry)) => {
                        format!("Retired the approval key {}", entry.key_id)
                    }
                    Ok(Retired::AlreadyRetired { retired_at }) => {
                        format!("The approval key was already retired at {retired_at}")
                    }
                    Err(error) => format!("{error}"),
                }
            });
            toast_when_done(message, window, cx);
        }),
        window,
        cx,
    );
}

/// `project: grant approval`: the person picks what to grant (one open change, or every change by
/// a person or an agent), signs the grant with this machine's key and the host takes it. With no
/// key for the person here, offers to pair instead.
fn grant_approval(
    repo: bongos_project_repo::ProjectRepo,
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let open: Vec<OpenChange> = repo
        .changes(&ChangeFilter::default())
        .log_err()
        .unwrap_or_default()
        .into_iter()
        .map(|row| OpenChange {
            change_id: row.change_id,
            name: row.name,
        })
        .collect();
    let options = grants::scope_options(&open, None);
    let labels = options.iter().map(|option| option.label.clone()).collect();
    modals::pick(
        workspace,
        "Grant approval for",
        labels,
        0,
        Box::new(move |index, _, window, cx| {
            let Some(option) = options.get(index) else {
                return;
            };
            let mut person = keyboard_context(window, cx);
            let approver = person.author.name.clone();
            let Some(marker) = person.take_attestation() else {
                no_person_at_keyboard(window, cx);
                return;
            };
            let grant_id = match grants::fresh_grant_id() {
                Ok(grant_id) => grant_id,
                Err(error) => {
                    toast_when_done(
                        Task::ready(format!("Cannot make a grant id: {error}")),
                        window,
                        cx,
                    );
                    return;
                }
            };
            let request = GrantRequest {
                grant_id,
                project_id: repo.location().id.clone(),
                approver,
                scope: option.scope.clone(),
                expires_at: None,
            };
            let label = option.label.clone();
            let granting = grants::grant_approval_in_window(marker, repo, request, cx);
            cx.spawn_in(window, async move |workspace, cx| {
                match granting.await {
                    Ok(signed) => {
                        let message = format!(
                            "Granted approval ({label}) until {}",
                            signed
                                .grant
                                .expires_at
                                .to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
                        );
                        workspace
                            .update(cx, |workspace, cx| show_toast(workspace, message, cx))
                            .log_err();
                    }
                    Err(GrantError::OfferPairing) => {
                        workspace
                            .update_in(cx, |workspace, window, cx| {
                                offer_grant_pairing(workspace, window, cx)
                            })
                            .log_err();
                    }
                    Err(error) => {
                        let message = format!("Cannot grant approval: {error}");
                        workspace
                            .update(cx, |workspace, cx| show_toast(workspace, message, cx))
                            .log_err();
                    }
                }
            })
            .detach();
        }),
        window,
        cx,
    );
}

/// This machine has no approval key for the person, so it cannot sign a grant: offers the pairing
/// flow, which starts at showing this machine's approval key (the line to trust on a machine that
/// holds the person's key, with `project: trust approval key`). Declining does nothing.
fn offer_grant_pairing(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    modals::pick(
        workspace,
        GRANT_PAIRING_OFFER,
        vec!["Yes, pair this machine".to_string(), "No".to_string()],
        1,
        Box::new(|choice, _, window, cx| {
            if choice == 0 {
                window.dispatch_action(Box::new(project::ShowApprovalKey), cx);
            }
        }),
        window,
        cx,
    );
}

/// `project: revoke approval grant`: the person picks one of the project's live grants and it is
/// revoked on the host. With none live it says so.
fn revoke_approval_grant(
    repo: bongos_project_repo::ProjectRepo,
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let live = match grants::read_live_grants(&repo, &SystemClock) {
        Ok(live) => live,
        Err(error) => {
            return show_toast(
                workspace,
                format!("Cannot read the approval grants: {error:#}"),
                cx,
            );
        }
    };
    let live = match grants::revoke_menu(live) {
        RevokeMenu::Empty(message) => return show_toast(workspace, message.to_string(), cx),
        RevokeMenu::Pick(live) => live,
    };
    let labels = live.iter().map(|grant| grant.label()).collect();
    modals::pick(
        workspace,
        "Revoke which approval grant",
        labels,
        0,
        Box::new(move |index, _, window, cx| {
            let Some(grant) = live.get(index) else {
                return;
            };
            let revoking = grants::revoke_approval_grant_in_window(repo, grant.grant_id.clone(), cx);
            cx.spawn_in(window, async move |workspace, cx| {
                let message = match revoking.await {
                    Ok(()) => "Revoked the approval grant".to_string(),
                    Err(error) => format!("Cannot revoke the approval grant: {error}"),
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
