//! The window's glue of the alert toasts: for every open project whose state this window opened,
//! the alert rows are read again whenever a state change names the `supervision` namespace, and
//! each alert that woke the person since the window attached is shown as a toast
//! ([`ToastTracker`]). The router leaves the desktop alone while a window is attached, so the
//! toast is how a window process tells the person; an engine host shows desktop notifications
//! instead and attaches no toasts.

use std::collections::BTreeSet;
use std::sync::Arc;

use bongos_project_repo::{ProjectRepo, StateEvent, StateWriter};
use bongos_supervision_model::router::AlertRow;
use bongos_work::OpenProjectRepos;
use futures::StreamExt as _;
use gpui::{App, Global};

use crate::router::router_store::{RouterStore as _, StateWriterStore};
use crate::router::toast_tracker::{AlertToast, ToastTracker};

/// The title of a supervision toast.
pub(crate) const TOAST_TITLE: &str = "Supervision";

/// The projects whose toasts this window shows.
#[derive(Default)]
struct ToastProjects(BTreeSet<String>);

impl Global for ToastProjects {}

/// Attaches the toasts of every open project not attached yet. Main thread; window only.
pub(crate) fn attach_open_projects(cx: &mut App) {
    let repos: Vec<ProjectRepo> = OpenProjectRepos::listed(cx)
        .into_iter()
        .map(|loaded| loaded.repo().clone())
        .collect();
    for repo in repos {
        attach(&repo, cx);
    }
}

/// The alert rows by key.
type Rows = Vec<(String, AlertRow)>;

fn alert_rows(writer: &Arc<StateWriter>) -> Option<Rows> {
    match StateWriterStore(writer.clone()).load() {
        Ok(rows) => Some(rows.alerts),
        Err(error) => {
            log::warn!("supervision: reading the alerts to toast: {error}");
            None
        }
    }
}

/// The toasts of a state change with `namespaces`; nothing (and no read) when it cannot carry new
/// alert rows.
pub(crate) fn toasts_of(
    tracker: &mut ToastTracker,
    namespaces: &[String],
    rows: impl FnOnce() -> Option<Rows>,
) -> Vec<AlertToast> {
    if !ToastTracker::concerns(namespaces) {
        return Vec::new();
    }
    rows().map_or_else(Vec::new, |rows| tracker.feed(&rows))
}

fn attach(repo: &ProjectRepo, cx: &mut App) {
    let project = repo.location().id.clone();
    if cx.default_global::<ToastProjects>().0.contains(&project) {
        return;
    }
    let Some(writer) = repo
        .state()
        .and_then(|state| state.opened_writer())
        .cloned()
    else {
        return;
    };
    cx.default_global::<ToastProjects>()
        .0
        .insert(project.clone());
    let mut events = writer.subscribe();
    let mut tracker = ToastTracker::attach(&alert_rows(&writer).unwrap_or_default());
    cx.spawn(async move |cx| {
        while let Some(StateEvent::Changed { namespaces, .. }) = events.next().await {
            for toast in toasts_of(&mut tracker, &namespaces, || alert_rows(&writer)) {
                cx.update(|cx| {
                    bongos_unattended::wait_keeping::notify(TOAST_TITLE, &toast.text, cx)
                });
            }
        }
        cx.update(|cx| {
            cx.default_global::<ToastProjects>().0.remove(&project);
        });
    })
    .detach();
}
