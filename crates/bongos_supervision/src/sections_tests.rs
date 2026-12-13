//! The supervision sections built from plain rows with an injected clock.

use bongos_supervision_model::alert::{ALERT_SCHEMA, AlertLine};
use bongos_supervision_model::compat::{Kind, Mark};
use bongos_supervision_model::heal::{
    ActiveHeal, HealLine, HealLogRow, KeptCopy, QueueItem, Trigger,
};
use bongos_supervision_model::roll::{ChangeRow, CommitAt, LaneCommit, SetBy, StopRow, StopState};
use bongos_supervision_model::router::{AlertRow, AlertState, RoutedTo, WakeMode};
use bongos_supervision_model::snapshot::Timestamp;
use bongos_supervision_model::watchers::{BUILTINS, Severity, Target, To};

use crate::sections::{
    AskAction, DeclaredWatcher, HealerContext, HealingState, LaneCounts, OpenTarget, SectionsInput,
    SupervisionSections, WatcherSource, WatcherState,
};
use crate::supervision_rows::{QueuedHeal, SupervisionRows};

pub(crate) const T0: Timestamp = 1_800_000_000_000;

pub(crate) fn alert(seq: u64, watcher: &str, text: &str, state: AlertState) -> (String, AlertRow) {
    (
        format!("supervision/alert/{seq}"),
        AlertRow {
            line: AlertLine {
                schema: ALERT_SCHEMA.into(),
                seq,
                at: T0 + seq as i64 * 1000,
                watcher: watcher.into(),
                kind: Severity::Alert,
                key: format!("{watcher}:{seq}"),
                target: Target::Project,
                severity: Severity::Alert,
                to: To::Person,
                text: text.into(),
                late: false,
                again: false,
                notified: false,
            },
            state,
            routed_to: RoutedTo::Shown,
            at: T0 + seq as i64 * 1000,
        },
    )
}

pub(crate) fn active(workflow: &str) -> ActiveHeal {
    ActiveHeal {
        heal_id: format!("heal-{workflow}"),
        workflow: workflow.into(),
        run: "run-1".into(),
        job: "job-1".into(),
        key: "boom".into(),
        trigger: Trigger::Failure,
        started_at: T0 - 90 * 60_000,
        muted: 0,
        heal_number: 1,
        of: 3,
        class: None,
        edit_by: None,
        cause: Some("a bad prompt".into()),
        landing: None,
        rerun: None,
        recurring: false,
        overrun_line: None,
    }
}

pub(crate) fn input(rows: SupervisionRows) -> SectionsInput {
    SectionsInput {
        rows,
        lanes: LaneCounts {
            running: 2,
            waiting_on_environment: 1,
            waiting_on_you: 1,
            stopped: 0,
        },
        healing_on: true,
        now: T0,
        ..SectionsInput::default()
    }
}

#[test]
fn the_watch_list_shows_the_eleven_shipped_watchers_with_their_last_report() {
    let mut rows = SupervisionRows::default();
    rows.alerts
        .push(alert(1, "stall", "run r1 is stalled", AlertState::Woke));
    rows.alerts
        .push(alert(2, "stall", "run r2 is stalled", AlertState::Woke));
    let sections = SupervisionSections::build(&input(rows));

    assert_eq!(sections.watchers.len(), 11);
    for info in &BUILTINS {
        let row = sections
            .watchers
            .iter()
            .find(|row| row.name == info.name)
            .unwrap_or_else(|| panic!("{} is listed", info.name));
        assert_eq!(row.source, WatcherSource::BuiltIn);
        assert_eq!(row.state, WatcherState::Running);
        assert_eq!(
            row.open,
            OpenTarget::Watcher {
                name: info.name.into()
            }
        );
    }
    let stall = sections
        .watchers
        .iter()
        .find(|row| row.name == "stall")
        .unwrap();
    assert_eq!(stall.last_report_at, Some(T0 + 2000));
    assert_eq!(stall.last_report, "run r2 is stalled");
    let halt = sections
        .watchers
        .iter()
        .find(|row| row.name == "halt")
        .unwrap();
    assert_eq!(halt.last_report_at, None);
    let lines = sections.watcher_lines();
    assert!(
        lines
            .iter()
            .any(|line| line.starts_with("halt (built-in): running, no report yet"))
    );
    assert!(lines.iter().any(|line| line.contains("last report 2027-")));
}

#[test]
fn watcher_states_cover_muted_silent_failed_and_scripts() {
    let mut rows = SupervisionRows::default();
    rows.alerts.push(alert(
        1,
        "halt",
        "failed",
        AlertState::Muted {
            heal_id: Some("h1".into()),
        },
    ));
    let mut with = input(rows);
    with.declared = vec![
        DeclaredWatcher {
            name: "mine".into(),
            script: true,
            enabled: true,
            failed: Some("exit 2".into()),
        },
        DeclaredWatcher {
            name: "stall".into(),
            script: false,
            enabled: false,
            failed: None,
        },
    ];
    let sections = SupervisionSections::build(&with);
    let state = |name: &str| {
        sections
            .watchers
            .iter()
            .find(|w| w.name == name)
            .unwrap()
            .clone()
    };
    assert_eq!(state("halt").state, WatcherState::MutedByHeal);
    assert_eq!(state("mine").state, WatcherState::Failed("exit 2".into()));
    assert_eq!(state("mine").source, WatcherSource::Script);
    assert!(!state("stall").enabled);
    assert_eq!(sections.watchers.len(), 12);

    with.host_silent = true;
    let silent = SupervisionSections::build(&with);
    assert!(
        silent
            .watchers
            .iter()
            .any(|w| w.name == "heartbeat" && w.state == WatcherState::Silent)
    );
}

#[test]
fn the_header_names_the_wake_mode_and_healing() {
    let mut rows = SupervisionRows::default();
    rows.wake = Some(WakeMode::Jobs);
    let sections = SupervisionSections::build(&input(rows.clone()));
    let text = sections.header.text();
    assert_eq!(
        text,
        "2 running, 1 waiting on environment, 1 waiting on you, 0 stopped, wake: jobs, healing: on"
    );
    assert!(!sections.header.paused);
    assert_eq!(sections.header.ledger, OpenTarget::Ledger);

    rows.wake = None;
    rows.paused = true;
    let mut stopped = input(rows);
    stopped.lanes = LaneCounts {
        stopped: 3,
        ..LaneCounts::default()
    };
    let sections = SupervisionSections::build(&stopped);
    assert!(sections.header.paused);
    assert_eq!(sections.header.healing, HealingState::Paused);
    assert_eq!(
        sections.header.text(),
        "paused, wake: alerts, healing: paused"
    );
}

#[test]
fn heals_healers_kept_copies_rolling_changes_and_asks_are_listed() {
    let mut rows = SupervisionRows::default();
    rows.active.insert("build".into(), active("build"));
    rows.lines.insert(
        "build".into(),
        HealLine {
            generation: 2,
            context_peak: 41_000,
            ..HealLine::default()
        },
    );
    rows.lines.insert("deploy".into(), HealLine::default());
    rows.queue.push(QueuedHeal {
        workflow: "build".into(),
        n: 1,
        item: QueueItem {
            run: "run-2".into(),
            key: "other".into(),
            alert_seq: 0,
            trigger: Trigger::Now,
            edit_by: None,
            overrun_line: None,
        },
    });
    rows.log.push((
        1,
        HealLogRow {
            at: T0 - 5,
            run: "run-1".into(),
            workflow: "build".into(),
            key: "boom".into(),
            action: "would fix".into(),
            ..HealLogRow::default()
        },
    ));
    rows.log.push((
        2,
        HealLogRow {
            at: T0,
            run: "run-1".into(),
            workflow: "build".into(),
            key: "boom".into(),
            action: "retry".into(),
            outcome: "landed".into(),
            ..HealLogRow::default()
        },
    ));
    rows.kept.push(KeptCopy {
        heal_id: "heal-x".into(),
        working_copy: "heal-x-copy".into(),
        workflow: "build".into(),
        run: "run-1".into(),
        why: "past its wall time".into(),
        at: T0,
    });
    let change = |seq: u64, commit: &str, kind: Kind| ChangeRow {
        seq,
        commit: commit.into(),
        change_id: format!("c{seq}"),
        subject: format!("change {seq}"),
        kind,
        mark: Mark::Safe,
        reason: String::new(),
        set_by: SetBy::default(),
        landed_at: T0,
        files: Vec::new(),
    };
    rows.changes = vec![
        change(1, "aaa", Kind::Live),
        change(2, "bbb", Kind::Marked),
        change(3, "ccc", Kind::Outside),
    ];
    rows.lane_commits.insert(
        "lane-a".into(),
        LaneCommit {
            commit: "aaa".into(),
            run: "r".into(),
            at: T0,
        },
    );
    rows.lane_commits.insert(
        "lane-b".into(),
        LaneCommit {
            commit: "bbb".into(),
            run: "r".into(),
            at: T0,
        },
    );
    rows.fleet = Some(CommitAt {
        commit: "bbb".into(),
        seq: 2,
        at: T0,
    });
    rows.stops.push(StopRow {
        seq: 2,
        commit: "bbb".into(),
        reason: "changes the dispatcher".into(),
        state: StopState::Asked,
        asked_at: T0,
        hand_started: Vec::new(),
        restart: None,
        note: String::new(),
    });
    let mut with = input(rows);
    with.notes
        .insert("build".into(), "# build\n\nfirst\nsecond\nthird\n".into());
    let sections = SupervisionSections::build(&with);

    assert_eq!(sections.heal_log[0].n, 2, "newest first");
    assert_eq!(sections.heals_in_progress.len(), 1);
    assert_eq!(sections.heals_in_progress[0].step, "fix");
    assert_eq!(sections.heals_in_progress[0].age_ms, 90 * 60_000);
    assert_eq!(sections.queued.len(), 1);
    let build = sections
        .healers
        .iter()
        .find(|h| h.workflow == "build")
        .unwrap();
    assert_eq!(build.generation, 2);
    assert_eq!(build.context, HealerContext::Tokens(41_000));
    assert_eq!(build.notes, vec!["# build", "first", "second"]);
    let deploy = sections
        .healers
        .iter()
        .find(|h| h.workflow == "deploy")
        .unwrap();
    assert_eq!(deploy.context, HealerContext::Idle);
    assert_eq!(
        sections.kept[0].open,
        OpenTarget::KeptCopy {
            heal_id: "heal-x".into()
        }
    );
    // Change 1 is taken by both lanes and the fleet; change 2 by lane-b only, and the fleet is
    // there; change 3 is outside the roll.
    assert_eq!(sections.rolling.len(), 1);
    assert_eq!(sections.rolling[0].seq, 2);
    assert_eq!(
        sections.rolling[0].lanes_waiting,
        vec!["lane-a".to_string()]
    );
    assert_eq!(sections.asks.len(), 1);
    assert_eq!(
        sections.asks[0].actions,
        vec![AskAction::StopAndRestart, AskAction::NotNow]
    );
    assert_eq!(sections.asks[0].open, OpenTarget::Ask { seq: 2 });
}
