use crate::release::{ReleaseAddress, ReleasePin, parse, release_address};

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

const RELEASES: &str = "https://example.com/owner/repo/releases";

fn repository() -> ReleaseAddress {
    ReleaseAddress::Repository {
        releases: RELEASES.to_string(),
    }
}

#[test]
fn release_address_a_releases_page_in_any_of_its_forms_addresses_the_repository() {
    for source in [
        RELEASES.to_string(),
        format!("{RELEASES}/"),
        format!("{RELEASES}/latest"),
        format!("{RELEASES}/latest/download"),
        format!("{RELEASES}/latest/download/"),
    ] {
        assert_eq!(release_address(&source, None), Ok(repository()), "{source}");
        assert_eq!(
            release_address(&source, Some("0.4.7")),
            Ok(repository()),
            "{source}"
        );
    }
}

#[test]
fn release_address_a_tag_directory_addresses_only_its_own_pin() {
    let base = format!("{RELEASES}/download/v0.4.7");
    let tagged = ReleaseAddress::Tagged { base: base.clone() };
    assert_eq!(release_address(&base, None), Ok(tagged.clone()));
    assert_eq!(release_address(&base, Some("0.4.7")), Ok(tagged));
    let error = release_address(&base, Some("0.5.0")).unwrap_err();
    assert!(error.contains("release pin 0.5.0"), "{error}");
    assert!(error.contains(&base), "{error}");
}

#[test]
fn release_address_a_plain_directory_serves_the_newest_release_but_cannot_serve_a_pin() {
    let directory = "https://example.com/files/bongos";
    assert_eq!(
        release_address(directory, None),
        Ok(ReleaseAddress::Directory)
    );
    let error = release_address(directory, Some("0.4.7")).unwrap_err();
    assert!(
        error.starts_with("release pin 0.4.7 cannot be downloaded from release_source"),
        "{error}"
    );
    assert!(error.contains(directory), "{error}");
    assert!(
        error.contains("https://<host>/<owner>/<repo>/releases"),
        "{error}"
    );
    // A path that only looks like a releases page is a directory.
    assert!(
        release_address(
            "https://example.com/owner/repo/releases/other",
            Some("0.4.7")
        )
        .is_err()
    );
    assert!(release_address("https://example.com/owner/releases", Some("0.4.7")).is_err());
}
