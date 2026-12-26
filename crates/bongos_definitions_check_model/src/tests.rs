use super::*;

fn problem(group: Group, file: &str, line: Option<u32>, rule: &str, message: &str) -> CheckProblem {
    CheckProblem {
        file: file.into(),
        line,
        rule: rule.into(),
        message: message.into(),
        group,
    }
}

fn report(problems: Vec<CheckProblem>) -> Report {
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
        .map(|p| (p.group, p.file.as_str(), p.line, p.message.as_str()))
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
    assert!(text.contains("\nf.toml: rule: msg\n"));
    assert!(!text.contains("f.toml:0") && !text.contains("f.toml:1"));
}

#[test]
fn text_and_json_list_the_same_problems() {
    let report = mixed();
    let text = render_text(&report);
    let json: Value = serde_json::from_str(&render_json(&report)).unwrap();
    let array = json["problems"].as_array().unwrap();
    assert_eq!(array.len(), report.problems.len());
    for (value, problem) in array.iter().zip(&report.problems) {
        assert_eq!(value["file"], problem.file.as_str());
        assert_eq!(value["rule"], problem.rule.as_str());
        assert_eq!(value["message"], problem.message.as_str());
        assert_eq!(value["group"], problem.group.name());
        assert_eq!(value["line"], json!(problem.line));
        let line = match problem.line {
            Some(line) => format!(
                "{}:{}: {}: {}",
                problem.file, line, problem.rule, problem.message
            ),
            None => format!("{}: {}: {}", problem.file, problem.rule, problem.message),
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
      "file": "d.toml",
      "line": 4,
      "rule": "r1",
      "message": "m1",
      "group": "definitions"
    },
    {
      "file": "m.toml",
      "line": null,
      "rule": "r2",
      "message": "m2",
      "group": "machine"
    },
    {
      "file": "h.toml",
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
fn split_line_lifts_the_line_prefix() {
    assert_eq!(
        split_line("line 12: bad key"),
        (Some(12), "bad key".to_string())
    );
    assert_eq!(split_line("bad key"), (None, "bad key".to_string()));
    assert_eq!(split_line("line x: bad"), (None, "line x: bad".to_string()));
    assert_eq!(
        split_line("at line 3: bad"),
        (None, "at line 3: bad".to_string())
    );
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
