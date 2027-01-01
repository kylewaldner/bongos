use std::cell::RefCell;
use std::rc::Rc;

use bongos_checks_model::flaky::{self, Entry, Platform};
use bongos_project_repo::{CheckFailure, LandingRefusal, LandingResult, LandingWait};
use bongos_project_repo_model::{Author, AuthorKind};
use futures::channel::oneshot;
use gpui::{App, TestAppContext};

use crate::flaky_writer::{
    Applied, LandOutcome, NO_REGISTRY, RegistryChange, RegistryProof, RegistryRepo, RegistryWriter,
    edit_registry, land_outcome,
};
use crate::test_support::fakes::{FakeRegistryRepo, Script};

/// The registry repository as the writer sees it: copies carry master's revision.
fn repo_with(master: Option<&str>) -> FakeRegistryRepo {
    FakeRegistryRepo::judge_by_revision(master)
}

const MASTER: &str = "\
# The flaky tests of this project.
version = 1

[registry]
queue = \"flaky\" # the fix queue

# Seen on the CI runner.
[[test]]
check = \"tests\"
key = \"suite::old\"
item = \"flaky#1\"
";

fn entry(key: &str) -> Entry {
    Entry {
        check: "tests".to_string(),
        key: key.to_string(),
        group: None,
        first_seen: Some("2026-12-01".to_string()),
        evidence: vec!["r1".to_string()],
        item: Some("flaky#2".to_string()),
        platform: Platform::default(),
        line: 0,
    }
}

fn add(key: &str) -> RegistryChange {
    RegistryChange::Add(entry(key))
}

fn remove(key: &str) -> RegistryChange {
    RegistryChange::Remove {
        check: "tests".to_string(),
        key: key.to_string(),
    }
}

/// Records each change it is given.
#[derive(Clone, Default)]
struct Proofs(Rc<RefCell<Vec<RegistryChange>>>);

impl RegistryProof for Proofs {
    fn put_proof(&self, change: &RegistryChange, _cx: &mut App) -> Result<(), crate::ChecksError> {
        self.0.borrow_mut().push(change.clone());
        Ok(())
    }
}

fn writer(repo: &FakeRegistryRepo, retries: u32) -> RegistryWriter {
    RegistryWriter::new(Rc::new(repo.clone()), retries)
}

async fn apply(
    writer: &RegistryWriter,
    change: RegistryChange,
    cx: &mut TestAppContext,
) -> Result<Applied, String> {
    cx.update(|cx| writer.apply("p1", change, cx))
        .await
        .map_err(|error| error.to_string())
}

fn keys(text: &str) -> Vec<String> {
    let (registry, findings) = flaky::parse(text);
    assert!(findings.is_empty(), "{findings:?}");
    registry.tests.into_iter().map(|entry| entry.key).collect()
}

#[gpui::test]
async fn an_add_lands_one_entry_keeping_comments_and_order(cx: &mut TestAppContext) {
    let repo = repo_with(Some(MASTER));
    let proofs = Proofs::default();
    let writer = writer(&repo, 3).with_proof(Rc::new(proofs.clone()));

    let applied = apply(&writer, add("suite::new"), cx).await;

    assert_eq!(
        applied,
        Ok(Applied::Landed {
            change_id: "c1".to_string(),
            commit: "r1".to_string(),
        })
    );
    let expected = format!(
        "{MASTER}\n[[test]]\ncheck = \"tests\"\nkey = \"suite::new\"\nfirst_seen = \"2026-12-01\"\nevidence = [\"r1\"]\nitem = \"flaky#2\"\n"
    );
    assert_eq!(repo.master_text().as_deref(), Some(expected.as_str()));
    assert_eq!(keys(&expected), ["suite::old", "suite::new"]);
    assert_eq!(*proofs.0.borrow(), [add("suite::new")]);
    assert_eq!(
        repo.calls(),
        ["read p1", "create c1", "write c1", "land c1"]
    );
}

#[gpui::test]
async fn adding_a_present_entry_is_unchanged(cx: &mut TestAppContext) {
    let repo = repo_with(Some(MASTER));
    let proofs = Proofs::default();
    let writer = writer(&repo, 3).with_proof(Rc::new(proofs.clone()));

    // Same check and key; the other fields do not matter.
    let applied = apply(&writer, add("suite::old"), cx).await;

    assert_eq!(applied, Ok(Applied::Unchanged));
    assert_eq!(repo.master_text().as_deref(), Some(MASTER));
    assert_eq!(repo.calls(), ["read p1"]);
    assert!(proofs.0.borrow().is_empty());
}

#[gpui::test]
async fn two_writers_adding_the_same_entry_end_with_one(cx: &mut TestAppContext) {
    let repo = repo_with(Some(MASTER));
    let (open_gate, gate) = oneshot::channel();
    repo.script(Script::Gate(gate));
    let first = writer(&repo, 3);
    let second = writer(&repo, 3);

    // The first writer reads master, makes its copy and waits in its landing.
    let first_apply = cx.update(|cx| first.apply("p1", add("suite::new"), cx));
    cx.run_until_parked();
    assert_eq!(
        repo.calls(),
        ["read p1", "create c1", "write c1", "land c1"]
    );

    // The second lands the same entry meanwhile, so master moves under the first.
    let landed = apply(&second, add("suite::new"), cx).await;
    assert_eq!(
        landed,
        Ok(Applied::Landed {
            change_id: "c2".to_string(),
            commit: "r1".to_string(),
        })
    );
    open_gate.send(()).unwrap();

    // The first loses the race, reads master again and finds the entry.
    assert_eq!(first_apply.await.ok(), Some(Applied::Unchanged));
    let master = repo.master_text().unwrap();
    assert_eq!(keys(&master), ["suite::old", "suite::new"]);
    assert_eq!(
        repo.calls()[4..],
        [
            "read p1",
            "create c2",
            "write c2",
            "land c2",
            "discard c1",
            "read p1"
        ]
    );
    assert!(repo.copies().is_empty());
}

#[gpui::test]
async fn a_moved_master_is_landed_again_from_a_fresh_read(cx: &mut TestAppContext) {
    let repo = repo_with(Some(MASTER));
    repo.script(Script::MoveMaster);
    let proofs = Proofs::default();
    let writer = writer(&repo, 3).with_proof(Rc::new(proofs.clone()));

    let applied = apply(&writer, add("suite::new"), cx).await;

    assert_eq!(
        applied,
        Ok(Applied::Landed {
            change_id: "c2".to_string(),
            commit: "r2".to_string(),
        })
    );
    let master = repo.master_text().unwrap();
    assert!(master.contains("# moved\n"), "{master}");
    assert_eq!(keys(&master), ["suite::old", "suite::new"]);
    // One proof per landing, each of exactly this change.
    assert_eq!(*proofs.0.borrow(), [add("suite::new"), add("suite::new")]);
    assert_eq!(
        repo.calls(),
        [
            "read p1",
            "create c1",
            "write c1",
            "land c1",
            "discard c1",
            "read p1",
            "create c2",
            "write c2",
            "land c2"
        ]
    );
}

#[gpui::test]
async fn removing_an_absent_entry_is_unchanged(cx: &mut TestAppContext) {
    let repo = repo_with(Some(MASTER));
    let writer = writer(&repo, 3);

    assert_eq!(
        apply(&writer, remove("suite::absent"), cx).await,
        Ok(Applied::Unchanged)
    );
    assert_eq!(repo.master_text().as_deref(), Some(MASTER));
    assert_eq!(repo.calls(), ["read p1"]);
}

#[gpui::test]
async fn a_remove_lands_without_the_entry(cx: &mut TestAppContext) {
    let repo = repo_with(Some(MASTER));
    let writer = writer(&repo, 3);

    let applied = apply(&writer, remove("suite::old"), cx).await;

    assert!(matches!(applied, Ok(Applied::Landed { .. })), "{applied:?}");
    let master = repo.master_text().unwrap();
    assert!(keys(&master).is_empty());
    assert!(
        master.starts_with("# The flaky tests of this project.\n"),
        "{master}"
    );
    assert!(
        master.contains("queue = \"flaky\" # the fix queue\n"),
        "{master}"
    );
}

#[gpui::test]
async fn a_relink_changes_only_the_item(cx: &mut TestAppContext) {
    let repo = repo_with(Some(MASTER));
    let writer = writer(&repo, 3);
    let relink = |item: &str| RegistryChange::Relink {
        check: "tests".to_string(),
        key: "suite::old".to_string(),
        item: item.to_string(),
    };

    assert_eq!(
        apply(&writer, relink("flaky#1"), cx).await,
        Ok(Applied::Unchanged)
    );
    let applied = apply(&writer, relink("flaky#9"), cx).await;
    assert!(matches!(applied, Ok(Applied::Landed { .. })), "{applied:?}");
    assert_eq!(
        repo.master_text(),
        Some(MASTER.replace("flaky#1", "flaky#9"))
    );

    let absent = RegistryChange::Relink {
        check: "tests".to_string(),
        key: "suite::absent".to_string(),
        item: "flaky#3".to_string(),
    };
    assert_eq!(
        apply(&writer, absent, cx).await,
        Err("no flaky entry for check `tests` and key `suite::absent` to relink".to_string())
    );
}

#[gpui::test]
async fn a_refusal_other_than_a_moved_master_is_returned(cx: &mut TestAppContext) {
    let repo = repo_with(Some(MASTER));
    repo.script(Script::Refuse("the secrets check failed".to_string()));
    let writer = writer(&repo, 3);

    let applied = apply(&writer, add("suite::new"), cx).await;

    assert_eq!(applied, Err("the secrets check failed".to_string()));
    assert_eq!(repo.master_text().as_deref(), Some(MASTER));
    // No retry: one landing, then its copy goes.
    assert_eq!(
        repo.calls(),
        ["read p1", "create c1", "write c1", "land c1", "discard c1"]
    );
    assert!(repo.copies().is_empty());
}

#[gpui::test]
async fn without_a_registry_an_add_is_refused(cx: &mut TestAppContext) {
    let repo = repo_with(None);
    let writer = writer(&repo, 3);

    assert_eq!(
        apply(&writer, add("suite::new"), cx).await,
        Err(NO_REGISTRY.to_string())
    );
    assert_eq!(NO_REGISTRY, "no flaky.toml in the definitions");
    assert_eq!(repo.master_text(), None);
    assert_eq!(repo.calls(), ["read p1"]);
}

#[gpui::test]
async fn a_failed_landing_returns_its_error_and_discards_the_copy(cx: &mut TestAppContext) {
    let repo = repo_with(Some(MASTER));
    repo.script(Script::Fail("git worktree add failed".to_string()));
    let writer = writer(&repo, 3);

    let applied = apply(&writer, add("suite::new"), cx).await;

    assert_eq!(applied, Err("git worktree add failed".to_string()));
    assert_eq!(repo.master_text().as_deref(), Some(MASTER));
    assert_eq!(
        repo.calls(),
        ["read p1", "create c1", "write c1", "land c1", "discard c1"]
    );
    assert!(repo.copies().is_empty());
}

#[gpui::test]
async fn a_left_working_copy_is_discarded_at_the_next_apply(cx: &mut TestAppContext) {
    let repo = repo_with(Some(MASTER));
    // An earlier apply is refused and its copy cannot be discarded, so it stays behind.
    repo.script(Script::Refuse("the secrets check failed".to_string()));
    repo.failing_discards(1);
    // A copy of someone else is not the writer's to discard.
    let other = Author::workflow("someone-else");
    assert_eq!(other.kind(), AuthorKind::Workflow);
    cx.update(|cx| repo.create_copy("p1", &other, cx))
        .await
        .unwrap();
    let writer = writer(&repo, 3);
    assert!(apply(&writer, add("suite::new"), cx).await.is_err());
    assert!(repo.copies().contains(&"c2".to_string()));

    repo.clear_calls();
    let applied = apply(&writer, remove("suite::absent"), cx).await;

    assert_eq!(applied, Ok(Applied::Unchanged));
    assert_eq!(repo.calls(), ["discard c2", "read p1"]);
    assert_eq!(repo.master_text().as_deref(), Some(MASTER));
    let copies = repo.copies();
    assert_eq!(copies, ["c1"]);
}

#[gpui::test]
async fn retries_stop_at_the_setting(cx: &mut TestAppContext) {
    let repo = repo_with(Some(MASTER));
    repo.always_move();
    let writer = writer(&repo, 2);

    let applied = apply(&writer, add("suite::new"), cx).await;

    let error = applied.unwrap_err();
    assert!(
        error.starts_with("master moved at every landing (3 tries): master moved to r"),
        "{error}"
    );
    let lands = repo
        .calls()
        .iter()
        .filter(|call| call.starts_with("land "))
        .count();
    assert_eq!(lands, 3);
    assert_eq!(repo.landed(), 0);
    assert!(repo.copies().is_empty());
}

#[gpui::test]
async fn a_writer_takes_its_retries_from_the_settings(cx: &mut TestAppContext) {
    use settings::Settings as _;
    cx.update(|cx| {
        let store = settings::SettingsStore::new(cx, &settings::default_settings());
        cx.set_global(store);
        release_channel::init(semver::Version::new(0, 0, 0), cx);
        crate::settings::TaskChecksSettings::register(cx);
    });
    let repo = repo_with(Some(MASTER));
    repo.always_move();
    let writer = cx.update(|cx| RegistryWriter::from_settings(Rc::new(repo.clone()), cx));

    let error = apply(&writer, add("suite::new"), cx).await.unwrap_err();

    assert!(
        error.starts_with("master moved at every landing (4 tries)"),
        "{error}"
    );
}

#[test]
fn an_add_to_a_registry_without_entries_starts_the_tests() {
    let master = "version = 1\n\n[registry]\nqueue = \"flaky\"\n";
    let text = edit_registry(master, &add("suite::new")).unwrap().unwrap();
    assert!(text.starts_with(master), "{text}");
    assert_eq!(keys(&text), ["suite::new"]);
}

#[test]
fn an_invalid_registry_or_result_is_refused() {
    let error = edit_registry("version = 1\n", &add("suite::new")).unwrap_err();
    assert_eq!(
        error,
        "flaky.toml is invalid: line 1: missing [registry] queue"
    );

    let mut bad = entry("two\nlines");
    bad.check = "tests".to_string();
    let error = edit_registry(MASTER, &RegistryChange::Add(bad)).unwrap_err();
    assert!(
        error.starts_with("the change would make flaky.toml invalid: "),
        "{error}"
    );
}

#[test]
fn a_moved_master_is_told_apart_from_other_refusals() {
    let moved = land_outcome(LandingResult::Refused {
        reasons: vec![LandingRefusal::MasterMoved {
            commit: "abc".to_string(),
        }],
    });
    assert!(
        matches!(moved, LandOutcome::MasterMoved { .. }),
        "{moved:?}"
    );
    let conflict = land_outcome(LandingResult::Conflict {
        files: vec!["definitions/checks/flaky.toml".to_string()],
    });
    assert!(
        matches!(conflict, LandOutcome::MasterMoved { .. }),
        "{conflict:?}"
    );
    assert_eq!(
        land_outcome(LandingResult::Refused {
            reasons: vec![
                LandingRefusal::Check {
                    check: "secrets".to_string(),
                    message: "a key".to_string(),
                    failure: CheckFailure::Other,
                },
                LandingRefusal::Relayed {
                    text: "size".to_string(),
                },
            ],
        }),
        LandOutcome::Refused {
            reason: "secrets: a key; size".to_string(),
        }
    );
    assert_eq!(
        land_outcome(LandingResult::Landed {
            commit: "abc".to_string(),
        }),
        LandOutcome::Landed {
            commit: "abc".to_string(),
        }
    );
    assert_eq!(
        land_outcome(LandingResult::NoVerdict {
            reason: LandingWait::SentAsPullRequest { number: 7 },
        }),
        LandOutcome::Sent {
            reason: "sent as pull request #7".to_string(),
        }
    );
    assert_eq!(
        land_outcome(LandingResult::NoVerdict {
            reason: LandingWait::relayed("the landing engine is busy".to_string()),
        }),
        LandOutcome::Refused {
            reason: "the landing engine is busy".to_string(),
        }
    );
}

const FIXTURE_REGISTRY: &str =
    include_str!("../../bongos_checks_model/test-fixtures/flaky_registry.toml");

#[test]
fn the_fixture_registry_round_trips_byte_identically_through_the_writer() {
    let (registry, findings) = flaky::parse(FIXTURE_REGISTRY);
    assert!(findings.is_empty(), "{findings:?}");
    let bare = registry.tests[1].clone();
    assert_eq!(bare.platform, Platform::default(), "no key reads as linux");
    let removed = edit_registry(
        FIXTURE_REGISTRY,
        &RegistryChange::Remove {
            check: bare.check.clone(),
            key: bare.key.clone(),
        },
    )
    .unwrap()
    .expect("the entry is removed");
    let added = edit_registry(&removed, &RegistryChange::Add(bare))
        .unwrap()
        .expect("the entry is added back");
    assert_eq!(added, FIXTURE_REGISTRY);
    assert!(!added.contains("platform"));
    for entry in registry.tests {
        assert_eq!(
            edit_registry(FIXTURE_REGISTRY, &RegistryChange::Add(entry)),
            Ok(None)
        );
    }
}
