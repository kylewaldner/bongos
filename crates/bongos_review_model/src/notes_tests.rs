use crate::key::{PrKey, parse_pr_ref};
use crate::notes::{
    LineEnding, NewNote, NoteAnchor, NoteEdit, NoteEditError, NoteRef, NoteState, NotesDoc,
    body_hash, edit_notes_text, parse_side_word, side_word,
};
use crate::types::Side;

const EXAMPLE: &str = "# Review notes: acme/billing#418

## Rounds half-up
file: src/money.rs:42-44, new, 9f3c2ab1
id: n1 · by: kyle · state: draft
```snippet
    let cents = (amount * 100.0).round();
```

Rounds half-up, the spec says half-even.

### Verdict
by: agent · checked: 5d1c
Correct: `round()` rounds half away from zero. Use `round_ties_even()`.

## The migration needs a down step
file: pr
by: agent
The PR adds a table but no down migration.
";

const THREE_NOTES: &str = "# Review notes: acme/billing#418

## First
id: n1 · by: kyle
One.

## Second
file: src/lib.rs:3, old, abc123
id: n2 · by: kyle · state: draft
Two.

## Third
Three, appended by the agent.
";

fn key() -> PrKey {
    parse_pr_ref("acme/billing#418").unwrap()
}

fn crlf(text: &str) -> String {
    text.replace('\n', "\r\n")
}

fn assert_roundtrip(text: &str) {
    assert_eq!(NotesDoc::parse(text).render(), text, "input: {text:?}");
}

fn pr_note(author: &str, heading: &str, body: &str) -> NewNote {
    NewNote {
        author: author.to_string(),
        heading: heading.to_string(),
        anchor: NoteAnchor::Pr,
        snippet: None,
        state: None,
        body: body.to_string(),
    }
}

#[test]
fn unedited_files_render_byte_identical() {
    let hand_edited = "Some notes I keep above the title.\n\
        # Review notes: acme/billing#418\n\
        \n\
        ##  Two spaces after the hashes\n\
        file:   src/a.rs:7 ,  new ,  ABCDEF  \n\
        id:n3·by:kyle\n\
        body with trailing spaces   \n\
        \n\
        \n\
        ## Agent note, no headers\n\
        Plain text from the agent.\n\
        ###not a verdict\n\
        ### Verdict\n\
        \n\
        no meta line\n\
        ##no space is not a heading\n\
        \t## indented is not a heading\n";
    let fixtures = [
        EXAMPLE.to_string(),
        crlf(EXAMPLE),
        EXAMPLE.trim_end().to_string(),
        crlf(EXAMPLE.trim_end()),
        THREE_NOTES.to_string(),
        hand_edited.to_string(),
        crlf(hand_edited),
        "preamble only, no newline".to_string(),
        "## Heading only".to_string(),
        "## A\r\n## B\n## C\r\nmixed endings".to_string(),
        "\n\n\n## After blank lines\n\n\n".to_string(),
    ];
    for fixture in &fixtures {
        assert_roundtrip(fixture);
    }

    let doc = NotesDoc::parse(hand_edited);
    assert_eq!(doc.notes().len(), 2);
    assert!(
        doc.preamble()
            .starts_with("Some notes I keep above the title.\n")
    );
    let first = &doc.notes()[0];
    assert_eq!(first.heading(), " Two spaces after the hashes");
    assert_eq!(
        first.anchor(),
        &NoteAnchor::Line {
            path: "src/a.rs".to_string(),
            line: 7,
            end_line: None,
            side: Side::Right,
            sha: "ABCDEF".to_string(),
        }
    );
    assert_eq!(first.id(), Some("n3"));
    assert_eq!(first.by(), Some("kyle"));
    assert_eq!(first.body(), "body with trailing spaces   ");
    let second = &doc.notes()[1];
    assert_eq!(
        second.body(),
        "Plain text from the agent.\n###not a verdict"
    );
    let verdict = second.verdict().unwrap();
    assert_eq!(verdict.by, None);
    assert_eq!(verdict.checked, None);
    assert_eq!(
        verdict.text,
        "no meta line\n##no space is not a heading\n\t## indented is not a heading"
    );
}

#[test]
fn the_example_parses() {
    for text in [EXAMPLE.to_string(), crlf(EXAMPLE)] {
        let doc = NotesDoc::parse(&text);
        assert_eq!(
            doc.preamble(),
            crlf_if(&text, "# Review notes: acme/billing#418\n\n")
        );
        assert_eq!(doc.notes().len(), 2);
        let note = &doc.notes()[0];
        assert_eq!(note.heading(), "Rounds half-up");
        assert_eq!(
            note.anchor(),
            &NoteAnchor::Line {
                path: "src/money.rs".to_string(),
                line: 42,
                end_line: Some(44),
                side: Side::Right,
                sha: "9f3c2ab1".to_string(),
            }
        );
        assert_eq!(note.id(), Some("n1"));
        assert_eq!(note.author().name, "kyle");
        assert!(note.author().explicit);
        assert_eq!(note.state(), Some(&NoteState::Draft));
        assert_eq!(
            note.snippet().unwrap(),
            ["    let cents = (amount * 100.0).round();".to_string()]
        );
        assert_eq!(note.body(), "Rounds half-up, the spec says half-even.");
        let pr = &doc.notes()[1];
        assert!(pr.is_pr_note());
        assert!(pr.has_file_line());
        assert_eq!(pr.by(), Some("agent"));
        assert_eq!(pr.body(), "The PR adds a table but no down migration.");
        assert!(pr.verdict().is_none());
    }
}

fn crlf_if(sample: &str, text: &str) -> String {
    if sample.contains("\r\n") {
        crlf(text)
    } else {
        text.to_string()
    }
}

#[test]
fn a_bare_agent_heading_is_a_pr_note_by_the_agent() {
    let doc = NotesDoc::parse("## Something looks off\nThe agent wrote this.\n");
    let note = &doc.notes()[0];
    assert!(note.is_pr_note());
    assert!(!note.has_file_line());
    assert_eq!(note.anchor(), &NoteAnchor::Pr);
    assert_eq!(note.author().name, "agent");
    assert!(!note.author().explicit);
    assert_eq!(note.id(), None);
    assert_eq!(note.state(), None);
    assert_eq!(note.body(), "The agent wrote this.");
}

#[test]
fn editing_one_note_leaves_the_others_byte_identical() {
    for text in [THREE_NOTES.to_string(), crlf(THREE_NOTES)] {
        let mut doc = NotesDoc::parse(&text);
        let before: Vec<String> = (0..3)
            .map(|i| text[doc.note_span(i).unwrap()].to_string())
            .collect();
        let target = doc.note_ref(1).unwrap();
        doc.apply(NoteEdit::SetBody {
            target,
            body: "Two, rewritten.\nWith a second line.".to_string(),
        })
        .unwrap();
        let after = doc.render();
        assert_eq!(after[doc.note_span(0).unwrap()], before[0]);
        assert_eq!(after[doc.note_span(2).unwrap()], before[2]);
        assert_eq!(&after[..doc.note_span(0).unwrap().start], doc.preamble());
        let edited = &after[doc.note_span(1).unwrap()];
        assert_eq!(
            edited,
            crlf_if(
                &text,
                "## Second\nfile: src/lib.rs:3, old, abc123\nid: n2 · by: kyle · state: draft\nTwo, rewritten.\nWith a second line.\n\n"
            )
        );
        assert_eq!(
            NotesDoc::parse(&after).notes()[1].body(),
            "Two, rewritten.\nWith a second line."
        );
    }
}

#[test]
fn crlf_files_keep_crlf_in_edited_and_added_notes() {
    let text = crlf(THREE_NOTES);
    let mut doc = NotesDoc::parse(&text);
    assert_eq!(doc.line_ending(), LineEnding::CrLf);
    let target = doc.note_ref(2).unwrap();
    doc.apply(NoteEdit::SetState {
        target,
        state: NoteState::Stale,
    })
    .unwrap();
    doc.apply(NoteEdit::Add(pr_note("kyle", "New", "Added.")))
        .unwrap();
    let rendered = doc.render();
    assert!(rendered.starts_with(&text[..doc.note_span(2).unwrap().start]));
    assert_eq!(
        rendered.matches('\n').count(),
        rendered.matches("\r\n").count()
    );
    assert!(rendered.ends_with("## New\r\nfile: pr\r\nid: n4 · by: kyle\r\nAdded.\r\n"));
}

#[test]
fn a_malformed_file_line_stays_in_the_body() {
    for line in [
        "file: src/a.rs, new, abc",
        "file: src/a.rs:0, new, abc",
        "file: src/a.rs:5-3, new, abc",
        "file: src/a.rs:5, sideways, abc",
        "file: src/a.rs:5, new, not-hex",
        "file: src/a.rs:5, new",
        "file:",
    ] {
        let text = format!("## Heading\n{line}\nid: n1\nThe body.\n");
        let doc = NotesDoc::parse(&text);
        let note = &doc.notes()[0];
        assert!(!note.has_file_line(), "{line}");
        assert!(note.is_pr_note());
        assert_eq!(note.id(), None, "{line}");
        assert_eq!(note.body(), format!("{line}\nid: n1\nThe body."));
        assert_eq!(doc.render(), text);
    }
}

#[test]
fn empty_and_title_only_files() {
    let doc = NotesDoc::parse("");
    assert!(doc.is_empty());
    assert!(doc.notes().is_empty());
    assert_eq!(doc.render(), "");

    for title in [
        "# Review notes: acme/billing#418",
        "# Review notes: acme/billing#418\n",
        "# Review notes: acme/billing#418\r\n\r\n",
    ] {
        let doc = NotesDoc::parse(title);
        assert!(!doc.is_empty());
        assert!(doc.notes().is_empty());
        assert_eq!(doc.preamble(), title);
        assert_eq!(doc.render(), title);
    }
}

#[test]
fn the_verdict_and_its_checked_hash_parse() {
    let doc = NotesDoc::parse(EXAMPLE);
    let note = &doc.notes()[0];
    let verdict = note.verdict().unwrap();
    assert_eq!(verdict.by.as_deref(), Some("agent"));
    assert_eq!(verdict.checked.as_deref(), Some("5d1c"));
    assert_eq!(
        verdict.text,
        "Correct: `round()` rounds half away from zero. Use `round_ties_even()`."
    );
    assert_eq!(note.body(), "Rounds half-up, the spec says half-even.");

    let body = "Rounds half-up.";
    let text = format!(
        "## N\n{body}\n\n### Verdict\nby: agent · checked: {}\nFine.\n",
        body_hash(body)
    );
    let doc = NotesDoc::parse(&text);
    let note = &doc.notes()[0];
    assert_eq!(
        note.verdict().unwrap().checked.as_deref(),
        Some(body_hash(note.body()).as_str())
    );
    let edited = NotesDoc::parse(&text.replace("half-up", "half-even"));
    let note = &edited.notes()[0];
    assert_ne!(
        note.verdict().unwrap().checked.as_deref(),
        Some(body_hash(note.body()).as_str())
    );
}

#[test]
fn body_hash_is_stable() {
    assert_eq!(body_hash(""), "f011");
    assert_eq!(body_hash("  \n"), "f011");
    assert_eq!(body_hash("a\nb"), body_hash("\n a\r\nb \r\n"));
    assert_ne!(body_hash("a"), body_hash("b"));
    let hash = body_hash("Rounds half-up, the spec says half-even.");
    assert_eq!(hash.len(), 4);
    assert!(
        hash.bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    );
}

#[test]
fn adding_skips_past_the_highest_id() {
    let text = "## A\nid: n2\nOne.\n\n## B\nid: n2 · by: kyle\nTwo.\n\n## C\nid: n7x\nThree.\n\n## D\nid: n1\nFour.\n";
    let mut doc = NotesDoc::parse(text);
    assert_eq!(doc.next_id(), Ok("n3".to_string()));
    doc.apply(NoteEdit::Add(pr_note("kyle", "E", "Five.")))
        .unwrap();
    let rendered = doc.render();
    assert!(rendered.starts_with(text));
    assert_eq!(
        &rendered[text.len()..],
        "\n## E\nfile: pr\nid: n3 · by: kyle\nFive.\n"
    );
    let ids: Vec<_> = NotesDoc::parse(&rendered)
        .notes()
        .iter()
        .map(|note| note.id().map(str::to_string))
        .collect();
    assert_eq!(
        ids,
        [
            Some("n2".to_string()),
            Some("n2".to_string()),
            Some("n7x".to_string()),
            Some("n1".to_string()),
            Some("n3".to_string())
        ]
    );
    assert_eq!(
        NotesDoc::parse("## A\nid: n41\n").next_id(),
        Ok("n42".to_string())
    );
    assert_eq!(NotesDoc::parse("## A\n").next_id(), Ok("n1".to_string()));
}

#[test]
fn a_heading_inside_a_fence_does_not_start_a_note() {
    let text =
        "## Real\nSee:\n```markdown\n## Not a note\n### Verdict\n```\nAfter.\n\n## Second\nx\n";
    let doc = NotesDoc::parse(text);
    assert_eq!(doc.notes().len(), 2);
    let note = &doc.notes()[0];
    assert_eq!(
        note.body(),
        "See:\n```markdown\n## Not a note\n### Verdict\n```\nAfter."
    );
    assert!(note.verdict().is_none());
    assert_eq!(doc.notes()[1].heading(), "Second");

    let unclosed = "## Real\n````\n## Inside\n```\n## Still inside\n";
    assert_eq!(NotesDoc::parse(unclosed).notes().len(), 1);
    assert_roundtrip(unclosed);
}

#[test]
fn a_long_snippet_block_stays_in_the_body() {
    let lines: Vec<String> = (1..=9).map(|i| format!("line {i}")).collect();
    let text = format!("## N\n```snippet\n{}\n```\nBody.\n", lines.join("\n"));
    let doc = NotesDoc::parse(&text);
    let note = &doc.notes()[0];
    assert!(note.snippet().is_none());
    assert!(note.body().starts_with("```snippet\nline 1\n"));
    assert!(note.body().ends_with("```\nBody."));
    assert_eq!(doc.render(), text);

    let eight = format!("## N\n```snippet\n{}\n```\nBody.\n", lines[..8].join("\n"));
    let doc = NotesDoc::parse(&eight);
    assert_eq!(doc.notes()[0].snippet().unwrap(), &lines[..8]);
    assert_eq!(doc.notes()[0].body(), "Body.");
}

/// A deterministic stream of numbers (a linear congruential generator), so the test needs no
/// randomness.
struct Lcg(u64);

impl Lcg {
    fn next(&mut self, bound: usize) -> usize {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        ((self.0 >> 33) as usize) % bound
    }
}

#[test]
fn odd_texts_roundtrip_and_edits_stay_local() {
    let tokens = [
        "## ",
        "\n## ",
        "\n## ",
        "\r\n## ",
        "##",
        "### ",
        "### Verdict",
        "#",
        "# Review notes: a/b#1",
        "```",
        "````",
        "```snippet",
        "\n",
        "\n",
        "\r\n",
        "\r",
        "\u{feff}",
        "é·ü",
        "·",
        " · ",
        "file: pr",
        "file: a.rs:1-2, new, ab",
        "file: a.rs:x",
        "id: n1",
        "id: n9 · by: kyle · state: posted https://x",
        "by: agent · checked: 0f0f",
        "state: posting 12:00",
        "text",
        " ",
        "\t",
        ":",
        "-",
    ];
    let mut rng = Lcg(7);
    let mut edits = 0;
    let mut refused = 0;
    for _ in 0..600 {
        let count = rng.next(40);
        let text: String = (0..count).map(|_| tokens[rng.next(tokens.len())]).collect();
        assert_roundtrip(&text);

        let doc = NotesDoc::parse(&text);
        for index in 0..doc.notes().len() {
            let mut edited = doc.clone();
            let target = doc.note_ref(index).unwrap();
            let result = edited.apply(NoteEdit::SetBody {
                target,
                body: "Rewritten.".to_string(),
            });
            let rendered = edited.render();
            match result {
                Ok(()) => {
                    let reparsed = NotesDoc::parse(&rendered);
                    assert_eq!(reparsed.notes().len(), doc.notes().len(), "{text:?}");
                    assert_eq!(reparsed.notes()[index].body(), "Rewritten.", "{text:?}");
                    for other in 0..doc.notes().len() {
                        if other != index {
                            assert_eq!(
                                rendered[edited.note_span(other).unwrap()],
                                text[doc.note_span(other).unwrap()],
                                "{text:?}"
                            );
                        }
                    }
                }
                Err(_) => {
                    refused += 1;
                    assert_eq!(rendered, text);
                }
            }
            edits += 1;
        }
    }
    assert!(edits > 300, "{edits} edits");
    assert!(refused * 10 < edits, "{refused} of {edits} edits refused");
}

#[test]
fn remove_deletes_only_that_note() {
    let mut doc = NotesDoc::parse(THREE_NOTES);
    let target = doc.note_ref(1).unwrap();
    let span = doc.note_span(1).unwrap();
    doc.apply(NoteEdit::Remove { target }).unwrap();
    let mut expected = THREE_NOTES.to_string();
    expected.replace_range(span, "");
    assert_eq!(doc.render(), expected);
    assert_eq!(doc.notes().len(), 2);
}

#[test]
fn set_state_assigns_an_id_but_no_author() {
    let text = "## Plain\nSome text.\n\n## Other\nid: n4 · by: kyle\nx\n";
    let mut doc = NotesDoc::parse(text);
    let target = doc.note_ref(0).unwrap();
    doc.apply(NoteEdit::SetState {
        target,
        state: NoteState::Posted("https://github.com/acme/billing/pull/418#r1".to_string()),
    })
    .unwrap();
    assert_eq!(
        doc.render(),
        "## Plain\nid: n5 · state: posted https://github.com/acme/billing/pull/418#r1\nSome text.\n\n## Other\nid: n4 · by: kyle\nx\n"
    );
    let reparsed = NotesDoc::parse(&doc.render());
    let note = &reparsed.notes()[0];
    assert_eq!(note.author().name, "agent");
    assert!(!note.author().explicit);
    assert_eq!(note.id(), Some("n5"));

    let mut doc = NotesDoc::parse(THREE_NOTES);
    let target = doc.note_ref(1).unwrap();
    doc.apply(NoteEdit::SetState {
        target,
        state: NoteState::Posting("2026-12-07T10:00:00Z".to_string()),
    })
    .unwrap();
    assert_eq!(doc.notes()[1].id(), Some("n2"));
    assert!(
        doc.render()
            .contains("id: n2 · by: kyle · state: posting 2026-12-07T10:00:00Z\n")
    );
}

#[test]
fn set_anchor_writes_the_file_line() {
    let mut doc = NotesDoc::parse("## Plain\n\nBody.\n");
    let target = doc.note_ref(0).unwrap();
    let anchor = NoteAnchor::Line {
        path: "src/x.rs".to_string(),
        line: 10,
        end_line: Some(12),
        side: Side::Left,
        sha: "deadbeef".to_string(),
    };
    doc.apply(NoteEdit::SetAnchor {
        target,
        anchor: anchor.clone(),
    })
    .unwrap();
    assert_eq!(
        doc.render(),
        "## Plain\nfile: src/x.rs:10-12, old, deadbeef\n\nBody.\n"
    );
    assert_eq!(NotesDoc::parse(&doc.render()).notes()[0].anchor(), &anchor);
}

#[test]
fn a_header_like_body_gets_a_blank_line() {
    let mut doc = NotesDoc::parse("## N\nx\n");
    let target = doc.note_ref(0).unwrap();
    doc.apply(NoteEdit::SetBody {
        target,
        body: "by: the way, this reads like a header".to_string(),
    })
    .unwrap();
    assert_eq!(
        doc.render(),
        "## N\n\nby: the way, this reads like a header\n"
    );
    assert_eq!(
        NotesDoc::parse(&doc.render()).notes()[0].body(),
        "by: the way, this reads like a header"
    );

    let mut doc = NotesDoc::parse("## N\nBody.\n### Verdict\n\nby: kyle\n");
    let target = doc.note_ref(0).unwrap();
    doc.apply(NoteEdit::SetBody {
        target,
        body: "New body.".to_string(),
    })
    .unwrap();
    assert_eq!(doc.render(), "## N\nNew body.\n\n### Verdict\n\nby: kyle\n");
    assert_eq!(doc.notes()[0].verdict().unwrap().text, "by: kyle");
}

#[test]
fn a_stale_target_is_rejected() {
    let mut doc = NotesDoc::parse(THREE_NOTES);
    let wrong_id = NoteRef {
        index: 1,
        id: Some("n9".to_string()),
        heading: "Second".to_string(),
        fingerprint: 0,
    };
    let wrong_heading = NoteRef {
        index: 1,
        id: Some("n2".to_string()),
        heading: "First".to_string(),
        fingerprint: 0,
    };
    let missing = NoteRef {
        index: 3,
        id: None,
        heading: "Third".to_string(),
        fingerprint: 0,
    };
    for target in [wrong_id, wrong_heading] {
        assert_eq!(
            doc.apply(NoteEdit::Remove { target }),
            Err(NoteEditError::TargetMismatch { index: 1 })
        );
    }
    assert_eq!(
        doc.apply(NoteEdit::SetBody {
            target: missing,
            body: String::new(),
        }),
        Err(NoteEditError::NoSuchNote { index: 3 })
    );
    assert_eq!(doc.render(), THREE_NOTES);

    let target = doc.note_ref(0).unwrap();
    doc.apply(NoteEdit::Remove {
        target: target.clone(),
    })
    .unwrap();
    assert_eq!(
        doc.apply(NoteEdit::Remove { target }),
        Err(NoteEditError::TargetMismatch { index: 0 })
    );
}

#[test]
fn unrepresentable_edits_are_refused() {
    let mut doc = NotesDoc::parse(THREE_NOTES);
    for body in ["Two.\n## Sneaky heading", "```\nunclosed fence"] {
        let target = doc.note_ref(1).unwrap();
        assert_eq!(
            doc.apply(NoteEdit::SetBody {
                target,
                body: body.to_string(),
            }),
            Err(NoteEditError::NotRepresentable)
        );
    }
    let mut new = pr_note("kyle", "Two\nlines", "x");
    assert_eq!(
        doc.apply(NoteEdit::Add(new.clone())),
        Err(NoteEditError::NotRepresentable)
    );
    new.heading = "Fine".to_string();
    new.snippet = Some((0..9).map(|i| i.to_string()).collect());
    assert_eq!(
        doc.apply(NoteEdit::Add(new)),
        Err(NoteEditError::SnippetTooLong)
    );
    assert_eq!(doc.render(), THREE_NOTES);

    let mut open = NotesDoc::parse("## A\n```\n");
    assert_eq!(
        open.apply(NoteEdit::Add(pr_note("kyle", "B", "x"))),
        Err(NoteEditError::OpenFence)
    );
}

#[test]
fn adding_to_an_empty_file_writes_the_title() {
    let new = NewNote {
        author: "kyle".to_string(),
        heading: "Rounds half-up".to_string(),
        anchor: NoteAnchor::Line {
            path: "src/money.rs".to_string(),
            line: 42,
            end_line: Some(44),
            side: Side::Right,
            sha: "9f3c2ab1".to_string(),
        },
        snippet: Some(vec![
            "    let cents = (amount * 100.0).round();".to_string(),
        ]),
        state: Some(NoteState::Draft),
        body: "Rounds half-up, the spec says half-even.\n".to_string(),
    };
    let mut doc = NotesDoc::parse("").with_title(key());
    doc.apply(NoteEdit::Add(new.clone())).unwrap();
    let expected = "# Review notes: acme/billing#418\n\n## Rounds half-up\nfile: src/money.rs:42-44, new, 9f3c2ab1\nid: n1 · by: kyle · state: draft\n```snippet\n    let cents = (amount * 100.0).round();\n```\n\nRounds half-up, the spec says half-even.\n";
    assert_eq!(doc.render(), expected);
    assert_eq!(
        edit_notes_text("", Some(&key()), NoteEdit::Add(new)).unwrap(),
        expected
    );

    let added = edit_notes_text(
        expected,
        None,
        NoteEdit::Add(pr_note("kyle", "Second", "PR-wide.")),
    )
    .unwrap();
    assert_eq!(
        added,
        format!("{expected}\n## Second\nfile: pr\nid: n2 · by: kyle\nPR-wide.\n")
    );
}

#[test]
fn adding_after_a_missing_final_newline_only_appends() {
    let title_only = "# Review notes: acme/billing#418";
    let added = edit_notes_text(
        title_only,
        Some(&key()),
        NoteEdit::Add(pr_note("kyle", "A", "x")),
    )
    .unwrap();
    assert_eq!(
        added,
        format!("{title_only}\n\n## A\nfile: pr\nid: n1 · by: kyle\nx\n")
    );

    let text = "## Old\nlast line";
    let added = edit_notes_text(text, None, NoteEdit::Add(pr_note("kyle", "A", "x"))).unwrap();
    assert_eq!(
        added,
        format!("{text}\n\n## A\nfile: pr\nid: n1 · by: kyle\nx\n")
    );

    let crlf_text = "## Old\r\nlast line";
    let added = edit_notes_text(crlf_text, None, NoteEdit::Add(pr_note("kyle", "A", "x"))).unwrap();
    assert_eq!(
        added,
        format!("{crlf_text}\r\n\r\n## A\r\nfile: pr\r\nid: n1 · by: kyle\r\nx\r\n")
    );
}

#[test]
fn states_anchors_and_sides_read_back() {
    for state in [
        NoteState::Draft,
        NoteState::Posting("12:00".to_string()),
        NoteState::Posted("https://x/y".to_string()),
        NoteState::Stale,
        NoteState::Discarded,
    ] {
        assert_eq!(NoteState::parse(&state.to_string()), Some(state));
    }
    for bad in ["", "posting", "posted ", "drafted", "Draft"] {
        assert_eq!(NoteState::parse(bad), None, "{bad}");
    }
    for side in [Side::Left, Side::Right] {
        assert_eq!(parse_side_word(side_word(side)), Some(side));
    }
    for anchor in [
        "pr",
        "src/a.rs:1, new, a1",
        "dir, with comma/a.rs:3-9, old, ABC",
    ] {
        assert_eq!(NoteAnchor::parse(anchor).unwrap().to_string(), anchor);
    }
}

#[test]
fn a_stale_target_with_a_twin_note_is_rejected() {
    let mut doc = NotesDoc::parse("## Nit\n\nFirst.\n\n## Nit\n\nSecond.\n\n## C\n\nThird.\n");
    let stale = doc.note_ref(0).unwrap();
    doc.apply(NoteEdit::Remove {
        target: stale.clone(),
    })
    .unwrap();
    // The second `## Nit` is now at index 0 with the same heading and no id.
    let before = doc.render();
    assert_eq!(
        doc.apply(NoteEdit::Remove { target: stale }),
        Err(NoteEditError::TargetMismatch { index: 0 })
    );
    assert_eq!(doc.render(), before);

    // Same index, same heading, but the text changed since the ref was taken.
    let target = doc.note_ref(0).unwrap();
    doc.apply(NoteEdit::SetBody {
        target: target.clone(),
        body: "Changed.".to_string(),
    })
    .unwrap();
    assert_eq!(
        doc.apply(NoteEdit::Remove { target }),
        Err(NoteEditError::TargetMismatch { index: 0 })
    );
}

#[test]
fn the_next_id_overflow_is_an_error() {
    let mut doc = NotesDoc::parse("## A\nid: n18446744073709551615\n");
    assert_eq!(doc.next_id(), Err(NoteEditError::IdOverflow));
    assert_eq!(
        doc.apply(NoteEdit::Add(pr_note("kyle", "New", "x"))),
        Err(NoteEditError::IdOverflow)
    );
    let target = doc.note_ref(0).unwrap();
    assert_eq!(
        doc.apply(NoteEdit::SetState {
            target,
            state: NoteState::Draft,
        }),
        Err(NoteEditError::IdOverflow)
    );
}
