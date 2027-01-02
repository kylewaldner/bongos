//! Tests for the flake history rows and the rate threshold ([`crate::flaky_history`]).

use std::collections::BTreeSet;
use std::sync::Arc;

use bongos_checks_model::decl::{CheckDecl, FlakyDecl, FlakyPolicy};
use bongos_checks_model::evidence::{EvidenceRecord, Params, Scope, StartedBy};
use bongos_checks_model::flaky::{FlakeId, Platform, Registry, TestVerdict, over_threshold};
use bongos_checks_model::verdict::{Exit, Verdict};
use bongos_project_repo::{ProjectRepo, StateWriter};
use futures::executor::block_on;
use tempfile::TempDir;

use crate::evidence_store::store_record;
use crate::flaky_history::{
    Included, PassedRow, append_outcomes_in, history_for, history_included, record_passed,
};
use crate::flaky_run::{Classified, FailedRow, classify_failed};
use crate::flaky_state::{HistoryRow, get_history, put_history};
use crate::pin::Pin;
use crate::pools_tests::FakeClock;
use crate::test_support::{commit_everything, fixture_project, record};
use bongos_core::cancel::CancelToken;

const CHECK: &str = "tests";
const RETRY: &str = "billing::retry";
const REFUND: &str = "billing::refund";
const INVOICE: &str = "billing::invoice";

const REGISTRY: &str = "version = 1

[registry]
queue = \"fixes\"

[[test]]
check = \"tests\"
key = \"billing::retry\"

[[test]]
check = \"tests\"
key = \"billing::refund\"
";

/// Fields drop in order: the pin goes before the folder holding it.
struct Fixture {
    pin: Pin,
    writer: Arc<StateWriter>,
    _repo: ProjectRepo,
    _root: TempDir,
}

fn fixture() -> Fixture {
    let root = TempDir::new().unwrap();
    let repo = fixture_project(&root);
    let repository = repo.location().repository.clone();
    let path = repository.join("definitions/checks/flaky.toml");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, REGISTRY).unwrap();
    commit_everything(&repository, "add the flaky registry");
    let pin = block_on(Pin::materialize(&repo, "main")).unwrap();
    let writer = repo.state().unwrap().writer().unwrap().clone();
    Fixture {
        pin,
        writer,
        _repo: repo,
        _root: root,
    }
}

fn decl() -> CheckDecl {
    CheckDecl {
        name: CHECK.to_string(),
        run: Some("checks/tests".to_string()),
        result_file: Some(true),
        ..CheckDecl::default()
    }
}

fn finished(fx: &Fixture, id: &str, verdict: Verdict, failing: &[&str]) -> EvidenceRecord {
    let mut record = record("l1", "tree-1", CHECK, id);
    record.variant.scope = Scope::Unscoped;
    if verdict == Verdict::Fail {
        record.exit = Some(Exit::Code(1));
        record.summary = Some("failed".to_string());
    }
    record.verdict = verdict;
    record.failing = failing.iter().map(|key| key.to_string()).collect();
    record.pin_commit = fx.pin.commit().to_string();
    record.started_by = StartedBy::Person;
    fx.writer.transact(|tx| store_record(tx, &record)).unwrap();
    record
}

fn signature(key: &str) -> String {
    Registry::signature(&FlakeId::new(CHECK, key), Platform::default())
}

fn outcomes(fx: &Fixture, key: &str) -> Option<Vec<bool>> {
    fx.writer
        .read(|read| get_history(read, &signature(key)))
        .unwrap()
        .map(|row| row.outcomes)
}

fn seed(fx: &Fixture, key: &str, outcomes: Vec<bool>) {
    fx.writer
        .transact(|tx| put_history(tx, &signature(key), &HistoryRow { outcomes }))
        .unwrap();
}

fn passed(fx: &Fixture, record: &EvidenceRecord, included: &Included) -> bool {
    record_passed(PassedRow {
        enabled: true,
        parameterized: false,
        decl: &decl(),
        pin: &fx.pin,
        writer: &fx.writer,
        record,
        included,
    })
}

fn only(key: &str) -> Included {
    Included::Items(BTreeSet::from([key.to_string()]))
}

#[test]
fn eleven_flakes_in_a_window_of_twenty_is_over_the_default_threshold_and_ten_is_not() {
    let policy = FlakyPolicy::resolve(None);
    assert_eq!((policy.rate_window, policy.rate_percent), (20, 50));
    let history = |flakes: usize| -> Vec<bool> { (0..20).map(|n| n < flakes).collect() };
    assert!(over_threshold(&history(11), &policy));
    assert!(!over_threshold(&history(10), &policy));
}

#[test]
fn a_pass_appends_a_not_flaked_entry_for_each_registered_test_it_ran() {
    let fx = fixture();
    let record = finished(&fx, "pass-1", Verdict::Pass, &[]);
    assert!(passed(&fx, &record, &Included::All));
    assert_eq!(outcomes(&fx, RETRY), Some(vec![false]));
    assert_eq!(outcomes(&fx, REFUND), Some(vec![false]));
    assert_eq!(outcomes(&fx, INVOICE), None);
}

#[test]
fn a_run_whose_items_lack_the_key_appends_nothing_for_it() {
    let fx = fixture();
    let record = finished(&fx, "pass-1", Verdict::Pass, &[]);
    assert!(passed(&fx, &record, &only(REFUND)));
    assert_eq!(outcomes(&fx, REFUND), Some(vec![false]));
    assert_eq!(outcomes(&fx, RETRY), None);
    assert!(!passed(&fx, &record, &Included::Items(BTreeSet::new())));
}

#[test]
fn the_window_keeps_the_newest_twenty_entries() {
    let fx = fixture();
    let sig = signature(RETRY);
    seed(&fx, RETRY, vec![true; 20]);
    fx.writer
        .transact(|tx| append_outcomes_in(tx, &[(sig.clone(), false)], 20))
        .unwrap();
    let kept = outcomes(&fx, RETRY).unwrap();
    assert_eq!(kept.len(), 20);
    assert_eq!(kept.iter().filter(|flaked| **flaked).count(), 19);
    assert_eq!(kept.last(), Some(&false));
    let id = FlakeId::new(CHECK, RETRY);
    assert_eq!(history_for(&fx.writer, [&id])[&id], kept);
}

#[test]
fn the_setting_off_or_a_disabled_policy_keeps_no_history() {
    let fx = fixture();
    let record = finished(&fx, "pass-1", Verdict::Pass, &[]);
    let off = record_passed(PassedRow {
        enabled: false,
        parameterized: false,
        decl: &decl(),
        pin: &fx.pin,
        writer: &fx.writer,
        record: &record,
        included: &Included::All,
    });
    let disabled = CheckDecl {
        flaky: Some(FlakyDecl {
            enabled: Some(false),
            ..FlakyDecl::default()
        }),
        ..decl()
    };
    let no_policy = record_passed(PassedRow {
        enabled: true,
        parameterized: false,
        decl: &disabled,
        pin: &fx.pin,
        writer: &fx.writer,
        record: &record,
        included: &Included::All,
    });
    assert!(!off && !no_policy);
    assert_eq!(outcomes(&fx, RETRY), None);
}

fn classify(
    fx: &Fixture,
    decl: &CheckDecl,
    failed: &EvidenceRecord,
    asked: &mut u32,
) -> Classified {
    let clock = FakeClock::manual();
    let stop = CancelToken::default();
    block_on(classify_failed(
        FailedRow {
            enabled: true,
            parameterized: false,
            slices: false,
            decl,
            pin: &fx.pin,
            writer: &fx.writer,
            record: failed,
            stop: &stop,
            clock: clock.as_ref(),
            hosted: false,
            included: &Included::All,
            rerun_by: None,
            changed: None,
        },
        |_, _, _| {
            *asked += 1;
            std::future::ready(None)
        },
    ))
}

#[test]
fn a_test_over_the_threshold_is_not_accepted_without_a_rerun_and_records_no_flake() {
    let fx = fixture();
    seed(&fx, RETRY, (0..20).map(|n| n < 11).collect());
    let failed = finished(&fx, "fail-1", Verdict::Fail, &[RETRY]);
    let mut asked = 0;
    let Classified::Written(outcome) = classify(&fx, &decl(), &failed, &mut asked) else {
        panic!("expected a written outcome");
    };
    assert_eq!(asked, 0);
    assert_eq!(
        outcome.tests[0].verdict,
        TestVerdict::NotAccepted {
            why: "flaking too often to hide".to_string()
        }
    );
    // The retry run counts as not flaked, and the refund test, in the run and passing, too.
    assert_eq!(outcomes(&fx, RETRY).unwrap().len(), 20);
    assert_eq!(outcomes(&fx, RETRY).unwrap().last(), Some(&false));
    assert_eq!(outcomes(&fx, REFUND), Some(vec![false]));
}

#[test]
fn a_known_flake_appends_a_flaked_entry_in_the_outcome_transaction_once() {
    let fx = fixture();
    let decl = CheckDecl {
        flaky: Some(FlakyDecl {
            rerun_registered: Some(false),
            ..FlakyDecl::default()
        }),
        ..decl()
    };
    let failed = finished(&fx, "fail-1", Verdict::Fail, &[RETRY]);
    let mut asked = 0;
    let Classified::Written(_) = classify(&fx, &decl, &failed, &mut asked) else {
        panic!("expected a written outcome");
    };
    assert_eq!(outcomes(&fx, RETRY), Some(vec![true]));
    assert_eq!(outcomes(&fx, REFUND), Some(vec![false]));
    // The record holds its outcome now: classifying it again appends nothing.
    let stored = finished_again(&fx, &failed);
    assert_eq!(
        classify(&fx, &decl, &stored, &mut asked),
        Classified::NotApplicable
    );
    assert_eq!(outcomes(&fx, RETRY), Some(vec![true]));
}

/// The record as the first classification left it.
fn finished_again(fx: &Fixture, failed: &EvidenceRecord) -> EvidenceRecord {
    fx.writer
        .read(|read| {
            crate::evidence_store::scan_records(read, &crate::evidence_store::task_prefix("l1"))
        })
        .unwrap()
        .into_iter()
        .find(|record| record.id == failed.id)
        .unwrap()
}

fn shard(items: &[&str]) -> Params {
    Params {
        items: items.iter().map(|item| item.to_string()).collect(),
        repeat_index: None,
        tree: None,
        at: None,
        flaky_rerun: false,
    }
}

#[test]
fn a_parameterized_run_speaks_only_for_the_tests_it_failed_or_its_items_name() {
    let fx = fixture();
    let mut whole = finished(&fx, "fail-1", Verdict::Fail, &[RETRY]);
    assert_eq!(history_included(&whole, &Included::All), Included::All);
    whole.variant.params = Some(shard(&["3", REFUND]));
    assert_eq!(
        history_included(&whole, &Included::All),
        Included::Items(BTreeSet::from([
            RETRY.to_string(),
            REFUND.to_string(),
            "3".to_string(),
        ]))
    );
}

#[test]
fn a_parameterized_pass_appends_only_with_the_setting_and_never_for_a_rerun() {
    let fx = fixture();
    let mut record = finished(&fx, "pass-1", Verdict::Pass, &[]);
    record.variant.params = Some(shard(&["3"]));
    let pass = |record: &EvidenceRecord, parameterized: bool| {
        record_passed(PassedRow {
            enabled: true,
            parameterized,
            decl: &decl(),
            pin: &fx.pin,
            writer: &fx.writer,
            record,
            included: &Included::All,
        })
    };
    assert!(!pass(&record, false));
    // A shard value is no test key: the shard's passing tests get nothing.
    assert!(!pass(&record, true));
    record.variant.params = Some(shard(&[REFUND]));
    assert!(pass(&record, true));
    assert_eq!(outcomes(&fx, REFUND), Some(vec![false]));
    assert_eq!(outcomes(&fx, RETRY), None);
    record.variant.params.as_mut().unwrap().flaky_rerun = true;
    assert!(!pass(&record, true));
    assert_eq!(outcomes(&fx, REFUND), Some(vec![false]));
}
