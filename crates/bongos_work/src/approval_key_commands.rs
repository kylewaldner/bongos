//! The approval key commands: a person at a window shows the line naming this machine's approval
//! key, pastes another machine's line to trust its key, enrolls this machine's key as the root,
//! re-enrolls the root, and retires a key. All are unbound; the work lives in
//! `bongos_approvals::window`.

use std::any::TypeId;
use std::rc::Rc;

use bongos_approvals::window::{self as approval_keys, Enrollment, Retired, Trusted};
use gpui::{AppContext as _, ClipboardItem, Context, Task, Window};
use util::ResultExt as _;
use workspace::Workspace;

use crate::actions::project;
use crate::commands::{keyboard_author, keyboard_context, show_toast};
use crate::modals;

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
    let message = cx.background_spawn(async move {
        match re_enrolling.await {
            Ok(re_enrolled) => format!(
                "The approval root {} is now the pinned root",
                re_enrolled.root_key_id
            ),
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
