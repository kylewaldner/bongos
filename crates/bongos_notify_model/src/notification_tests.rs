use super::*;

fn event(title: &str, body: &str) -> Event {
    Event {
        source: Source::Runs,
        kind: None,
        title: title.to_string(),
        body: body.to_string(),
        target: Some(Target::Lanes),
        key: "k".to_string(),
    }
}

fn body_of(body: &str) -> String {
    Notification::from_event(&event("t", body), false)
        .body()
        .to_string()
}

fn title_of(title: &str) -> String {
    Notification::from_event(&event(title, "b"), false)
        .title()
        .to_string()
}

#[test]
fn from_event_copies_fields() {
    let n = Notification::from_event(&event("Gate failed", "node 3"), true);
    assert_eq!(n.source(), Source::Runs);
    assert_eq!(n.title(), "Gate failed");
    assert_eq!(n.body(), "node 3");
    assert_eq!(n.target(), Some(&Target::Lanes));
    assert!(n.sound());
    assert!(!Notification::from_event(&event("a", "b"), false).sound());
}

#[test]
fn test_notification_text() {
    let n = Notification::test();
    assert_eq!(n.source(), Source::Inbox);
    assert_eq!(n.title(), "bongos");
    assert_eq!(n.body(), "Test notification: notifications are working");
    assert_eq!(n.target(), None);
    assert!(!n.sound());
}

#[test]
fn three_line_body_keeps_first_line() {
    assert_eq!(body_of("one\ntwo\nthree"), "one");
    assert_eq!(body_of("one\r\ntwo\r\nthree"), "one");
    assert_eq!(body_of("one\rtwo"), "one");
}

#[test]
fn empty_first_line_uses_first_non_empty_line() {
    assert_eq!(body_of("\n\n  \nreal line\nlater"), "real line");
    assert_eq!(title_of("\nTitle\nmore"), "Title");
}

#[test]
fn truncation_at_exact_limits() {
    let exact_body = "a-".repeat(60);
    assert_eq!(body_of(&exact_body), exact_body);
    let over_body = format!("{exact_body}a");
    let cut = body_of(&over_body);
    assert_eq!(cut.chars().count(), 120);
    assert_eq!(cut, format!("{}a…", "a-".repeat(59)));

    let exact_title = "b ".repeat(30);
    let exact_title = exact_title.trim_end().to_string();
    assert_eq!(exact_title.chars().count(), 59);
    assert_eq!(title_of(&exact_title), exact_title);
    let exact60 = "c-".repeat(30);
    assert_eq!(title_of(&exact60), exact60);
    let cut = title_of(&format!("{exact60}c"));
    assert_eq!(cut.chars().count(), 60);
    assert_eq!(cut, format!("{}c…", "c-".repeat(29)));
}

#[test]
fn truncation_respects_char_boundaries() {
    let body = "\u{e9}\u{1f600}".repeat(100);
    let cut = body_of(&body);
    assert_eq!(cut.chars().count(), 120);
    assert!(cut.ends_with('…'));
    let title = "\u{4e2d}".repeat(70);
    let cut = title_of(&title);
    assert_eq!(cut, format!("{}…", "\u{4e2d}".repeat(59)));
}

#[test]
fn redaction_happens_before_truncation() {
    let body = format!("{} ghp_abcdefghijklmnopqrstuvwxyz", "x".repeat(100));
    let out = body_of(&body);
    assert!(out.ends_with("[hidden]"), "{out}");
    assert!(!out.contains("ghp_"));
}

#[test]
fn secret_prefixes_are_hidden() {
    for prefix in [
        "ghp_",
        "gho_",
        "github_pat_",
        "glpat-",
        "sk-",
        "xoxb-",
        "xoxp-",
        "AKIA",
    ] {
        let body = format!("used {prefix}abc123 today");
        assert_eq!(body_of(&body), "used [hidden] today", "{prefix}");
        let at_start = format!("{prefix}abc123");
        assert_eq!(body_of(&at_start), "[hidden]", "{prefix}");
    }
}

#[test]
fn prefix_inside_a_word_is_not_a_secret() {
    assert_eq!(
        body_of("a task-force and risk-free"),
        "a task-force and risk-free"
    );
}

#[test]
fn bearer_is_hidden_case_insensitively() {
    assert_eq!(
        body_of("Authorization: Bearer abc.def done"),
        "Authorization: [hidden] [hidden] done"
    );
    assert_eq!(body_of("bearer xyz"), "[hidden] [hidden]");
    assert_eq!(body_of("BEARER xyz"), "[hidden] [hidden]");
    assert_eq!(body_of("a Bearer"), "a Bearer");
}

#[test]
fn secret_assignments_are_hidden() {
    for name in [
        "TOKEN",
        "SECRET",
        "PASSWORD",
        "PASSWD",
        "KEY",
        "api_key",
        "My_Token_2",
    ] {
        let body = format!("set {name}=hunter2 now");
        assert_eq!(
            body_of(&body),
            "set {name}=[hidden] now".replace("{name}", name)
        );
    }
    assert_eq!(body_of("PATH=/usr/bin ok"), "PATH=/usr/bin ok");
    assert_eq!(body_of("a=b"), "a=b");
    assert_eq!(body_of("a=1&b=2"), "a=1&b=2");
}

#[test]
fn secret_assignments_in_odd_shapes_are_hidden() {
    for (input, want) in [
        ("url?access_token=abc123", "url?access_token=[hidden]"),
        ("a=1&api_key=hunter2", "a=1&api_key=[hidden]"),
        ("a=1&api_key=hunter2&b=2", "a=1&api_key=[hidden]&b=2"),
        ("\"API_KEY=hunter2\"", "\"API_KEY=[hidden]\""),
        ("'SECRET=x'", "'SECRET=[hidden]'"),
        ("FOO=1,PASSWORD=x", "FOO=1,PASSWORD=[hidden]"),
        ("--api-key=x", "--api-key=[hidden]"),
        ("A=1;TOKEN=x;B=2", "A=1;TOKEN=[hidden];B=2"),
    ] {
        assert_eq!(body_of(input), want, "{input}");
    }
}

#[test]
fn invisible_characters_are_dropped_before_secret_detection() {
    assert_eq!(body_of("gh\u{200B}p_abc123"), "[hidden]");
    assert_eq!(body_of("API\u{2060}_KEY=x"), "API_KEY=[hidden]");
    for c in [
        '\u{200B}', '\u{200F}', '\u{202A}', '\u{202E}', '\u{2060}', '\u{2064}', '\u{2066}',
        '\u{2069}', '\u{FEFF}', '\u{2028}', '\u{2029}', '\u{00AD}', '\u{061C}', '\u{180E}',
    ] {
        assert_eq!(body_of(&format!("a{c}b")), "ab", "{c:?}");
    }
}

#[test]
fn control_characters_are_dropped_before_blank_line_check() {
    assert_eq!(body_of("\u{1b}\nreal"), "real");
    assert_eq!(title_of("\u{200B}\r\nTitle"), "Title");
}

#[test]
fn long_runs_are_hidden() {
    let hex = "0123456789abcdef".repeat(2);
    assert_eq!(body_of(&format!("hash {hex} ok")), "hash [hidden] ok");
    let b64 = format!("{}==", "Ab+/".repeat(10));
    assert_eq!(body_of(&format!("blob {b64}")), "blob [hidden]");
    let short = "a".repeat(31);
    assert_eq!(body_of(&short), short);
}

#[test]
fn normal_sentence_is_untouched() {
    let s = "Build finished in 3 minutes: 12 passed, 0 failed (main).";
    assert_eq!(body_of(s), s);
    assert_eq!(title_of("Review requested"), "Review requested");
}

#[test]
fn control_characters_are_dropped() {
    assert_eq!(body_of("a\u{7}b\u{1b}[0mc\u{0}d"), "ab[0mcd");
    assert_eq!(body_of("a\tb"), "a b");
    assert_eq!(title_of("\u{7}Hi\u{85}"), "Hi");
}

#[test]
fn empty_and_odd_input_never_panics() {
    assert_eq!(title_of(""), "bongos");
    assert_eq!(title_of("   "), "bongos");
    assert_eq!(title_of("\n\n"), "bongos");
    assert_eq!(title_of("\u{7}\u{0}\t"), "bongos");
    assert_eq!(body_of(""), "");
    assert_eq!(body_of("\u{7}\u{0}"), "");
    for odd in [
        "=",
        "==",
        "%",
        "-=-",
        "Bearer",
        "Bearer  ",
        "ghp_",
        "sk-",
        "\u{1f600}",
        "e\u{301}",
        "=KEY",
        "KEY=",
        "\u{a0}",
        "////",
    ] {
        let _ = title_of(odd);
        let _ = body_of(odd);
    }
    let _ = body_of(&"\u{1f600}".repeat(1000));
}

#[test]
fn quoted_secret_values_are_hidden_whole() {
    assert_eq!(body_of("API_KEY=\"hunter2\""), "API_KEY=[hidden]");
    assert_eq!(body_of("--password='x'"), "--password=[hidden]");
    assert_eq!(body_of("TOKEN='x'"), "TOKEN=[hidden]");
    assert_eq!(body_of("TOKEN=`x`"), "TOKEN=[hidden]");
    assert_eq!(body_of("TOKEN=\"abc"), "TOKEN=[hidden]");
    assert_eq!(body_of("TOKEN=\"é\"&a=b"), "TOKEN=[hidden]&a=b");
    assert_eq!(body_of("TOKEN="), "TOKEN=[hidden]");
    assert_eq!(body_of("TOKEN=\""), "TOKEN=[hidden]");
}

#[test]
fn quoted_secret_values_with_spaces_are_hidden_whole() {
    assert_eq!(
        body_of("set API_KEY=\"hunter two three\" now"),
        "set API_KEY=[hidden] now"
    );
    assert_eq!(
        body_of("--password='correct horse battery' ok"),
        "--password=[hidden] ok"
    );
    assert_eq!(body_of("TOKEN=\"abc def"), "TOKEN=[hidden]");
}

#[test]
fn escaped_quotes_and_glued_text_stay_hidden() {
    assert_eq!(
        body_of(r#"TOKEN="ab\"cd ef" after"#),
        "TOKEN=[hidden] after"
    );
    assert_eq!(body_of(r#"TOKEN="abc"leak more"#), "TOKEN=[hidden] more");
    assert_eq!(body_of(r#"TOKEN='a'b\'c,x=1"#), "TOKEN=[hidden],x=1");
}

#[test]
fn more_default_ignorable_characters_are_dropped() {
    for c in [
        '\u{034F}',
        '\u{180B}',
        '\u{180C}',
        '\u{180D}',
        '\u{180F}',
        '\u{17B4}',
        '\u{17B5}',
        '\u{2065}',
        '\u{1BCA0}',
        '\u{1BCA3}',
    ] {
        assert_eq!(body_of(&format!("a{c}b")), "ab", "{c:?}");
        assert_eq!(body_of(&format!("gh{c}p_abc123")), "[hidden]", "{c:?}");
    }
}

#[test]
fn unquoted_secret_values_end_at_delimiters() {
    assert_eq!(body_of("token=abc&x=1"), "token=[hidden]&x=1");
    assert_eq!(body_of("token=abc,x"), "token=[hidden],x");
    assert_eq!(body_of("token=abc;x"), "token=[hidden];x");
}

#[test]
fn invisible_characters_cannot_split_secrets() {
    assert_eq!(body_of("gh\u{FE0F}p_abc123"), "[hidden]");
    assert_eq!(body_of("ghp\u{E0041}_abc123"), "[hidden]");
    assert_eq!(body_of("ghp\u{3164}_abc123"), "[hidden]");
    assert_eq!(body_of("ghp\u{E0100}_abc123"), "[hidden]");
}
