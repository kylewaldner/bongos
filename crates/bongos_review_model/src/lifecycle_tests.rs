use crate::lifecycle::{
    NoteStatus, OUTDATED_THREADS_ONLY, Relocation, ThreadPlace, TransitionError, anchor_thread,
    anchor_threads, effective_status, fold_into_body, relocate,
};
use crate::notes::{NoteAnchor, NotesDoc, body_hash};
use crate::types::{FileStatus, PrFile, Side, Thread, ThreadState};

fn note_text(state: &str, body: &str, checked: Option<&str>) -> String {
    let verdict = checked
        .map(|hash| format!("\n### Verdict\nby: agent · checked: {hash}\nFine.\n"))
        .unwrap_or_default();
    format!(
        "## A note\nfile: src/a.rs:2, new, abc123\nid: n1 · by: kyle · state: {state}\n\n{body}\n{verdict}"
    )
}

fn status_of(text: &str) -> NoteStatus {
    let doc = NotesDoc::parse(text);
    effective_status(doc.note(0).expect("one note"))
}

fn line_anchor(side: Side) -> NoteAnchor {
    NoteAnchor::Line {
        path: "src/a.rs".to_string(),
        line: 2,
        end_line: None,
        side,
        sha: "old1".to_string(),
    }
}

fn snippet(lines: &[&str]) -> Vec<String> {
    lines.iter().map(|l| l.to_string()).collect()
}

fn moved(line: u32, end_line: Option<u32>, side: Side) -> Relocation {
    Relocation::Moved(NoteAnchor::Line {
        path: "src/a.rs".to_string(),
        line,
        end_line,
        side,
        sha: "new2".to_string(),
    })
}

fn pr_file(path: &str) -> PrFile {
    PrFile {
        path: path.to_string(),
        old_path: None,
        status: FileStatus::Modified,
        added: 1,
        removed: 1,
        old_oid: "a".to_string(),
        new_oid: "b".to_string(),
        binary: false,
    }
}

fn thread(path: &str, line: Option<u32>, outdated: bool, side: Side, hunk: &str) -> Thread {
    Thread {
        id: format!("t-{path}"),
        path: path.to_string(),
        line,
        start_line: None,
        original_line: Some(9),
        side,
        state: ThreadState::Open,
        outdated,
        diff_hunk: hunk.to_string(),
        comments: Vec::new(),
    }
}

const HUNK: &str = "@@ -1,4 +1,4 @@\n one\n-two\n+three\n four\n+five";

#[test]
fn editing_a_checked_body_makes_it_draft() {
    let hash = body_hash("Rounds up.");
    let checked = note_text("draft", "Rounds up.", Some(&hash));
    assert_eq!(status_of(&checked), NoteStatus::Checked);
    let edited = note_text("draft", "Rounds down.", Some(&hash));
    assert_eq!(status_of(&edited), NoteStatus::Draft);
    assert_eq!(
        status_of(&note_text("posted https://x/1", "b", Some("0000"))),
        NoteStatus::Posted("https://x/1".to_string())
    );
    assert_eq!(status_of(&note_text("stale", "b", None)), NoteStatus::Stale);
    assert!(status_of(&note_text("discarded", "b", None)).is_discarded());
}

#[test]
fn transitions_refuse_illegal_moves() {
    assert_eq!(NoteStatus::Draft.check(), Ok(NoteStatus::Checked));
    assert!(NoteStatus::Discarded.check().is_err());
    assert_eq!(NoteStatus::Checked.discard(), Ok(NoteStatus::Discarded));
    assert_eq!(
        NoteStatus::Discarded.discard(),
        Err(TransitionError::AlreadyDiscarded)
    );
    assert_eq!(NoteStatus::Draft.mark_stale(), Ok(NoteStatus::Stale));
    assert!(NoteStatus::Posted("u".to_string()).mark_stale().is_err());
    let posting = NoteStatus::Checked
        .start_posting("t")
        .expect("checked posts");
    assert_eq!(posting.posted("u"), Ok(NoteStatus::Posted("u".to_string())));
    assert!(NoteStatus::Draft.start_posting("t").is_err());
    assert!(NoteStatus::Draft.posted("u").is_err());
}

#[test]
fn a_snippet_found_once_moves_the_range_and_sha() {
    let text = "a\nb\nlet x = 1;\nlet y = 2;\nc\n";
    let found = relocate(
        &line_anchor(Side::Right),
        &NoteStatus::Draft,
        &snippet(&["let x = 1;", "let y = 2;"]),
        text,
        "new2",
    );
    assert_eq!(found, moved(3, Some(4), Side::Right));
    let single = relocate(
        &line_anchor(Side::Right),
        &NoteStatus::Checked,
        &snippet(&["c"]),
        "a\r\nc\r\n",
        "new2",
    );
    assert_eq!(single, moved(2, None, Side::Right));
}

#[test]
fn zero_matches_give_stale() {
    let outcome = relocate(
        &line_anchor(Side::Right),
        &NoteStatus::Draft,
        &snippet(&["gone"]),
        "a\nb\n",
        "new2",
    );
    assert_eq!(outcome, Relocation::Stale);
    let empty = relocate(
        &line_anchor(Side::Right),
        &NoteStatus::Draft,
        &[],
        "a\n",
        "new2",
    );
    assert_eq!(empty, Relocation::Stale);
}

#[test]
fn two_matches_give_stale() {
    let outcome = relocate(
        &line_anchor(Side::Right),
        &NoteStatus::Draft,
        &snippet(&["x"]),
        "x\ny\nx\n",
        "new2",
    );
    assert_eq!(outcome, Relocation::Stale);
}

#[test]
fn an_old_side_note_relocates_against_base_text() {
    let outcome = relocate(
        &line_anchor(Side::Left),
        &NoteStatus::Checked,
        &snippet(&["old line"]),
        "x\ny\nold line\n",
        "new2",
    );
    assert_eq!(outcome, moved(3, None, Side::Left));
}

#[test]
fn posted_and_discarded_notes_are_never_relocated() {
    let lines = snippet(&["x"]);
    for status in [
        NoteStatus::Posted("u".to_string()),
        NoteStatus::Posting("t".to_string()),
        NoteStatus::Discarded,
    ] {
        let outcome = relocate(&line_anchor(Side::Right), &status, &lines, "x\n", "new2");
        assert_eq!(outcome, Relocation::NotRelocated);
    }
    let pr = relocate(&NoteAnchor::Pr, &NoteStatus::Draft, &lines, "x\n", "new2");
    assert_eq!(pr, Relocation::NotRelocated);
}

#[test]
fn an_outdated_thread_anchors_by_its_hunk_else_at_the_file_top() {
    let file = pr_file("src/a.rs");
    let t = thread("src/a.rs", None, true, Side::Right, HUNK);
    // Right side keeps context and added lines: four, three... last three are "three", "four", "five".
    let head = "zero\nthree\nfour\nfive\nsix\n";
    let anchor = anchor_thread(&t, Some(&file), head, "");
    assert_eq!(
        anchor.place,
        ThreadPlace::Line {
            line: 4,
            side: Side::Right,
            label: Some("outdated, originally line 9".to_string()),
        }
    );
    let anchor = anchor_thread(&t, Some(&file), "unrelated\n", "");
    assert_eq!(
        anchor.place,
        ThreadPlace::FileTop {
            quote: HUNK.to_string()
        }
    );
    let current = thread("src/a.rs", Some(7), false, Side::Right, HUNK);
    assert_eq!(
        anchor_thread(&current, Some(&file), "", "").place,
        ThreadPlace::Line {
            line: 7,
            side: Side::Right,
            label: None
        }
    );
}

#[test]
fn a_thread_on_a_file_that_left_the_diff_is_file_only() {
    let t = thread("gone.rs", Some(3), false, Side::Right, HUNK);
    let anchor = anchor_thread(&t, None, "", "");
    assert_eq!(anchor.path, "gone.rs");
    assert_eq!(
        anchor.place,
        ThreadPlace::FileOnly {
            label: OUTDATED_THREADS_ONLY
        }
    );
}

#[test]
fn folded_body_lines_read_path_line_text() {
    let text = format!(
        "{}\n{}\n{}",
        note_text("stale", "Needs a test.", None),
        note_text("draft", "Kept.", None).replace("src/a.rs:2", "src/b.rs:5"),
        note_text("draft", "File left.", None).replace("src/a.rs:2", "src/c.rs:7"),
    );
    let doc = NotesDoc::parse(&text);
    let files = [pr_file("src/a.rs"), pr_file("src/b.rs")];
    let folded = fold_into_body(doc.notes(), &files);
    assert_eq!(
        folded.lines,
        vec![
            "`src/a.rs:2`: Needs a test.".to_string(),
            "`src/c.rs:7`: File left.".to_string()
        ]
    );
    assert_eq!(
        folded.notice().as_deref(),
        Some("2 notes will be added to the summary")
    );
}

#[test]
fn thread_count_equals_anchor_count() {
    let files = [pr_file("a.rs"), pr_file("b.rs")];
    let threads = vec![
        thread("a.rs", Some(1), false, Side::Right, HUNK),
        thread("a.rs", None, true, Side::Right, HUNK),
        thread("b.rs", None, true, Side::Left, ""),
        thread("gone.rs", None, true, Side::Right, HUNK),
    ];
    let anchors = anchor_threads(&threads, |t| {
        (files.iter().find(|f| f.path == t.path), "", "")
    });
    assert_eq!(anchors.len(), threads.len());
}
