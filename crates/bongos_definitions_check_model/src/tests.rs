use super::*;

fn problem(
    group: Group,
    file: &str,
    line: Option<u32>,
    rule: &str,
    message: &str,
) -> (Group, Diagnostic) {
    let mut diagnostic = Diagnostic::new(file, message);
    if let Some(line) = line {
        diagnostic = diagnostic.at(line);
    }
    diagnostic.rule = rule.into();
    (group, diagnostic)
}

fn report(problems: Vec<(Group, Diagnostic)>) -> Report {
    Report::new(
        "/repo",
        problems,
        vec!["a".into()],
        vec!["b".into(), "c".into()],
        vec!["x".into()],
    )
}

fn mixed() -> Report {
    report(vec![
        problem(Group::HostedOffline, "h.toml", Some(2), "r3", "m3"),
        problem(Group::Machine, "m.toml", None, "r2", "m2"),
        problem(Group::Definitions, "d.toml", Some(4), "r1", "m1"),
    ])
}

#[test]
fn order_and_dedupe() {
    let report = report(vec![
        problem(Group::Machine, "a", None, "r", "m"),
        problem(Group::Definitions, "b", Some(2), "r", "m"),
        problem(Group::Definitions, "b", Some(2), "r", "m"),
        problem(Group::Definitions, "b", None, "r", "m"),
        problem(Group::Definitions, "a", Some(9), "r", "z"),
        problem(Group::Definitions, "a", Some(9), "r", "y"),
    ]);
    let order: Vec<_> = report
        .problems
        .iter()
        .map(|(group, p)| (*group, p.file.as_str(), shown_line(p), p.message.as_str()))
        .collect();
    assert_eq!(
        order,
        vec![
            (Group::Definitions, "a", Some(9), "y"),
            (Group::Definitions, "a", Some(9), "z"),
            (Group::Definitions, "b", None, "m"),
            (Group::Definitions, "b", Some(2), "m"),
            (Group::Machine, "a", None, "m"),
        ]
    );
}

#[test]
fn unknown_line_prints_without_a_line() {
    let text = render_text(&report(vec![problem(
        Group::Definitions,
        "f.toml",
        None,
        "rule",
        "msg",
    )]));
    assert!(text.contains("\ndefinitions/f.toml: rule: msg\n"));
    assert!(!text.contains("f.toml:0") && !text.contains("f.toml:1"));
}

#[test]
fn text_and_json_list_the_same_problems() {
    let report = mixed();
    let text = render_text(&report);
    let json: Value = serde_json::from_str(&render_json(&report)).unwrap();
    let array = json["problems"].as_array().unwrap();
    assert_eq!(array.len(), report.problems.len());
    for (value, (group, problem)) in array.iter().zip(&report.problems) {
        let file = shown_file(problem);
        assert_eq!(value["file"], file.as_str());
        assert_eq!(value["rule"], problem.rule.as_str());
        assert_eq!(value["message"], problem.message.as_str());
        assert_eq!(value["group"], group.name());
        assert_eq!(value["line"], json!(shown_line(problem)));
        let line = match shown_line(problem) {
            Some(line) => format!("{file}:{line}: {}: {}", problem.rule, problem.message),
            None => format!("{file}: {}: {}", problem.rule, problem.message),
        };
        assert!(text.lines().any(|l| l == line), "{line}");
    }
}

#[test]
fn counts_per_group() {
    let report = report(vec![
        problem(Group::Definitions, "a", None, "r", "1"),
        problem(Group::Definitions, "a", None, "r", "2"),
        problem(Group::Machine, "a", None, "r", "3"),
        problem(Group::HostedOffline, "a", None, "r", "4"),
        problem(Group::HostedOffline, "a", None, "r", "5"),
        problem(Group::HostedOffline, "a", None, "r", "6"),
    ]);
    assert_eq!(report.count(Group::Definitions), 2);
    assert_eq!(report.count(Group::Machine), 1);
    assert_eq!(report.count(Group::HostedOffline), 3);
    assert_eq!(report.exit_class().code(), 1);
    let text = render_text(&report);
    assert_eq!(
        text.lines().last(),
        Some("6 problems (definitions 2, machine 1, hosted offline 3)")
    );
}

#[test]
fn clean_report_says_so() {
    let report = report(Vec::new());
    assert_eq!(report.exit_class(), ExitClass::Clean);
    assert_eq!(ExitClass::CannotRun.code(), 2);
    let text = render_text(&report);
    assert_eq!(text.lines().last(), Some("definitions are clean"));
    assert!(!text.contains("Definitions\n"));
}

#[test]
fn json_document_is_pinned() {
    let expected = r#"{
  "schema": "definitions-check 1",
  "checkout": "/repo",
  "clean": false,
  "problems": [
    {
      "file": "definitions/d.toml",
      "line": 4,
      "rule": "r1",
      "message": "m1",
      "group": "definitions"
    },
    {
      "file": "definitions/m.toml",
      "line": null,
      "rule": "r2",
      "message": "m2",
      "group": "machine"
    },
    {
      "file": "definitions/h.toml",
      "line": 2,
      "rule": "r3",
      "message": "m3",
      "group": "hosted-offline"
    }
  ],
  "counts": {
    "definitions": 1,
    "machine": 1,
    "hosted_offline": 1
  },
  "machine_checks": {
    "ran": [
      "a"
    ],
    "not_run": [
      "b",
      "c"
    ]
  },
  "not_checked": [
    "x"
  ]
}
"#;
    assert_eq!(render_json(&mixed()), expected);
}

#[test]
fn the_not_checked_list_names_every_item_in_order() {
    assert_eq!(
        DEFAULT_NOT_CHECKED,
        [
            "token reach",
            "secrets",
            "repository settings",
            "workflow files on the host",
            "project repository remote",
            "change-relative landing checks",
            "usage-dependent start rules",
            "files outside definitions/",
        ]
    );
}

#[test]
fn two_renders_are_equal() {
    let report = mixed();
    assert_eq!(render_text(&report), render_text(&report));
    assert_eq!(render_json(&report), render_json(&report));
}

#[test]
fn an_empty_report_renders_clean_with_the_same_json() {
    let report = Report::new("/repo", Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let text = render_text(&report);
    assert_eq!(text.lines().last(), Some("definitions are clean"));
    let expected = r#"{
  "schema": "definitions-check 1",
  "checkout": "/repo",
  "clean": true,
  "problems": [],
  "counts": {
    "definitions": 0,
    "machine": 0,
    "hosted_offline": 0
  },
  "machine_checks": {
    "ran": [],
    "not_run": []
  },
  "not_checked": []
}
"#;
    assert_eq!(render_json(&report), expected);
}

#[test]
fn problems_that_differ_only_in_unprinted_fields_print_once() {
    let (group, base) = problem(Group::Definitions, "a.toml", Some(3), "r", "m");
    let mut warning = base.clone();
    warning.severity = Severity::Warning;
    let mut column = base.clone();
    column.span = Some(Span {
        line: 3,
        column: Some(9),
    });
    let machine = base.clone().machine_dependent_on("flow");
    let report = report(vec![
        (group, base.clone()),
        (group, warning),
        (group, column),
        (group, machine),
    ]);
    assert_eq!(report.problems, vec![(group, base)]);
    let text = render_text(&report);
    assert_eq!(
        text.lines()
            .filter(|line| *line == "definitions/a.toml:3: r: m")
            .count(),
        1
    );
    assert_eq!(report.count(Group::Definitions), 1);
}

#[test]
fn the_folder_itself_shows_as_definitions() {
    let (_, folder) = problem(Group::Definitions, "", None, "r", "m");
    assert_eq!(shown_file(&folder), "definitions");
    assert_eq!(problem_line(&folder), "definitions: r: m");
    assert_eq!(definitions_relative("definitions"), "");
    assert_eq!(definitions_relative("definitions/a/b.toml"), "a/b.toml");
    assert_eq!(definitions_relative("other/x"), "other/x");
}

/// A line is a field the producer sets: a message that only looks like it names one prints as
/// it is.
#[test]
fn a_message_naming_a_line_is_not_read_for_one() {
    for message in ["line x: bad", "at line 3: bad", "line 12: bad key"] {
        let (_, found) = problem(Group::Definitions, "a.toml", None, "r", message);
        assert_eq!(shown_line(&found), None);
        assert_eq!(
            problem_line(&found),
            format!("definitions/a.toml: r: {message}")
        );
    }
    let (_, found) = problem(Group::Definitions, "a.toml", Some(12), "r", "bad key");
    assert_eq!(problem_line(&found), "definitions/a.toml:12: r: bad key");
}
