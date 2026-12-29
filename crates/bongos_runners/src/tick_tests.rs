//! Tests of the tick, the remote reads and stale honesty, on the fixed clock moved by the fake
//! executor.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Duration;

use anyhow::Result;
use bongos_buffers_core::live::{self, LiveBuffers};
use bongos_lanes_ui::LanesSource;
use bongos_project_repo::{LedgerRead, StateError};
use bongos_project_repo_model::authority::{EngineId, UnixSeconds};
use bongos_runners_model::{RowKey, RunKey};
use bongos_unattended_model::ledger::{JobRow, Row, job_key};
use chrono::{DateTime, Utc};
use futures::channel::oneshot;
use gpui::{BorrowAppContext as _, Entity, Task, TestAppContext, size};
use language::Point;
use settings::SettingsStore;

use crate::model::refreshed;
use crate::view_tests::{FakeRunners, MINUTE, NOW, World, fixture, running_key, setup};
use crate::{OFF_MESSAGE, RemoteFacts, RunnersBuffers, RunnersModel, RunnersSource, RunnersView};

const RUN_URL: &str = "https://github.com/acme/app/actions/runs/7";
const HOSTED_TASK: &str = "deploy";

fn rfc3339(ms: i64) -> String {
    DateTime::<Utc>::from_timestamp_millis(ms)
        .expect("a valid time")
        .to_rfc3339()
}

fn secs(ms: i64) -> UnixSeconds {
    UnixSeconds::try_from(ms / 1000).expect("a time after 1970")
}

/// A hosted job running for ten minutes before `NOW`, as a line of a remote ledger.
fn hosted_line() -> String {
    let row: JobRow = serde_json::from_value(serde_json::json!({
        "run": "hosted-run",
        "lane": "gh-1",
        "workflow": "implement step",
        "task": HOSTED_TASK,
        "subject": format!("task:{HOSTED_TASK}"),
        "started": rfc3339(NOW - 10 * MINUTE),
        "outcome": "running",
        "run_url": RUN_URL,
    }))
    .expect("a job row");
    let value = Row::Job(row.clone()).to_value().expect("a row value");
    format!("{} {value}", job_key(&row.run))
}

fn hosted_read(at_ms: i64) -> LedgerRead {
    LedgerRead {
        engines: vec![(
            EngineId::new("hosted-acme").expect("an engine id"),
            vec![hosted_line()],
        )],
        at: Some(secs(at_ms)),
        newest_commit: Some(secs(at_ms - MINUTE)),
    }
}

fn hosted_key() -> RowKey {
    RowKey::run(HOSTED_TASK, RunKey::Url(RUN_URL.to_string()))
}

/// A project's records with a remote: the fake lanes and ledger, the facts of its last refresh
/// and the answer each ledger read gives.
struct RemoteRunners {
    local: Rc<FakeRunners>,
    id: String,
    facts: Cell<Option<RemoteFacts>>,
    answer: RefCell<Result<LedgerRead, String>>,
    /// While set, each read waits for its gate.
    hold: Cell<bool>,
    gates: RefCell<Vec<oneshot::Sender<()>>>,
    reads: Cell<usize>,
}

impl RunnersSource for RemoteRunners {
    fn lanes(&self) -> &dyn LanesSource {
        self.local.lanes()
    }

    fn local_jobs(&self, since: DateTime<Utc>, cx: &gpui::App) -> Result<Vec<JobRow>> {
        self.local.local_jobs(since, cx)
    }

    fn run_status(&self, _: &str, _: &gpui::App) -> Option<bongos_workflow::RunStatus> {
        None
    }

    fn project_id(&self) -> Option<String> {
        Some(self.id.clone())
    }

    fn remote_facts(&self) -> Option<RemoteFacts> {
        self.facts.get()
    }

    fn read_ledgers(
        &self,
        _: UnixSeconds,
        cx: &gpui::App,
    ) -> Option<Task<Result<LedgerRead, StateError>>> {
        self.reads.set(self.reads.get() + 1);
        let answer = self
            .answer
            .borrow()
            .clone()
            .map_err(StateError::RemoteUnreachable);
        if !self.hold.get() {
            return Some(Task::ready(answer));
        }
        let (gate, opened) = oneshot::channel();
        self.gates.borrow_mut().push(gate);
        Some(cx.background_executor().spawn(async move {
            opened.await.ok();
            answer
        }))
    }
}

/// A project `slug` whose lanes are `kind`'s, refreshed and read at `NOW`.
fn remote(slug: &str, kind: &str) -> Rc<RemoteRunners> {
    Rc::new(RemoteRunners {
        local: fixture(kind, "usage"),
        id: format!("{slug}-repository"),
        facts: Cell::new(Some(RemoteFacts {
            at: Some(secs(NOW)),
            unreachable: false,
        })),
        answer: RefCell::new(Ok(hosted_read(NOW))),
        hold: Cell::new(false),
        gates: RefCell::new(Vec::new()),
        reads: Cell::new(0),
    })
}

/// The world, with the projects of `sources` resolving to them.
async fn world_of(sources: &[(&str, Rc<RemoteRunners>)], cx: &mut TestAppContext) -> World {
    let mut world = setup(true, cx).await;
    let map: HashMap<String, Rc<RemoteRunners>> = sources
        .iter()
        .map(|(slug, source)| (slug.to_string(), source.clone()))
        .collect();
    world.cx.update(|_, cx| {
        crate::set_source_resolver(
            move |slug, _| {
                map.get(slug)
                    .cloned()
                    .map(|source| source as Rc<dyn RunnersSource>)
            },
            cx,
        )
    });
    world
}

impl World {
    fn advance(&mut self, by: Duration) {
        self.cx.executor().advance_clock(by);
        self.cx.run_until_parked();
    }

    fn read<T>(&mut self, model: &Entity<RunnersModel>, f: impl FnOnce(&RunnersModel) -> T) -> T {
        self.cx.update(|_, cx| f(model.read(cx)))
    }

    fn refreshed(&mut self, source: &RemoteRunners) {
        let id = source.id.clone();
        self.cx.update(|_, cx| refreshed(&id, cx));
        self.cx.run_until_parked();
    }

    fn line(&mut self, view: &Entity<RunnersView>, key: &RowKey) -> Option<String> {
        let line = self.line_of(view, key)?;
        self.text(view).lines().nth(line).map(str::to_string)
    }

    /// Kills the buffer of `slug` and closes its view.
    fn kill(&mut self, slug: &str, view: Entity<RunnersView>) {
        let (id, _) = self
            .cx
            .update(|_, cx| RunnersBuffers::get(slug, cx))
            .expect("the buffer is live");
        let kind = self
            .cx
            .update(|_, cx| LiveBuffers::global(cx).and_then(|registry| registry.read(cx).kind(id)))
            .expect("the buffer has a kind");
        self.cx.update(|window, cx| kind.kill(window, cx).detach());
        assert!(self.cx.update(|_, cx| live::remove(id, cx)));
        let pane = self
            .cx
            .update(|_, cx| self.workspace.read(cx).active_pane().clone());
        let item = view.entity_id();
        self.cx.update(|window, cx| {
            pane.update(cx, |pane, cx| {
                pane.close_item_by_id(item, workspace::SaveIntent::Skip, window, cx)
                    .detach()
            })
        });
        drop(view);
        drop(kind);
        self.cx.run_until_parked();
    }
}

/// How many cells of `line` the bar fills.
fn bar_cells(line: &str) -> usize {
    line.chars()
        .filter(|c| matches!(c, '=' | '>' | '~'))
        .count()
}

#[gpui::test]
async fn a_visible_buffer_redraws_each_second_and_its_running_bar_grows(cx: &mut TestAppContext) {
    let alpha = remote("alpha", "build");
    let mut world = world_of(&[("alpha", alpha.clone())], cx).await;
    let view = world.open("alpha");
    let model = world.model(&view);
    let key = running_key("build", "usage");
    let line = world.line_of(&view, &key).expect("the running row");
    world.put_cursor(&view, Point::new(line as u32, 4));
    world
        .cx
        .update(|_, cx| model.update(cx, |model, cx| model.toggle_fold("usage-next", cx)));
    world.cx.run_until_parked();
    let folded = world.read(&model, |model| model.folded().clone());
    let before = bar_cells(&world.line(&view, &key).expect("the running row"));
    assert!(world.read(&model, RunnersModel::ticking));
    for second in 1..=3 {
        let redraws = world.read(&model, RunnersModel::redraws);
        world.advance(Duration::from_secs(1));
        assert_eq!(world.read(&model, RunnersModel::ticks), second);
        assert_eq!(world.read(&model, RunnersModel::redraws), redraws + 1);
    }
    world.advance(Duration::from_secs(20 * 60));
    let after = bar_cells(&world.line(&view, &key).expect("the running row"));
    assert!(
        after > before,
        "the bar grew from {before} to {after} cells"
    );
    // Fold state and point are kept across the ticks.
    assert_eq!(world.read(&model, |model| model.folded().clone()), folded);
    let (_, head) = world.selections(&view)[0];
    assert_eq!(world.key_at(&view, head.row as usize), Some(key));
    assert_eq!(head.column, 4);
}

#[gpui::test]
async fn a_hidden_buffer_stops_ticking_and_resumes_on_show(cx: &mut TestAppContext) {
    let alpha = remote("alpha", "build");
    let beta = remote("beta", "check");
    let mut world = world_of(&[("alpha", alpha.clone()), ("beta", beta.clone())], cx).await;
    let alpha_view = world.open("alpha");
    let alpha_model = world.model(&alpha_view);
    // Beta's buffer covers alpha's in the one pane.
    world.open("beta");
    world.advance(Duration::from_secs(1));
    world.advance(Duration::from_secs(1));
    assert!(!world.read(&alpha_model, RunnersModel::ticking));
    let ticks = world.read(&alpha_model, RunnersModel::ticks);
    let redraws = world.read(&alpha_model, RunnersModel::redraws);
    for _ in 0..5 {
        world.advance(Duration::from_secs(1));
    }
    assert_eq!(world.read(&alpha_model, RunnersModel::ticks), ticks);
    assert_eq!(world.read(&alpha_model, RunnersModel::redraws), redraws);
    world.open("alpha");
    assert!(world.read(&alpha_model, RunnersModel::ticking));
    world.advance(Duration::from_secs(1));
    assert_eq!(world.read(&alpha_model, RunnersModel::ticks), ticks + 1);
}

#[gpui::test]
async fn a_refresh_of_a_project_reads_its_ledger_only(cx: &mut TestAppContext) {
    let alpha = remote("alpha", "build");
    let beta = remote("beta", "check");
    let gamma = remote("gamma", "lint");
    let mut world = world_of(
        &[
            ("alpha", alpha.clone()),
            ("beta", beta.clone()),
            ("gamma", gamma.clone()),
        ],
        cx,
    )
    .await;
    world.open("alpha");
    world.open("beta");
    // Each buffer read once as it opened; gamma has no buffer and reads nothing.
    assert_eq!((alpha.reads.get(), beta.reads.get()), (1, 1));
    world.refreshed(&alpha);
    assert_eq!((alpha.reads.get(), beta.reads.get()), (2, 1));
    world.refreshed(&gamma);
    assert_eq!(gamma.reads.get(), 0);
    assert_eq!((alpha.reads.get(), beta.reads.get()), (2, 1));
}

#[gpui::test]
async fn a_newer_read_replaces_the_one_in_flight(cx: &mut TestAppContext) {
    let alpha = remote("alpha", "build");
    alpha.hold.set(true);
    let mut world = world_of(&[("alpha", alpha.clone())], cx).await;
    let view = world.open("alpha");
    let model = world.model(&view);
    // No read landed yet: the age is "never".
    alpha.facts.set(Some(RemoteFacts {
        at: None,
        unreachable: false,
    }));
    world
        .cx
        .update(|_, cx| model.update(cx, |model, cx| model.redraw(cx)));
    let text = world.text(&view);
    assert!(text.contains("remote not read"), "{text}");
    assert!(world.line_of(&view, &hosted_key()).is_none(), "{text}");
    world.refreshed(&alpha);
    let gates = alpha.gates.take();
    assert_eq!(gates.len(), 2);
    assert!(gates[0].is_canceled(), "the first read was dropped");
    assert!(!gates[1].is_canceled());
    assert!(world.read(&model, RunnersModel::remote_reading));
    let mut gates = gates.into_iter();
    gates.nth(1).expect("the second gate").send(()).ok();
    world.cx.run_until_parked();
    assert!(!world.read(&model, RunnersModel::remote_reading));
    assert!(world.line_of(&view, &hosted_key()).is_some());
}

#[gpui::test]
async fn killing_a_buffer_stops_its_tick_and_reads_only(cx: &mut TestAppContext) {
    let alpha = remote("alpha", "build");
    let beta = remote("beta", "check");
    let mut world = world_of(&[("alpha", alpha.clone()), ("beta", beta.clone())], cx).await;
    let alpha_view = world.open("alpha");
    let alpha_model = world.model(&alpha_view).downgrade();
    let beta_view = world.open("beta");
    let beta_model = world.model(&beta_view);
    world.kill("alpha", alpha_view);
    assert!(alpha_model.upgrade().is_none(), "alpha's model is gone");
    world.refreshed(&alpha);
    assert_eq!(alpha.reads.get(), 1);
    world.refreshed(&beta);
    assert_eq!(beta.reads.get(), 2);
    let ticks = world.read(&beta_model, RunnersModel::ticks);
    world.advance(Duration::from_secs(1));
    world.advance(Duration::from_secs(1));
    assert_eq!(world.read(&beta_model, RunnersModel::ticks), ticks + 2);
}

#[gpui::test]
async fn past_the_poll_interval_the_header_says_stale_and_hosted_bars_stop(
    cx: &mut TestAppContext,
) {
    let alpha = remote("alpha", "build");
    let mut world = world_of(&[("alpha", alpha.clone())], cx).await;
    let view = world.open("alpha");
    let local = running_key("build", "usage");
    let text = world.text(&view);
    assert!(text.contains("remote read"), "{text}");
    assert!(!text.contains("(stale)"), "{text}");
    let hosted = world.line(&view, &hosted_key()).expect("the hosted row");
    assert!(hosted.trim_end().ends_with('>'), "{hosted}");
    world.advance(Duration::from_secs(61));
    let text = world.text(&view);
    assert!(text.contains("(stale)"), "{text}");
    world.advance(Duration::from_secs(20 * 60));
    let text = world.text(&view);
    assert!(text.contains("remote read 21m ago (stale)"), "{text}");
    let hosted = world.line(&view, &hosted_key()).expect("the hosted row");
    assert!(hosted.trim_end().ends_with('~'), "{hosted}");
    let local = world.line(&view, &local).expect("the local row");
    assert!(
        hosted.trim_end().chars().count() < local.trim_end().chars().count(),
        "the hosted bar ends at the read time, before now:\n{hosted}\n{local}"
    );
}

#[gpui::test]
async fn a_runner_clock_ahead_of_the_remote_shows_skew_on_the_header_and_the_row(
    cx: &mut TestAppContext,
) {
    let alpha = remote("alpha", "build");
    let mut world = world_of(&[("alpha", alpha.clone())], cx).await;
    let view = world.open("alpha");
    let text = world.text(&view);
    assert!(!text.contains("clock skew"), "{text}");
    let row = world.line(&view, &hosted_key()).expect("the hosted row");
    assert!(!row.contains('^'), "{row}");
    // The newest commit is 30 seconds past the last read: the runner clock is ahead.
    let mut read = hosted_read(NOW);
    read.newest_commit = Some(secs(NOW + 30_000));
    *alpha.answer.borrow_mut() = Ok(read);
    world.refreshed(&alpha);
    let text = world.text(&view);
    assert!(text.contains("clock skew +30s vs github"), "{text}");
    let row = world.line(&view, &hosted_key()).expect("the hosted row");
    assert!(row.contains('^'), "{row}");
}

#[gpui::test]
async fn an_unreachable_remote_is_stale_at_once(cx: &mut TestAppContext) {
    let alpha = remote("alpha", "build");
    alpha.facts.set(Some(RemoteFacts {
        at: Some(secs(NOW)),
        unreachable: true,
    }));
    let mut world = world_of(&[("alpha", alpha.clone())], cx).await;
    let view = world.open("alpha");
    let text = world.text(&view);
    assert!(text.contains("(stale)"), "{text}");
    let hosted = world.line(&view, &hosted_key()).expect("the hosted row");
    assert!(hosted.trim_end().ends_with('~'), "{hosted}");
}

#[gpui::test]
async fn a_failed_read_keeps_the_old_rows_and_shows_the_error(cx: &mut TestAppContext) {
    let alpha = remote("alpha", "build");
    let mut world = world_of(&[("alpha", alpha.clone())], cx).await;
    let view = world.open("alpha");
    assert!(world.line_of(&view, &hosted_key()).is_some());
    *alpha.answer.borrow_mut() = Err("network down".to_string());
    world.refreshed(&alpha);
    let text = world.text(&view);
    assert!(
        text.lines()
            .any(|line| line == "ledger read failed: the remote cannot be reached: network down"),
        "{text}"
    );
    assert!(text.contains("(stale)"), "{text}");
    assert!(world.line_of(&view, &hosted_key()).is_some(), "{text}");
    // The next good read clears the error.
    *alpha.answer.borrow_mut() = Ok(hosted_read(NOW));
    world.refreshed(&alpha);
    let text = world.text(&view);
    assert!(!text.contains("ledger read failed"), "{text}");
}

#[cfg(debug_assertions)]
#[gpui::test]
async fn dump_while_off_says_the_off_message(cx: &mut TestAppContext) {
    let alpha = remote("alpha", "build");
    let mut world = world_of(&[("alpha", alpha.clone())], cx).await;
    world.open("alpha");
    world.cx.update(|_, cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.runners.get_or_insert_default().enabled = Some(false);
            });
        });
    });
    world.cx.run_until_parked();
    world.run(crate::Dump);
    assert_eq!(*world.messages.borrow(), [OFF_MESSAGE.to_string()]);
}

#[gpui::test]
async fn the_page_is_laid_out_as_wide_as_the_editor_shows(cx: &mut TestAppContext) {
    let alpha = remote("alpha", "build");
    let mut world = world_of(&[("alpha", alpha.clone())], cx).await;
    let view = world.open("alpha");
    let model = world.model(&view);
    let editor = world.editor(&view);
    let shown = |world: &mut World| {
        world.cx.update(|_, cx| {
            editor
                .read(cx)
                .visible_column_count()
                .map(|columns| columns.floor() as usize)
        })
    };
    let wide = shown(&mut world).expect("the editor measured its width");
    assert_eq!(world.read(&model, RunnersModel::width), wide);
    world
        .cx
        .simulate_resize(size(gpui::px(400.), gpui::px(600.)));
    world.cx.run_until_parked();
    let narrow = shown(&mut world).expect("the editor measured its width");
    assert_ne!(narrow, wide);
    assert_eq!(world.read(&model, RunnersModel::width), narrow);
    let text = world.text(&view);
    assert!(
        text.lines().all(|line| line.chars().count() <= narrow),
        "{text}"
    );
}
