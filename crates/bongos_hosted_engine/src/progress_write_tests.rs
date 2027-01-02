//! The decision of the `github progress` verb on when to write, with a writer of its own (the
//! verb's is process-wide) and without a remote: a write that ends, one that panics and one whose
//! task is dropped.

use std::sync::Arc;

use bongos_hosted::progress::{Outcome, ProgressWriter};
use bongos_lanes_model::{Progress, ProgressLifecycle};

use bongos_lanes::github_host::{SharedWriter, begin_write, run_write};
use bongos_lanes::remote_claims::ProgressWrite;

const INTERVAL: u32 = 30;

fn progress(phase: &str) -> Progress {
    Progress {
        lifecycle: ProgressLifecycle::Running,
        phase: phase.to_string(),
        ..Progress::default()
    }
}

fn writer() -> Arc<SharedWriter> {
    Arc::new(std::sync::Mutex::new(Some(ProgressWriter::new(u64::from(
        INTERVAL,
    )))))
}

fn skipped(writer: &Arc<SharedWriter>, now: u64, current: Option<&Progress>) -> Outcome {
    match begin_write(writer, INTERVAL, now, current) {
        Ok(_) => panic!("a write was started"),
        Err(outcome) => outcome,
    }
}

#[test]
fn a_changed_progress_is_written_once_and_then_it_is_unchanged() {
    let writer = writer();
    let current = progress("running a");
    let flight = begin_write(&writer, INTERVAL, 100, Some(&current)).unwrap();
    // While it is in flight another tick writes nothing.
    assert_eq!(skipped(&writer, 101, Some(&current)), Outcome::InFlight);
    smol::block_on(run_write(flight, async {
        Ok::<_, String>(ProgressWrite::Written)
    }));
    assert_eq!(skipped(&writer, 200, Some(&current)), Outcome::Unchanged);
    // A change inside the interval waits for it.
    let newer = progress("running b");
    assert_eq!(skipped(&writer, 101 + 1, Some(&newer)), Outcome::NotDue);
}

#[test]
fn a_run_that_ended_writes_nothing() {
    let writer = writer();
    assert_eq!(skipped(&writer, 100, None), Outcome::NoRun);
}

#[test]
fn a_write_that_was_skipped_or_failed_is_offered_again() {
    let writer = writer();
    let current = progress("running a");
    for result in [
        Ok(ProgressWrite::BudgetSpent),
        Ok(ProgressWrite::NoClaim),
        Err("lost the swap".to_string()),
    ] {
        let flight = begin_write(&writer, INTERVAL, 100, Some(&current)).unwrap();
        smol::block_on(run_write(flight, async { result }));
    }
    assert!(begin_write(&writer, INTERVAL, 100, Some(&current)).is_ok());
}

#[test]
fn a_write_that_panics_does_not_leave_the_writer_in_flight() {
    let writer = writer();
    let current = progress("running a");
    let flight = begin_write(&writer, INTERVAL, 100, Some(&current)).unwrap();
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        smol::block_on(run_write(flight, async {
            if true {
                panic!("the write panicked");
            }
            Ok::<_, String>(ProgressWrite::Written)
        }));
    }));
    assert!(outcome.is_err());
    // It was not written, so the same progress is offered again, and the writer is free.
    assert!(begin_write(&writer, INTERVAL, 100, Some(&current)).is_ok());
}

#[test]
fn a_write_whose_task_is_dropped_does_not_leave_the_writer_in_flight() {
    let writer = writer();
    let current = progress("running a");
    let flight = begin_write(&writer, INTERVAL, 100, Some(&current)).unwrap();
    drop(run_write(
        flight,
        std::future::pending::<Result<ProgressWrite, String>>(),
    ));
    assert!(begin_write(&writer, INTERVAL, 100, Some(&current)).is_ok());
}
