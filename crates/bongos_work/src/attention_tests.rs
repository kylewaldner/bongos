//! The "need you" pill of the attention group: hidden at zero, counting the tasks the sources
//! report, the same in every window, and drawing no divider while it is hidden.

use std::rc::Rc;

use gpui::{AppContext as _, Entity, Styled as _, TestAppContext, VisualTestContext, WindowHandle};
use workspace::{MultiWorkspace, StatusGroup, StatusSlot, Workspace};

use crate::attention::NeedsYouPill;
use crate::command_tests::harness;
use crate::registry::{NeedsYouRegistry, NeedsYouSource};
use crate::registry_tests::{FakeGates, gate};

fn place(cx: &mut VisualTestContext, workspace: &Entity<Workspace>) -> Entity<NeedsYouPill> {
    let pill = cx.update(|_, cx| cx.new(NeedsYouPill::new));
    workspace.update_in(cx, |workspace, window, cx| {
        workspace.status_bar().update(cx, |bar, cx| {
            bar.add_item(StatusSlot::NeedsYou, pill.clone(), window, cx);
        });
    });
    cx.run_until_parked();
    pill
}

/// A plain item for the task slot.
struct TaskStub;

impl gpui::Render for TaskStub {
    fn render(
        &mut self,
        _: &mut gpui::Window,
        _: &mut gpui::Context<Self>,
    ) -> impl gpui::IntoElement {
        gpui::div().w(gpui::px(40.)).h(gpui::px(16.))
    }
}

impl workspace::StatusItemView for TaskStub {
    fn set_active_pane_item(
        &mut self,
        _: Option<&dyn workspace::ItemHandle>,
        _: &mut gpui::Window,
        _: &mut gpui::Context<Self>,
    ) {
    }

    fn hide_setting(&self, _: &gpui::App) -> Option<workspace::HideStatusItem> {
        None
    }
}

fn label(pill: &Entity<NeedsYouPill>, cx: &VisualTestContext) -> Option<String> {
    pill.read_with(cx, |pill, cx| pill.label(cx).map(|label| label.to_string()))
}

fn shown(pill: &Entity<NeedsYouPill>, cx: &VisualTestContext) -> bool {
    pill.read_with(cx, |pill, cx| workspace::StatusItemView::is_shown(pill, cx))
}

fn set_gates(source: &FakeGates, ids: &[&str], cx: &mut VisualTestContext) {
    *source.0.borrow_mut() = ids.iter().map(|id| gate(id, "waiting")).collect();
    cx.update(|_, cx| NeedsYouRegistry::changed(cx));
    cx.run_until_parked();
}

fn divider(cx: &mut VisualTestContext, left: StatusGroup, right: StatusGroup) -> bool {
    let selector = format!("status-divider-{}-{}", left.name(), right.name());
    cx.debug_bounds(Box::leak(selector.into_boxed_str()))
        .is_some()
}

#[gpui::test]
async fn the_pill_is_hidden_at_zero_and_counts_two_sources_after_they_report(
    cx: &mut TestAppContext,
) {
    let (harness, cx) = harness(cx, true, true).await;
    let pill = place(cx, &harness.workspace);
    assert!(!shown(&pill, cx));
    assert_eq!(label(&pill, cx), None);
    assert!(cx.debug_bounds("needs-you-pill").is_none());

    let first = Rc::new(FakeGates::default());
    let second = Rc::new(FakeGates::default());
    first.0.borrow_mut().push(gate("l1", "gate: approve"));
    second.0.borrow_mut().push(gate("l2", "todo: waiting"));
    cx.update(|_, cx| {
        NeedsYouRegistry::add_source("first", first.clone() as Rc<dyn NeedsYouSource>, cx);
        NeedsYouRegistry::add_source("second", second.clone() as Rc<dyn NeedsYouSource>, cx);
    });
    cx.run_until_parked();
    assert!(shown(&pill, cx));
    assert_eq!(label(&pill, cx).as_deref(), Some("2 need you"));
    assert!(cx.debug_bounds("needs-you-pill").is_some());

    cx.update(|_, cx| NeedsYouRegistry::remove_source("second", cx));
    cx.run_until_parked();
    assert_eq!(label(&pill, cx).as_deref(), Some("1 need you"));
    cx.update(|_, cx| NeedsYouRegistry::remove_source("first", cx));
    cx.run_until_parked();
    assert!(!shown(&pill, cx));
    assert!(cx.debug_bounds("needs-you-pill").is_none());
}

#[gpui::test]
async fn the_attention_group_and_its_divider_follow_the_count(cx: &mut TestAppContext) {
    let (harness, cx) = harness(cx, true, true).await;
    let _pill = place(cx, &harness.workspace);
    // A task item after the group, so a shown pill has a neighbor to divide from.
    let task = cx.update(|_, cx| cx.new(|_| TaskStub));
    harness.workspace.update_in(cx, |workspace, window, cx| {
        workspace.status_bar().update(cx, |bar, cx| {
            bar.add_item(StatusSlot::Task, task, window, cx);
        });
    });
    let source = Rc::new(FakeGates::default());
    cx.update(|_, cx| NeedsYouRegistry::add_source("gates", source.clone(), cx));
    cx.run_until_parked();

    // Nothing reported: no box and no divider for the group.
    assert!(cx.debug_bounds("status-slot-needs-you").is_none());
    assert!(!divider(cx, StatusGroup::Attention, StatusGroup::Task));

    set_gates(&source, &["l1"], cx);
    assert!(divider(cx, StatusGroup::Attention, StatusGroup::Task));
    assert!(cx.debug_bounds("needs-you-pill").is_some());

    set_gates(&source, &[], cx);
    assert!(!divider(cx, StatusGroup::Attention, StatusGroup::Task));
    assert!(cx.debug_bounds("needs-you-pill").is_none());
}

#[gpui::test]
async fn two_windows_read_the_same_count(cx: &mut TestAppContext) {
    let (harness, first_cx) = harness(cx, true, true).await;
    let first = place(first_cx, &harness.workspace);

    let fs = harness
        .project
        .read_with(first_cx, |project, _| project.fs().clone());
    let project = project::Project::test(fs, [], first_cx).await;
    let handle: WindowHandle<MultiWorkspace> =
        first_cx.add_window(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let second_workspace = handle
        .read_with(first_cx, |multi, _| multi.workspace().clone())
        .unwrap();
    let mut second_cx = VisualTestContext::from_window(handle.into(), first_cx);
    let second = place(&mut second_cx, &second_workspace);

    let source = Rc::new(FakeGates::default());
    first_cx.update(|_, cx| NeedsYouRegistry::add_source("gates", source.clone(), cx));
    set_gates(&source, &["l1", "l2"], first_cx);
    second_cx.run_until_parked();
    assert_eq!(label(&first, first_cx).as_deref(), Some("2 need you"));
    assert_eq!(label(&second, &second_cx).as_deref(), Some("2 need you"));
    assert!(second_cx.debug_bounds("needs-you-pill").is_some());

    set_gates(&source, &[], first_cx);
    second_cx.run_until_parked();
    assert!(!shown(&first, first_cx));
    assert!(!shown(&second, &second_cx));
}
