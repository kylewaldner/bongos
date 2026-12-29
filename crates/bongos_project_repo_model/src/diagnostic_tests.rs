use super::*;

fn full(file: &str, line: u32, rule: &str, message: &str) -> Diagnostic {
    let mut d = Diagnostic::new(file, message).at(line);
    d.rule = rule.to_string();
    d
}

#[test]
fn to_problem_with_span_names_the_line() {
    let problem = Diagnostic::new("a/task.toml", "bad key").at(7).to_problem();
    assert_eq!(problem.path, "a/task.toml");
    assert_eq!(problem.reason, format!("line {}: {}", 7, "bad key"));
}

#[test]
fn to_problem_without_span_is_the_bare_message() {
    let problem = Diagnostic::new("", "empty").to_problem();
    assert_eq!(problem.path, "");
    assert_eq!(problem.reason, "empty");
}

#[test]
fn to_problem_never_renders_the_column() {
    let mut d = Diagnostic::new("f", "m").at(3);
    d.span = Some(Span {
        line: 3,
        column: Some(9),
    });
    assert_eq!(d.to_problem().reason, "line 3: m");
}

#[test]
fn builders_set_their_fields() {
    let d = Diagnostic::new("f", "m");
    assert_eq!(d.span, None);
    assert_eq!(d.rule, "");
    assert_eq!(d.severity, Severity::Error);
    assert_eq!(d.machine, None);
    let d = d.at(4).machine_dependent_on("wf");
    assert_eq!(
        d.span,
        Some(Span {
            line: 4,
            column: None
        })
    );
    assert_eq!(d.machine, Some(MachineDependence::Workflow("wf".into())));
}

#[test]
fn differing_only_in_unprinted_fields_dedups() {
    let a = full("f", 1, "r", "m");
    let mut b = a.clone();
    b.severity = Severity::Warning;
    let mut c = a.clone();
    c.span = Some(Span {
        line: 1,
        column: Some(5),
    });
    let d = a.clone().machine_dependent_on("wf");
    let mut items = vec![b, c, d, a.clone()];
    Diagnostic::sort_and_dedup(&mut items);
    assert_eq!(items.len(), 1);
}

#[test]
fn differing_in_printed_fields_does_not_dedup() {
    let base = full("f", 1, "r", "m");
    let mut items = vec![
        base.clone(),
        full("g", 1, "r", "m"),
        full("f", 2, "r", "m"),
        full("f", 1, "s", "m"),
        full("f", 1, "r", "n"),
    ];
    Diagnostic::sort_and_dedup(&mut items);
    assert_eq!(items.len(), 5);
}

#[test]
fn ordering_is_file_then_line_then_rule_then_message() {
    let mut items = vec![
        full("b", 1, "a", "a"),
        full("a", 2, "a", "a"),
        full("a", 1, "b", "a"),
        full("a", 1, "a", "b"),
        full("a", 1, "a", "a"),
    ];
    Diagnostic::sort_and_dedup(&mut items);
    let keys: Vec<_> = items.iter().map(Diagnostic::print_key).collect();
    assert_eq!(
        keys,
        vec![
            ("a", Some(1), "a", "a"),
            ("a", Some(1), "a", "b"),
            ("a", Some(1), "b", "a"),
            ("a", Some(2), "a", "a"),
            ("b", Some(1), "a", "a"),
        ]
    );
}
