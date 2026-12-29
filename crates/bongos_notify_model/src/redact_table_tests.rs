//! The shared token-shape cases and property run against a notification's body.

use bongos_redact::cases::Kind;
use bongos_redact::check::{check_heuristics, run_table};

use crate::{Event, Notification, Source, Target};

fn body_of(body: &str) -> String {
    let event = Event {
        source: Source::Runs,
        kind: None,
        title: "t".to_string(),
        body: body.to_string(),
        target: Some(Target::Lanes),
        key: "k".to_string(),
    };
    Notification::from_event(&event, false).body().to_string()
}

#[test]
fn a_notification_body_passes_every_heuristics_case() {
    run_table(Kind::Heuristics, |case| body_of(case.text));
    check_heuristics(body_of);
}
