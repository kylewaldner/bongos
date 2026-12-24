//! The notice shown once per generation when the shell's environment could not be read.

use bongos_shell_env::{EnvStatus, ShellEnvEvent, ShellEnvState, ShellEnvironment};
use gpui::{App, AppContext as _, Global};
use workspace::notifications::{
    NotificationId, dismiss_app_notification, show_app_notification,
    simple_message_notification::MessageNotification,
};

/// Marks the notice, so that every window shows and dismisses the same one.
pub(crate) struct ShellEnvFailed;

/// The generation whose failure has been announced.
#[derive(Default)]
struct Announced(Option<u64>);

impl Global for Announced {}

/// What the notice says for `state`; `None` when nothing failed.
pub(crate) fn message(state: &ShellEnvState) -> Option<String> {
    let EnvStatus::Failed(failure) = &state.status else {
        return None;
    };
    let shell = state.shell.as_ref().map_or_else(
        || "the login shell".to_string(),
        |s| s.display().to_string(),
    );
    Some(format!(
        "Could not read the environment from {shell}: {}. bongos is using the environment it was started with.",
        failure.reason()
    ))
}

/// Shows or dismisses the notice whenever the shell environment changes.
pub(crate) fn observe(cx: &mut App) {
    cx.observe_new(|environment: &mut ShellEnvironment, _, cx| {
        let state = environment.state().clone();
        update(&state, cx);
        cx.subscribe_self(|environment, _: &ShellEnvEvent, cx| {
            let state = environment.state().clone();
            update(&state, cx);
        })
        .detach();
    })
    .detach();
    if let Some(environment) = ShellEnvironment::global(cx) {
        let state = environment.read(cx).state().clone();
        update(&state, cx);
        cx.subscribe(&environment, |environment, _: &ShellEnvEvent, cx| {
            let state = environment.read(cx).state().clone();
            update(&state, cx);
        })
        .detach();
    }
}

fn update(state: &ShellEnvState, cx: &mut App) {
    let id = NotificationId::unique::<ShellEnvFailed>();
    let Some(message) = message(state) else {
        cx.default_global::<Announced>().0 = None;
        dismiss_app_notification(&id, cx);
        return;
    };
    let announced = cx.default_global::<Announced>();
    if announced.0 == Some(state.generation) {
        return;
    }
    announced.0 = Some(state.generation);
    log::info!("shell environment: notice shown: {message}");
    show_app_notification(id, cx, move |cx| {
        cx.new(|cx| MessageNotification::new(message.clone(), cx))
    });
}
