//! Tests of the reruns of a failed check against the flaky test registry. Each test builds its
//! own project, pin and state store in a temporary folder; the reruns are answered by a fake
//! that writes the record the engine would, so no check process starts. Time is a fake clock
//! that moves only when a fake rerun moves it (record stamps are opaque strings).

use std::cell::{Cell, RefCell};
use std::future::Future;
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;
use std::task::Poll;
use std::time::{Duration, Instant};

use bongos_checks_model::decl::{CheckDecl, FlakyDecl, FlakyPolicy};
use bongos_checks_model::effective::{Declared, Row, Source};
use bongos_checks_model::evidence::{
    CheckState, Current, EvidenceRecord, Params, RowStatus, Scope, StartedBy, TreeKind, row_status,
};
use bongos_checks_model::flaky::{
    self, FlakeId, FlakyOutcome, Platform, Registry, TestOutcome, TestVerdict,
};
use bongos_checks_model::verdict::{Exit, NoVerdictReason, Verdict};
use bongos_project_repo::{ProjectRepo, StateWriter};
use futures::executor::block_on;
use tempfile::TempDir;

use crate::evidence_store::{scan_records, store_record, task_prefix};
use crate::flaky_history::Included;
use crate::flaky_run::{
    BASE_UNAVAILABLE, Classified, FailedRow, NEAR_LIMIT, NOT_REGISTERED, TREE_CHANGED,
    budget_reached, cap_first_time, classify_failed, rerun_params,
};
use crate::pin::Pin;
use crate::pools::CheckClock;
use crate::pools_tests::FakeClock;
use crate::test_support::{commit_everything, fixture_project, record};
use bongos_core::cancel::CancelToken;

const TASK: &str = "l1";
const TREE: &str = "tree-1";
const CHECK: &str = "tests";
const RETRY: &str = "billing::retry";
const REFUND: &str = "billing::refund";
const FAILED_ID: &str = "fail-1";
/// Not in the registry.
const INVOICE: &str = "billing::invoice";
const LEDGER: &str = "billing::ledger";
const TAX: &str = "billing::tax";
/// What the fake engine checks out for a base rerun asked for with no `at`.
const BASE_COMMIT: &str = "c0ffee";
const BASE_TREE: &str = "base-tree-1";

/// `billing::retry` and `billing::refund` of `tests` are registered.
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
    repo: ProjectRepo,
    writer: Arc<StateWriter>,
    _root: TempDir,
}

/// A project whose master holds `registry` (none when `None`), pinned at `main`.
fn fixture(registry: Option<&str>) -> Fixture {
    let root = TempDir::new().unwrap();
    let repo = fixture_project(&root);
    let repository = repo.location().repository.clone();
    if let Some(text) = registry {
        write_registry(&repository, text);
        commit_everything(&repository, "add the flaky registry");
    }
    let pin = block_on(Pin::materialize(&repo, "main")).unwrap();
    let writer = repo.state().unwrap().writer().unwrap().clone();
    Fixture {
        pin,
        repo,
        writer,
        _root: root,
    }
}

fn write_registry(repository: &Path, text: &str) {
    let path = repository.join("definitions/checks/flaky.toml");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

/// `tests`, unscoped in one part, writing a result file.
fn decl() -> CheckDecl {
    CheckDecl {
        name: CHECK.to_string(),
        run: Some("checks/tests".to_string()),
        result_file: Some(true),
        ..CheckDecl::default()
    }
}

fn row(decl: &CheckDecl) -> Row {
    Row {
        decl: decl.clone(),
        declared: Declared {
            file: "tasks/backfill/task.toml".to_string(),
            check: CHECK.to_string(),
            line: None,
        },
        source: Source::Own,
    }
}

/// A finished fail of `tests` on `tree-1` naming `failing`, as stored in the fixture.
fn failed(fx: &Fixture, failing: &[&str]) -> EvidenceRecord {
    failed_with(fx, None, failing)
}

/// [`failed`] with `params`.
fn failed_with(fx: &Fixture, params: Option<Params>, failing: &[&str]) -> EvidenceRecord {
    let mut failed = record(TASK, TREE, CHECK, FAILED_ID);
    failed.variant.params = params;
    failed.variant.scope = Scope::Unscoped;
    failed.verdict = Verdict::Fail;
    failed.exit = Some(Exit::Code(1));
    failed.summary = Some("2 failed".to_string());
    failed.failing = failing.iter().map(|key| key.to_string()).collect();
    failed.pin_commit = fx.pin.commit().to_string();
    failed.started_by = StartedBy::Person;
    fx.writer.transact(|tx| store_record(tx, &failed)).unwrap();
    failed
}

/// What a fake rerun's record says.
struct Answer {
    verdict: Verdict,
    failing: Vec<String>,
    tree_key: String,
    summary: Option<String>,
    /// The record's tree, when not the one the params ask for.
    tree: Option<TreeKind>,
}

fn pass() -> Option<Answer> {
    Some(Answer {
        verdict: Verdict::Pass,
        failing: Vec::new(),
        tree_key: TREE.to_string(),
        summary: Some("1 passed".to_string()),
        tree: None,
    })
}

fn fail(key: &str) -> Option<Answer> {
    Some(Answer {
        verdict: Verdict::Fail,
        failing: vec![key.to_string()],
        tree_key: TREE.to_string(),
        summary: Some("1 failed".to_string()),
        tree: None,
    })
}

/// A pass on the base tree.
fn base_pass() -> Option<Answer> {
    Some(Answer {
        tree_key: BASE_TREE.to_string(),
        ..pass().unwrap()
    })
}

fn cancelled() -> Option<Answer> {
    Some(Answer {
        verdict: Verdict::NoVerdict(NoVerdictReason::Cancelled),
        failing: Vec::new(),
        tree_key: BASE_TREE.to_string(),
        summary: None,
        tree: None,
    })
}

/// The key a rerun ran alone.
fn key_of(params: &Params) -> &str {
    params.items[0].as_str()
}

fn is_base(params: &Params) -> bool {
    params.tree == Some(TreeKind::Base)
}

fn base_asked(asked: &[(Params, StartedBy)]) -> Vec<&Params> {
    asked
        .iter()
        .map(|(params, _)| params)
        .filter(|params| is_base(params))
        .collect()
}

/// Classifies `failed` with `enabled` as `task_checks.flaky_registry`, off the hosted runner,
/// each rerun answered at once by `answer` (`None` writes no record). The classification and
/// every rerun asked for, in order.
fn classify(
    fx: &Fixture,
    enabled: bool,
    decl: &CheckDecl,
    failed: &EvidenceRecord,
    stop: &CancelToken,
    mut answer: impl FnMut(&Params) -> Option<Answer>,
) -> (Classified, Vec<(Params, StartedBy)>) {
    classify_on(
        fx,
        (enabled, false, false),
        false,
        &FakeClock::manual(),
        decl,
        failed,
        stop,
        |params, _| std::future::ready(answer(params)),
    )
}

/// [`classify`] with `task_checks.flaky_registry` on and `parameterized` as
/// `task_checks.flaky_parameterized`.
fn classify_parameterized(
    fx: &Fixture,
    parameterized: bool,
    decl: &CheckDecl,
    failed: &EvidenceRecord,
    mut answer: impl FnMut(&Params) -> Option<Answer>,
) -> (Classified, Vec<(Params, StartedBy)>) {
    classify_on(
        fx,
        (true, parameterized, false),
        false,
        &FakeClock::manual(),
        decl,
        failed,
        &CancelToken::default(),
        |params, _| std::future::ready(answer(params)),
    )
}

/// [`classify`] with `task_checks.flaky_registry` and `task_checks.flaky_parameterized` on and
/// `slices` as `task_checks.flaky_slices`.
fn classify_slices(
    fx: &Fixture,
    slices: bool,
    decl: &CheckDecl,
    failed: &EvidenceRecord,
    mut answer: impl FnMut(&Params) -> Option<Answer>,
) -> (Classified, Vec<(Params, StartedBy)>) {
    classify_on(
        fx,
        (true, true, slices),
        false,
        &FakeClock::manual(),
        decl,
        failed,
        &CancelToken::default(),
        |params, _| std::future::ready(answer(params)),
    )
}

/// [`classify`] on `clock`, with `(flaky_registry, flaky_parameterized, flaky_slices)` as
/// `settings`, on the hosted runner when `hosted`, each rerun answered by the future `answer` gives for its params
/// and stop handle.
#[allow(clippy::too_many_arguments)]
fn classify_on<Fut>(
    fx: &Fixture,
    settings: (bool, bool, bool),
    hosted: bool,
    clock: &FakeClock,
    decl: &CheckDecl,
    failed: &EvidenceRecord,
    stop: &CancelToken,
    answer: impl FnMut(&Params, &CancelToken) -> Fut,
) -> (Classified, Vec<(Params, StartedBy)>)
where
    Fut: Future<Output = Option<Answer>>,
{
    classify_by(
        fx, settings, hosted, clock, None, decl, failed, stop, answer,
    )
}

/// [`classify_on`] with `rerun_by` as the run's limit.
#[allow(clippy::too_many_arguments)]
fn classify_by<Fut>(
    fx: &Fixture,
    flags: (bool, bool, bool),
    hosted: bool,
    clock: &FakeClock,
    rerun_by: Option<Instant>,
    decl: &CheckDecl,
    failed: &EvidenceRecord,
    stop: &CancelToken,
    answer: impl FnMut(&Params, &CancelToken) -> Fut,
) -> (Classified, Vec<(Params, StartedBy)>)
where
    Fut: Future<Output = Option<Answer>>,
{
    classify_changed(
        fx, flags, hosted, clock, rerun_by, None, decl, failed, stop, answer,
    )
}

/// [`classify_by`] with the branch's changed files.
#[allow(clippy::too_many_arguments)]
fn classify_changed<Fut>(
    fx: &Fixture,
    (enabled, parameterized, slices): (bool, bool, bool),
    hosted: bool,
    clock: &FakeClock,
    rerun_by: Option<Instant>,
    changed: Option<&[String]>,
    decl: &CheckDecl,
    failed: &EvidenceRecord,
    stop: &CancelToken,
    mut answer: impl FnMut(&Params, &CancelToken) -> Fut,
) -> (Classified, Vec<(Params, StartedBy)>)
where
    Fut: Future<Output = Option<Answer>>,
{
    let asked = RefCell::new(Vec::new());
    let classified = block_on(classify_failed(
        FailedRow {
            enabled,
            parameterized,
            slices,
            decl,
            pin: &fx.pin,
            writer: &fx.writer,
            record: failed,
            stop,
            clock,
            hosted,
            included: &Included::All,
            rerun_by,
            changed,
        },
        |params, started_by, stop| {
            asked
                .borrow_mut()
                .push((params.clone(), started_by.clone()));
            let n = asked.borrow().len();
            let answered = answer(&params, &stop);
            async move {
                answered.await.map(|answer| {
                    let mut ran = failed.clone();
                    ran.id = format!("rerun-{n}");
                    ran.tree = answer.tree.or(params.tree).unwrap_or(TreeKind::Tip);
                    ran.base = (ran.tree == TreeKind::Base)
                        .then(|| params.at.clone().unwrap_or(BASE_COMMIT.to_string()));
                    ran.variant.params = Some(params);
                    ran.started_by = started_by;
                    ran.verdict = answer.verdict;
                    ran.exit = None;
                    ran.failing = answer.failing;
                    ran.tree_key = answer.tree_key;
                    ran.summary = answer.summary;
                    ran.flaky = None;
                    fx.writer.transact(|tx| store_record(tx, &ran)).unwrap();
                    ran
                })
            }
        },
    ));
    (classified, asked.into_inner())
}

/// Ready on its second poll, waking itself after the first, so whatever else is polled with it
/// runs in between.
async fn yield_once() {
    let mut yielded = false;
    std::future::poll_fn(|cx| {
        if yielded {
            Poll::Ready(())
        } else {
            yielded = true;
            cx.waker().wake_by_ref();
            Poll::Pending
        }
    })
    .await
}

fn with_policy(flaky: FlakyDecl) -> CheckDecl {
    CheckDecl {
        flaky: Some(flaky),
        ..decl()
    }
}

fn not_accepted(unregistered: usize, cap: u32) -> TestVerdict {
    TestVerdict::NotAccepted {
        why: format!(
            "{unregistered} tests not in the registry failed; at most {cap} first-time flakes are accepted per run"
        ),
    }
}

fn records(fx: &Fixture) -> Vec<EvidenceRecord> {
    fx.writer
        .read(|read| scan_records(read, &task_prefix(TASK)))
        .unwrap()
}

fn stored_failed(fx: &Fixture) -> EvidenceRecord {
    records(fx)
        .into_iter()
        .find(|record| record.id == FAILED_ID)
        .unwrap()
}

fn status(fx: &Fixture, decl: &CheckDecl) -> RowStatus {
    let row = row(decl);
    let current = Current {
        checks: [(
            CHECK.to_string(),
            CheckState {
                tree_key: TREE.to_string(),
                key_inputs: "k1".to_string(),
                digest: "d1".to_string(),
            },
        )]
        .into(),
    };
    row_status(
        &row,
        &records(fx),
        &current,
        std::slice::from_ref(&row),
        TASK,
    )
}

fn written(classified: Classified) -> FlakyOutcome {
    match classified {
        Classified::Written(outcome) => outcome,
        other => panic!("expected a written outcome, got {other:?}"),
    }
}

fn verdict_of<'a>(outcome: &'a FlakyOutcome, key: &str) -> &'a TestVerdict {
    &outcome
        .tests
        .iter()
        .find(|test| test.key == key)
        .unwrap()
        .verdict
}

fn unclassified(why: &str) -> TestVerdict {
    TestVerdict::Unclassified {
        why: why.to_string(),
    }
}

#[test]
fn two_registered_tests_rerun_and_pass_and_the_check_passes_with_the_note() {
    let fx = fixture(Some(REGISTRY));
    let decl = decl();
    let failed = failed(&fx, &[RETRY, REFUND]);
    let (classified, asked) = classify(&fx, true, &decl, &failed, &CancelToken::default(), |_| {
        pass()
    });
    let outcome = written(classified);

    // Three reruns of each test, alone, at the tip, started as the failed run was.
    let expected: Vec<(Vec<String>, Option<u32>)> = [RETRY, REFUND]
        .iter()
        .flat_map(|key| (1..=3).map(move |n| (vec![key.to_string()], Some(n))))
        .collect();
    let seen: Vec<(Vec<String>, Option<u32>)> = asked
        .iter()
        .map(|(params, _)| (params.items.clone(), params.repeat_index))
        .collect();
    assert_eq!(seen, expected);
    for (params, started_by) in &asked {
        assert_eq!(params.tree, Some(TreeKind::Tip));
        assert_eq!(params.at, None);
        assert!(
            params.flaky_rerun,
            "a rerun is marked so it is never classified"
        );
        assert_eq!(*started_by, failed.started_by);
    }

    assert_eq!(
        *verdict_of(&outcome, RETRY),
        TestVerdict::Known {
            reruns: vec!["rerun-1".into(), "rerun-2".into(), "rerun-3".into()]
        }
    );
    assert!(matches!(
        verdict_of(&outcome, REFUND),
        TestVerdict::Known { .. }
    ));
    assert_eq!(outcome.pin_commit, failed.pin_commit);

    let stored = stored_failed(&fx);
    assert_eq!(stored.verdict, Verdict::Fail, "the verdict stays a fail");
    assert_eq!(stored.flaky.as_ref(), Some(&outcome));
    assert_eq!(
        status(&fx, &decl),
        RowStatus::Satisfied {
            record_id: FAILED_ID.to_string(),
            accepted_by: None,
            flaky: Some("pass, 2 flaky (rerun and passed)".to_string()),
        }
    );
}

#[test]
fn a_registered_test_failing_alone_fails_the_check() {
    let fx = fixture(Some(REGISTRY));
    let decl = decl();
    let failed = failed(&fx, &[RETRY, REFUND]);
    let (classified, asked) = classify(
        &fx,
        true,
        &decl,
        &failed,
        &CancelToken::default(),
        |params| {
            if is_base(params) {
                base_pass()
            } else if key_of(params) == RETRY {
                fail(RETRY)
            } else {
                pass()
            }
        },
    );
    let outcome = written(classified);
    assert_eq!(
        *verdict_of(&outcome, RETRY),
        TestVerdict::Regression {
            rerun: "rerun-1".to_string()
        }
    );
    // A test that failed alone is decided: it is not rerun further at the tip.
    let retries = asked
        .iter()
        .filter(|(params, _)| key_of(params) == RETRY && !is_base(params))
        .count();
    assert_eq!(retries, 1);
    assert!(outcome.blocks_accepting());
    assert_eq!(status(&fx, &decl), RowStatus::Failing);
}

#[test]
fn an_unregistered_test_failing_alone_at_the_tip_is_a_regression() {
    let fx = fixture(Some(REGISTRY));
    let decl = decl();
    let failed = failed(&fx, &["billing::invoice"]);
    let (classified, asked) = classify(
        &fx,
        true,
        &decl,
        &failed,
        &CancelToken::default(),
        |params| {
            if is_base(params) {
                base_pass()
            } else {
                fail("billing::invoice")
            }
        },
    );
    let outcome = written(classified);
    assert_eq!(
        *verdict_of(&outcome, "billing::invoice"),
        TestVerdict::Regression {
            rerun: "rerun-1".to_string()
        }
    );
    // Decided at its first tip rerun and its first base rerun, which passed.
    assert_eq!(asked.len(), 2);
    assert!(outcome.blocks_accepting());
    assert_eq!(status(&fx, &decl), RowStatus::Failing);
}

#[test]
fn a_working_copy_registry_edit_changes_nothing() {
    let fx = fixture(Some(REGISTRY));
    let decl = decl();
    // Registered only in the master checkout's files, never committed, so not at the pin.
    let edited = format!("{REGISTRY}\n[[test]]\ncheck = \"tests\"\nkey = \"billing::invoice\"\n");
    write_registry(&fx.repo.location().repository, &edited);
    let failed = failed(&fx, &["billing::invoice"]);
    let (classified, asked) = classify(
        &fx,
        true,
        &decl,
        &failed,
        &CancelToken::default(),
        |params| {
            if is_base(params) { base_pass() } else { pass() }
        },
    );
    let outcome = written(classified);
    // Judged as a test not in the registry: rerun at the base commit too, so a first-time flake,
    // never a known one.
    assert!(matches!(
        verdict_of(&outcome, "billing::invoice"),
        TestVerdict::FirstTime { .. }
    ));
    assert_eq!(base_asked(&asked).len(), 3);
}

#[test]
fn rerun_output_text_claiming_a_pass_is_ignored() {
    let fx = fixture(Some(REGISTRY));
    let decl = decl();
    let failed = failed(&fx, &[RETRY]);
    let (classified, _) = classify(
        &fx,
        true,
        &decl,
        &failed,
        &CancelToken::default(),
        |params| {
            if is_base(params) {
                return base_pass();
            }
            Some(Answer {
                summary: Some("PASS: every test passed".to_string()),
                ..fail(RETRY).unwrap()
            })
        },
    );
    let outcome = written(classified);
    assert_eq!(
        *verdict_of(&outcome, RETRY),
        TestVerdict::Regression {
            rerun: "rerun-1".to_string()
        }
    );
    assert_eq!(status(&fx, &decl), RowStatus::Failing);
}

#[test]
fn a_cancel_mid_rerun_leaves_a_failing_record_that_the_next_run_classifies() {
    let fx = fixture(Some(REGISTRY));
    let decl = decl();
    let failed = failed(&fx, &[RETRY, REFUND]);
    let stop = CancelToken::default();
    let mut calls = 0;
    let (classified, asked) = classify(&fx, true, &decl, &failed, &stop, |_| {
        calls += 1;
        if calls == 2 {
            // Cancelled while the second rerun runs.
            stop.cancel();
            return Some(Answer {
                verdict: Verdict::NoVerdict(NoVerdictReason::Cancelled),
                failing: Vec::new(),
                tree_key: TREE.to_string(),
                summary: None,
                tree: None,
            });
        }
        pass()
    });
    assert_eq!(classified, Classified::Stopped);
    assert_eq!(asked.len(), 2, "no rerun starts after the cancel");
    assert_eq!(stored_failed(&fx).flaky, None);
    assert_eq!(status(&fx, &decl), RowStatus::Failing);

    // The next run finds the same finished fail and classifies it before reporting.
    let (classified, _) = classify(
        &fx,
        true,
        &decl,
        &stored_failed(&fx),
        &CancelToken::default(),
        |_| pass(),
    );
    let outcome = written(classified);
    assert!(outcome.clears(&failed.failing));
    assert!(matches!(
        status(&fx, &decl),
        RowStatus::Satisfied { flaky: Some(_), .. }
    ));
}

#[test]
fn no_registry_at_the_pin_runs_as_on_main() {
    let fx = fixture(None);
    let decl = decl();
    // A registry in the master checkout's files that was never committed is not at the pin.
    write_registry(&fx.repo.location().repository, REGISTRY);
    let failed = failed(&fx, &[RETRY]);
    let (classified, asked) = classify(&fx, true, &decl, &failed, &CancelToken::default(), |_| {
        pass()
    });
    assert_eq!(classified, Classified::NotApplicable);
    assert!(asked.is_empty());
    assert_eq!(stored_failed(&fx), failed);
    assert_eq!(status(&fx, &decl), RowStatus::Failing);
}

#[test]
fn the_setting_off_runs_as_on_main() {
    let fx = fixture(Some(REGISTRY));
    let decl = decl();
    let failed = failed(&fx, &[RETRY]);
    let (classified, asked) = classify(&fx, false, &decl, &failed, &CancelToken::default(), |_| {
        pass()
    });
    assert_eq!(classified, Classified::NotApplicable);
    assert!(asked.is_empty());
    assert_eq!(stored_failed(&fx), failed);
}

#[test]
fn a_check_the_registry_cannot_judge_runs_as_on_main() {
    let fx = fixture(Some(REGISTRY));
    let failed = failed(&fx, &[RETRY]);
    let disabled = CheckDecl {
        flaky: Some(FlakyDecl {
            enabled: Some(false),
            ..FlakyDecl::default()
        }),
        ..decl()
    };
    let no_result_file = CheckDecl {
        result_file: None,
        ..decl()
    };
    for decl in [disabled, no_result_file] {
        let (classified, asked) =
            classify(&fx, true, &decl, &failed, &CancelToken::default(), |_| {
                pass()
            });
        assert_eq!(classified, Classified::NotApplicable, "{decl:?}");
        assert!(asked.is_empty());
    }
    let parameterized = EvidenceRecord {
        variant: bongos_checks_model::evidence::Variant {
            params: Some(Params {
                items: vec![RETRY.to_string()],
                repeat_index: None,
                tree: None,
                at: None,
                flaky_rerun: false,
            }),
            ..failed.variant.clone()
        },
        ..failed
    };
    let (classified, asked) = classify(
        &fx,
        true,
        &decl(),
        &parameterized,
        &CancelToken::default(),
        |_| pass(),
    );
    assert_eq!(classified, Classified::NotApplicable);
    assert!(asked.is_empty());

    // A registry that does not parse clears nothing.
    let broken = fixture(Some("version = 2\n[registry]\nqueue = \"fixes\"\n"));
    let in_broken = self::failed(&broken, &[RETRY]);
    let (classified, asked) = classify(
        &broken,
        true,
        &decl(),
        &in_broken,
        &CancelToken::default(),
        |_| pass(),
    );
    assert_eq!(classified, Classified::NotApplicable);
    assert!(asked.is_empty());
    assert_eq!(stored_failed(&broken).flaky, None);
    assert_eq!(stored_failed(&fx).flaky, None);
}

#[test]
fn a_rerun_with_no_verdict_is_inconclusive_and_the_check_fails() {
    let fx = fixture(Some(REGISTRY));
    let decl = decl();
    let failed = failed(&fx, &[RETRY, REFUND]);
    let (classified, asked) = classify(
        &fx,
        true,
        &decl,
        &failed,
        &CancelToken::default(),
        |params| {
            if key_of(params) == RETRY {
                Some(Answer {
                    verdict: Verdict::NoVerdict(NoVerdictReason::TimeBudgetReached),
                    failing: Vec::new(),
                    tree_key: TREE.to_string(),
                    summary: Some("PASS".to_string()),
                    tree: None,
                })
            } else {
                // The rerun wrote no record at all.
                None
            }
        },
    );
    let outcome = written(classified);
    assert_eq!(
        *verdict_of(&outcome, RETRY),
        unclassified("tip rerun was inconclusive")
    );
    assert_eq!(
        *verdict_of(&outcome, REFUND),
        unclassified("tip rerun was inconclusive")
    );
    assert_eq!(asked.len(), 2, "an inconclusive test is not rerun further");
    assert_eq!(status(&fx, &decl), RowStatus::Failing);
}

#[test]
fn a_failed_record_without_its_outcome_counts_as_failing_and_is_classified_next() {
    let fx = fixture(Some(REGISTRY));
    let decl = decl();
    // As a crash leaves it: the fail is written, its outcome is not.
    let failed = failed(&fx, &[RETRY]);
    assert_eq!(status(&fx, &decl), RowStatus::Failing);

    let (classified, _) = classify(&fx, true, &decl, &failed, &CancelToken::default(), |_| {
        pass()
    });
    written(classified);
    assert!(matches!(
        status(&fx, &decl),
        RowStatus::Satisfied { flaky: Some(_), .. }
    ));

    // Once it has its outcome the record is never classified again.
    let (classified, asked) = classify(
        &fx,
        true,
        &decl,
        &stored_failed(&fx),
        &CancelToken::default(),
        |_| pass(),
    );
    assert_eq!(classified, Classified::NotApplicable);
    assert!(asked.is_empty());
    // Nor when the caller still holds the record as it was before its outcome.
    let (classified, _) = classify(&fx, true, &decl, &failed, &CancelToken::default(), |_| {
        fail(RETRY)
    });
    assert_eq!(classified, Classified::NotApplicable);
    assert!(stored_failed(&fx).flaky.unwrap().clears(&failed.failing));
}

#[test]
fn a_tree_change_while_rerunning_leaves_the_tests_unclassified() {
    let fx = fixture(Some(REGISTRY));
    let decl = decl();
    let failed = failed(&fx, &[RETRY, REFUND]);
    let (classified, asked) = classify(&fx, true, &decl, &failed, &CancelToken::default(), |_| {
        Some(Answer {
            tree_key: "tree-2".to_string(),
            ..pass().unwrap()
        })
    });
    let outcome = written(classified);
    assert_eq!(*verdict_of(&outcome, RETRY), unclassified(TREE_CHANGED));
    assert_eq!(*verdict_of(&outcome, REFUND), unclassified(TREE_CHANGED));
    assert_eq!(asked.len(), 1, "no rerun runs once the tree changed");
    assert_eq!(status(&fx, &decl), RowStatus::Failing);
}

#[test]
fn a_first_time_test_whose_file_the_branch_changed_is_unclassified() {
    let fx = fixture(Some(REGISTRY));
    let decl = decl();
    let failed = failed(&fx, &[INVOICE, LEDGER]);
    let changed = vec!["src/billing/invoice.rs".to_string()];
    let (classified, _) = classify_changed(
        &fx,
        (true, false, false),
        false,
        &FakeClock::manual(),
        None,
        Some(&changed),
        &decl,
        &failed,
        &CancelToken::default(),
        |params, _| std::future::ready(if is_base(params) { base_pass() } else { pass() }),
    );
    let outcome = written(classified);
    assert_eq!(
        *verdict_of(&outcome, INVOICE),
        unclassified("test changed by the branch")
    );
    assert!(matches!(
        verdict_of(&outcome, LEDGER),
        TestVerdict::FirstTime { .. }
    ));
    assert_eq!(status(&fx, &decl), RowStatus::Failing);
}

#[test]
fn a_test_passing_alone_at_the_tip_and_the_base_is_a_first_time_flake() {
    let fx = fixture(Some(REGISTRY));
    let decl = decl();
    let failed = failed(&fx, &[INVOICE]);
    let (classified, asked) = classify(
        &fx,
        true,
        &decl,
        &failed,
        &CancelToken::default(),
        |params| {
            if is_base(params) { base_pass() } else { pass() }
        },
    );
    let outcome = written(classified);
    assert_eq!(
        *verdict_of(&outcome, INVOICE),
        TestVerdict::FirstTime {
            tip: vec!["rerun-1".into(), "rerun-2".into(), "rerun-3".into()],
            base: vec!["rerun-4".into(), "rerun-5".into(), "rerun-6".into()],
        }
    );
    // The base reruns come after the tip ones, alone, started as the failed run was; the first
    // takes the merge base, the others run at the commit it checked out.
    let base: Vec<(Option<u32>, Option<String>)> = base_asked(&asked)
        .iter()
        .map(|params| (params.repeat_index, params.at.clone()))
        .collect();
    assert_eq!(
        base,
        vec![
            (Some(1), None),
            (Some(2), Some(BASE_COMMIT.to_string())),
            (Some(3), Some(BASE_COMMIT.to_string())),
        ]
    );
    for (params, started_by) in &asked[3..] {
        assert_eq!(params.items, vec![INVOICE.to_string()]);
        assert_eq!(*started_by, failed.started_by);
    }
    assert_eq!(
        status(&fx, &decl),
        RowStatus::Satisfied {
            record_id: FAILED_ID.to_string(),
            accepted_by: None,
            flaky: Some("pass, 1 flaky (first time)".to_string()),
        }
    );
}

#[test]
fn a_test_passing_at_the_tip_and_failing_at_the_base_is_unclassified() {
    let fx = fixture(Some(REGISTRY));
    let decl = decl();
    let failed = failed(&fx, &[INVOICE]);
    let (classified, asked) = classify(
        &fx,
        true,
        &decl,
        &failed,
        &CancelToken::default(),
        |params| {
            if is_base(params) {
                Some(Answer {
                    tree_key: BASE_TREE.to_string(),
                    ..fail(INVOICE).unwrap()
                })
            } else {
                pass()
            }
        },
    );
    let outcome = written(classified);
    assert_eq!(
        *verdict_of(&outcome, INVOICE),
        unclassified("passed at the tip, failed at the base commit")
    );
    assert_eq!(
        base_asked(&asked).len(),
        1,
        "a base failure decides the test"
    );
    assert_eq!(status(&fx, &decl), RowStatus::Failing);
}

#[test]
fn a_test_failing_at_the_tip_and_at_every_base_rerun_fails_at_base_and_clears() {
    let fx = fixture(Some(REGISTRY));
    let decl = decl();
    let failed = failed(&fx, &[INVOICE]);
    let (classified, asked) = classify(
        &fx,
        true,
        &decl,
        &failed,
        &CancelToken::default(),
        |params| {
            if is_base(params) {
                Some(Answer {
                    tree_key: BASE_TREE.to_string(),
                    ..fail(INVOICE).unwrap()
                })
            } else {
                fail(INVOICE)
            }
        },
    );
    let outcome = written(classified);
    assert_eq!(
        base_asked(&asked).len(),
        3,
        "a tip failure is rerun at the base"
    );
    assert_eq!(asked.len(), 4, "the tip reruns stop at the first failure");
    assert_eq!(
        *verdict_of(&outcome, INVOICE),
        TestVerdict::FailsAtBase {
            tip: vec!["rerun-1".into()],
            base: vec!["rerun-2".into(), "rerun-3".into(), "rerun-4".into()],
        }
    );
    assert_eq!(stored_failed(&fx).flaky.as_ref(), Some(&outcome), "written");
    assert!(!outcome.blocks_accepting());
    assert!(outcome.clears(&[INVOICE.to_string()]));
    assert!(matches!(status(&fx, &decl), RowStatus::Satisfied { .. }));
}

#[test]
fn a_base_failure_naming_no_test_never_clears_a_tip_failure() {
    let fx = fixture(Some(REGISTRY));
    let decl = decl();
    let failed = failed(&fx, &[INVOICE]);
    let (classified, asked) = classify(
        &fx,
        true,
        &decl,
        &failed,
        &CancelToken::default(),
        |params| {
            if is_base(params) {
                Some(Answer {
                    tree_key: BASE_TREE.to_string(),
                    failing: Vec::new(),
                    ..fail(INVOICE).unwrap()
                })
            } else {
                fail(INVOICE)
            }
        },
    );
    let outcome = written(classified);
    assert_eq!(
        base_asked(&asked).len(),
        1,
        "a broken base decides the test"
    );
    assert_eq!(
        *verdict_of(&outcome, INVOICE),
        unclassified("failed at the tip, base rerun was inconclusive")
    );
    assert_eq!(status(&fx, &decl), RowStatus::Failing);
}

#[test]
fn more_unregistered_failures_than_the_cap_run_no_base_rerun_and_are_not_accepted() {
    let fx = fixture(Some(REGISTRY));
    let decl = decl();
    assert_eq!(FlakyPolicy::resolve(None).first_time_cap, 2);
    let failed = failed(&fx, &[INVOICE, LEDGER, TAX]);
    let (classified, asked) = classify(
        &fx,
        true,
        &decl,
        &failed,
        &CancelToken::default(),
        |params| {
            if is_base(params) { base_pass() } else { pass() }
        },
    );
    let outcome = written(classified);
    assert!(base_asked(&asked).is_empty(), "no base rerun runs");
    assert_eq!(asked.len(), 9, "each still gets its tip reruns");
    for key in [INVOICE, LEDGER, TAX] {
        assert_eq!(*verdict_of(&outcome, key), not_accepted(3, 2));
    }
    assert_eq!(status(&fx, &decl), RowStatus::Failing);
}

#[test]
fn past_the_cap_a_tip_failure_is_still_a_regression() {
    let fx = fixture(Some(REGISTRY));
    let decl = decl();
    let failed = failed(&fx, &[INVOICE, LEDGER, TAX]);
    let (classified, asked) = classify(
        &fx,
        true,
        &decl,
        &failed,
        &CancelToken::default(),
        |params| {
            if is_base(params) {
                base_pass()
            } else if key_of(params) == LEDGER {
                fail(LEDGER)
            } else {
                pass()
            }
        },
    );
    let outcome = written(classified);
    assert_eq!(
        base_asked(&asked).len(),
        1,
        "only the tip failure runs at the base"
    );
    assert!(matches!(
        verdict_of(&outcome, LEDGER),
        TestVerdict::Regression { .. }
    ));
    assert_eq!(*verdict_of(&outcome, INVOICE), not_accepted(3, 2));
}

#[test]
fn two_first_time_flakes_past_a_cap_of_one_are_not_accepted() {
    let fx = fixture(Some(REGISTRY));
    let decl = with_policy(FlakyDecl {
        first_time_cap: Some(1),
        ..FlakyDecl::default()
    });
    let failed = failed(&fx, &[INVOICE, LEDGER]);
    let (classified, asked) = classify(
        &fx,
        true,
        &decl,
        &failed,
        &CancelToken::default(),
        |params| {
            if is_base(params) { base_pass() } else { pass() }
        },
    );
    let outcome = written(classified);
    assert!(base_asked(&asked).is_empty());
    assert_eq!(*verdict_of(&outcome, INVOICE), not_accepted(2, 1));
    assert_eq!(*verdict_of(&outcome, LEDGER), not_accepted(2, 1));
    assert_eq!(status(&fx, &decl), RowStatus::Failing);
}

#[test]
fn first_time_flakes_past_the_cap_are_not_accepted_in_the_order_of_the_failing_list() {
    let registry = flaky::parse(REGISTRY).0;
    let policy = FlakyPolicy {
        first_time_cap: 1,
        ..FlakyPolicy::resolve(None)
    };
    let failing = vec![LEDGER.to_string(), RETRY.to_string(), INVOICE.to_string()];
    let first_time = TestVerdict::FirstTime {
        tip: vec!["t".into()],
        base: vec!["b".into()],
    };
    // Listed in another order than the failing list.
    let mut outcome = FlakyOutcome {
        pin_commit: "p".to_string(),
        tests: [INVOICE, RETRY, LEDGER]
            .iter()
            .map(|key| TestOutcome {
                check: CHECK.to_string(),
                key: key.to_string(),
                signature: Registry::signature(&FlakeId::new(CHECK, key), Platform::default()),
                verdict: if *key == RETRY {
                    TestVerdict::KnownNotRerun
                } else {
                    first_time.clone()
                },
            })
            .collect(),
        skipped: None,
    };
    cap_first_time(&mut outcome, CHECK, &failing, &registry, &policy);
    assert_eq!(*verdict_of(&outcome, LEDGER), first_time);
    assert_eq!(*verdict_of(&outcome, RETRY), TestVerdict::KnownNotRerun);
    assert_eq!(*verdict_of(&outcome, INVOICE), not_accepted(2, 1));
}

/// Each tip rerun takes 5 fake minutes and each base rerun 6, then passes, or ends cancelled
/// when it was stopped meanwhile. The stop handles of the base reruns, in order.
fn timed_reruns(
    clock: Rc<FakeClock>,
    stops: Rc<RefCell<Vec<CancelToken>>>,
) -> impl FnMut(&Params, &CancelToken) -> std::pin::Pin<Box<dyn Future<Output = Option<Answer>>>> {
    move |params, stop| {
        if !is_base(params) {
            clock.advance(Duration::from_secs(5 * 60));
            return Box::pin(std::future::ready(pass()));
        }
        stops.borrow_mut().push(stop.clone());
        let stop = stop.clone();
        let clock = clock.clone();
        Box::pin(async move {
            clock.advance(Duration::from_secs(6 * 60));
            // Whatever watches the time runs while this rerun is still running.
            yield_once().await;
            if stop.is_cancelled() {
                cancelled()
            } else {
                base_pass()
            }
        })
    }
}

#[test]
fn on_the_hosted_runner_the_base_phase_is_stopped_at_its_budget() {
    let fx = fixture(Some(REGISTRY));
    let decl = decl();
    assert_eq!(FlakyPolicy::resolve(None).hosted_base_budget_minutes, 10);
    let failed = failed(&fx, &[INVOICE, LEDGER]);
    let clock = FakeClock::manual();
    let stops = Rc::new(RefCell::new(Vec::new()));
    let (classified, asked) = classify_on(
        &fx,
        (true, false, false),
        true,
        &clock,
        &decl,
        &failed,
        &CancelToken::default(),
        timed_reruns(clock.clone(), stops.clone()),
    );
    let outcome = written(classified);
    // 30 minutes of tip reruns do not count; the first base rerun ends at 6 minutes, the second
    // is stopped at 10 while it runs, and no other starts.
    assert_eq!(base_asked(&asked).len(), 2);
    let stops = stops.borrow();
    assert!(!stops[0].is_cancelled());
    assert!(stops[1].is_cancelled(), "the running base rerun is stopped");
    let why = budget_reached(10);
    assert_eq!(why, "base reruns stopped at the 10 minute budget");
    assert_eq!(*verdict_of(&outcome, INVOICE), unclassified(&why));
    assert_eq!(*verdict_of(&outcome, LEDGER), unclassified(&why));
    assert_eq!(status(&fx, &decl), RowStatus::Failing);
}

#[test]
fn off_the_hosted_runner_no_budget_bounds_the_base_phase() {
    let fx = fixture(Some(REGISTRY));
    let decl = decl();
    let failed = failed(&fx, &[INVOICE, LEDGER]);
    let clock = FakeClock::manual();
    let stops = Rc::new(RefCell::new(Vec::new()));
    let (classified, asked) = classify_on(
        &fx,
        (true, false, false),
        false,
        &clock,
        &decl,
        &failed,
        &CancelToken::default(),
        timed_reruns(clock.clone(), stops.clone()),
    );
    let outcome = written(classified);
    // 36 fake minutes of base reruns, all run to their end.
    assert_eq!(base_asked(&asked).len(), 6);
    assert!(stops.borrow().iter().all(|stop| !stop.is_cancelled()));
    assert!(matches!(
        verdict_of(&outcome, INVOICE),
        TestVerdict::FirstTime { .. }
    ));
    assert!(matches!(
        verdict_of(&outcome, LEDGER),
        TestVerdict::FirstTime { .. }
    ));
    assert!(matches!(status(&fx, &decl), RowStatus::Satisfied { .. }));
}

#[test]
fn with_no_base_branch_every_unregistered_test_is_unclassified() {
    let fx = fixture(Some(REGISTRY));
    let decl = decl();
    let failed = failed(&fx, &[INVOICE, RETRY, LEDGER]);
    // The engine writes no base record when the merge base cannot be found.
    let (classified, asked) = classify(
        &fx,
        true,
        &decl,
        &failed,
        &CancelToken::default(),
        |params| {
            if is_base(params) { None } else { pass() }
        },
    );
    let outcome = written(classified);
    assert_eq!(
        base_asked(&asked).len(),
        1,
        "no other test tries the base again"
    );
    assert_eq!(
        *verdict_of(&outcome, INVOICE),
        unclassified(BASE_UNAVAILABLE)
    );
    assert_eq!(
        *verdict_of(&outcome, LEDGER),
        unclassified(BASE_UNAVAILABLE)
    );
    assert!(matches!(
        verdict_of(&outcome, RETRY),
        TestVerdict::Known { .. }
    ));
    assert_eq!(status(&fx, &decl), RowStatus::Failing);
}

#[test]
fn a_base_tree_that_cannot_be_built_never_passes() {
    let fx = fixture(Some(REGISTRY));
    let decl = decl();
    let failed = failed(&fx, &[INVOICE]);
    let base_runs = Cell::new(0);
    // The first base rerun passes, the second could not build its tree.
    let (classified, asked) = classify(
        &fx,
        true,
        &decl,
        &failed,
        &CancelToken::default(),
        |params| {
            if !is_base(params) {
                return pass();
            }
            base_runs.set(base_runs.get() + 1);
            if base_runs.get() == 1 {
                base_pass()
            } else {
                None
            }
        },
    );
    let outcome = written(classified);
    assert_eq!(base_asked(&asked).len(), 2);
    assert_eq!(
        *verdict_of(&outcome, INVOICE),
        unclassified(BASE_UNAVAILABLE)
    );
    assert!(!outcome.clears(&failed.failing));
    assert_eq!(status(&fx, &decl), RowStatus::Failing);
}

#[test]
fn a_base_rerun_on_another_base_tree_or_not_a_base_record_never_passes() {
    // The second base rerun lands on another base tree.
    let fx = fixture(Some(REGISTRY));
    let decl = decl();
    let failed = failed(&fx, &[INVOICE]);
    let base_runs = Cell::new(0);
    let (classified, asked) = classify(
        &fx,
        true,
        &decl,
        &failed,
        &CancelToken::default(),
        |params| {
            if !is_base(params) {
                return pass();
            }
            base_runs.set(base_runs.get() + 1);
            Some(Answer {
                tree_key: format!("base-tree-{}", base_runs.get().min(2)),
                ..pass().unwrap()
            })
        },
    );
    let outcome = written(classified);
    assert_eq!(base_asked(&asked).len(), 2);
    assert_eq!(
        *verdict_of(&outcome, INVOICE),
        unclassified("base rerun was inconclusive")
    );
    assert_eq!(status(&fx, &decl), RowStatus::Failing);

    // The base rerun's record is a tip record.
    let fx = fixture(Some(REGISTRY));
    let failed = self::failed(&fx, &[INVOICE]);
    let (classified, _) = classify(
        &fx,
        true,
        &decl,
        &failed,
        &CancelToken::default(),
        |params| {
            if is_base(params) {
                Some(Answer {
                    tree: Some(TreeKind::Tip),
                    ..base_pass().unwrap()
                })
            } else {
                pass()
            }
        },
    );
    let outcome = written(classified);
    assert_eq!(
        *verdict_of(&outcome, INVOICE),
        unclassified("base rerun was inconclusive")
    );
    assert_eq!(status(&fx, &decl), RowStatus::Failing);
}

#[test]
fn a_stop_during_a_base_rerun_stops_it_and_writes_no_outcome() {
    let fx = fixture(Some(REGISTRY));
    let decl = decl();
    let failed = failed(&fx, &[INVOICE]);
    let stop = CancelToken::default();
    let stops = RefCell::new(Vec::new());
    let (classified, asked) = classify_on(
        &fx,
        (true, false, false),
        false,
        &FakeClock::manual(),
        &decl,
        &failed,
        &stop,
        |params, part| {
            let base = is_base(params);
            if base {
                stops.borrow_mut().push(part.clone());
            }
            let (stop, part) = (stop.clone(), part.clone());
            async move {
                if !base {
                    return pass();
                }
                // Cancelled while the base rerun runs: the rerun sees its own stop and ends, so
                // the engine lets go of its trees and leases.
                stop.cancel();
                yield_once().await;
                assert!(part.is_cancelled());
                cancelled()
            }
        },
    );
    assert_eq!(classified, Classified::Stopped);
    assert_eq!(base_asked(&asked).len(), 1);
    assert!(stops.borrow()[0].is_cancelled());
    assert_eq!(stored_failed(&fx).flaky, None);
}

/// The params of a run of shard `shard`.
fn shard_params(shard: &str) -> Params {
    Params {
        items: vec![shard.to_string()],
        repeat_index: None,
        tree: None,
        at: None,
        flaky_rerun: false,
    }
}

/// [`failed`], but a run of shard `shard`, as stored in the fixture.
fn failed_shard(fx: &Fixture, shard: &str, failing: &[&str]) -> EvidenceRecord {
    failed_with(fx, Some(shard_params(shard)), failing)
}

#[test]
fn rerun_params_keep_a_parents_items_and_always_mark_the_rerun() {
    let whole = rerun_params(None, RETRY, 2, TreeKind::Tip, None);
    assert_eq!(
        whole,
        Params {
            items: vec![RETRY.to_string()],
            repeat_index: Some(2),
            tree: Some(TreeKind::Tip),
            at: None,
            flaky_rerun: true,
        }
    );
    let parent = Params {
        repeat_index: Some(4),
        ..shard_params("7")
    };
    let shard = rerun_params(
        Some(&parent),
        RETRY,
        1,
        TreeKind::Base,
        Some(BASE_COMMIT.to_string()),
    );
    assert_eq!(
        shard,
        Params {
            items: vec!["7".to_string()],
            repeat_index: Some(1),
            tree: Some(TreeKind::Base),
            at: Some(BASE_COMMIT.to_string()),
            flaky_rerun: true,
        }
    );
}

#[test]
fn a_registered_test_is_known_under_every_shard_and_its_reruns_carry_the_shard() {
    for shard in ["1", "7"] {
        let fx = fixture(Some(REGISTRY));
        let failed = failed_shard(&fx, shard, &[RETRY]);
        let (classified, asked) = classify_parameterized(&fx, true, &decl(), &failed, |_| pass());
        let outcome = written(classified);
        assert_eq!(
            *verdict_of(&outcome, RETRY),
            TestVerdict::Known {
                reruns: vec!["rerun-1".into(), "rerun-2".into(), "rerun-3".into()]
            },
            "shard {shard}"
        );
        assert_eq!(
            outcome.tests[0].signature,
            Registry::signature(&FlakeId::new(CHECK, RETRY), Platform::default())
        );
        let expected: Vec<Params> = (1..=3)
            .map(|n| Params {
                repeat_index: Some(n),
                tree: Some(TreeKind::Tip),
                flaky_rerun: true,
                ..shard_params(shard)
            })
            .collect();
        let seen: Vec<Params> = asked.into_iter().map(|(params, _)| params).collect();
        assert_eq!(seen, expected, "shard {shard}");
        let stored = stored_failed(&fx);
        assert_eq!(stored.verdict, Verdict::Fail, "the verdict stays a fail");
        assert!(stored.flaky.as_ref().unwrap().clears(&stored.failing));
    }
}

#[test]
fn a_rerun_record_of_a_shard_is_matched_and_never_classified_itself() {
    let fx = fixture(Some(REGISTRY));
    let failed = failed_shard(&fx, "3", &[RETRY]);
    // Each rerun's record carries the params it was asked with, so it is judged.
    let (classified, _) = classify_parameterized(&fx, true, &decl(), &failed, |_| pass());
    assert!(matches!(
        verdict_of(&written(classified), RETRY),
        TestVerdict::Known { .. }
    ));
    let rerun = records(&fx)
        .into_iter()
        .find(|record| record.id == "rerun-1")
        .unwrap();
    assert!(rerun.variant.params.as_ref().unwrap().flaky_rerun);
    // A failing rerun record is never classified again, even with the setting on.
    let failing_rerun = EvidenceRecord {
        verdict: Verdict::Fail,
        failing: vec![RETRY.to_string()],
        ..rerun
    };
    let (classified, asked) =
        classify_parameterized(&fx, true, &decl(), &failing_rerun, |_| pass());
    assert_eq!(classified, Classified::NotApplicable);
    assert!(asked.is_empty());
}

#[test]
fn an_unregistered_failure_in_a_shard_stays_failing() {
    let fx = fixture(Some(REGISTRY));
    let failed = failed_shard(&fx, "1", &[RETRY, INVOICE]);
    let (classified, asked) = classify_parameterized(&fx, true, &decl(), &failed, |_| pass());
    let outcome = written(classified);
    assert!(matches!(
        verdict_of(&outcome, RETRY),
        TestVerdict::Known { .. }
    ));
    assert_eq!(
        *verdict_of(&outcome, INVOICE),
        TestVerdict::NotAccepted {
            why: NOT_REGISTERED.to_string()
        }
    );
    // Only the registered test's three tip reruns ran; none at the base.
    assert_eq!(asked.len(), 3);
    assert!(base_asked(&asked).is_empty());
    let stored = stored_failed(&fx);
    assert_eq!(stored.verdict, Verdict::Fail);
    assert!(!stored.flaky.as_ref().unwrap().clears(&stored.failing));
    assert!(stored.flaky.as_ref().unwrap().blocks_accepting());
}

#[test]
fn with_the_parameterized_setting_off_a_shard_is_not_classified() {
    let fx = fixture(Some(REGISTRY));
    let failed = failed_shard(&fx, "1", &[RETRY]);
    let (classified, asked) = classify_parameterized(&fx, false, &decl(), &failed, |_| pass());
    assert_eq!(classified, Classified::NotApplicable);
    assert!(asked.is_empty());
    assert_eq!(stored_failed(&fx), failed);
}

// `task_checks.flaky_slices`: a slice's tests not in the registry are rerun alone.

/// The params of the `n`th rerun of `key` alone on `tree`, at `at`.
fn alone(key: &str, n: u32, tree: TreeKind, at: Option<&str>) -> Params {
    Params {
        items: vec![key.to_string()],
        repeat_index: Some(n),
        tree: Some(tree),
        at: at.map(str::to_string),
        flaky_rerun: true,
    }
}

/// The params of a slice whose items are the test keys `keys`.
fn keys_params(keys: &[&str]) -> Params {
    Params {
        items: keys.iter().map(|key| key.to_string()).collect(),
        ..shard_params("")
    }
}

/// [`failed`], but a run of the slice whose items are the test keys `keys`, as stored in the
/// fixture: the slice's items name its tests, so a pass of a rerun of one alone counts.
fn failed_keys(fx: &Fixture, keys: &[&str], failing: &[&str]) -> EvidenceRecord {
    failed_with(fx, Some(keys_params(keys)), failing)
}

/// The checks node's output for the stored failed record, as its only check's result.
fn node_output(fx: &Fixture) -> serde_json::Value {
    let result = crate::engine::CheckResult {
        check: CHECK.to_string(),
        verdict: Verdict::Fail,
        record_id: Some(FAILED_ID.to_string()),
    };
    crate::workflow_node::node_result(&[result], &records(fx), &[decl()])
}

#[test]
fn with_slices_on_a_new_flake_in_a_slice_passing_its_reruns_alone_clears_the_slice_with_the_note() {
    let fx = fixture(Some(REGISTRY));
    // The slice's items name the test, so a pass of its rerun alone speaks for it.
    let failed = failed_keys(&fx, &[INVOICE, LEDGER], &[INVOICE]);
    let (classified, asked) = classify_slices(&fx, true, &decl(), &failed, |params| {
        if is_base(params) { base_pass() } else { pass() }
    });
    let outcome = written(classified);
    assert_eq!(
        *verdict_of(&outcome, INVOICE),
        TestVerdict::FirstTime {
            tip: vec!["rerun-1".into(), "rerun-2".into(), "rerun-3".into()],
            base: vec!["rerun-4".into(), "rerun-5".into(), "rerun-6".into()],
        }
    );
    // Each rerun ran the test alone, as a whole run's would: three at the tip, three at the base.
    let seen: Vec<Params> = asked.into_iter().map(|(params, _)| params).collect();
    let expected: Vec<Params> = (1..=3)
        .map(|n| alone(INVOICE, n, TreeKind::Tip, None))
        .chain([
            alone(INVOICE, 1, TreeKind::Base, None),
            alone(INVOICE, 2, TreeKind::Base, Some(BASE_COMMIT)),
            alone(INVOICE, 3, TreeKind::Base, Some(BASE_COMMIT)),
        ])
        .collect();
    assert_eq!(seen, expected);
    let stored = stored_failed(&fx);
    assert_eq!(
        stored.verdict,
        Verdict::Fail,
        "the record's verdict stays a fail"
    );
    let cleared = crate::workflow_node::cleared_verdict(&stored).expect("the slice is cleared");
    assert_eq!(cleared.note, "pass, 1 flaky (first-time flake, filed)");
    let line = "tests: billing::invoice (billing::invoice, billing::ledger)";
    assert_eq!(cleared.tests, [line]);
    let output = node_output(&fx);
    assert_eq!(output["verdict"], "pass", "{output}");
    assert_eq!(
        output["summary"], "1 of 1 checks passed; tests: pass, 1 flaky (first-time flake, filed)",
        "{output}"
    );
    assert_eq!(output["cleared"], serde_json::json!([line]), "{output}");
}

#[test]
fn with_slices_on_a_pass_alone_of_a_key_the_slice_does_not_name_fails_the_slice() {
    // A check whose items are shard names: `items: [key]` may run no test at all and exit 0, at
    // the tip and at the base. Nothing in the record shows the key ran, so the pass is no
    // evidence: the test is unclassified, nothing is filed and the slice keeps failing.
    let fx = fixture(Some(REGISTRY));
    let failed = failed_shard(&fx, "3", &[INVOICE]);
    let (classified, asked) = classify_slices(&fx, true, &decl(), &failed, |params| {
        if is_base(params) { base_pass() } else { pass() }
    });
    let outcome = written(classified);
    assert_eq!(
        *verdict_of(&outcome, INVOICE),
        unclassified("tip rerun was inconclusive")
    );
    assert_eq!(asked.len(), 1, "an inconclusive test is not rerun further");
    assert_eq!(asked[0].0, alone(INVOICE, 1, TreeKind::Tip, None));
    assert!(base_asked(&asked).is_empty());
    let stored = stored_failed(&fx);
    assert!(stored.flaky.as_ref().unwrap().blocks_accepting());
    assert_eq!(crate::workflow_node::cleared_verdict(&stored), None);
    let output = node_output(&fx);
    assert_eq!(output["verdict"], "fail", "{output}");
    assert!(output.get("cleared").is_none(), "{output}");
}

#[test]
fn with_slices_on_a_new_flake_failing_its_rerun_alone_fails_the_slice() {
    let fx = fixture(Some(REGISTRY));
    let failed = failed_shard(&fx, "3", &[INVOICE]);
    let (classified, asked) = classify_slices(&fx, true, &decl(), &failed, |params| {
        if is_base(params) {
            base_pass()
        } else {
            fail(INVOICE)
        }
    });
    let outcome = written(classified);
    // A pass alone of a key the slice does not name proves nothing, at the base too.
    assert_eq!(
        *verdict_of(&outcome, INVOICE),
        unclassified("failed at the tip, base rerun was inconclusive")
    );
    assert_eq!(asked.len(), 2, "a failing rerun decides the tip");
    assert_eq!(asked[0].0, alone(INVOICE, 1, TreeKind::Tip, None));
    let stored = stored_failed(&fx);
    assert!(stored.flaky.as_ref().unwrap().blocks_accepting());
    assert_eq!(crate::workflow_node::cleared_verdict(&stored), None);
    let output = node_output(&fx);
    assert_eq!(output["verdict"], "fail", "{output}");
    assert!(output.get("cleared").is_none(), "{output}");
}

#[test]
fn with_slices_on_a_registered_test_keeps_its_whole_slice_reruns() {
    let fx = fixture(Some(REGISTRY));
    let failed = failed_keys(&fx, &[RETRY, INVOICE], &[RETRY, INVOICE]);
    let (classified, asked) = classify_slices(&fx, true, &decl(), &failed, |params| {
        if is_base(params) { base_pass() } else { pass() }
    });
    let outcome = written(classified);
    assert_eq!(
        *verdict_of(&outcome, RETRY),
        TestVerdict::Known {
            reruns: vec!["rerun-1".into(), "rerun-2".into(), "rerun-3".into()]
        }
    );
    assert!(matches!(
        verdict_of(&outcome, INVOICE),
        TestVerdict::FirstTime { .. }
    ));
    let seen: Vec<Params> = asked.into_iter().map(|(params, _)| params).collect();
    // The registered test reruns the whole slice, as with the setting off; the new one alone.
    let whole: Vec<Params> = (1..=3)
        .map(|n| Params {
            repeat_index: Some(n),
            tree: Some(TreeKind::Tip),
            flaky_rerun: true,
            ..keys_params(&[RETRY, INVOICE])
        })
        .collect();
    assert_eq!(seen[..3], whole[..]);
    assert!(
        seen[3..]
            .iter()
            .all(|params| params.items == [INVOICE.to_string()]),
        "{seen:?}"
    );
    assert_eq!(seen.len(), 9);
    let cleared = crate::workflow_node::cleared_verdict(&stored_failed(&fx)).expect("cleared");
    assert_eq!(
        cleared.note,
        "pass, 2 flaky (1 rerun and passed, 1 first-time flake, filed)"
    );
    assert_eq!(
        cleared.tests,
        [
            "tests: billing::retry (billing::retry, billing::invoice)",
            "tests: billing::invoice (billing::retry, billing::invoice)"
        ]
    );
}

#[test]
fn with_slices_off_a_new_flake_in_a_slice_is_not_registered_and_not_rerun() {
    let fx = fixture(Some(REGISTRY));
    let failed = failed_shard(&fx, "3", &[INVOICE]);
    let (classified, asked) = classify_slices(&fx, false, &decl(), &failed, |params| {
        if is_base(params) { base_pass() } else { pass() }
    });
    let outcome = written(classified);
    assert_eq!(
        *verdict_of(&outcome, INVOICE),
        TestVerdict::NotAccepted {
            why: NOT_REGISTERED.to_string()
        }
    );
    assert!(asked.is_empty(), "{asked:?}");
    assert_eq!(
        crate::workflow_node::cleared_verdict(&stored_failed(&fx)),
        None
    );
    assert_eq!(node_output(&fx)["verdict"], "fail");
}

#[test]
fn with_slices_on_an_inconclusive_rerun_alone_leaves_the_test_unclassified_and_fails_the_slice() {
    // A check whose items are not test keys: it gives no verdict for the key, writes no record,
    // or fails tests of its own that are not the key. None of those is a pass.
    let answers: [fn() -> Option<Answer>; 3] = [
        || {
            Some(Answer {
                verdict: Verdict::NoVerdict(NoVerdictReason::TimeBudgetReached),
                failing: Vec::new(),
                tree_key: TREE.to_string(),
                summary: Some("PASS".to_string()),
                tree: None,
            })
        },
        || None,
        || fail("shard::setup"),
    ];
    for (n, answer) in answers.iter().enumerate() {
        let fx = fixture(Some(REGISTRY));
        let failed = failed_shard(&fx, "3", &[INVOICE]);
        let (classified, asked) = classify_slices(&fx, true, &decl(), &failed, |_| answer());
        let outcome = written(classified);
        assert_eq!(
            *verdict_of(&outcome, INVOICE),
            unclassified("tip rerun was inconclusive"),
            "answer {n}"
        );
        assert_eq!(
            asked.len(),
            1,
            "answer {n}: an inconclusive test is not rerun further"
        );
        assert!(base_asked(&asked).is_empty(), "answer {n}");
        assert_eq!(
            crate::workflow_node::cleared_verdict(&stored_failed(&fx)),
            None,
            "answer {n}"
        );
        assert_eq!(node_output(&fx)["verdict"], "fail", "answer {n}");
    }
}

#[test]
fn with_slices_on_the_first_time_cap_counts_per_slice_record() {
    assert_eq!(FlakyPolicy::resolve(None).first_time_cap, 2);
    // Two slices of one run, each failing two new tests: four in all, but two per record, so
    // each slice's are within the cap and accepted.
    for (shard, failing) in [("1", [INVOICE, LEDGER]), ("2", [TAX, "billing::fees"])] {
        let fx = fixture(Some(REGISTRY));
        let failed = failed_keys(&fx, &failing, &failing);
        let (classified, asked) = classify_slices(&fx, true, &decl(), &failed, |params| {
            if is_base(params) { base_pass() } else { pass() }
        });
        let outcome = written(classified);
        for key in failing {
            assert!(
                matches!(verdict_of(&outcome, key), TestVerdict::FirstTime { .. }),
                "shard {shard}: {key}"
            );
        }
        assert_eq!(base_asked(&asked).len(), 6, "shard {shard}");
        assert!(crate::workflow_node::cleared_verdict(&stored_failed(&fx)).is_some());
    }
    // A slice failing three new tests is past the cap: no base rerun, none accepted.
    let fx = fixture(Some(REGISTRY));
    let failed = failed_keys(&fx, &[INVOICE, LEDGER, TAX], &[INVOICE, LEDGER, TAX]);
    let (classified, asked) = classify_slices(&fx, true, &decl(), &failed, |params| {
        if is_base(params) { base_pass() } else { pass() }
    });
    let outcome = written(classified);
    assert!(base_asked(&asked).is_empty());
    assert_eq!(asked.len(), 9, "each still gets its tip reruns");
    for key in [INVOICE, LEDGER, TAX] {
        assert_eq!(*verdict_of(&outcome, key), not_accepted(3, 2));
    }
    assert_eq!(node_output(&fx)["verdict"], "fail");
}

// A slice's time limit (`rerun_by`): its new tests are rerun only when their reruns fit.

const MINUTE: Duration = Duration::from_secs(60);

/// [`failed_keys`], stored as having run for `lasted`.
fn failed_lasting(
    fx: &Fixture,
    keys: &[&str],
    failing: &[&str],
    lasted: Duration,
) -> EvidenceRecord {
    let mut failed = failed_keys(fx, keys, failing);
    failed.duration_ms = Some(u64::try_from(lasted.as_millis()).unwrap());
    fx.writer.transact(|tx| store_record(tx, &failed)).unwrap();
    failed
}

/// [`classify_slices`] with `task_checks.flaky_slices` on, on `clock`, with the run's limit
/// `rerun_by`; every rerun passes at once.
fn classify_limited(
    fx: &Fixture,
    clock: &FakeClock,
    rerun_by: Option<Instant>,
    failed: &EvidenceRecord,
) -> (Classified, Vec<(Params, StartedBy)>) {
    classify_by(
        fx,
        (true, true, true),
        false,
        clock,
        rerun_by,
        &decl(),
        failed,
        &CancelToken::default(),
        |params, _| std::future::ready(if is_base(params) { base_pass() } else { pass() }),
    )
}

#[test]
fn with_slices_on_a_new_flake_is_rerun_when_its_reruns_fit_before_the_limit() {
    let fx = fixture(Some(REGISTRY));
    let clock = FakeClock::manual();
    // Six reruns of a minute each and the two minute grace: eight minutes, within nine.
    let failed = failed_lasting(&fx, &[INVOICE, LEDGER], &[INVOICE], MINUTE);
    let rerun_by = Some(clock.now() + 9 * MINUTE);
    let (classified, asked) = classify_limited(&fx, &clock, rerun_by, &failed);
    let outcome = written(classified);
    assert!(matches!(
        verdict_of(&outcome, INVOICE),
        TestVerdict::FirstTime { .. }
    ));
    assert_eq!(asked.len(), 6);
    assert!(crate::workflow_node::cleared_verdict(&stored_failed(&fx)).is_some());
}

#[test]
fn with_slices_on_near_the_limit_no_new_flake_is_rerun_and_the_slice_fails() {
    let fx = fixture(Some(REGISTRY));
    let clock = FakeClock::manual();
    // Eight minutes needed, seven left.
    let failed = failed_lasting(&fx, &[RETRY, INVOICE], &[RETRY, INVOICE], MINUTE);
    let rerun_by = Some(clock.now() + 7 * MINUTE);
    let (classified, asked) = classify_limited(&fx, &clock, rerun_by, &failed);
    let outcome = written(classified);
    assert_eq!(
        NEAR_LIMIT,
        "the slice's time limit is near; the rerun was skipped"
    );
    assert_eq!(
        *verdict_of(&outcome, INVOICE),
        TestVerdict::NotAccepted {
            why: NEAR_LIMIT.to_string()
        }
    );
    // The registered test keeps its own rules: its whole-slice reruns still run.
    assert_eq!(
        *verdict_of(&outcome, RETRY),
        TestVerdict::Known {
            reruns: vec!["rerun-1".into(), "rerun-2".into(), "rerun-3".into()]
        }
    );
    assert_eq!(asked.len(), 3, "{asked:?}");
    assert!(
        asked
            .iter()
            .all(|(params, _)| params.items == [RETRY.to_string(), INVOICE.to_string()]),
        "{asked:?}"
    );
    let stored = stored_failed(&fx);
    assert!(stored.flaky.as_ref().unwrap().blocks_accepting());
    assert_eq!(crate::workflow_node::cleared_verdict(&stored), None);
    assert_eq!(node_output(&fx)["verdict"], "fail");
}

#[test]
fn with_slices_on_and_no_limit_a_new_flake_is_always_rerun() {
    let fx = fixture(Some(REGISTRY));
    let clock = FakeClock::manual();
    // However long the slice ran, with no limit the reruns run.
    let failed = failed_lasting(&fx, &[INVOICE, LEDGER], &[INVOICE], 600 * MINUTE);
    let (classified, asked) = classify_limited(&fx, &clock, None, &failed);
    let outcome = written(classified);
    assert!(matches!(
        verdict_of(&outcome, INVOICE),
        TestVerdict::FirstTime { .. }
    ));
    assert_eq!(asked.len(), 6);
}

#[test]
fn with_slices_on_the_rerun_estimate_uses_the_failed_records_duration() {
    // The same clock and limit: a minute a rerun fits (eight minutes), two do not (fourteen).
    for (lasted, reruns) in [(MINUTE, 6), (2 * MINUTE, 0)] {
        let fx = fixture(Some(REGISTRY));
        let clock = FakeClock::manual();
        let failed = failed_lasting(&fx, &[INVOICE, LEDGER], &[INVOICE], lasted);
        let rerun_by = Some(clock.now() + 9 * MINUTE);
        let (classified, asked) = classify_limited(&fx, &clock, rerun_by, &failed);
        let outcome = written(classified);
        assert_eq!(asked.len(), reruns, "{lasted:?}");
        if reruns == 0 {
            assert_eq!(
                *verdict_of(&outcome, INVOICE),
                TestVerdict::NotAccepted {
                    why: NEAR_LIMIT.to_string()
                }
            );
        } else {
            assert!(matches!(
                verdict_of(&outcome, INVOICE),
                TestVerdict::FirstTime { .. }
            ));
        }
    }
}

#[test]
fn with_slices_on_a_long_slice_charges_each_rerun_of_one_test_a_capped_allowance() {
    let fx = fixture(Some(REGISTRY));
    let clock = FakeClock::manual();
    // Six reruns of one test, two minutes each, and the two minute grace: fourteen minutes,
    // within twenty, though the slice lasted fifteen minutes.
    let failed = failed_lasting(&fx, &[INVOICE, LEDGER], &[INVOICE], 15 * MINUTE);
    let rerun_by = Some(clock.now() + 20 * MINUTE);
    let (classified, asked) = classify_limited(&fx, &clock, rerun_by, &failed);
    let outcome = written(classified);
    assert_eq!(asked.len(), 6, "{asked:?}");
    assert!(matches!(
        verdict_of(&outcome, INVOICE),
        TestVerdict::FirstTime { .. }
    ));
}

#[test]
fn with_slices_on_a_long_slice_whose_capped_reruns_do_not_fit_is_still_skipped() {
    let fx = fixture(Some(REGISTRY));
    let clock = FakeClock::manual();
    // Fourteen minutes needed, thirteen left.
    let failed = failed_lasting(&fx, &[INVOICE, LEDGER], &[INVOICE], 15 * MINUTE);
    let rerun_by = Some(clock.now() + 13 * MINUTE);
    let (classified, asked) = classify_limited(&fx, &clock, rerun_by, &failed);
    let outcome = written(classified);
    assert!(asked.is_empty(), "{asked:?}");
    assert_eq!(
        *verdict_of(&outcome, INVOICE),
        TestVerdict::NotAccepted {
            why: NEAR_LIMIT.to_string()
        }
    );
}

#[test]
fn with_slices_on_a_clock_passing_the_limit_mid_phase_still_stops_at_the_budget() {
    // The estimate (eight minutes) fits the twenty left, but the reruns take longer than the
    // record did: the tip reruns end at 15 minutes, the first base rerun at 21, past the limit,
    // and the second is stopped while it runs at the hosted budget's end, 25.
    let fx = fixture(Some(REGISTRY));
    let clock = FakeClock::manual();
    let failed = failed_lasting(&fx, &[INVOICE, LEDGER], &[INVOICE], MINUTE);
    let rerun_by = Some(clock.now() + 20 * MINUTE);
    let stops = Rc::new(RefCell::new(Vec::new()));
    let (classified, asked) = classify_by(
        &fx,
        (true, true, true),
        true,
        &clock,
        rerun_by,
        &decl(),
        &failed,
        &CancelToken::default(),
        timed_reruns(clock.clone(), stops.clone()),
    );
    let outcome = written(classified);
    assert_eq!(asked.len() - base_asked(&asked).len(), 3);
    assert_eq!(base_asked(&asked).len(), 2);
    let stops = stops.borrow();
    assert!(!stops[0].is_cancelled());
    assert!(stops[1].is_cancelled(), "the running base rerun is stopped");
    assert_eq!(
        *verdict_of(&outcome, INVOICE),
        unclassified(&budget_reached(10))
    );
    assert_eq!(node_output(&fx)["verdict"], "fail");
}
