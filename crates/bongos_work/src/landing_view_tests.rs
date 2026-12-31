//! The landing view: its sections and rows, what each key does on a row, the "amended by" row
//! and the modal that sends keys to them. The sections come from a real project repository in a
//! `TempDir`; the key rules are checked on rows built by hand.

use bongos_project_repo::{
    AmendCommit, AmendedBy, ChangeListing, ChangeRow, ChangeState, CheckOutcome, CheckResult,
    Identity, LandMode, LandRequest, LandingEnd, LandingEvent, ListedChange, OutsideChange,
    SplitMaster,
};
use bongos_project_repo_model::ChangeMeta;
use bongos_work_model::Author;
use bongos_work_model::commands::Context;
use chrono::{DateTime, Duration, Utc};
use gpui::TestAppContext;

use crate::command_tests::{dispatch, wait_until};
use crate::landing_commands::LandingModal;
use crate::landing_view::{LandingCommand, LandingView, RowTarget, Section, command_for};
use crate::working_copy_tests::{fixture, start};

fn row(id: &str, name: &str, state: ChangeState, age_days: i64) -> ChangeRow {
    let at = start() - Duration::days(age_days);
    ChangeRow {
        change_id: id.to_string(),
        name: name.to_string(),
        branch: format!("work/{name}"),
        author: Author::agent("chat 1"),
        created: at,
        updated: at,
        state,
        commit: (state == ChangeState::Landed).then(|| format!("{id}{id}{id}{id}{id}{id}{id}{id}")),
        amend_commits: Vec::new(),
    }
}

fn listed(row: ChangeRow, summary: &str) -> ListedChange {
    ListedChange {
        subject: (row.state == ChangeState::Landed).then(|| format!("subject of {}", row.name)),
        row,
        summary: summary.to_string(),
        findings: Vec::new(),
        not_landed: None,
        landing: None,
        end: None,
        checks: Vec::new(),
        amended: None,
        move_note: None,
    }
}

fn listing(changes: Vec<ListedChange>) -> ChangeListing {
    ChangeListing {
        split: None,
        outside: None,
        changes,
    }
}

#[test]
fn the_view_has_a_section_for_each_kind_of_change_and_leaves_empty_ones_out() {
    let mut not_landed = listed(row("c2", "refused", ChangeState::Open, 20), "adds 1 task");
    not_landed.not_landed = Some("not landed".to_string());
    let view = LandingView::build(
        &listing(vec![
            listed(row("c1", "fresh", ChangeState::Open, 1), "adds 2 tasks"),
            not_landed,
            listed(row("c3", "older", ChangeState::Landed, 9), "retags 1"),
            listed(row("c4", "newer", ChangeState::Landed, 2), "adds 5 tasks"),
            listed(row("c5", "dropped", ChangeState::Abandoned, 3), ""),
        ]),
        start(),
        14,
    );
    let sections: Vec<Section> = view.sections.iter().map(|block| block.section).collect();
    assert_eq!(
        sections,
        [Section::Waiting, Section::Landed, Section::Abandoned]
    );
    assert_eq!(
        view.lines(),
        [
            "Waiting (2)",
            "  fresh (chat 1, idle 1d): adds 2 tasks",
            "  refused (chat 1, idle 20d, stale): adds 1 task [not landed]",
            "Landed (2)",
            "  subject of newer (chat 1, c4c4c4c4): adds 5 tasks",
            "  subject of older (chat 1, c3c3c3c3): retags 1",
            "Abandoned (1)",
            "  dropped (chat 1)",
        ]
    );
    assert!(
        LandingView::build(&listing(Vec::new()), start(), 14)
            .sections
            .is_empty()
    );
}

#[test]
fn a_waiting_row_shows_its_state_its_checks_and_its_move_note() {
    let with = |state: ChangeState, landing: Option<LandingEvent>| {
        let mut change = listed(row("c1", "fresh", state, 1), "adds 1 task");
        change.landing = landing;
        LandingView::build(&listing(vec![change]), start(), 14).lines()[1].clone()
    };
    let base = "  fresh (chat 1, idle 1d): adds 1 task";
    assert_eq!(with(ChangeState::Open, None), base);
    assert_eq!(
        with(ChangeState::Requested, None),
        format!("{base} [landing]")
    );
    for (event, state) in [
        (LandingEvent::Checking, "checking"),
        (
            LandingEvent::Queued { position: 2 },
            "in queue at position 2",
        ),
        (
            LandingEvent::Waiting {
                reason: bongos_project_repo::LandingWait::relayed(
                    "waiting for approval".to_string(),
                ),
                approvals: 0,
            },
            "waiting for approval",
        ),
        (
            LandingEvent::Conflict {
                files: vec!["a.toml".to_string(), "b.toml".to_string()],
            },
            "conflict in a.toml, b.toml",
        ),
        (
            LandingEvent::Refused {
                reasons: vec!["check tests failed: 2 broke".to_string()],
            },
            "failed: check tests failed: 2 broke",
        ),
        (
            LandingEvent::Ended {
                reason: "the schema check timed out".to_string(),
            },
            "no verdict: the schema check timed out",
        ),
    ] {
        assert_eq!(
            with(ChangeState::Requested, Some(event)),
            format!("{base} [{state}]")
        );
    }

    // With no event in this process, the kept mark says why it did not land.
    let mut change = listed(row("c1", "fresh", ChangeState::Open, 1), "adds 1 task");
    change.not_landed = Some("not landed: check tests failed: 2 broke".to_string());
    change.checks = vec![
        CheckResult {
            check: "schema".to_string(),
            tree: "t".to_string(),
            stamp: "s".to_string(),
            outcome: CheckOutcome::Pass,
            ran_on: None,
        },
        CheckResult {
            check: "tests".to_string(),
            tree: "t".to_string(),
            stamp: "s".to_string(),
            outcome: CheckOutcome::fail("2 broke"),
            ran_on: None,
        },
    ];
    change.move_note = Some("move m1 needs you".to_string());
    assert_eq!(
        LandingView::build(&listing(vec![change]), start(), 14).lines()[1],
        format!(
            "{base} [not landed: check tests failed: 2 broke] \
             (checks: schema passed; tests failed: 2 broke) [move m1 needs you]"
        )
    );
}

#[test]
fn a_check_result_with_an_output_file_shows_its_path_in_place() {
    let mut change = listed(row("c1", "fresh", ChangeState::Open, 1), "adds 1 task");
    change.checks = vec![
        CheckResult {
            check: "validate".to_string(),
            tree: "t".to_string(),
            stamp: "s".to_string(),
            outcome: CheckOutcome::Fail {
                message: "2 broke".to_string(),
                output: Some("/files/landing/checks/r1/part-1.log".into()),
            },
            ran_on: None,
        },
        CheckResult {
            check: "slow".to_string(),
            tree: "t".to_string(),
            stamp: "s".to_string(),
            outcome: CheckOutcome::NoVerdict {
                reason: "time budget reached".to_string(),
                output: Some("/files/landing/checks/r2/part-1.log".into()),
            },
            ran_on: None,
        },
    ];
    let line = LandingView::build(&listing(vec![change]), start(), 14).lines()[1].clone();
    assert!(
        line.ends_with(
            "(checks: validate failed: 2 broke, output /files/landing/checks/r1/part-1.log; \
             slow no verdict: time budget reached, output /files/landing/checks/r2/part-1.log)"
        ),
        "{line}"
    );
}

#[test]
fn master_warnings_come_first_and_only_a_split_master_row_resolves() {
    let mut listing = listing(vec![listed(
        row("c1", "fresh", ChangeState::Open, 1),
        "adds 1 task",
    )]);
    listing.split = Some(SplitMaster {
        change_id: "c9".to_string(),
        main: "mainmainmain".to_string(),
        verified: "verifiedverified".to_string(),
        old: "old".to_string(),
    });
    listing.outside = Some(OutsideChange {
        commit: "outsideoutside".to_string(),
        passed: true,
        problems: Vec::new(),
    });
    let view = LandingView::build(&listing, start(), 14);
    assert_eq!(view.sections[0].section, Section::Master);
    let rows = view.rows();
    assert_eq!(rows[0].target, RowTarget::SplitMaster);
    assert!(
        rows[0]
            .text
            .contains("master was changed outside bongos while c9")
    );
    assert_eq!(rows[1].target, RowTarget::OutsideCommit);

    assert_eq!(view.command("r", 0), Ok(LandingCommand::ResolveSplit));
    for key in ["d", "o", "a", "k", "l", "R"] {
        assert!(view.command(key, 0).is_err(), "{key} on a split master");
    }
    // `r` on any other row does nothing: only a split master is resolved.
    assert!(view.command("r", 2).is_err());
    for key in ["r", "d", "a", "k", "l", "o"] {
        assert!(view.command(key, 1).is_err(), "{key} on an outside commit");
    }
    assert!(view.command("d", 99).is_err());
}

#[test]
fn keys_dispatch_to_the_command_of_the_row_and_refuse_what_the_change_cannot_do() {
    let change = |state| RowTarget::Change {
        change_id: "c1".to_string(),
        state,
    };
    let id = || "c1".to_string();
    for state in [ChangeState::Open, ChangeState::Requested] {
        let target = change(state);
        assert_eq!(
            command_for(&target, "d"),
            Ok(LandingCommand::OpenTaskDiff { change_id: id() })
        );
        assert_eq!(
            command_for(&target, "D"),
            Ok(LandingCommand::OpenRawDiff { change_id: id() })
        );
        assert_eq!(
            command_for(&target, "o"),
            Ok(LandingCommand::CheckOut { change_id: id() })
        );
        assert_eq!(
            command_for(&target, "a"),
            Ok(LandingCommand::Approve { change_id: id() })
        );
        assert_eq!(
            command_for(&target, "k"),
            Ok(LandingCommand::Abandon { change_id: id() })
        );
        assert_eq!(
            command_for(&target, "l"),
            Ok(LandingCommand::Land { change_id: id() })
        );
        assert!(command_for(&target, "R").is_err());
        assert!(command_for(&target, "r").is_err());
        assert!(command_for(&target, "x").is_err());
    }
    let landed = change(ChangeState::Landed);
    assert_eq!(
        command_for(&landed, "d"),
        Ok(LandingCommand::OpenTaskDiff { change_id: id() })
    );
    assert_eq!(
        command_for(&landed, "R"),
        Ok(LandingCommand::Revert { change_id: id() })
    );
    for key in ["o", "a", "k", "l", "r"] {
        assert!(
            command_for(&landed, key).is_err(),
            "{key} on a landed change"
        );
    }
    let abandoned = change(ChangeState::Abandoned);
    for key in ["o", "a", "k", "l", "R"] {
        assert!(
            command_for(&abandoned, key).is_err(),
            "{key} on an abandoned change"
        );
    }
}

#[test]
fn an_amended_change_has_one_amended_by_row_and_d_on_it_opens_the_amend_commit() {
    let mut amended = listed(row("c1", "alpha", ChangeState::Landed, 1), "adds 1 task");
    // The row's own record names the amending check; the commit subject is not consulted.
    amended.row.amend_commits = vec![AmendCommit {
        commit: "a".repeat(40),
        check: "edges".to_string(),
    }];
    amended.amended = Some(AmendedBy {
        checks: vec!["edges".to_string()],
        files: 3,
        commit: "a".repeat(40),
    });
    let view = LandingView::build(&listing(vec![amended]), start(), 14);
    let rows = view.rows();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[1].text, "  amended by edges: 3 files");
    assert_eq!(
        view.lines()
            .iter()
            .filter(|line| line.contains("amended by"))
            .count(),
        1
    );
    assert_eq!(
        view.command("d", 1),
        Ok(LandingCommand::OpenAmendDiff {
            change_id: "c1".to_string(),
            commit: "a".repeat(40),
        })
    );
    // On the change's own row `d` is still its task-aware diff, and the amended row's other
    // keys act on its change.
    assert_eq!(
        view.command("d", 0),
        Ok(LandingCommand::OpenTaskDiff {
            change_id: "c1".to_string()
        })
    );
    assert_eq!(
        view.command("R", 1),
        Ok(LandingCommand::Revert {
            change_id: "c1".to_string()
        })
    );
    assert!(view.command("a", 1).is_err());
}

fn person_context() -> Context {
    Context::at_keyboard(bongos_work_model::PersonAtKeyboard::for_test())
}

#[gpui::test]
async fn show_changes_lists_a_real_repository_by_section_and_d_opens_the_task_diff(
    cx: &mut TestAppContext,
) {
    let (fixture, cx) = fixture(cx).await;
    let person = person_context().author;
    let at: DateTime<Utc> = start();
    let landed = fixture
        .repo
        .create_working_copy("landed-one", "work/", &person, at)
        .await
        .unwrap();
    std::fs::write(landed.path.join("definitions/plan.md"), "the plan\n").unwrap();
    let request = LandRequest {
        meta: ChangeMeta::new("Write the plan", person.clone()),
        mode: LandMode::Land,
    };
    fixture
        .repo
        .land_as_person(&landed.change_id, request, person_context(), at)
        .await
        .unwrap();
    let waiting = fixture
        .repo
        .create_working_copy("waiting-one", "work/", &person, at)
        .await
        .unwrap();
    std::fs::write(waiting.path.join("definitions/plan.md"), "another plan\n").unwrap();
    fixture
        .repo
        .git()
        .commit_all(&waiting.path, "edit", &Identity::default())
        .await
        .unwrap();
    let dropped = fixture
        .repo
        .create_working_copy("dropped-one", "work/", &person, at)
        .await
        .unwrap();
    fixture
        .repo
        .abandon_now(&dropped.change_id, at)
        .await
        .unwrap();

    let listing = fixture.repo.change_listing().await.unwrap();
    let view = LandingView::build(&listing, at, 14);
    let sections: Vec<Section> = view.sections.iter().map(|block| block.section).collect();
    assert_eq!(
        sections,
        [Section::Waiting, Section::Landed, Section::Abandoned]
    );
    let lines = view.lines();
    assert!(lines[1].starts_with("  waiting-one"), "{lines:?}");
    assert!(
        lines.iter().any(|line| line.contains("Write the plan")),
        "{lines:?}"
    );

    // The modal: `d` on the first row (the waiting change) writes and opens its diff.
    dispatch(cx, "project::ShowChanges");
    wait_until(cx, "the landing view", |cx| {
        fixture
            .workspace
            .read_with(cx, |workspace, cx| {
                workspace.active_modal::<LandingModal>(cx)
            })
            .is_some()
    })
    .await;
    cx.simulate_keystrokes("d");
    let diff = fixture
        .repo
        .location()
        .state
        .join("diffs")
        .join(format!("{}-tasks.txt", waiting.change_id));
    wait_until(cx, "the diff file", |_| diff.is_file()).await;
    let text = std::fs::read_to_string(&diff).unwrap();
    assert!(
        text.contains("changes 1 file") || text.contains("no changes"),
        "{text}"
    );
}

#[test]
fn an_approval_passes_over_only_approval_waits_of_its_change_announced_before_it() {
    use crate::project_repos::is_passed_wait;
    use bongos_project_repo::{LandingEvent, LandingWait};

    let wait = |id: &str, reason: LandingWait, approvals: usize| {
        (id.to_string(), LandingEvent::Waiting { reason, approvals })
    };
    let approval = || LandingWait::Approval {
        pending: "the project's approval policy asks a person".to_string(),
    };
    // The host-relayed text of the wait decodes to the same variant.
    assert_eq!(LandingWait::relayed(approval().to_string()), approval());
    // The approval written made the change's rows number 1: a wait that saw none is over.
    assert!(is_passed_wait(&wait("c1", approval(), 0), "c1", 1));
    // A wait announced again after the approval (it saw the row, which was not enough: a
    // second approver, a stale tip) still holds.
    assert!(!is_passed_wait(&wait("c1", approval(), 1), "c1", 1));
    // A second approval passes over the wait that saw only the first.
    assert!(is_passed_wait(&wait("c1", approval(), 1), "c1", 2));
    assert!(!is_passed_wait(
        &wait("c1", LandingWait::MasterSplit, 0),
        "c1",
        1
    ));
    assert!(!is_passed_wait(&wait("c2", approval(), 0), "c1", 1));
    assert!(!is_passed_wait(
        &("c1".to_string(), LandingEvent::Checking),
        "c1",
        1
    ));
}

#[test]
fn the_verify_warning_shows_after_a_failing_run_and_clears_after_a_clean_one() {
    use bongos_approvals::verify_view::{landing_warning, write_last_verify};
    use bongos_project_repo::ApprovalAudit;

    let data = tempfile::tempdir().unwrap();
    let run = |failing: usize, checked: usize| {
        let audit = ApprovalAudit {
            checked,
            failing,
            ..ApprovalAudit::default()
        };
        write_last_verify(data.path(), "p1", &audit, start()).unwrap();
        LandingView::build(&listing(Vec::new()), start(), 14)
            .with_verify_warning(landing_warning(data.path(), "p1"))
            .lines()
    };
    assert!(
        LandingView::build(&listing(Vec::new()), start(), 14)
            .with_verify_warning(landing_warning(data.path(), "p1"))
            .sections
            .is_empty()
    );
    let failed = run(2, 5);
    assert_eq!(failed[0], "Master (1)");
    assert!(failed[1].starts_with("  2 approvals failed the last verify"));
    assert!(run(0, 5).is_empty());
}

#[test]
fn each_finding_shows_as_a_warning_line_under_the_change_row() {
    let mut change = listed(
        row("c1", "alpha", ChangeState::Open, 1),
        "adds 1 edge; 2 warnings",
    );
    change.findings = vec!["a mentions b".to_string(), "c depends on d".to_string()];
    let view = LandingView::build(&listing(vec![change]), start(), 14);
    let rows = &view.sections[0].rows;
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[1].text, "  warning: a mentions b");
    assert_eq!(rows[2].text, "  warning: c depends on d");
    assert_eq!(rows[1].target, rows[0].target);
}

/// Opens the landing modal on a repository with two waiting changes.
async fn open_landing_modal(
    fixture: &crate::working_copy_tests::Fixture,
    cx: &mut gpui::VisualTestContext,
) -> gpui::Entity<LandingModal> {
    let person = person_context().author;
    for name in ["waiting-one", "waiting-two"] {
        let copy = fixture
            .repo
            .create_working_copy(name, "work/", &person, start())
            .await
            .unwrap();
        std::fs::write(copy.path.join("definitions/plan.md"), name).unwrap();
        fixture
            .repo
            .git()
            .commit_all(&copy.path, "edit", &Identity::default())
            .await
            .unwrap();
    }
    dispatch(cx, "project::ShowChanges");
    wait_until(cx, "the landing view", |cx| {
        fixture
            .workspace
            .read_with(cx, |workspace, cx| {
                workspace.active_modal::<LandingModal>(cx)
            })
            .is_some()
    })
    .await;
    fixture
        .workspace
        .read_with(cx, |workspace, cx| {
            workspace.active_modal::<LandingModal>(cx)
        })
        .unwrap()
}

fn modal_open(
    fixture: &crate::working_copy_tests::Fixture,
    cx: &mut gpui::VisualTestContext,
) -> bool {
    fixture
        .workspace
        .read_with(cx, |workspace, cx| {
            workspace.active_modal::<LandingModal>(cx)
        })
        .is_some()
}

#[gpui::test]
async fn modified_keys_run_no_landing_command(cx: &mut TestAppContext) {
    let (fixture, cx) = fixture(cx).await;
    let modal = open_landing_modal(&fixture, cx).await;
    for keys in [
        "ctrl-a", "ctrl-k", "ctrl-l", "alt-l", "ctrl-q", "ctrl-d", "alt-a",
    ] {
        cx.simulate_keystrokes(keys);
        cx.run_until_parked();
        assert!(modal_open(&fixture, cx), "{keys} dismissed the modal");
        assert_eq!(
            modal.read_with(cx, |modal, _| modal.selected()),
            0,
            "{keys}"
        );
    }
}

#[gpui::test]
async fn ctrl_g_closes_the_landing_modal(cx: &mut TestAppContext) {
    let (fixture, cx) = fixture(cx).await;
    open_landing_modal(&fixture, cx).await;
    cx.simulate_keystrokes("ctrl-g");
    cx.run_until_parked();
    assert!(!modal_open(&fixture, cx));
}

#[gpui::test]
async fn ctrl_n_and_ctrl_p_move_the_landing_selection(cx: &mut TestAppContext) {
    let (fixture, cx) = fixture(cx).await;
    let modal = open_landing_modal(&fixture, cx).await;
    cx.simulate_keystrokes("ctrl-n");
    assert_eq!(modal.read_with(cx, |modal, _| modal.selected()), 1);
    cx.simulate_keystrokes("ctrl-p");
    assert_eq!(modal.read_with(cx, |modal, _| modal.selected()), 0);
    assert!(modal_open(&fixture, cx));
}

#[test]
fn an_ended_landing_shows_its_typed_end() {
    let ended = |end: LandingEnd| {
        let mut change = listed(row("c1", "fresh", ChangeState::Requested, 1), "adds 1 task");
        change.landing = Some(LandingEvent::Ended {
            reason: end.to_string(),
        });
        change.end = Some(end);
        LandingView::build(&listing(vec![change]), start(), 14).lines()[1].clone()
    };
    let base = "  fresh (chat 1, idle 1d): adds 1 task";
    // A failed landing, also a quick edit that failed before its landing started.
    assert_eq!(
        ended(LandingEnd::Failed {
            error: "boom".to_string()
        }),
        format!("{base} [the landing failed: boom]")
    );
    assert_eq!(
        ended(LandingEnd::Abandoned),
        format!("{base} [no verdict: the change was abandoned]")
    );
    assert_eq!(
        ended(LandingEnd::NotRequested),
        format!("{base} [no verdict: the change was not asked to land]")
    );
    assert_eq!(
        ended(LandingEnd::NoVerdict(
            bongos_project_repo::LandingWait::relayed("the schema check timed out".to_string())
        )),
        format!("{base} [no verdict: the schema check timed out]")
    );
}
