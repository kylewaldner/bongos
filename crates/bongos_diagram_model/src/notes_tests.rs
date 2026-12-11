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

fn every_newline_is_crlf(text: &str) -> bool {
    text.match_indices('\n')
        .all(|(at, _)| text.get(..at).is_some_and(|before| before.ends_with('\r')))
}

#[test]
fn notes_append_heading_keeps_the_line_ending_of_the_note() {
    let clock = FakeClock::at_unix_seconds(951_782_400);
    let (text, cursor) = append_dated_heading("# T\r\nh\r\nbody\r\n", &clock, false);
    assert_eq!(text, "# T\r\nh\r\nbody\r\n\r\n## 2000-02-29\r\n\r\n");
    assert_eq!(text.get(cursor..), Some("\r\n"));
    assert!(every_newline_is_crlf(&text));

    // A missing final line ending is added in the note's style, a lone final CR is completed.
    let (text, _) = append_dated_heading("# T\r\nbody", &clock, true);
    assert_eq!(text, "# T\r\nbody\r\n\r\n## 2000-02-29 (agent)\r\n\r\n");
    let (text, _) = append_dated_heading("# T\r\nbody\r", &clock, false);
    assert_eq!(text, "# T\r\nbody\r\n\r\n## 2000-02-29\r\n\r\n");
    // A blank line that is already there is kept as it is.
    let (text, _) = append_dated_heading("a\r\n\r\n", &clock, false);
    assert_eq!(text, "a\r\n\r\n## 2000-02-29\r\n\r\n");
    // LF notes and empty notes stay LF.
    assert_eq!(line_ending("a\nb\r\n"), "\n");
    assert_eq!(line_ending("a\r\nb\n"), "\r\n");
    assert_eq!(line_ending(""), "\n");
    let (text, cursor) = append_dated_heading("", &clock, false);
    assert_eq!(text, "## 2000-02-29\n\n");
    assert_eq!(cursor, "## 2000-02-29\n".len());
}

#[test]
fn notes_header_round_trips_with_the_separator_in_its_paths() {
    let odd = NoteHeader {
        diagram: "diagrams/a \u{b7} b.canvas".into(),
        box_id: "x \u{b7} y".into(),
        code: Some(("src/a \u{b7} b.rs".into(), 3, 9)),
        hunks: vec![
            "acme/app#7 src/c \u{b7} d.rs +1,2".into(),
            "acme/app#7 src/e.rs +4,5".into(),
        ],
    };
    assert_eq!(NoteHeader::parse(&odd.render()), Some(odd.clone()));
    let mut no_code = odd.clone();
    no_code.code = None;
    assert_eq!(NoteHeader::parse(&no_code.render()), Some(no_code));
    let mut bare = odd.clone();
    (bare.code, bare.hunks) = (None, Vec::new());
    assert_eq!(NoteHeader::parse(&bare.render()), Some(bare));

    // The rewrite of such a note works, in LF and CRLF, and keeps every other byte.
    let mut new = odd.clone();
    new.code = Some(("src/moved \u{b7} here.rs".into(), 5, 6));
    for eol in ["\n", "\r\n"] {
        let text = format!("# T{eol}{}{eol}body \u{b7} box: z{eol}", odd.render());
        let expect = format!("# T{eol}{}{eol}body \u{b7} box: z{eol}", new.render());
        assert_eq!(rewrite_header(&text, &new), Some(expect));
        let (_, found) = find_header(&text).unwrap();
        assert_eq!(found, odd);
    }

    // A repeated part is still refused.
    assert_eq!(
        NoteHeader::parse("diagram: d \u{b7} box: x \u{b7} code: a:1-2 \u{b7} code: b:1-2"),
        None
    );
    assert_eq!(
        NoteHeader::parse("diagram: d \u{b7} box: x \u{b7} hunks: a \u{b7} hunks: b"),
        None
    );
}

#[test]
fn notes_header_of_a_box_names_its_code_and_hunks() {
    use crate::format::{CodeBinding, HunkBinding, HunkRef, Node, NodeMeta, NodeType};

    let mut node = Node::new("validate", NodeType::Text, 0, 0, 10, 10);
    assert_eq!(
        NoteHeader::for_node("diagrams/flow.canvas", &node).render(),
        "diagram: diagrams/flow.canvas \u{b7} box: validate"
    );
    node.bongos = Some(NodeMeta {
        code: Some(CodeBinding {
            path: "src/lib.rs".into(),
            start_line: 10,
            end_line: 20,
            symbol: None,
            snippet: None,
            state: None,
            proposal: None,
            extra: Default::default(),
        }),
        hunks: Some(HunkBinding {
            pr: serde_json::json!({ "owner": "acme", "repo": "app", "number": 7 }),
            head: "abc".into(),
            hunks: Some(vec![HunkRef {
                path: "src/lib.rs".into(),
                side: "RIGHT".into(),
                new_start: 10,
                new_len: 5,
                extra: Default::default(),
            }]),
            extra: Default::default(),
        }),
        ..NodeMeta::default()
    });
    let header = NoteHeader::for_node("diagrams/flow.canvas", &node);
    assert_eq!(
        header.render(),
        "diagram: diagrams/flow.canvas \u{b7} box: validate \u{b7} code: src/lib.rs:10-20 \
         \u{b7} hunks: acme/app#7 src/lib.rs +10,5"
    );
    assert_eq!(NoteHeader::parse(&header.render()), Some(header));
}
