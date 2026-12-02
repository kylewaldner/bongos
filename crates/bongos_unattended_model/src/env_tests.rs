use bongos_workflow_model::{FailureReason, FailureWait, WaitAction};
use chrono::{DateTime, Duration, Utc};

use crate::env::{
    EnvSettings, EnvStep, EnvWaitView, FloorMiss, Observation, action_for, after_cleanup,
    bytes_text, network_probe_due, next,
};

/// A pinned instant; every time is an offset from it.
fn now() -> DateTime<Utc> {
    DateTime::from_timestamp(2_000_000_000, 0).unwrap()
}

fn settings() -> EnvSettings {
    EnvSettings {
        recheck: Duration::seconds(30),
        cleanup_tries: 3,
        network_retry: Duration::minutes(15),
    }
}

fn cleanup(cleanups: u32, can_clean: bool) -> EnvWaitView {
    EnvWaitView {
        action: WaitAction::Cleanup { tries: 3 },
        cleanups,
        can_clean,
    }
}

fn low() -> Observation {
    Observation::BelowFloor(FloorMiss {
        location: "/data/runs".to_string(),
        free: 1000,
        floor: 2_000_000_000,
    })
}

#[test]
fn every_reason_has_its_default_action() {
    let settings = settings();
    for reason in [
        FailureReason::UsageLimit,
        FailureReason::NetworkUnavailable,
        FailureReason::McpServerUnavailable,
        FailureReason::PoolUnavailable,
    ] {
        assert_eq!(
            action_for(reason, None, &settings),
            WaitAction::Wait,
            "{reason}"
        );
    }
    assert_eq!(
        action_for(FailureReason::DiskBelowFloor, None, &settings),
        WaitAction::Cleanup { tries: 3 }
    );
    for reason in [
        FailureReason::MountMissing,
        FailureReason::AgentNotInstalledOrLoggedOut,
        FailureReason::ProgramInterpreterMissing,
        FailureReason::WorktreeUnavailable,
        FailureReason::ProfileVerifyFailed,
        FailureReason::CheckNoVerdict,
    ] {
        assert_eq!(
            action_for(reason, None, &settings),
            WaitAction::Ask,
            "{reason}"
        );
    }
}

#[test]
fn a_declared_reason_uses_its_declaration() {
    let settings = settings();
    let declared = |wait| action_for(FailureReason::ProgramDeclared, wait, &settings);
    assert_eq!(declared(Some(FailureWait::Wait)), WaitAction::Wait);
    assert_eq!(
        declared(Some(FailureWait::Cleanup)),
        WaitAction::Cleanup { tries: 3 }
    );
    assert_eq!(declared(Some(FailureWait::Ask)), WaitAction::Ask);
    assert_eq!(declared(None), WaitAction::Ask);
}

#[test]
fn a_fine_environment_clears_every_wait_an_ask_one_included() {
    for action in [
        WaitAction::Wait,
        WaitAction::Ask,
        WaitAction::Cleanup { tries: 3 },
    ] {
        let wait = EnvWaitView {
            action,
            cleanups: 0,
            can_clean: false,
        };
        assert_eq!(
            next(&wait, &Observation::Fine, &settings(), now()),
            EnvStep::Clear
        );
    }
}

#[test]
fn a_probe_still_failing_keeps_the_wait_and_rechecks_later() {
    let still = Observation::Still("drive fast is not mounted".to_string());
    for action in [WaitAction::Wait, WaitAction::Ask] {
        let wait = EnvWaitView {
            action,
            cleanups: 0,
            can_clean: true,
        };
        assert_eq!(
            next(&wait, &still, &settings(), now()),
            EnvStep::RecheckAt(now() + Duration::seconds(30))
        );
    }
}

#[test]
fn a_disk_below_its_floor_cleans_up_three_times_then_asks() {
    let settings = settings();
    for cleanups in 0..3 {
        assert_eq!(
            next(&cleanup(cleanups, true), &low(), &settings, now()),
            EnvStep::RunCleanup
        );
    }
    // After the third cleanup the free space is read again and still too low: ask.
    assert_eq!(
        after_cleanup(&cleanup(3, true), &low(), &settings, now()),
        EnvStep::Ask(
            "disk below floor on /data/runs: 1000 B free, floor 2 GB; cleanup ran 3 times"
                .to_string()
        )
    );
    // A cleanup that freed enough clears the wait.
    assert_eq!(
        after_cleanup(&cleanup(1, true), &Observation::Fine, &settings, now()),
        EnvStep::Clear
    );
    // After an earlier cleanup the next one waits for the next recheck.
    assert_eq!(
        after_cleanup(&cleanup(1, true), &low(), &settings, now()),
        EnvStep::RecheckAt(now() + Duration::seconds(30))
    );
}

#[test]
fn with_no_cleanup_to_run_the_first_recheck_asks() {
    assert_eq!(
        next(&cleanup(0, false), &low(), &settings(), now()),
        EnvStep::Ask(
            "disk below floor on /data/runs: 1000 B free, floor 2 GB; no cleanup hook to run"
                .to_string()
        )
    );
}

#[test]
fn an_asked_wait_below_its_floor_runs_no_more_cleanups() {
    let wait = EnvWaitView {
        action: WaitAction::Ask,
        cleanups: 3,
        can_clean: true,
    };
    assert_eq!(
        next(&wait, &low(), &settings(), now()),
        EnvStep::RecheckAt(now() + Duration::seconds(30))
    );
}

#[test]
fn the_network_probe_runs_at_most_every_retry_interval() {
    let settings = settings();
    assert!(network_probe_due(None, &settings, now()));
    let last = now();
    assert!(!network_probe_due(
        Some(last),
        &settings,
        now() + Duration::minutes(14)
    ));
    assert!(network_probe_due(
        Some(last),
        &settings,
        now() + Duration::minutes(15)
    ));
}

#[test]
fn byte_counts_read_as_a_person_reads_them() {
    assert_eq!(bytes_text(512), "512 B");
    assert_eq!(bytes_text(3_000), "3 KB");
    assert_eq!(bytes_text(20_000_000), "20 MB");
    assert_eq!(bytes_text(1_500_000_000), "1.5 GB");
    assert_eq!(bytes_text(953_674_316), "953 MB");
}
