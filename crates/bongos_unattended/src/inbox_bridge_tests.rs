//! The inbox bridge: the items of decisions and of "waiting on you" rows, their redaction, the
//! once-only rows (across a restart and a failed delivery), and one decision reaching the
//! decisions file, the tab's data, one notification and exactly one inbox item. Real SQLite and
//! real files, each test in its own `TempDir`; times are fixed.

use std::path::Path;
use std::sync::Arc;

use bongos_inbox_model::format::{self, Item};
use bongos_inbox_model::maildir;
use bongos_unattended_model::decisions::{DECISIONS_FILE, Decision, DecisionStatus};
use bongos_unattended_model::secrets::{PatternList, SecretPatterns};
use bongos_unattended_model::waiting::{WaitingKind, WaitingRow};
use fs::RealFs;
use gpui::{TestAppContext, UpdateGlobal as _};
use settings::SettingsStore;
use tempfile::TempDir;

use crate::decisions::{DecisionStore, keep};
use crate::decisions_tests::{decision, now};
use crate::inbox_bridge::*;
use crate::ledger_tests::{location, writer};
use crate::wait_keeping::{WaitKeeper, install};
use crate::wait_keeping_tests::FakePools;
use crate::waiting::DecisionFilter;

const TOKEN: &str = "ghp_0123456789abcdefABCDEF0123456789abcd";

fn patterns() -> SecretPatterns {
    SecretPatterns::compile(&[PatternList::new(
        "unattended",
        &["ghp_[A-Za-z0-9]+".to_string()],
    )])
}

fn items_in(root: &Path) -> Vec<Item> {
    let Ok(entries) = maildir::scan(root) else {
        return Vec::new();
    };
    entries
        .iter()
        .map(|entry| format::parse(&std::fs::read(&entry.path).unwrap()).unwrap())
        .collect()
}

fn extra<'a>(item: &'a Item, name: &str) -> Option<&'a str> {
    item.extra
        .iter()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.as_str())
}

fn row(run: &str, key: &str, kind: WaitingKind, text: &str, since: &str) -> WaitingRow {
    WaitingRow::for_you(run, key, kind, text.to_string(), since)
}

// A decision's item is grouped by its run, targets the run and lists the two decision actions; a
// "waiting on you" item lists `answer`. Neither carries a secret, and each is one line of summary.
#[test]
fn the_items_are_grouped_by_run_target_it_list_their_actions_and_hold_no_secret() {
    let mut taken = decision("d-1", now());
    taken.question = format!("Which token\nshould {TOKEN} use?");
    taken.why = format!("the {TOKEN} one is fine");
    let item = decision_item("project-1", &taken, &patterns(), now());
    assert_eq!(item.kind, "decision-default");
    assert_eq!(item.group.as_deref(), Some("run-7"));
    assert_eq!(item.target.as_deref(), Some("run:run-7"));
    assert_eq!(item.actions, ["decision-accept", "decision-overturn"]);
    assert_eq!(extra(&item, "project"), Some("project-1"));
    assert_eq!(extra(&item, "decision"), Some("d-1"));
    assert!(!item.summary.contains('\n'), "{}", item.summary);
    let text = format::render(&item);
    assert!(!text.contains(TOKEN), "{text}");
    assert!(text.contains("[redacted:"), "{text}");
    assert!(text.contains("Took: sqlite"), "{text}");

    let waiting = row(
        "run-7",
        "build#1",
        WaitingKind::Attention,
        &format!("asked: use {TOKEN}?"),
        "2026-12-01T11:00:00Z",
    );
    let item = needs_you_item("project-1", &waiting, &patterns(), now());
    assert_eq!(item.kind, "needs-you");
    assert_eq!(item.group.as_deref(), Some("run-7"));
    assert_eq!(item.target.as_deref(), Some("run:run-7"));
    assert_eq!(item.actions, ["answer"]);
    assert_eq!(extra(&item, "key"), Some("build#1"));
    assert_eq!(extra(&item, "row"), Some("attention"));
    assert!(!format::render(&item).contains(TOKEN));

    // A change of a run waiting for a person belongs to no run: no group and no run target.
    let change = row(
        "change:c-1",
        "landing",
        WaitingKind::Change,
        "change c-1 waits",
        "2026-12-01T11:00:00Z",
    );
    let item = needs_you_item("project-1", &change, &patterns(), now());
    assert_eq!((item.group, item.target), (None, None));

    // The bytes parse back as the item they were made from.
    let reparsed = format::parse(
        format::render(&decision_item(
            "p",
            &decision("d-2", now()),
            &patterns(),
            now(),
        ))
        .as_bytes(),
    )
    .unwrap();
    assert_eq!(reparsed.kind, "decision-default");
}

// An item is posted once: a second post, a rebuild of the rows and a new writer over the same
// state (a restart) post nothing; a wait that starts again is a new item; a failed delivery keeps
// no row, so the item is posted when the inbox works.
#[test]
fn an_item_is_posted_once_across_rebuilds_and_restarts_and_again_after_a_failed_delivery() {
    let temp = TempDir::new().unwrap();
    let location = location(&temp);
    let root = temp.path().join("inbox");
    let rows = [
        row(
            "run-7",
            "build#1",
            WaitingKind::Attention,
            "a question",
            "t1",
        ),
        // The judge's halt is an attention item like any other.
        row(
            "run-8",
            "run",
            WaitingKind::JudgeHalt,
            "judge halted: x; resume from a window",
            "t2",
        ),
        // The count of decisions and an environment wait nobody has to answer post nothing.
        row(
            "decisions",
            "pending",
            WaitingKind::Decisions,
            "2 decisions",
            "t3",
        ),
        WaitingRow::environment(
            "run-9",
            "build#1",
            WaitingKind::Environment,
            "net".into(),
            "t4",
            None,
            false,
        ),
    ];
    let patterns = patterns();
    let at = |root| Posting {
        root,
        patterns: &patterns,
        now: now(),
    };
    {
        let writer = writer(&location);
        post_rows("project-1", &writer, &rows, &[], &at(Some(&root)));
        post_rows("project-1", &writer, &rows, &[], &at(Some(&root)));
    }
    assert_eq!(items_in(&root).len(), 2);
    let kinds: Vec<_> = items_in(&root)
        .iter()
        .map(|item| extra(item, "row").unwrap().to_string())
        .collect();
    assert!(kinds.contains(&"judge_halt".to_string()), "{kinds:?}");

    // A restart: a new writer over the same state posts nothing again.
    let restarted = writer(&location);
    post_rows("project-1", &restarted, &rows, &[], &at(Some(&root)));
    assert_eq!(items_in(&root).len(), 2);

    // The same wait started again (a new `since`) is told again.
    let mut again = rows[0].clone();
    again.since = "t9".to_string();
    post_rows("project-1", &restarted, &[again], &[], &at(Some(&root)));
    assert_eq!(items_in(&root).len(), 3);

    // An inbox that is off posts nothing and keeps no row, so the item comes when it is on.
    let late = row("run-10", "build#1", WaitingKind::Attention, "late", "t5");
    post_rows(
        "project-1",
        &restarted,
        std::slice::from_ref(&late),
        &[],
        &at(None),
    );
    assert_eq!(items_in(&root).len(), 3);
    post_rows(
        "project-1",
        &restarted,
        std::slice::from_ref(&late),
        &[],
        &at(Some(&root)),
    );
    assert_eq!(items_in(&root).len(), 4);

    // A delivery that fails (the root is a file) leaves no row: the next try posts it.
    let blocked = temp.path().join("blocked");
    std::fs::write(&blocked, "not a directory").unwrap();
    let fresh = row("run-11", "build#1", WaitingKind::Attention, "fresh", "t6");
    let failed = needs_you_item("project-1", &fresh, &patterns, now());
    assert!(post_once(&restarted, &waiting_mark(&fresh), "t6", &blocked, &failed).is_err());
    assert!(post_once(&restarted, &waiting_mark(&fresh), "t6", &root, &failed).unwrap());
    assert!(!post_once(&restarted, &waiting_mark(&fresh), "t6", &root, &failed).unwrap());
    assert_eq!(items_in(&root).len(), 5);
}

/// The inbox, enabled over `root`.
fn enabled_inbox(cx: &mut TestAppContext, root: &Path) {
    cx.executor().allow_parking();
    let executor = cx.executor();
    cx.update(|cx| {
        let settings = SettingsStore::test(cx);
        cx.set_global(settings);
        let fs = Arc::new(RealFs::new(None, executor));
        bongos_inbox_engine::init(
            bongos_inbox_engine::InboxDirs::at(root.to_path_buf()),
            fs,
            cx,
        );
        SettingsStore::update_global(cx, |store, cx| {
            store.update_user_settings(cx, |content| {
                content.inbox.get_or_insert_default().enabled = Some(true);
            });
        });
    });
}

// A decision a run took is kept in the decisions file, listed pending for the tab, told once and
// posted as exactly one inbox item; a reload that hands it on again and a rebuild of the waiting
// rows add nothing.
#[gpui::test]
async fn a_decision_reaches_the_file_the_tab_one_notification_and_one_inbox_item(
    cx: &mut TestAppContext,
) {
    let temp = TempDir::new().unwrap();
    let location = location(&temp);
    let root = temp.path().join("inbox");
    enabled_inbox(cx, &root);
    let writer = writer(&location);
    let store = DecisionStore::new(writer.clone(), location.state.join(DECISIONS_FILE));
    let pools = FakePools::new(writer.clone());
    cx.update(|cx| install(WaitKeeper::new(pools.clone()), cx));

    let mut taken = decision("d-1", now());
    taken.why = format!("the {TOKEN} one");
    cx.update(|cx| {
        keep(&store, "project-1", taken.clone(), cx);
        // A reload hands the decision on again.
        keep(&store, "project-1", taken.clone(), cx);
        post_waiting("project-1", &writer, &[], cx);
    });

    // The decisions file.
    let file = std::fs::read_to_string(store.file()).unwrap();
    assert!(file.contains("d-1"), "{file}");
    // The tab's data: the decision, pending.
    let pending: Vec<Decision> = store
        .all()
        .unwrap()
        .into_iter()
        .filter(|decision| DecisionFilter::Pending.matches(decision))
        .collect();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].status, DecisionStatus::Pending);
    // One notification.
    let notices = pools.notices.borrow().clone();
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert!(notices[0].1.contains("sqlite"), "{notices:?}");
    // Exactly one inbox item, with no secret in it.
    let items = items_in(&root);
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].kind, "decision-default");
    assert_eq!(items[0].group.as_deref(), Some("run-7"));
    assert_eq!(extra(&items[0], "decision"), Some("d-1"));
    assert!(!format::render(&items[0]).contains(TOKEN));
}

// The wait commands an `answer` runs: the question is answered first, then the blocked step is
// let go with the same text; a key that is no step key is left out, which each command reads as
// the run's only one.
#[test]
fn answer_tries_the_question_then_the_blocked_step_with_the_same_text() {
    use crate::wait_engine::WaitCommand;
    let [answer, unblock] = answer_commands("run-7", Some("build#1"), "yes", "Ann");
    assert_eq!(
        answer,
        WaitCommand::Answer {
            run: "run-7".into(),
            key: Some("build#1".into()),
            text: "yes".into(),
            person: Some("Ann".into()),
        }
    );
    assert_eq!(
        unblock,
        WaitCommand::Unblock {
            run: "run-7".into(),
            key: Some("build#1".into()),
            text: Some("yes".into()),
            person: Some("Ann".into()),
        }
    );
    let [answer, _] = answer_commands("run-7", Some("run"), "yes", "Ann");
    assert!(matches!(answer, WaitCommand::Answer { key: None, .. }));
}
