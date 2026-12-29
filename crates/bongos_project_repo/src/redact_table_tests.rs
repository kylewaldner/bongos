//! The shared pattern cases and property run against the snapshot's secret patterns.

use bongos_redact::cases::Kind;
use bongos_redact::check::{check_patterns, run_table};

use crate::snapshot::Secrets;

fn clean(patterns: &[&str], text: &str) -> String {
    let patterns: Vec<String> = patterns.iter().map(|pattern| pattern.to_string()).collect();
    Secrets::new(&patterns, &[]).unwrap().clean(text)
}

#[test]
fn the_snapshot_secrets_pass_every_patterns_case() {
    run_table(Kind::Patterns, |case| clean(case.patterns, case.text));
    check_patterns(clean);
}
