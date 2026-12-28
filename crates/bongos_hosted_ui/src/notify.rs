//! What a click on a hosted-lane notification opens: the confirmation of the release of the task
//! that needs you, or of clearing the pause. The click never acts: the confirmation does.

use bongos_notify::{Target, TargetOpeners};
use gpui::{App, Context, Window};
use workspace::Workspace;

/// What a notification key asks for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Need {
    /// `needs-you/<task>`: release the task kept halted.
    Release(String),
    /// `dispatch-held/pause-over-limit`: clear the pause.
    ClearPause,
}

/// The need a `hosted-need` key names; `None` for any other key.
pub fn need_of(key: &str) -> Option<Need> {
    if key == "dispatch-held/pause-over-limit" {
        return Some(Need::ClearPause);
    }
    key.strip_prefix("needs-you/")
        .filter(|task| !task.is_empty())
        .map(|task| Need::Release(task.to_string()))
}

/// Adds the opener of hosted-need notifications. Call once at start-up.
pub fn register_openers(cx: &mut App) {
    TargetOpeners::register(open_hosted_need, cx);
}

/// Opens the confirmation `target` names in the active window (else the first). False for any
/// other target, for a key it does not know, or when no window is open.
pub fn open_hosted_need(target: &Target, cx: &mut App) -> bool {
    let Target::HostedNeed(key) = target else {
        return false;
    };
    let Some(need) = need_of(key) else {
        return false;
    };
    let window = cx
        .active_window()
        .and_then(|window| window.downcast::<workspace::MultiWorkspace>())
        .or_else(|| {
            cx.windows()
                .into_iter()
                .find_map(|window| window.downcast::<workspace::MultiWorkspace>())
        });
    let Some(window) = window else {
        return false;
    };
    window
        .update(cx, |multi, window, cx| {
            window.activate_window();
            multi.workspace().update(cx, |workspace, cx| {
                confirm_need(need, workspace, window, cx)
            });
        })
        .is_ok()
}

/// The sources a test stands in for the project repository.
#[cfg(test)]
#[derive(Default)]
pub(crate) struct TestSources {
    pub release: Option<crate::release::Source>,
    pub clear_pause: Option<crate::clear_pause::Source>,
}

#[cfg(test)]
impl gpui::Global for TestSources {}

fn confirm_need(
    need: Need,
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    match need {
        Need::Release(task) => {
            #[cfg(test)]
            if let Some(source) = cx
                .try_global::<TestSources>()
                .and_then(|sources| sources.release.clone())
            {
                let target = cx.spawn(async move |_, _| Some(source));
                crate::release::release_confirming_for(target, task, window, cx);
                return;
            }
            crate::release::release_confirming(task, workspace, window, cx);
        }
        Need::ClearPause => {
            #[cfg(test)]
            if let Some(source) = cx
                .try_global::<TestSources>()
                .and_then(|sources| sources.clear_pause.clone())
            {
                let target = cx.spawn(async move |_, _| Some(source));
                crate::clear_pause::clear_pause_for(target, window, cx);
                return;
            }
            crate::clear_pause::clear_pause(workspace, window, cx);
        }
    }
}
