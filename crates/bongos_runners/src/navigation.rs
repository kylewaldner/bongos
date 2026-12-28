//! Moving through a runners buffer: rows and groups, folding, zoom and scroll of the window, and
//! burying the buffer. Every action is a no-op while `runners.enabled` is false.

use bongos_runners_model::RowKey;
use editor::SelectionEffects;
use gpui::{App, Context, Div, InteractiveElement as _, Window, actions};
use language::Point;
use workspace::Workspace;

use crate::RunnersSettings;
use crate::view::{RunnersView, runners_view_of};

actions!(
    runners,
    [
        /// Moves point to the next row of the chart.
        NextRow,
        /// Moves point to the previous row of the chart.
        PreviousRow,
        /// Moves point to the next group heading.
        NextGroup,
        /// Moves point to the previous group heading.
        PreviousGroup,
        /// Moves point to the first row of the chart.
        FirstRow,
        /// Moves point to the last row of the chart.
        LastRow,
        /// Folds the group at point, or opens it when folded.
        ToggleGroup,
        /// Folds every group, or opens every group when all are folded.
        CycleGroups,
        /// Halves the span of the window, down to 5 minutes.
        ZoomIn,
        /// Doubles the span of the window, up to 7 days.
        ZoomOut,
        /// Moves the window back in time by half a span.
        ScrollBack,
        /// Moves the window forward by half a span, up to now.
        ScrollForward,
        /// Returns the window to now and follows it.
        FollowNow,
        /// Hides the runners buffer.
        Bury,
    ]
);

/// Where a motion goes.
#[derive(Clone, Copy)]
enum Motion {
    Next,
    Previous,
    NextGroup,
    PreviousGroup,
    First,
    Last,
}

/// The line `motion` reaches from line `from` over the line keys of a page; `None` when it stays.
/// Only lines with a key are rows: the header and the axis are skipped.
fn target(keys: &[Option<RowKey>], from: usize, motion: Motion) -> Option<usize> {
    let is_row = |line: &usize| keys[*line].is_some();
    let is_heading = |line: &usize| keys[*line].as_ref().is_some_and(|key| key.run.is_none());
    let after = (from + 1).min(keys.len())..keys.len();
    let before = 0..from.min(keys.len());
    let line = match motion {
        Motion::Next => after.into_iter().find(is_row),
        Motion::Previous => before.into_iter().rev().find(is_row),
        Motion::NextGroup => after.into_iter().find(is_heading),
        Motion::PreviousGroup => before.into_iter().rev().find(is_heading),
        Motion::First => (0..keys.len()).find(is_row),
        Motion::Last => (0..keys.len()).rev().find(is_row),
    };
    line.filter(|line| *line != from)
}

impl RunnersView {
    /// The line point is on.
    pub(crate) fn point_line(&self, cx: &mut Context<Self>) -> usize {
        self.editor().update(cx, |editor, cx| {
            let snapshot = editor.display_snapshot(cx);
            editor
                .selections
                .all::<Point>(&snapshot)
                .first()
                .map_or(0, |selection| selection.head().row as usize)
        })
    }

    fn go(&mut self, motion: Motion, window: &mut Window, cx: &mut Context<Self>) {
        let from = self.point_line(cx);
        let page = self.model().read(cx).page();
        let Some(line) = target(&page.keys, from, motion) else {
            return;
        };
        let at = Point::new(line as u32, 0);
        self.editor().update(cx, |editor, cx| {
            editor.change_selections(SelectionEffects::default(), window, cx, |selections| {
                selections.select_ranges([at..at])
            });
        });
    }

    pub(crate) fn toggle_group(&mut self, cx: &mut Context<Self>) {
        let line = self.point_line(cx);
        let model = self.model().clone();
        let task = model
            .read(cx)
            .page()
            .keys
            .get(line)
            .cloned()
            .flatten()
            .map(|key| key.task);
        if let Some(task) = task {
            // The model tells every view the old page, this one included: after this update.
            cx.defer(move |cx| model.update(cx, |model, cx| model.toggle_fold(&task, cx)));
        }
    }

    fn window_change(
        &mut self,
        change: fn(&mut crate::RunnersModel, &mut Context<crate::RunnersModel>),
        cx: &mut Context<Self>,
    ) {
        let model = self.model().clone();
        // The model tells every view the old page, this one included: after this update.
        cx.defer(move |cx| model.update(cx, change));
    }
}

/// Adds the handlers of the navigation actions to the view's root.
pub(crate) fn bind(root: Div, cx: &mut Context<RunnersView>) -> Div {
    root.on_action(cx.listener(|this, _: &NextRow, window, cx| {
        guarded(cx, |cx| this.go(Motion::Next, window, cx))
    }))
    .on_action(cx.listener(|this, _: &PreviousRow, window, cx| {
        guarded(cx, |cx| this.go(Motion::Previous, window, cx))
    }))
    .on_action(cx.listener(|this, _: &NextGroup, window, cx| {
        guarded(cx, |cx| this.go(Motion::NextGroup, window, cx))
    }))
    .on_action(cx.listener(|this, _: &PreviousGroup, window, cx| {
        guarded(cx, |cx| this.go(Motion::PreviousGroup, window, cx))
    }))
    .on_action(cx.listener(|this, _: &FirstRow, window, cx| {
        guarded(cx, |cx| this.go(Motion::First, window, cx))
    }))
    .on_action(cx.listener(|this, _: &LastRow, window, cx| {
        guarded(cx, |cx| this.go(Motion::Last, window, cx))
    }))
    .on_action(cx.listener(|this, _: &ToggleGroup, _, cx| guarded(cx, |cx| this.toggle_group(cx))))
    .on_action(cx.listener(|this, _: &CycleGroups, _, cx| {
        guarded(cx, |cx| this.window_change(|m, cx| m.cycle_groups(cx), cx))
    }))
    .on_action(cx.listener(|this, _: &ZoomIn, _, cx| {
        guarded(cx, |cx| this.window_change(|m, cx| m.zoom_in(cx), cx))
    }))
    .on_action(cx.listener(|this, _: &ZoomOut, _, cx| {
        guarded(cx, |cx| this.window_change(|m, cx| m.zoom_out(cx), cx))
    }))
    .on_action(cx.listener(|this, _: &ScrollBack, _, cx| {
        guarded(cx, |cx| this.window_change(|m, cx| m.scroll_back(cx), cx))
    }))
    .on_action(cx.listener(|this, _: &ScrollForward, _, cx| {
        guarded(cx, |cx| {
            this.window_change(|m, cx| m.scroll_forward(cx), cx)
        })
    }))
    .on_action(cx.listener(|this, _: &FollowNow, _, cx| {
        guarded(cx, |cx| this.window_change(|m, cx| m.follow_now(cx), cx))
    }))
}

/// Runs `f` when runners are on.
pub(crate) fn guarded<C: std::ops::DerefMut<Target = App>>(cx: &mut C, f: impl FnOnce(&mut C)) {
    if RunnersSettings::enabled(cx) {
        f(cx);
    }
}

/// `runners: bury`: hides the runners buffer in front.
pub(crate) fn bury(
    workspace: &mut Workspace,
    _: &Bury,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    if !RunnersSettings::enabled(cx) {
        return;
    }
    let Some(item) = workspace.active_item(cx) else {
        return;
    };
    if runners_view_of(&*item, cx).is_some() {
        let workspace = cx.entity();
        window.defer(cx, move |window, cx| {
            let item = workspace.read(cx).active_item(cx);
            if let Some(item) = item {
                bongos_buffers_core::live::hide(&*item, window, cx);
            }
        });
    }
}
