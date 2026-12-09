use bongos_review_model::FakeClock;

use super::*;

fn header() -> NoteHeader {
    NoteHeader {
        diagram: "diagrams/a.canvas".into(),
        box_id: "b1".into(),
        code: Some(("src/lib.rs".into(), 10, 20)),
        hunks: vec![
            "acme/app#7 src/lib.rs +10,5".into(),
            "acme/app#7 src/x.rs +1,2".into(),
        ],
    }
}

#[test]
fn notes_header_round_trips() {
    let full = header();
    assert_eq!(NoteHeader::parse(&full.render()), Some(full));
    let line = "diagram: d.canvas \u{b7} box: x";
    let bare = NoteHeader::parse(line).unwrap();
    assert_eq!(bare.code, None);
    assert!(bare.hunks.is_empty());
    assert_eq!(bare.render(), line);
    assert_eq!(NoteHeader::parse("just some text"), None);
    assert_eq!(
        NoteHeader::parse("diagram: d \u{b7} box: x \u{b7} code: nope"),
        None
    );
}

#[test]
fn notes_rewrite_header_keeps_every_other_byte() {
    let old = "diagram: d.canvas \u{b7} box: x";
    let mut new = header();
    new.box_id = "x".into();
    let rendered = new.render();
    for (text, expect) in [
        (
            format!("# Titel é\n{old}\nbody ü\n"),
            format!("# Titel é\n{rendered}\nbody ü\n"),
        ),
        (
            format!("# T\r\n\r\n{old}\r\nbody\r\n"),
            format!("# T\r\n\r\n{rendered}\r\nbody\r\n"),
        ),
        (format!("# T\n{old}"), format!("# T\n{rendered}")),
    ] {
        assert_eq!(rewrite_header(&text, &new), Some(expect));
    }
    assert_eq!(rewrite_header("# T\nno header here\n", &new), None);
    assert_eq!(rewrite_header("", &new), None);
    assert_eq!(rewrite_header(&format!("{old}\n"), &new), None);
}

#[test]
fn notes_new_note_has_header() {
    let text = new_note("Hello", &header());
    let (span, found) = find_header(&text).unwrap();
    assert_eq!(found, header());
    assert_eq!(text.get(span), Some(header().render().as_str()));
    assert_eq!(note_path("review", "b1"), "notes/review/b1.md");
}

#[test]
fn notes_civil_date_known_values() {
    let date = |seconds| civil_date(&FakeClock::at_unix_seconds(seconds));
    assert_eq!(date(0), "1970-01-01");
    assert_eq!(date(86_400 * 59 + 5), "1970-03-01");
    assert_eq!(date(951_782_400), "2000-02-29");
    assert_eq!(date(951_782_400 + 86_400), "2000-03-01");
    assert_eq!(date(4_107_542_400), "2100-03-01");
    assert_eq!(date(1_709_164_800 + 86_399), "2024-02-29");
    let before = FakeClock::new(std::time::UNIX_EPOCH - std::time::Duration::from_secs(5));
    assert_eq!(civil_date(&before), "1970-01-01");
}

#[test]
fn notes_append_heading() {
    let clock = FakeClock::at_unix_seconds(951_782_400);
    let (text, cursor) = append_dated_heading("# T\nh\nbody", &clock, false);
    assert_eq!(text, "# T\nh\nbody\n\n## 2000-02-29\n\n");
    assert_eq!(text.get(cursor..), Some("\n"));
    let (text, _) = append_dated_heading("a\n\n", &clock, true);
    assert_eq!(text, "a\n\n## 2000-02-29 (agent)\n\n");
    let (text, _) = append_dated_heading("a\n", &clock, false);
    assert_eq!(text, "a\n\n## 2000-02-29\n\n");
}

#[test]
fn notes_box_links() {
    let text = "see [[a]] and [[b-2]]\n[[ ]] [[]] [[bad\n]] [[x[[y]] [[é]] [[open";
    let ids: Vec<_> = box_links(text).into_iter().map(|(_, id)| id).collect();
    assert_eq!(ids, ["a", "b-2", " ", "y", "é"]);
    for (span, id) in box_links(text) {
        assert_eq!(text.get(span), Some(format!("[[{id}]]").as_str()));
    }
    assert!(box_links("[[").is_empty());
    assert!(box_links("é[[é").is_empty());
}
