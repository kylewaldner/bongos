//! Plain rows for tests of the supervision sections, here and in `bongos_supervision_ui`.

use bongos_supervision_model::alert::{ALERT_SCHEMA, AlertLine};
use bongos_supervision_model::heal::{ActiveHeal, Trigger};
use bongos_supervision_model::router::{AlertRow, AlertState, RoutedTo};
use bongos_supervision_model::snapshot::Timestamp;
use bongos_supervision_model::watchers::{Severity, Target, To};

use crate::sections::{LaneCounts, SectionsInput};
use crate::supervision_rows::SupervisionRows;

/// The injected clock's now.
pub const T0: Timestamp = 1_800_000_000_000;

/// The alert row `seq` of `watcher`, shown to the person.
pub fn alert(seq: u64, watcher: &str, text: &str, state: AlertState) -> (String, AlertRow) {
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

/// A heal of `workflow` running for an hour and a half.
pub fn active(workflow: &str) -> ActiveHeal {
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

/// The sections' input of `rows` at [`T0`], healing on, with some lanes.
pub fn input(rows: SupervisionRows) -> SectionsInput {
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
