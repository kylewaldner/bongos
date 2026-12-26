//! The MCP call log view: a read-only workspace item listing the calls agent sessions made, newest
//! first, with filters, expandable entries and live updates.

use std::collections::HashSet;

use gpui::{
    App, Context, EventEmitter, FocusHandle, Focusable, IntoElement, Render, SharedString, Task,
    Window, actions,
};
use serde_json::Value;
use smol::channel::Receiver;
use ui::prelude::*;
use workspace::Workspace;
use workspace::item::{Item, ItemEvent};

use bongos_mcp::{McpLog, McpLogEvent};
use bongos_mcp_model::LogEntry;

actions!(
    mcp,
    [
        /// Opens the MCP call log.
        ShowLog
    ]
);

/// Which entries the view shows.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LogFilter {
    pub tool: Option<String>,
    pub session: Option<String>,
    pub errors_only: bool,
}

/// Whether `entry` failed: an error result or a refused connection.
pub fn is_error_entry(entry: &LogEntry) -> bool {
    entry.error.is_some() || entry.flags.refused
}

impl LogFilter {
    pub fn matches(&self, entry: &LogEntry) -> bool {
        self.tool
            .as_ref()
            .is_none_or(|tool| entry.tool.as_ref() == Some(tool))
            && self
                .session
                .as_ref()
                .is_none_or(|session| &entry.session.id == session)
            && (!self.errors_only || is_error_entry(entry))
    }
}

/// The entries that pass `filter`, newest first.
pub fn visible_entries<'a>(entries: &'a [LogEntry], filter: &LogFilter) -> Vec<&'a LogEntry> {
    let mut visible: Vec<&LogEntry> = entries.iter().filter(|e| filter.matches(e)).collect();
    visible.sort_by_key(|entry| std::cmp::Reverse(entry.seq));
    visible
}

/// The task ids an entry mentions, in the arguments or the result, without duplicates.
pub fn task_ids(entry: &LogEntry) -> Vec<String> {
    fn collect(value: &Value, found: &mut Vec<String>) {
        match value {
            Value::Object(map) => {
                for (key, value) in map {
                    match (key.as_str(), value) {
                        ("task_id" | "task" | "taskId", Value::String(id))
                            if !id.is_empty() && !found.contains(id) =>
                        {
                            found.push(id.clone())
                        }
                        // Tool results carry the task as an object: `{"task": {"id": "t-1"}}`.
                        ("task", Value::Object(task)) => {
                            if let Some(Value::String(id)) = task.get("id")
                                && !id.is_empty()
                                && !found.contains(id)
                            {
                                found.push(id.clone());
                            }
                            collect(value, found);
                        }
                        _ => collect(value, found),
                    }
                }
            }
            Value::Array(items) => items.iter().for_each(|item| collect(item, found)),
            _ => {}
        }
    }
    let mut found = Vec::new();
    collect(&entry.arguments, &mut found);
    if let Some(result) = &entry.result {
        collect(result, &mut found);
    }
    found
}

/// Events of the view.
#[derive(Clone, Debug, PartialEq)]
pub enum McpLogViewEvent {
    /// A task link was clicked; the owner focuses the task in the Work panel.
    FocusTask(String),
}

pub struct McpLogView {
    title: SharedString,
    log: McpLog,
    entries: Vec<LogEntry>,
    append_error: Option<String>,
    memory_only: bool,
    filter: LogFilter,
    expanded: HashSet<u64>,
    focus_handle: FocusHandle,
    _events: Task<()>,
}

impl McpLogView {
    pub fn new(log: McpLog, events: Receiver<McpLogEvent>, cx: &mut Context<Self>) -> Self {
        Self::with_title(MCP_LOG_TITLE, log, events, cx)
    }

    /// A view over `log` whose tab reads `title`, for a log other than the MCP server's.
    pub fn with_title(
        title: impl Into<SharedString>,
        log: McpLog,
        events: Receiver<McpLogEvent>,
        cx: &mut Context<Self>,
    ) -> Self {
        let task = cx.spawn(async move |this, cx| {
            while let Ok(event) = events.recv().await {
                let alive = this
                    .update(cx, |this, cx| {
                        this.apply(event);
                        cx.notify();
                    })
                    .is_ok();
                if !alive {
                    break;
                }
            }
        });
        Self {
            title: title.into(),
            entries: log.entries(),
            append_error: log.append_error(),
            memory_only: log.is_memory_only(),
            log,
            filter: LogFilter::default(),
            expanded: HashSet::new(),
            focus_handle: cx.focus_handle(),
            _events: task,
        }
    }

    fn apply(&mut self, event: McpLogEvent) {
        match event {
            McpLogEvent::Recorded(entry) => {
                if !self.entries.iter().any(|e| e.seq == entry.seq) {
                    self.entries.push(entry);
                }
            }
            McpLogEvent::AppendFailed(error) => {
                self.append_error.get_or_insert(error);
            }
        }
    }

    pub fn filter(&self) -> &LogFilter {
        &self.filter
    }

    /// The shown entries, newest first.
    pub fn visible(&self) -> Vec<&LogEntry> {
        visible_entries(&self.entries, &self.filter)
    }

    pub fn append_error(&self) -> Option<&str> {
        self.append_error.as_deref()
    }

    pub fn is_memory_only(&self) -> bool {
        self.memory_only
    }

    pub fn log(&self) -> &McpLog {
        &self.log
    }

    pub fn set_filter(&mut self, filter: LogFilter, cx: &mut Context<Self>) {
        self.filter = filter;
        cx.notify();
    }

    pub fn toggle_tool(&mut self, tool: &str, cx: &mut Context<Self>) {
        let mut filter = self.filter.clone();
        filter.tool = if filter.tool.as_deref() == Some(tool) {
            None
        } else {
            Some(tool.to_string())
        };
        self.set_filter(filter, cx);
    }

    pub fn toggle_session(&mut self, session: &str, cx: &mut Context<Self>) {
        let mut filter = self.filter.clone();
        filter.session = if filter.session.as_deref() == Some(session) {
            None
        } else {
            Some(session.to_string())
        };
        self.set_filter(filter, cx);
    }

    pub fn toggle_errors_only(&mut self, cx: &mut Context<Self>) {
        let mut filter = self.filter.clone();
        filter.errors_only = !filter.errors_only;
        self.set_filter(filter, cx);
    }

    pub fn toggle_expanded(&mut self, seq: u64, cx: &mut Context<Self>) {
        if !self.expanded.remove(&seq) {
            self.expanded.insert(seq);
        }
        cx.notify();
    }

    pub fn is_expanded(&self, seq: u64) -> bool {
        self.expanded.contains(&seq)
    }

    /// Called when a task link is clicked.
    pub fn focus_task(&mut self, task_id: &str, cx: &mut Context<Self>) {
        cx.emit(McpLogViewEvent::FocusTask(task_id.to_string()));
    }

    fn render_entry(&self, entry: &LogEntry, cx: &mut Context<Self>) -> impl IntoElement {
        let seq = entry.seq;
        let tool = entry.tool.clone().unwrap_or_else(|| "(none)".to_string());
        let session = &entry.session;
        let error = is_error_entry(entry);
        let expanded = self.is_expanded(seq);
        let mut row = v_flex()
            .id(("mcp-log-entry", seq as usize))
            .gap_1()
            .p_1()
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Button::new(("toggle", seq as usize), if expanded { "v" } else { ">" })
                            .on_click(
                                cx.listener(move |this, _, _, cx| this.toggle_expanded(seq, cx)),
                            ),
                    )
                    .child(Label::new(format!("#{seq}")))
                    .child({
                        Button::new(("tool", seq as usize), tool.clone()).on_click(
                            cx.listener(move |this, _, _, cx| this.toggle_tool(&tool, cx)),
                        )
                    })
                    .child({
                        let id = session.id.clone();
                        Button::new(("session", seq as usize), session.label.clone()).on_click(
                            cx.listener(move |this, _, _, cx| this.toggle_session(&id, cx)),
                        )
                    })
                    .child(Label::new(format!("{} ms", entry.duration_ms)))
                    .when(error, |row| {
                        row.child(
                            Label::new(entry.error.clone().unwrap_or_else(|| "error".into()))
                                .color(Color::Error),
                        )
                    }),
            );
        let ids = task_ids(entry);
        if !ids.is_empty() {
            row = row.child(h_flex().gap_1().children(ids.into_iter().enumerate().map(
                |(index, id)| {
                    let target = id.clone();
                    Button::new(("task", seq as usize * 1000 + index), id)
                        .on_click(cx.listener(move |this, _, _, cx| this.focus_task(&target, cx)))
                },
            )));
        }
        if expanded {
            let pretty = |value: &Value| {
                serde_json::to_string_pretty(value).unwrap_or_else(|_| value.to_string())
            };
            row = row
                .child(Label::new(format!(
                    "arguments: {}",
                    pretty(&entry.arguments)
                )))
                .child(Label::new(format!(
                    "result: {}",
                    entry.result.as_ref().map(pretty).unwrap_or_default()
                )));
        }
        row
    }
}

impl EventEmitter<McpLogViewEvent> for McpLogView {}

impl Focusable for McpLogView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for McpLogView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let visible: Vec<LogEntry> = self.visible().into_iter().cloned().collect();
        let errors_only = self.filter.errors_only;
        v_flex()
            .id("mcp-log-view")
            .key_context("McpLogView")
            .track_focus(&self.focus_handle)
            .size_full()
            .overflow_y_scroll()
            .p_2()
            .gap_1()
            .when(self.memory_only, |this| {
                this.child(Label::new(
                    "The call log is memory-only: entries are not saved to disk.",
                ))
            })
            .when_some(self.append_error.clone(), |this, error| {
                this.child(
                    Label::new(format!("Could not save to the log file: {error}"))
                        .color(Color::Error),
                )
            })
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Button::new("errors-only", "Errors only")
                            .toggle_state(errors_only)
                            .on_click(cx.listener(|this, _, _, cx| this.toggle_errors_only(cx))),
                    )
                    .child(Button::new("clear-filters", "Clear filters").on_click(
                        cx.listener(|this, _, _, cx| this.set_filter(LogFilter::default(), cx)),
                    ))
                    .when_some(self.filter.tool.clone(), |this, tool| {
                        this.child(Label::new(format!("tool: {tool}")))
                    })
                    .when_some(self.filter.session.clone(), |this, session| {
                        this.child(Label::new(format!("session: {session}")))
                    }),
            )
            .children(
                visible
                    .iter()
                    .map(|entry| self.render_entry(entry, cx).into_any_element()),
            )
    }
}

impl Item for McpLogView {
    type Event = McpLogViewEvent;

    fn major_mode(&self, _: &gpui::App) -> Option<bongos_buffers_model::ModeName> {
        Some(bongos_buffers_model::ModeName::new("mcp-log-mode"))
    }

    fn to_item_events(_: &Self::Event, _: &mut dyn FnMut(ItemEvent)) {}

    fn tab_content_text(&self, _detail: usize, _cx: &App) -> SharedString {
        self.title.clone()
    }

    fn telemetry_event_text(&self) -> Option<&'static str> {
        None
    }
}

/// The title of the MCP log's view.
pub const MCP_LOG_TITLE: &str = "MCP Log";

/// The title of the attach log's view.
pub const ATTACH_LOG_TITLE: &str = "Attach log";

/// The action of the attach log; the status item runs it when it shows the attach text alone.
pub mod attach {
    use gpui::actions;

    actions!(
        attach,
        [
            /// Opens the attach log.
            ShowLog
        ]
    );
}

impl McpLogView {
    /// The title of the view's tab, which tells the log views apart.
    pub fn title(&self) -> &SharedString {
        &self.title
    }
}

/// Opens the log view titled `title` over `log` on `workspace`, or activates the one already open
/// with that title. `events` is the receiver of the log; each opened view consumes a clone of it.
pub fn open_log_view(
    workspace: &mut Workspace,
    title: &'static str,
    log: &McpLog,
    events: &Receiver<McpLogEvent>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let existing = workspace
        .items_of_type::<McpLogView>(cx)
        .find(|view| view.read(cx).title().as_ref() == title);
    if let Some(existing) = existing {
        workspace.activate_item(&existing, true, true, window, cx);
        return;
    }
    let view = cx.new(|cx| McpLogView::with_title(title, log.clone(), events.clone(), cx));
    cx.subscribe_in(&view, window, |workspace, _, event, window, cx| {
        let McpLogViewEvent::FocusTask(id) = event;
        bongos_work::focus_task(id, workspace, window, cx);
    })
    .detach();
    workspace.add_item_to_active_pane(Box::new(view), None, true, window, cx);
}

/// Registers `mcp: show log` on `workspace`: it opens the log view, or activates it when open.
/// `events` is the receiver `McpLog::open` returned; each opened view consumes a clone of it.
/// The caller registers this only when `mcp.enabled` is on.
pub fn register_show_log(workspace: &mut Workspace, log: McpLog, events: Receiver<McpLogEvent>) {
    workspace.register_action(move |workspace, _: &ShowLog, window, cx| {
        open_log_view(workspace, MCP_LOG_TITLE, &log, &events, window, cx);
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use bongos_mcp::{PeerInfo, refused_entry};
    use bongos_mcp_model::{Clock, LogFlags, LogSession};
    use gpui::TestAppContext;
    use serde_json::json;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicI64, Ordering};

    struct FakeClock(AtomicI64);

    impl Clock for FakeClock {
        fn now_millis(&self) -> i64 {
            self.0.fetch_add(10, Ordering::SeqCst)
        }
    }

    fn entry(tool: &str, session: &str, error: Option<&str>, arguments: Value) -> LogEntry {
        LogEntry {
            seq: 0,
            at: 0,
            session: LogSession {
                id: session.to_string(),
                label: session.to_string(),
                kind: "chat".to_string(),
            },
            tool: Some(tool.to_string()),
            arguments,
            result: Some(json!({ "ok": true })),
            error: error.map(str::to_string),
            duration_ms: 1,
            flags: LogFlags::default(),
        }
    }

    fn open(dir: &tempfile::TempDir) -> (McpLog, Receiver<McpLogEvent>) {
        McpLog::open(dir.path(), Arc::new(FakeClock(AtomicI64::new(1000))))
    }

    fn seqs(entries: &[&LogEntry]) -> Vec<u64> {
        entries.iter().map(|e| e.seq).collect()
    }

    #[gpui::test]
    fn entries_are_newest_first(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let (log, events) = open(&dir);
        for tool in ["a", "b", "c"] {
            log.record(entry(tool, "s1", None, json!({})));
        }
        let view = cx.new(|cx| McpLogView::new(log, events, cx));
        view.read_with(cx, |view, _| {
            let tools: Vec<_> = view
                .visible()
                .iter()
                .map(|e| e.tool.clone().unwrap())
                .collect();
            assert_eq!(tools, ["c", "b", "a"]);
        });
    }

    #[gpui::test]
    fn a_titled_log_view_names_its_tab(cx: &mut TestAppContext) {
        let (log, events) = McpLog::memory_only(Arc::new(FakeClock(AtomicI64::new(1000))));
        log.record(entry("read", "s1", None, json!({})));
        let titled = cx.new(|cx| McpLogView::with_title("Attach log", log, events, cx));
        let plain = filter_view(cx);
        cx.read(|cx| {
            assert_eq!(titled.read(cx).tab_content_text(0, cx), "Attach log");
            assert_eq!(titled.read(cx).visible().len(), 1);
            assert_eq!(plain.read(cx).tab_content_text(0, cx), "MCP Log");
        });
    }

    #[gpui::test]
    fn the_log_tab_reports_mcp_log_mode(cx: &mut TestAppContext) {
        let view = filter_view(cx);
        let mode = cx.read(|cx| {
            workspace::item::ItemHandle::major_mode(&view, cx)
                .as_str()
                .to_string()
        });
        assert_eq!(mode, "mcp-log-mode");
    }

    fn filter_view(cx: &mut TestAppContext) -> gpui::Entity<McpLogView> {
        let dir = tempfile::tempdir().unwrap();
        let (log, events) = open(&dir);
        log.record(entry("read", "s1", None, json!({})));
        log.record(entry("write", "s1", Some("denied"), json!({})));
        log.record(entry("read", "s2", Some("boom"), json!({})));
        cx.new(|cx| McpLogView::new(log, events, cx))
    }

    #[gpui::test]
    fn filters_by_tool(cx: &mut TestAppContext) {
        let view = filter_view(cx);
        view.update(cx, |view, cx| {
            view.toggle_tool("read", cx);
            assert_eq!(seqs(&view.visible()), [3, 1]);
        });
    }

    #[gpui::test]
    fn filters_by_session(cx: &mut TestAppContext) {
        let view = filter_view(cx);
        view.update(cx, |view, cx| {
            view.toggle_session("s1", cx);
            assert_eq!(seqs(&view.visible()), [2, 1]);
        });
    }

    #[gpui::test]
    fn filters_errors_only(cx: &mut TestAppContext) {
        let view = filter_view(cx);
        view.update(cx, |view, cx| {
            view.toggle_errors_only(cx);
            assert_eq!(seqs(&view.visible()), [3, 2]);
        });
    }

    #[gpui::test]
    fn refused_connection_is_shown_as_an_error(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let (log, events) = open(&dir);
        log.record(entry("read", "s1", None, json!({})));
        log.record(refused_entry("bad token", &PeerInfo { uid: Some(1) }));
        let view = cx.new(|cx| McpLogView::new(log, events, cx));
        view.update(cx, |view, cx| {
            view.toggle_errors_only(cx);
            let shown = view.visible();
            assert_eq!(shown.len(), 1);
            assert!(shown[0].flags.refused && is_error_entry(shown[0]));
        });
    }

    #[gpui::test]
    fn new_entry_appears_on_event(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let (log, events) = open(&dir);
        let view = cx.new(|cx| McpLogView::new(log.clone(), events, cx));
        view.read_with(cx, |view, _| assert!(view.visible().is_empty()));
        log.record(entry("read", "s1", None, json!({})));
        cx.run_until_parked();
        view.read_with(cx, |view, _| assert_eq!(seqs(&view.visible()), [1]));
    }

    #[gpui::test]
    fn task_link_focuses_the_task(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let (log, events) = open(&dir);
        let recorded = log.record(entry("task_get", "s1", None, json!({ "task_id": "T-7" })));
        assert_eq!(task_ids(&recorded), ["T-7"]);
        let view = cx.new(|cx| McpLogView::new(log, events, cx));
        let seen = Arc::new(parking_lot::Mutex::new(Vec::new()));
        let sink = seen.clone();
        let _subscription = cx.update(|cx| {
            cx.subscribe(&view, move |_, event: &McpLogViewEvent, _| {
                sink.lock().push(event.clone())
            })
        });
        view.update(cx, |view, cx| view.focus_task("T-7", cx));
        assert_eq!(
            *seen.lock(),
            [McpLogViewEvent::FocusTask("T-7".to_string())]
        );
    }
}
