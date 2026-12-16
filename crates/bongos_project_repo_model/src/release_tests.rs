use crate::release::{ReleasePin, parse};

fn refused_at(text: &str, line: usize) -> String {
    let error = parse(text).unwrap_err();
    assert_eq!(error.line, line, "{error}");
    assert_eq!(error.file, "project.toml");
    let shown = error.to_string();
    assert!(
        shown.starts_with(&format!("project.toml line {line}: ")),
        "{shown}"
    );
    shown
}

#[test]
fn an_absent_table_or_version_is_no_pin() {
    assert_eq!(parse("").unwrap(), None);
    assert_eq!(parse("name = \"x\"\n").unwrap(), None);
    assert_eq!(parse("[release]\n").unwrap(), None);
    assert_eq!(parse("[release]\nchannel = \"x\"\n").unwrap(), None);
}

#[test]
fn a_three_part_version_parses() {
    let text = "name = \"x\"\n[release]\nversion = \"0.4.7\"\n";
    assert_eq!(parse(text).unwrap(), Some(ReleasePin("0.4.7".to_string())));
    let text = "[release]\nversion = \"10.0.123\"\n";
    assert_eq!(
        parse(text).unwrap(),
        Some(ReleasePin("10.0.123".to_string()))
    );
}

#[test]
fn a_malformed_version_is_refused_naming_its_line() {
    for bad in [
        "v0.4.7",
        "0.4",
        "0.4.7.1",
        "0.4.x",
        "0..1",
        "",
        "1.2.3-beta",
        " 1.2.3",
        "+1.2.3",
    ] {
        refused_at(
            &format!("name = \"x\"\n\n[release]\nversion = \"{bad}\"\n"),
            4,
        );
    }
}

#[test]
fn leading_zeros_are_refused() {
    let shown = refused_at("[release]\nversion = \"0.04.7\"\n", 2);
    assert!(shown.contains("leading zeros"), "{shown}");
    refused_at("[release]\nversion = \"00.4.7\"\n", 2);
    assert!(parse("[release]\nversion = \"0.0.0\"\n").unwrap().is_some());
}

#[test]
fn a_toml_number_is_refused() {
    refused_at("[release]\nversion = 4\n", 2);
    refused_at("[release]\nversion = 0.4\n", 2);
}

#[test]
fn a_bad_version_beside_an_unknown_key_names_the_versions_line() {
    refused_at("[release]\nchannel = \"x\"\nversion = \"v1\"\n", 3);
    refused_at("[release]\nversion = \"v1\"\nchannel = \"x\"\n", 2);
}

#[test]
fn a_toml_syntax_error_names_the_line_it_reports() {
    refused_at("name = \"x\"\n[release\nversion = \"1.2.3\"\n", 2);
}
