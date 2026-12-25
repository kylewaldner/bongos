//! Tests of the Lanes view's pool, queue and trigger sections and of the `lanes: start` summary:
//! the rows as plain functions of their facts at a fixed time, the keys on the rows, and a fresh
//! home that shows nothing.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::Result;
use bongos_lanes::SummarySection as _;
use bongos_lanes_ui::{LanesViewSection as _, SectionActions, SectionCommand};
use bongos_pools_model::{
    GuardCheck, GuardReading, GuardValue, Hold, Holder, HolderLabel, HolderPath, HostRef, Item,
    ItemState, Level, Need, NeedMode, OwnerKey, PoolKind, PoolState, PoolTable, RequestId, Stamp,
    Timestamp, Waiter,
};
use chrono::{DateTime, Utc};
use gpui::{
    App, Context, FocusHandle, Focusable, InteractiveElement as _, IntoElement, KeyBinding, Render,
    Styled as _, TestAppContext, Window, div,
};

use crate::lanes_sections::FactsSection;
use bongos_pools::Zone;
use bongos_pools::lanes_sections::{
    POOLS_CONTEXT, PoolsViewSource, Row, SummaryPart, Target, ViewFacts, duration_text, guard_text,
    hook_summary, pool_rows, pool_summary, queue_rows, queue_summary, trigger_rows,
    trigger_summary,
};
use bongos_pools::triggers::{FiringResult, TriggerRecord};
use bongos_pools::{Declaration, DefinitionTexts, ProjectRef};
use bongos_pools::{MachineFile, PoolMeta};

pub(crate) fn at(text: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(text)
        .unwrap()
        .with_timezone(&Utc)
}

/// 2026-03-01 10:00:00 UTC, the time every row is measured to.
pub(crate) fn now() -> DateTime<Utc> {
    at("2026-03-01T10:00:00Z")
}

fn stamp_ago(span: Duration) -> Timestamp {
    let now = u64::try_from(now().timestamp_millis()).unwrap();
    Timestamp(now - u64::try_from(span.as_millis()).unwrap())
}

fn holder(owner: &str, label: &str, level: Level) -> Holder {
    Holder {
        project: "p".to_string(),
        path: HolderPath {
            owner: OwnerKey(owner.to_string()),
            level,
        },
        label: HolderLabel(label.to_string()),
        host: HostRef { pid: 1, start: 1 },
        process: None,
    }
}

fn need(pool: &str) -> Need {
    Need {
        pool: pool.to_string(),
        mode: None,
        count: None,
    }
}

fn hold(ticket: u64, holder: Holder, ago: Duration) -> Hold {
    Hold {
        ticket,
        request: RequestId(ticket),
        holder,
        need: need("jobs"),
        since: stamp_ago(ago),
    }
}

fn waiter(ticket: u64, holder: Holder, ago: Duration) -> Waiter {
    Waiter {
        ticket,
        request: RequestId(ticket),
        holder,
        mixed: false,
        need: need("jobs"),
        since: stamp_ago(ago),
    }
}

pub(crate) fn facts() -> ViewFacts {
    ViewFacts {
        now: now(),
        zone: Zone::Fixed(chrono::FixedOffset::east_opt(0).unwrap()),
        project_pools: PoolTable::default(),
        machine: MachineFile::default(),
        max_hold: None,
        items: Vec::new(),
        links: false,
        records: BTreeMap::new(),
        effective: BTreeMap::new(),
        texts: None,
        source_note: None,
    }
}

pub(crate) fn texts(
    pools: &str,
    lanes: Option<&str>,
    queues: &str,
    triggers: &str,
) -> Option<Arc<DefinitionTexts>> {
    Some(Arc::new(DefinitionTexts {
        pools: pools.to_string(),
        lanes: lanes.map(str::to_string),
        queues: queues.to_string(),
        triggers: triggers.to_string(),
    }))
}

/// `jobs`, a project rw pool declared with a `max_hold` of 4h, held by the release check for five
/// hours and by a lane job for ten minutes, with two waiters whose tickets are out of order in
/// the table.
pub(crate) fn jobs_facts() -> ViewFacts {
    let mut pool = PoolState::new(PoolKind::Rw, 1);
    pool.holds = vec![
        hold(
            1,
            holder(
                "run-aaaa",
                "release check",
                Level::Step {
                    key: "check".to_string(),
                },
            ),
            Duration::from_secs(5 * 3600),
        ),
        hold(
            2,
            holder("run-bbbb", "lane build-1, job on Usage", Level::Job),
            Duration::from_secs(600),
        ),
    ];
    pool.waiters = vec![
        waiter(
            9,
            holder("run-cccc", "lane docs-1, job on Docs", Level::Job),
            Duration::from_secs(30),
        ),
        waiter(
            7,
            holder("check/usage/lint", "lint check", Level::Run),
            Duration::from_secs(90),
        ),
    ];
    let mut facts = facts();
    facts.project_pools.pools.insert("jobs".to_string(), pool);
    facts.texts = texts(
        "schema = 1\n[[pool]]\nname = \"jobs\"\nkind = \"rw\"\nmax_hold = \"4h\"\n",
        None,
        "",
        "",
    );
    facts
}

fn lines(rows: &[Row]) -> Vec<&str> {
    rows.iter().map(|row| row.text.as_str()).collect()
}

#[test]
fn the_pools_section_lists_holders_and_waiters_in_order_with_times_and_a_flagged_long_hold() {
    let rows = pool_rows(&jobs_facts());
    assert_eq!(
        lines(&rows),
        [
            "jobs  rw  project  size n/a  2 held, 2 waiting",
            "    holds: release check (step check), held 5h, over max hold 4h",
            "    holds: lane build-1, job on Usage (job), held 10m",
            "    waits, place 1: lint check, waited 1m",
            "    waits, place 2: lane docs-1, job on Docs, waited 30s",
        ]
    );
    assert_eq!(
        rows[1].target,
        Target::Hold {
            id: "jobs#1".to_string(),
            run: Some("run-aaaa".to_string())
        }
    );
    assert_eq!(rows[0].target, Target::Run("run-aaaa".to_string()));
    assert_eq!(
        rows[3].target,
        Target::None,
        "a check's key names no run to open"
    );
    assert_eq!(rows[4].target, Target::Run("run-cccc".to_string()));
}

#[test]
fn a_pools_own_max_hold_wins_over_the_setting_in_the_flag() {
    let mut facts = jobs_facts();
    // The setting says 1h; the pool's declared 4h still stands, so only the 5h hold is flagged.
    facts.max_hold = Some(Duration::from_secs(3600));
    let flagged: Vec<bool> = pool_rows(&facts)
        .iter()
        .filter(|row| row.text.contains("holds:"))
        .map(|row| row.text.contains("over max hold"))
        .collect();
    assert_eq!(flagged, [true, false]);
    // A pool that declares none takes the setting's.
    facts.texts = texts(
        "schema = 1\n[[pool]]\nname = \"jobs\"\nkind = \"rw\"\n",
        None,
        "",
        "",
    );
    let flagged: Vec<bool> = pool_rows(&facts)
        .iter()
        .filter(|row| row.text.contains("holds:"))
        .map(|row| row.text.contains("over max hold 1h"))
        .collect();
    assert_eq!(flagged, [true, false]);
}

#[test]
fn a_machine_pool_shows_its_guard_reading_its_size_layer_and_warnings() {
    let mut facts = facts();
    let mut gpu = PoolState::new(PoolKind::Slots, 2).with_guard(GuardCheck::FreeMemoryGb(12.0), 5);
    gpu.guard.as_mut().unwrap().reading = Some(GuardReading {
        value: GuardValue::FreeMemoryGb(9.0),
        at: stamp_ago(Duration::from_secs(3)),
    });
    facts.machine.table.pools.insert("gpu".to_string(), gpu);
    let invoicing = ProjectRef {
        id: "p-1".to_string(),
        name: "Invoicing".to_string(),
    };
    facts.machine.meta.insert(
        "gpu".to_string(),
        PoolMeta {
            set_by: Some(invoicing.clone()),
            declared: vec![
                Declaration {
                    project: invoicing,
                    kind: PoolKind::Slots,
                    size: 2,
                },
                Declaration {
                    project: ProjectRef {
                        id: "p-2".to_string(),
                        name: "Usage".to_string(),
                    },
                    kind: PoolKind::Slots,
                    size: 3,
                },
            ],
        },
    );
    assert_eq!(
        lines(&pool_rows(&facts)),
        [
            "gpu  slots  machine  size 2 (set by project Invoicing)  guard: free memory 9 GB, needs 12  0 held, 0 waiting",
            "    warning: machine pool gpu: project Usage declares 3, project Invoicing set 2",
        ]
    );
    let guard = PoolState::new(PoolKind::Guard, 1).with_guard(
        GuardCheck::FreeDiskGb {
            gb: 20.5,
            path: Some("/work".to_string()),
        },
        5,
    );
    assert_eq!(
        guard_text(guard.guard.as_ref().unwrap()),
        "free disk on /work not read yet, needs 20.5"
    );
}

#[test]
fn durations_are_written_short() {
    let text = |seconds: u64| duration_text(Duration::from_secs(seconds));
    assert_eq!(
        [text(5), text(125), text(3600), text(4500), text(90_000)],
        ["5s", "2m", "1h", "1h 15m", "1d 1h"]
    );
}

pub(crate) fn item(queue: &str, seq: u64, state: ItemState, pushed: &str) -> Item {
    Item {
        id: format!("id-{queue}-{seq}"),
        queue: queue.to_string(),
        seq,
        fields: BTreeMap::new(),
        state,
        attempts: 0,
        claim: None,
        failures: Vec::new(),
        pushed: Stamp {
            by: "kyle".to_string(),
            at: pushed.to_string(),
        },
        ended: None,
        unattended: None,
        refused: None,
        before: Vec::new(),
        after: Vec::new(),
        link_notes: Vec::new(),
        scope: None,
        healing: None,
        areas: Vec::new(),
        paths: Vec::new(),
    }
}

pub(crate) const LANES: &str = r#"schema = 1
[[kind]]
name = "build"
pulls = { queue = "fixes", workflow = "fix" }
[kind.binding]
pools = ["jobs", { pool = "gpu", count = 2, mode = "exclusive" }]
[kind.binding.hooks]
before_job = { run = "lanes/hooks/pre" }
during_job = { run = "lanes/hooks/tick", every = "15m" }

[[kind]]
name = "docs"
"#;

pub(crate) const QUEUES: &str =
    "schema = 1\n[[queue]]\nname = \"fixes\"\n[[queue]]\nname = \"empty\"\n";

#[test]
fn the_queues_section_counts_by_state_and_ages_the_oldest_open_item() {
    let mut facts = facts();
    facts.texts = texts("", None, QUEUES, "");
    facts.items = vec![
        item("fixes", 1, ItemState::Open, "2026-03-01T08:30:00Z"),
        item("fixes", 2, ItemState::Open, "2026-03-01T09:50:00Z"),
        item("fixes", 3, ItemState::Claimed, "2026-03-01T07:00:00Z"),
        item("fixes", 4, ItemState::Done, "2026-02-28T07:00:00Z"),
    ];
    let rows = queue_rows(&facts);
    assert_eq!(
        lines(&rows),
        [
            "empty  no items",
            "fixes  2 open, 1 claimed, 1 done  oldest open 1h 30m",
        ]
    );
    assert_eq!(rows[1].target, Target::Queue("fixes".to_string()));
}

// With links on, a `pulls` entry that names `after_picker` gets a note in the Queues section; with
// them off the section is as it was.
#[test]
fn the_queues_section_notes_a_priority_that_links_make_moot() {
    let lanes = "schema = 1\n[[kind]]\nname = \"build\"\ncount = 1\npulls = [{ queue = \"fixes\", priority = \"after_picker\", workflow = \"fix\" }]\n";
    let mut facts = facts();
    facts.texts = texts("", Some(lanes), QUEUES, "");
    let plain_rows = queue_rows(&facts);
    let plain = lines(&plain_rows);
    assert_eq!(plain, ["empty  no items", "fixes  no items"]);

    facts.links = true;
    let rows = queue_rows(&facts);
    let shown = lines(&rows);
    assert_eq!(shown[..2], plain[..], "the queue rows stay as they were");
    assert_eq!(
        shown[2..],
        [
            "lanes.toml line 5: priority after_picker no longer applies; fixes are taken before the picker"
        ]
    );
    assert_eq!(rows[2].target, Target::None);
}

pub(crate) const TRIGGERS: &str = r#"schema = 1
[[trigger]]
name = "nightly"
on = { timer = { at = ["03:00"] } }
action = { workflow = "release" }

[[trigger]]
name = "on-fixes"
on = { queue = "fixes" }
action = { workflow = "fix" }
"#;

#[test]
fn the_triggers_section_shows_the_next_firing_with_its_layer_and_the_last_result() {
    let mut facts = facts();
    facts.texts = texts("", None, "", TRIGGERS);
    facts.records.insert(
        "nightly".to_string(),
        TriggerRecord {
            last_fired: Some("2026-03-01T03:00:00Z".to_string()),
            last_result: Some(FiringResult::Skipped {
                why: "release already running".to_string(),
            }),
            ..TriggerRecord::default()
        },
    );
    let rows = trigger_rows(&facts);
    assert_eq!(
        lines(&rows),
        [
            "nightly  timer  next 03:00 (definition)  last 7h ago, skipped: release already running",
            "on-fixes  queue fixes  next: when it happens  never fired",
        ]
    );
    assert_eq!(rows[0].target, Target::Trigger("nightly".to_string()));

    // Where the writer knows the project profile, its schedule and its layer are shown.
    let decl = bongos_pools_model::parse_triggers(TRIGGERS).unwrap().decls[0].clone();
    let bongos_pools_model::On::Timer(default) = &decl.on else {
        unreachable!()
    };
    let profile = bongos_pools_model::ProfileSchedule {
        schedule: bongos_pools_model::Schedule::Every(Duration::from_secs(3600)),
        catch_up: None,
    };
    facts.effective.insert(
        "nightly".to_string(),
        bongos_pools_model::effective_schedule(Some(&profile), default, false),
    );
    assert!(
        trigger_rows(&facts)[0]
            .text
            .starts_with("nightly  timer  next 11:00 (project profile)"),
        "{}",
        trigger_rows(&facts)[0].text
    );
}

#[test]
fn the_summary_lists_pools_queues_triggers_and_hooks() {
    let mut facts = jobs_facts();
    facts.texts = texts(
        "schema = 1\n[[pool]]\nname = \"jobs\"\nkind = \"rw\"\n[[pool]]\nname = \"gpu\"\nkind = \"slots\"\nsize = 2\n",
        Some(LANES),
        QUEUES,
        TRIGGERS,
    );
    facts.items = vec![item("fixes", 1, ItemState::Open, "2026-03-01T08:30:00Z")];
    assert_eq!(
        pool_summary(&facts),
        [
            "jobs: rw, project, size n/a",
            "gpu: slots, project, size 2 (declaration)",
            "lane kind build holds jobs, gpu x2 exclusive per job",
        ]
    );
    assert_eq!(
        queue_summary(&facts),
        [
            "fixes: 1 open, pulled by build",
            "empty: 0 open, pulled by no lane kind",
        ]
    );
    assert_eq!(
        trigger_summary(&facts),
        [
            "nightly  timer  next 03:00 (definition)",
            "on-fixes  queue fixes  next: when it happens",
        ]
    );
    assert_eq!(
        hook_summary(&facts),
        ["lane kind build: before_job lanes/hooks/pre, during_job lanes/hooks/tick every 15m"]
    );
}

#[test]
fn a_fresh_home_with_nothing_declared_shows_nothing() {
    let mut facts = facts();
    assert!(pool_rows(&facts).is_empty());
    assert!(queue_rows(&facts).is_empty());
    assert!(trigger_rows(&facts).is_empty());
    assert!(pool_summary(&facts).is_empty());
    assert!(queue_summary(&facts).is_empty());
    assert!(trigger_summary(&facts).is_empty());
    assert!(hook_summary(&facts).is_empty());
    // The same with definitions read and empty, and a lane table that names no pool or hook.
    facts.texts = texts("", Some("schema = 1\n[[kind]]\nname = \"build\"\n"), "", "");
    assert!(pool_rows(&facts).is_empty());
    assert!(pool_summary(&facts).is_empty());
    assert!(hook_summary(&facts).is_empty());
}

/// Facts the test sets, standing for the state store and the commit's definitions.
struct FakeSource(Mutex<ViewFacts>);

impl PoolsViewSource for FakeSource {
    fn facts(&self, _cx: &App) -> Result<ViewFacts> {
        Ok(self.0.lock().unwrap().clone())
    }
}

#[gpui::test]
fn enter_on_a_pool_row_opens_the_holders_run_and_on_a_queue_or_trigger_row_asks_for_show(
    cx: &mut TestAppContext,
) {
    let mut all = jobs_facts();
    all.texts = texts(
        "schema = 1\n[[pool]]\nname = \"jobs\"\nkind = \"rw\"\nmax_hold = \"4h\"\n",
        None,
        QUEUES,
        TRIGGERS,
    );
    all.items = vec![item("fixes", 1, ItemState::Open, "2026-03-01T08:30:00Z")];
    let source: Arc<dyn PoolsViewSource> = Arc::new(FakeSource(Mutex::new(all)));
    let pools = FactsSection::pools(source.clone());
    let queues = FactsSection::queues(source.clone());
    let triggers = FactsSection::triggers(source);
    cx.update(|cx| {
        assert_eq!(pools.key_context(), "LanesPoolsSection");
        assert_eq!(queues.key_context(), "LanesQueuesSection");
        assert_eq!(triggers.key_context(), "LanesTriggersSection");
        assert_eq!(pools.rows(cx).len(), 5);
        assert_eq!(queues.rows(cx).len(), 2);
        assert_eq!(triggers.rows(cx).len(), 2);

        // The pool row and a holder row open the holder's run; a waiter's row, the waiter's.
        let run = |row| Some(SectionCommand::OpenRun(row));
        assert_eq!(pools.enter(0, cx), run("run-aaaa".to_string()));
        assert_eq!(pools.enter(2, cx), run("run-bbbb".to_string()));
        assert_eq!(pools.enter(4, cx), run("run-cccc".to_string()));
        assert_eq!(pools.enter(3, cx), None);
        assert_eq!(pools.enter(9, cx), None);

        let ask = |action: &str, subject: &str| {
            Some(SectionCommand::Action {
                action: action.to_string(),
                subject: subject.to_string(),
            })
        };
        // `empty` sorts before `fixes`.
        assert_eq!(queues.enter(1, cx), ask("queue: show", "fixes"));
        assert_eq!(triggers.enter(1, cx), ask("trigger: show", "on-fixes"));
    });
}

/// A bare element in the Pools section's key context, decorated as the view decorates it.
struct Probe {
    section: Arc<FactsSection>,
    focus: FocusHandle,
}

impl Focusable for Probe {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for Probe {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        self.section.decorate(
            div()
                .id("probe")
                .key_context(POOLS_CONTEXT)
                .track_focus(&self.focus)
                .size_full(),
        )
    }
}

#[gpui::test]
fn z_releases_the_hold_at_point_and_nothing_on_another_row(cx: &mut TestAppContext) {
    let source: Arc<dyn PoolsViewSource> = Arc::new(FakeSource(Mutex::new(jobs_facts())));
    let section = Arc::new(FactsSection::pools(source));
    let released = Arc::new(Mutex::new(Vec::new()));
    cx.update(|cx| {
        cx.bind_keys([KeyBinding::new(
            "z",
            crate::pool::Release,
            Some(POOLS_CONTEXT),
        )]);
        let sink = released.clone();
        SectionActions::register(
            "pool: release",
            move |hold, _, _| sink.lock().unwrap().push(hold.to_string()),
            cx,
        );
        section.rows(cx);
    });
    let probe = section.clone();
    let (view, cx) = cx.add_window_view(move |_, cx| Probe {
        section: probe,
        focus: cx.focus_handle(),
    });
    let focus = view.read_with(cx, |view, _| view.focus.clone());
    cx.update(|window, cx| window.focus(&focus, cx));

    // On the pool's own row and on a waiter's row there is no hold to release.
    section.point_at(Some(0));
    cx.simulate_keystrokes("z");
    section.point_at(Some(3));
    cx.simulate_keystrokes("z");
    assert!(released.lock().unwrap().is_empty());

    // On the second hold's row it is that hold.
    section.point_at(Some(2));
    cx.simulate_keystrokes("z");
    section.point_at(None);
    cx.simulate_keystrokes("z");
    assert_eq!(*released.lock().unwrap(), ["jobs#2"]);
}

#[gpui::test]
fn the_summary_sections_read_the_same_facts_and_leave_out_what_is_empty(cx: &mut TestAppContext) {
    let mut all = jobs_facts();
    all.texts = texts("", Some(LANES), "", "");
    let source: Arc<dyn PoolsViewSource> = Arc::new(FakeSource(Mutex::new(all)));
    let part = |title, lines: fn(&ViewFacts) -> Vec<String>| {
        SummaryPart::new(title, lines, source.clone())
    };
    cx.update(|cx| {
        let pools = part("Pools", pool_summary);
        assert_eq!(pools.title(), "Pools");
        assert_eq!(
            pools.lines(cx),
            ["lane kind build holds jobs, gpu x2 exclusive per job"]
        );
        assert!(part("Queues", queue_summary).lines(cx).is_empty());
        assert!(part("Triggers", trigger_summary).lines(cx).is_empty());
        assert_eq!(part("Hooks", hook_summary).lines(cx).len(), 1);
    });
}

#[test]
fn need_modes_show_in_the_summary() {
    let exclusive = Need {
        pool: "gpu".to_string(),
        mode: Some(NeedMode::Exclusive),
        count: Some(2),
    };
    assert_eq!(
        bongos_pools::lanes_sections::need_text(&exclusive),
        "gpu x2 exclusive"
    );
    assert_eq!(
        bongos_pools::lanes_sections::need_text(&need("jobs")),
        "jobs"
    );
}

#[gpui::test]
fn explain_takes_the_wait_graph_item_of_a_waiter_row_only(cx: &mut TestAppContext) {
    let source: Arc<dyn PoolsViewSource> = Arc::new(FakeSource(Mutex::new(jobs_facts())));
    let section = FactsSection::pools(source);
    cx.update(|cx| section.rows(cx));
    let item = |row| section.explain_item(row);
    assert_eq!(item(0), None, "the pool's own row");
    assert_eq!(item(1), None, "a hold");
    for waiter in [3, 4] {
        let key = item(waiter).expect("a waiter row names its request");
        assert!(key.starts_with("request:"), "{key}");
    }
    assert_ne!(item(3), item(4));
    assert_eq!(item(9), None);
}

#[test]
fn a_machine_pool_row_says_this_machine_only_under_a_remote_authority_and_not_under_local() {
    let mut facts = facts();
    facts
        .machine
        .table
        .pools
        .insert("gpu".to_string(), PoolState::new(PoolKind::Slots, 2));
    facts
        .project_pools
        .pools
        .insert("jobs".to_string(), PoolState::new(PoolKind::Slots, 3));
    let rows = pool_rows(&facts);
    let local = lines(&rows);
    assert!(
        local.iter().all(|line| !line.contains("this machine only")),
        "{local:?}"
    );

    facts.source_note = Some("remote, 4 s ago".to_string());
    let rows = pool_rows(&facts);
    let remote = lines(&rows);
    assert_eq!(remote[0], "remote, 4 s ago");
    let gpu = remote.iter().find(|line| line.starts_with("gpu")).unwrap();
    assert!(
        gpu.ends_with("0 held, 0 waiting  this machine only"),
        "{gpu}"
    );
    let jobs = remote.iter().find(|line| line.starts_with("jobs")).unwrap();
    assert!(!jobs.contains("this machine only"), "{jobs}");
}
