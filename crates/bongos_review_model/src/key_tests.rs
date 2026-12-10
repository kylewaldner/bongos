use crate::key::{ACCEPTED_FORMS, PrKey, PrRefError, RefName, RefNameError, parse_pr_ref};

fn key(owner: &str, repo: &str, number: u64) -> PrKey {
    parse_pr_ref(&format!("{owner}/{repo}#{number}")).unwrap()
}

#[test]
fn accepts_the_url_forms() {
    let expected = key("acme", "billing", 418);
    for input in [
        "https://github.com/acme/billing/pull/418",
        "https://github.com/acme/billing/pull/418/",
        "https://github.com/acme/billing/pull/418/files",
        "https://github.com/acme/billing/pull/418/commits/abc123",
        "https://github.com/acme/billing/pull/418?w=1",
        "https://github.com/acme/billing/pull/418#discussion_r123",
        "https://github.com/acme/billing/pull/418/files?diff=unified#r1",
        "HTTPS://GitHub.com/acme/billing/pull/418",
        "  https://github.com/acme/billing/pull/418\n",
        "acme/billing#418",
        " acme/billing#418 ",
    ] {
        assert_eq!(parse_pr_ref(input), Ok(expected.clone()), "{input:?}");
    }
}

#[test]
fn keeps_names_and_builds_the_canonical_url() {
    let key = parse_pr_ref("Some-Org/my.repo_x-1#7").unwrap();
    assert_eq!(key.owner(), "Some-Org");
    assert_eq!(key.repo(), "my.repo_x-1");
    assert_eq!(key.number(), 7);
    assert_eq!(key.to_string(), "Some-Org/my.repo_x-1#7");
    assert_eq!(key.url(), "https://github.com/Some-Org/my.repo_x-1/pull/7");
    assert_eq!(parse_pr_ref(&key.url()), Ok(key));
}

#[test]
fn accepts_the_largest_number() {
    let max = u64::MAX;
    assert_eq!(parse_pr_ref(&format!("o/r#{max}")).unwrap().number(), max);
}

#[test]
fn refuses_other_hosts() {
    for input in [
        "https://gitlab.com/acme/billing/pull/418",
        "https://github.com.evil.com/acme/billing/pull/418",
        "https://evil.com/github.com/acme/billing/pull/418",
        "https://www.github.com/acme/billing/pull/418",
        "https://api.github.com/acme/billing/pull/418",
        "https://github.com:443/acme/billing/pull/418",
        "https://user@github.com/acme/billing/pull/418",
        "https://github.com@evil.com/acme/billing/pull/418",
        "http://github.com/acme/billing/pull/418",
        "http://user:pass@github.com/acme/billing/pull/418",
        "ssh://git@github.com/acme/billing/pull/418",
        "file:///acme/billing/pull/418",
    ] {
        assert_eq!(
            parse_pr_ref(input),
            Err(PrRefError::UnsupportedHost),
            "{input:?}"
        );
    }
}

#[test]
fn refuses_bad_owners_and_repos() {
    for input in [
        "../billing#1",
        "acme/..#1",
        "acme/.#1",
        "acme/a..b#1",
        "https://github.com/../billing/pull/1",
        "https://github.com/acme/../pull/1",
        "-acme/billing#1",
        "acme/-billing#1",
        "https://github.com/-acme/billing/pull/1",
        "https://github.com/acme/-billing/pull/1",
        "ac.me/billing#1",
        "ac_me/billing#1",
        "acme/bil;ling#1",
        "acme/bil$ling#1",
        "/billing#1",
        "acme/#1",
        "acme/billing/extra#1",
        "github.com.evil.com/billing#1",
    ] {
        let result = parse_pr_ref(input);
        assert!(
            matches!(
                result,
                Err(PrRefError::InvalidOwner | PrRefError::InvalidRepo)
            ),
            "{input:?} gave {result:?}"
        );
    }
    let long_owner = "a".repeat(40);
    assert_eq!(
        parse_pr_ref(&format!("{long_owner}/r#1")),
        Err(PrRefError::InvalidOwner)
    );
    let long_repo = "r".repeat(101);
    assert_eq!(
        parse_pr_ref(&format!("o/{long_repo}#1")),
        Err(PrRefError::InvalidRepo)
    );
    assert!(parse_pr_ref(&format!("{}/{}#1", "a".repeat(39), "r".repeat(100))).is_ok());
}

#[test]
fn refuses_whitespace_control_and_non_ascii_inside() {
    for input in [
        "acme /billing#1",
        "acme/bil ling#1",
        "acme/billing #1",
        "acme\n/billing#1",
        "acme/bil\nling#1",
        "acme/billing#1\n--upload-pack=x",
        "acme/billing#1 --flag",
        "acme/bil\tling#1",
        "acme/bil\u{0}ling#1",
        "acme/bil\u{7f}ling#1",
        "https://github.com/acme/billing/pull/1/files\nmore",
        "https://github.com/acme/billing/pull/1 x",
        "acmé/billing#1",
        "acme/billing#１",
        "acme/billing\u{200b}#1",
        "https://github.com/acme/billing/pull/1#ünïcode",
    ] {
        assert!(parse_pr_ref(input).is_err(), "{input:?}");
    }
}

#[test]
fn refuses_bad_numbers() {
    for input in [
        "acme/billing#0",
        "acme/billing#00",
        "acme/billing#07",
        "acme/billing#",
        "acme/billing#-1",
        "acme/billing#+1",
        "acme/billing#1.5",
        "acme/billing#1x",
        "acme/billing#1/files",
        "acme/billing#18446744073709551616",
        "acme/billing#99999999999999999999999999999999999999",
        "https://github.com/acme/billing/pull/0",
        "https://github.com/acme/billing/pull/",
        "https://github.com/acme/billing/pull/18446744073709551616",
        "https://github.com/acme/billing/pull/x",
    ] {
        assert_eq!(
            parse_pr_ref(input),
            Err(PrRefError::InvalidNumber),
            "{input:?}"
        );
    }
}

#[test]
fn refuses_malformed_references() {
    for input in [
        "acme/billing",
        "acme#1",
        "418",
        "github.com/acme/billing/pull/418",
        "https://github.com",
        "https://github.com/",
        "https://github.com/acme",
        "https://github.com/acme/billing",
        "https://github.com/acme/billing/issues/418",
        "https://github.com/acme/billing/pulls/418",
        "https://github.com/acme/billing/pull418",
        "https://github.com?acme/billing/pull/418",
        "--upload-pack=touch",
    ] {
        let result = parse_pr_ref(input);
        assert!(
            matches!(
                result,
                Err(PrRefError::Malformed
                    | PrRefError::InvalidOwner
                    | PrRefError::InvalidRepo
                    | PrRefError::InvalidNumber)
            ),
            "{input:?} gave {result:?}"
        );
    }
}

#[test]
fn empty_input_lists_the_accepted_forms() {
    for input in ["", " ", "\n\t  "] {
        let error = parse_pr_ref(input).unwrap_err();
        assert_eq!(error, PrRefError::Empty);
        let message = error.to_string();
        assert!(message.contains(ACCEPTED_FORMS), "{message}");
    }
    assert!(ACCEPTED_FORMS.contains("https://github.com/<owner>/<repo>/pull/<number>"));
    assert!(ACCEPTED_FORMS.contains("<owner>/<repo>#<number>"));
}

#[test]
fn other_host_message_names_github() {
    let message = parse_pr_ref("https://gitlab.com/a/b/pull/1")
        .unwrap_err()
        .to_string();
    assert!(message.starts_with("Review mode supports github.com pull requests"));
}

#[test]
fn never_panics_on_odd_input() {
    let long = "a/".repeat(100_000);
    let digits = "9".repeat(10_000);
    for input in [
        long.as_str(),
        digits.as_str(),
        "#",
        "/#",
        "//#",
        "://",
        "https://",
        "https:///",
        "https://github.com//",
        "https://github.com///pull/1",
        "\u{feff}acme/billing#1",
        "日本/語#1",
        "https://github.com/日本/語/pull/1",
        "a/b#\u{10ffff}",
        "\u{0}",
    ] {
        let _ = parse_pr_ref(input);
    }
    assert!(parse_pr_ref(&format!("o/r#{digits}")).is_err());
    assert!(parse_pr_ref(&format!("https://github.com/o/r/pull/{digits}")).is_err());
}

#[test]
fn key_serde_round_trips_and_validates() {
    let key = key("acme", "billing", 418);
    let json = serde_json::to_string(&key).unwrap();
    assert_eq!(json, r#"{"owner":"acme","repo":"billing","number":418}"#);
    assert_eq!(serde_json::from_str::<PrKey>(&json).unwrap(), key);
    for bad in [
        r#"{"owner":"-acme","repo":"billing","number":1}"#,
        r#"{"owner":"acme","repo":"..","number":1}"#,
        r#"{"owner":"acme","repo":"a b","number":1}"#,
        r#"{"owner":"acme","repo":"billing","number":0}"#,
        r#"{"owner":"acme","repo":"billing","number":-1}"#,
        r#"{"owner":"acme","repo":"billing"}"#,
    ] {
        assert!(serde_json::from_str::<PrKey>(bad).is_err(), "{bad}");
    }
}

#[test]
fn ref_name_accepts_branch_names() {
    for name in [
        "main",
        "feature/x",
        "invoice-rounding-1",
        "release/v1.2.3",
        "a.b",
        "user@host",
        "@/etc/passwd",
        "ü-branch",
        "a{b}",
    ] {
        assert_eq!(RefName::new(name).unwrap().as_str(), name);
    }
}

#[test]
fn ref_name_refuses_unsafe_names() {
    let cases: &[(&str, RefNameError)] = &[
        ("", RefNameError::Empty),
        ("-x", RefNameError::LeadingDash),
        ("--upload-pack=touch", RefNameError::LeadingDash),
        ("a..b", RefNameError::BadSequence),
        ("..", RefNameError::BadSequence),
        ("a@{1}", RefNameError::BadSequence),
        ("@{-1}", RefNameError::BadSequence),
        ("@", RefNameError::BadSequence),
        ("main.", RefNameError::BadSequence),
        ("a\nb", RefNameError::BadCharacter),
        ("a\rb", RefNameError::BadCharacter),
        ("a\tb", RefNameError::BadCharacter),
        ("a\u{0}b", RefNameError::BadCharacter),
        ("a\u{7f}b", RefNameError::BadCharacter),
        ("a\u{85}b", RefNameError::BadCharacter),
        ("a b", RefNameError::BadCharacter),
        ("a\u{a0}b", RefNameError::BadCharacter),
        ("a~1", RefNameError::BadCharacter),
        ("a^", RefNameError::BadCharacter),
        ("a:b", RefNameError::BadCharacter),
        ("a?", RefNameError::BadCharacter),
        ("a*", RefNameError::BadCharacter),
        ("a[b", RefNameError::BadCharacter),
        ("a\\b", RefNameError::BadCharacter),
        ("/main", RefNameError::BadComponent),
        ("main/", RefNameError::BadComponent),
        ("a//b", RefNameError::BadComponent),
        (".hidden", RefNameError::BadComponent),
        ("a/.b", RefNameError::BadComponent),
        ("main.lock", RefNameError::BadComponent),
        ("a.lock/b", RefNameError::BadComponent),
    ];
    for (name, expected) in cases {
        assert_eq!(RefName::new(*name), Err(expected.clone()), "{name:?}");
    }
    assert_eq!(RefName::new("a".repeat(256)), Err(RefNameError::TooLong));
    assert!(RefName::new("a".repeat(255)).is_ok());
}

#[test]
fn ref_name_serde_round_trips_and_validates() {
    let name = RefName::new("feature/x").unwrap();
    let json = serde_json::to_string(&name).unwrap();
    assert_eq!(json, r#""feature/x""#);
    assert_eq!(serde_json::from_str::<RefName>(&json).unwrap(), name);
    for bad in [r#""-x""#, r#""a..b""#, r#""a@{1}""#, r#""a\nb""#, r#""""#] {
        assert!(serde_json::from_str::<RefName>(bad).is_err(), "{bad}");
    }
}
