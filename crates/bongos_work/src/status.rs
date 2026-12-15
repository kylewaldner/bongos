//! The status bar item of the focused task (D21): its path, current todo and kind, such as
//! `usage-events > backfill [implement] pr-ship`. Clicking it runs `task: focus`. It renders
//! nothing while `work.enabled` is false or no task is focused.

use bongos_work_model::commands::kind_name;
use bongos_work_model::derive::{self, Shape};
use bongos_work_model::rules::Place;
use bongos_work_model::slug::oneoff_slug;
use bongos_work_model::store::WorkTree;
use gpui::{App, Context, IntoElement, ParentElement as _, Render, Subscription, Window, div};
use ui::{Clickable as _, Tooltip, prelude::*};
use workspace::{ItemHandle, StatusItemView, StatusText, StatusTone, status_button};

use crate::actions::task;
use crate::focus::Focus;
use crate::{OpenProjectRepos, WorkStore};

/// The breadcrumb of the task `id`: the slugs from its project (or its one-off activity) down to
/// it, then, for a leaf, its current todo in brackets and its kind.
pub fn breadcrumb(tree: &WorkTree, id: &str) -> Option<String> {
    let place = Place::locate(tree, id).ok()?;
    let mut path: Vec<&str> = Vec::new();
    let root = place.ancestors.last().copied().unwrap_or(place.task);
    if place.project.is_none() {
        if let Some(activity) = tree
            .activities
            .iter()
            .find(|activity| activity.oneoffs.iter().any(|oneoff| oneoff.dir == root.dir))
        {
            path.push(&activity.slug);
        }
    }
    for task in place.ancestors.iter().rev().chain([&place.task]) {
        if place.project.is_none() && task.dir == root.dir {
            path.push(oneoff_slug(&task.slug));
        } else {
            path.push(&task.slug);
        }
    }
    let mut text = path.join(" > ");
    if derive::shape(place.task, tree) == Shape::Leaf {
        if let Some(todo) = derive::current_todo(place.task) {
            text.push_str(&format!(" [{}]", todo.name));
        }
        if let Some(file) = &place.task.file {
            text.push(' ');
            text.push_str(kind_name(file.kind));
        }
    }
    Some(text)
}

/// The status bar item. One per workspace; every one shows the same global focus.
pub struct FocusStatus {
    _subscriptions: Vec<Subscription>,
}

impl FocusStatus {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let mut subscriptions = Vec::new();
        if let Some(focus) = Focus::global(cx) {
            subscriptions.push(cx.observe(&focus, |_, _, cx| cx.notify()));
        }
        if let Some(store) = WorkStore::global(cx) {
            subscriptions.push(cx.subscribe(&store, |_, _, _, cx| cx.notify()));
        }
        Self {
            _subscriptions: subscriptions,
        }
    }

    /// What the item shows, or `None` when it shows nothing.
    pub fn text(&self, cx: &App) -> Option<String> {
        self.with_focused(cx, breadcrumb)
    }

    /// The status bar line `task: <title> · <stage>`, or `None` when it shows nothing. The title
    /// is the task's goal, or its slug when the goal is empty; the stage is the current todo of a
    /// leaf and is left out when there is none.
    pub fn label(&self, cx: &App) -> Option<StatusText> {
        self.with_focused(cx, |tree, id| {
            let place = Place::locate(tree, id).ok()?;
            let goal = place.task.file.as_ref().map_or("", |file| file.goal.trim());
            let title = if goal.is_empty() {
                let root = place.ancestors.last().copied().unwrap_or(place.task);
                if place.project.is_none() && place.task.dir == root.dir {
                    oneoff_slug(&place.task.slug)
                } else {
                    &place.task.slug
                }
            } else {
                goal
            };
            let mut label = StatusText::new("task: ", StatusTone::Muted)
                .segment(title.to_string(), StatusTone::Text);
            if derive::shape(place.task, tree) == Shape::Leaf {
                if let Some(todo) = derive::current_todo(place.task) {
                    label = label
                        .segment(" · ", StatusTone::Muted)
                        .segment(todo.name.clone(), StatusTone::Info);
                }
            }
            Some(label)
        })
    }

    fn with_focused<T>(&self, cx: &App, f: impl FnOnce(&WorkTree, &str) -> Option<T>) -> Option<T> {
        let store = WorkStore::global(cx)?;
        let store = store.read(cx);
        if !store.is_enabled() {
            return None;
        }
        let tree = store.snapshot()?;
        let focus = Focus::global(cx)?;
        let id = focus.read(cx).task_id()?;
        f(&tree, id)
    }
}

impl Render for FocusStatus {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(label) = self.label(cx) else {
            return div().hidden().into_any_element();
        };
        div()
            .child(
                status_button("work-focus-status", label)
                    .tooltip(Tooltip::for_action_title("Focus a task", &task::Focus))
                    .on_click(|_, window, cx| window.dispatch_action(Box::new(task::Focus), cx)),
            )
            .into_any_element()
    }
}

impl StatusItemView for FocusStatus {
    fn set_active_pane_item(
        &mut self,
        _active_pane_item: Option<&dyn ItemHandle>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
    }

    fn is_shown(&self, cx: &App) -> bool {
        self.label(cx).is_some()
    }

    fn hide_setting(&self, _: &App) -> Option<workspace::HideStatusItem> {
        // The item appears only while `work.enabled` is true and a task is focused.
        None
    }
}

/// How often the source note item reads the note again, as its words carry an age.
const SOURCE_NOTE_REFRESH: std::time::Duration = std::time::Duration::from_secs(5);

/// The status bar item that says where the run state of the open project comes from ("remote,
/// 4 s ago", "cache, 4 min ago", "remote unreachable, showing cache from 3m ago"). It renders
/// nothing under local authority.
pub struct SourceNoteStatus {
    _refresh: Option<gpui::Task<()>>,
}

impl SourceNoteStatus {
    /// An item that reads its note when it is rendered.
    pub fn new() -> Self {
        Self { _refresh: None }
    }

    /// An item that also renders again every few seconds, so the age in its words moves.
    pub fn refreshing(cx: &mut Context<Self>) -> Self {
        let refresh = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(SOURCE_NOTE_REFRESH).await;
                if this.update(cx, |_, cx| cx.notify()).is_err() {
                    break;
                }
            }
        });
        Self {
            _refresh: Some(refresh),
        }
    }

    /// What the item shows as of `now` (unix seconds), or `None` when it shows nothing: the
    /// source note of the one open project.
    pub fn text(&self, now: u64, cx: &App) -> Option<String> {
        match OpenProjectRepos::listed(cx).as_slice() {
            [loaded] => loaded.repo().source_note(now),
            _ => None,
        }
    }
}

impl Default for SourceNoteStatus {
    fn default() -> Self {
        Self::new()
    }
}

impl Render for SourceNoteStatus {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let now = chrono::Utc::now().timestamp().max(0) as u64;
        let Some(text) = self.text(now, cx) else {
            return div().hidden().into_any_element();
        };
        div()
            .child(Label::new(text).size(LabelSize::Small).color(Color::Muted))
            .into_any_element()
    }
}

impl StatusItemView for SourceNoteStatus {
    fn set_active_pane_item(
        &mut self,
        _active_pane_item: Option<&dyn ItemHandle>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
    }

    fn hide_setting(&self, _: &App) -> Option<workspace::HideStatusItem> {
        // The item appears only under a remote authority.
        None
    }
}

#[cfg(test)]
mod source_note_tests {
    use std::sync::Arc;

    use bongos_project_repo::{
        EngineEnvironment, HandoffSide, LandingRoute, LoadedProject, LocalAuthority, Missing,
        ProjectRepo, RefreshReport, SharedLocks, SharedWrites,
    };
    use bongos_project_repo_model::authority::{AuthorityRecord, EngineId, Provenance};
    use gpui::{AppContext as _, Task, TestAppContext};

    use super::SourceNoteStatus;
    use crate::OpenProjectRepos;

    /// A system that says where its values come from, with the rest as the local one's.
    struct Noted {
        inner: LocalAuthority,
        provenance: Provenance,
        down: Option<Option<u64>>,
    }

    impl bongos_project_repo::AuthoritySystem for Noted {
        fn engine_id(&self) -> &EngineId {
            self.inner.engine_id()
        }
        fn record(&self) -> &AuthorityRecord {
            self.inner.record()
        }
        fn sentence(&self) -> String {
            self.inner.sentence()
        }
        fn shared(&self) -> SharedWrites {
            self.inner.shared()
        }
        fn landing(&self) -> LandingRoute {
            self.inner.landing()
        }
        fn locks(&self) -> Option<Arc<dyn SharedLocks>> {
            None
        }
        fn provenance(&self, _namespace: &str) -> Provenance {
            self.provenance
        }
        fn remote_unreachable(&self) -> Option<Option<u64>> {
            self.down
        }
        fn approvals_here(&self) -> bool {
            false
        }
        fn readiness(&self, env: &EngineEnvironment) -> Task<Vec<Missing>> {
            self.inner.readiness(env)
        }
        fn refresh(&self) -> Task<anyhow::Result<RefreshReport>> {
            self.inner.refresh()
        }
        fn handoff(&self) -> Arc<dyn HandoffSide> {
            self.inner.handoff()
        }
    }

    fn open_project(
        authority: Option<(Provenance, Option<Option<u64>>)>,
        cx: &mut TestAppContext,
    ) -> tempfile::TempDir {
        let root = tempfile::TempDir::new().unwrap();
        let repo: ProjectRepo = crate::seam_tests::project_repo(root.path());
        let engine = EngineId::new("laptop").unwrap();
        match authority {
            Some((provenance, down)) => repo.use_authority(Arc::new(Noted {
                inner: LocalAuthority::new(engine, Default::default()),
                provenance,
                down,
            })),
            None => repo.use_authority(Arc::new(LocalAuthority::new(engine, Default::default()))),
        }
        cx.update(|cx| OpenProjectRepos::list_for_test(LoadedProject::new(repo), cx));
        root
    }

    #[gpui::test]
    fn the_status_item_shows_the_source_note_under_a_remote_authority(cx: &mut TestAppContext) {
        let now = 1_000_000;
        let _root = open_project(Some((Provenance::Remote { at: now - 4 }, None)), cx);
        let status = cx.update(|cx| cx.new(|_| SourceNoteStatus::new()));
        let text = status.read_with(cx, |status, cx| status.text(now, cx));
        assert_eq!(text.as_deref(), Some("remote, 4 s ago"));
    }

    #[gpui::test]
    fn the_status_item_shows_nothing_under_local_authority(cx: &mut TestAppContext) {
        let _root = open_project(None, cx);
        let status = cx.update(|cx| cx.new(|_| SourceNoteStatus::new()));
        let text = status.read_with(cx, |status, cx| status.text(1_000_000, cx));
        assert_eq!(text, None);
    }
}
