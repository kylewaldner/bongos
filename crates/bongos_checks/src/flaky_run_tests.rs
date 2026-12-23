//! Tests of the reruns of a failed check against the flaky test registry. Each test builds its
//! own project, pin and state store in a temporary folder; the reruns are answered by a fake
//! that writes the record the engine would, so no check process starts and nothing reads a
//! clock (record stamps are opaque strings).

use std::cell::RefCell;
use std::path::Path;
use std::sync::Arc;

use bongos_checks_model::decl::{CheckDecl, FlakyDecl};
use bongos_checks_model::effective::{Declared, Row, Source};
use bongos_checks_model::evidence::{
    CheckState, Current, EvidenceRecord, Params, RowStatus, Scope, StartedBy, TreeKind, row_status,
};
use bongos_checks_model::flaky::{FlakyOutcome, TestVerdict};
use bongos_checks_model::verdict::{Exit, NoVerdictReason, Verdict};
use bongos_project_repo::{ProjectRepo, StateWriter};
use futures::executor::block_on;
use tempfile::TempDir;

use crate::evidence_store::{scan_records, store_record, task_prefix};
use crate::flaky_run::{BASE_NOT_AVAILABLE, Classified, FailedRow, TREE_CHANGED, classify_failed};
use crate::pin::Pin;
use crate::process::StopHandle;
use crate::test_support::{commit_everything, fixture_project, record};

const TASK: &str = "l1";
const TREE: &str = "tree-1";
const CHECK: &str = "tests";
const RETRY: &str = "billing::retry";
const REFUND: &str = "billing::refund";
const FAILED_ID: &str = "fail-1";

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
    let mut failed = record(TASK, TREE, CHECK, FAILED_ID);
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
}

fn pass() -> Option<Answer> {
    Some(Answer {
        verdict: Verdict::Pass,
        failing: Vec::new(),
        tree_key: TREE.to_string(),
        summary: Some("1 passed".to_string()),
    })
}

fn fail(key: &str) -> Option<Answer> {
    Some(Answer {
        verdict: Verdict::Fail,
        failing: vec![key.to_string()],
        tree_key: TREE.to_string(),
        summary: Some("1 failed".to_string()),
    })
}

/// The key a rerun ran alone.
fn key_of(params: &Params) -> &str {
    params.items[0].as_str()
}

/// Classifies `failed` with `enabled` as `task_checks.flaky_registry`, each rerun answered by
/// `answer` (`None` writes no record). The classification and every rerun asked for, in order.
fn classify(
    fx: &Fixture,
    enabled: bool,
    decl: &CheckDecl,
    failed: &EvidenceRecord,
    stop: &StopHandle,
    mut answer: impl FnMut(&Params) -> Option<Answer>,
) -> (Classified, Vec<(Params, StartedBy)>) {
    let asked = RefCell::new(Vec::new());
    let classified = block_on(classify_failed(
        FailedRow {
            enabled,
            decl,
            pin: &fx.pin,
            writer: &fx.writer,
            record: failed,
            stop,
        },
        |params, started_by| {
            asked
                .borrow_mut()
                .push((params.clone(), started_by.clone()));
            let n = asked.borrow().len();
            let ran = answer(&params).map(|answer| {
                let mut ran = failed.clone();
                ran.id = format!("rerun-{n}");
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
            });
            std::future::ready(ran)
        },
    ));
    (classified, asked.into_inner())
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
    let (classified, asked) = classify(&fx, true, &decl, &failed, &StopHandle::default(), |_| {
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
        &StopHandle::default(),
        |params| {
            if key_of(params) == RETRY {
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
    // A test that failed alone is decided: it is not rerun further.
    let retries = asked
        .iter()
        .filter(|(params, _)| key_of(params) == RETRY)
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
    let (classified, asked) = classify(&fx, true, &decl, &failed, &StopHandle::default(), |_| {
        fail("billing::invoice")
    });
    let outcome = written(classified);
    assert_eq!(
        *verdict_of(&outcome, "billing::invoice"),
        TestVerdict::Regression {
            rerun: "rerun-1".to_string()
        }
    );
    // Decided at its first tip rerun; no base rerun is asked for.
    assert_eq!(asked.len(), 1);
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
    let (classified, _) = classify(&fx, true, &decl, &failed, &StopHandle::default(), |_| {
        pass()
    });
    let outcome = written(classified);
    assert_eq!(
        *verdict_of(&outcome, "billing::invoice"),
        unclassified(BASE_NOT_AVAILABLE)
    );
    assert_eq!(status(&fx, &decl), RowStatus::Failing);
}

#[test]
fn rerun_output_text_claiming_a_pass_is_ignored() {
    let fx = fixture(Some(REGISTRY));
    let decl = decl();
    let failed = failed(&fx, &[RETRY]);
    let (classified, _) = classify(&fx, true, &decl, &failed, &StopHandle::default(), |_| {
        Some(Answer {
            summary: Some("PASS: every test passed".to_string()),
            ..fail(RETRY).unwrap()
        })
    });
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
    let stop = StopHandle::default();
    let mut calls = 0;
    let (classified, asked) = classify(&fx, true, &decl, &failed, &stop, |_| {
        calls += 1;
        if calls == 2 {
            // Cancelled while the second rerun runs.
            stop.stop();
            return Some(Answer {
                verdict: Verdict::NoVerdict(NoVerdictReason::Cancelled),
                failing: Vec::new(),
                tree_key: TREE.to_string(),
                summary: None,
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
        &StopHandle::default(),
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
    let (classified, asked) = classify(&fx, true, &decl, &failed, &StopHandle::default(), |_| {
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
    let (classified, asked) = classify(&fx, false, &decl, &failed, &StopHandle::default(), |_| {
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
            classify(&fx, true, &decl, &failed, &StopHandle::default(), |_| {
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
        &StopHandle::default(),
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
        &StopHandle::default(),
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
        &StopHandle::default(),
        |params| {
            if key_of(params) == RETRY {
                Some(Answer {
                    verdict: Verdict::NoVerdict(NoVerdictReason::TimeBudgetReached),
                    failing: Vec::new(),
                    tree_key: TREE.to_string(),
                    summary: Some("PASS".to_string()),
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

    let (classified, _) = classify(&fx, true, &decl, &failed, &StopHandle::default(), |_| {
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
        &StopHandle::default(),
        |_| pass(),
    );
    assert_eq!(classified, Classified::NotApplicable);
    assert!(asked.is_empty());
    // Nor when the caller still holds the record as it was before its outcome.
    let (classified, _) = classify(&fx, true, &decl, &failed, &StopHandle::default(), |_| {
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
    let (classified, asked) = classify(&fx, true, &decl, &failed, &StopHandle::default(), |_| {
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
