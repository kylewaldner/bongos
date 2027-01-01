//! Tests of the group values the engine's wiring holds: two wirings stay apart, and an unset slot
//! is `None`.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use bongos_work::group_landing::LandingChecksRun;
use bongos_work_model::{Extra, ResultKind, TaskResult};
use futures::FutureExt as _;

use crate::builtin_group_guard::StepResults;
use crate::builtin_land_group::{ChecksSource, NoChecks};
use crate::extensions::EngineWiring;

fn source(message: &'static str) -> ChecksSource {
    Arc::new(move |_task| {
        async move {
            if message.is_empty() {
                Ok(Arc::new(NoChecks) as Arc<dyn LandingChecksRun>)
            } else {
                Err(message.to_string())
            }
        }
        .boxed()
    })
}

fn answer(source: &ChecksSource) -> Result<(), String> {
    futures::executor::block_on(source("task".to_string()))
        .and_then(|checks| futures::executor::block_on(checks.run(Path::new("/nonexistent"))))
}

fn results(count: usize) -> StepResults {
    Arc::new(move |_fresh| {
        (0..count)
            .map(|index| {
                (
                    index.to_string(),
                    TaskResult {
                        kind: ResultKind::Branch,
                        url: None,
                        state: None,
                        urls: Vec::new(),
                        extra: Extra::new(),
                    },
                )
            })
            .collect::<BTreeMap<_, _>>()
    })
}

#[test]
fn an_unset_wiring_has_no_checks_source_and_no_step_results() {
    let wiring = EngineWiring::new();

    assert!(wiring.checks_source().is_none());
    assert!(wiring.step_results().is_none());
}

#[test]
fn two_wirings_keep_their_own_checks_sources() {
    let first = EngineWiring::new();
    let second = EngineWiring::new();
    let third = EngineWiring::new();

    first.set_checks_source(source(""));
    second.set_checks_source(source("red"));

    assert_eq!(answer(&first.checks_source().unwrap()), Ok(()));
    assert_eq!(
        answer(&second.checks_source().unwrap()),
        Err("red".to_string())
    );
    assert!(third.checks_source().is_none());
}

#[test]
fn two_wirings_keep_their_own_step_results_readers() {
    let first = EngineWiring::new();
    let second = EngineWiring::new();
    let third = EngineWiring::new();

    first.set_step_results(results(1));
    second.set_step_results(results(2));

    let fresh = bongos_project_repo::Fresh::default();
    assert_eq!((first.step_results().unwrap())(&fresh).len(), 1);
    assert_eq!((second.step_results().unwrap())(&fresh).len(), 2);
    assert!(third.step_results().is_none());
}

#[test]
fn a_later_set_replaces_the_earlier_value() {
    let wiring = EngineWiring::new();
    wiring.set_checks_source(source(""));
    wiring.set_checks_source(source("red"));

    assert_eq!(
        answer(&wiring.checks_source().unwrap()),
        Err("red".to_string())
    );
}
