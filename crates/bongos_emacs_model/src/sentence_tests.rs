use crate::sentence::*;

const PROSE: SentenceContext = SentenceContext {
    kind: TextKind::Prose,
    regions: &[],
};
const CODE: SentenceContext = SentenceContext {
    kind: TextKind::Code,
    regions: &[],
};
const MARKDOWN: SentenceContext = SentenceContext {
    kind: TextKind::Markdown,
    regions: &[],
};

/// Walks forward from 0 with `sentence_end` and returns the trimmed slices.
fn forward(text: &str, ctx: &SentenceContext) -> Vec<String> {
    let mut out = Vec::new();
    let mut pos = 0;
    loop {
        let end = sentence_end(text, pos, ctx);
        if end == pos {
            break;
        }
        let piece = text[pos..end].trim();
        if !piece.is_empty() {
            out.push(piece.to_string());
        }
        pos = end;
    }
    out
}

/// Walks backward from the end with `sentence_start`, returns the stops.
fn backward_stops(text: &str, ctx: &SentenceContext) -> Vec<usize> {
    let mut out = Vec::new();
    let mut pos = text.len();
    while pos > 0 {
        pos = sentence_start(text, pos, ctx);
        out.push(pos);
    }
    out
}

/// Every forward stop must round-trip back to the start of its sentence.
fn assert_round_trip(text: &str, ctx: &SentenceContext) {
    let mut pos = 0;
    loop {
        let end = sentence_end(text, pos, ctx);
        if end == pos || text[pos..].trim().is_empty() {
            break;
        }
        let start = sentence_start(text, end, ctx);
        assert!(start < end);
        assert_eq!(sentence_end(text, start, ctx), end, "text: {text:?}");
        pos = end;
    }
}

#[test]
fn prose_terminators_and_closing_quote() {
    let text = "Hello there. Is it? Yes! He said \"go.\" Done";
    assert_eq!(
        forward(text, &PROSE),
        ["Hello there.", "Is it?", "Yes!", "He said \"go.\"", "Done"]
    );
    assert_eq!(sentence_end(text, 0, &PROSE), 12);
    assert_eq!(sentence_end(text, 12, &PROSE), 19);
    assert_eq!(sentence_start(text, 19, &PROSE), 13);
    assert_eq!(sentence_start(text, 13, &PROSE), 0);
    assert_eq!(sentence_start(text, 5, &PROSE), 0);
    assert_round_trip(text, &PROSE);
    assert_eq!(backward_stops(text, &PROSE).len(), 5);
}

#[test]
fn prose_period_inside_word_is_not_a_boundary() {
    assert_eq!(
        forward("Version 1.5 is out. Yes", &PROSE),
        ["Version 1.5 is out.", "Yes"]
    );
    assert_eq!(
        forward("He left (really.) Next", &PROSE),
        ["He left (really.)", "Next"]
    );
}

#[test]
fn blank_line_ends_a_sentence() {
    let text = "first line\nstill first\n \n\nsecond one.";
    assert_eq!(
        forward(text, &PROSE),
        ["first line\nstill first", "second one."]
    );
    assert_eq!(
        sentence_end(text, 0, &PROSE),
        "first line\nstill first".len()
    );
    assert_eq!(
        sentence_start(text, text.len(), &PROSE),
        text.find("second").unwrap()
    );
    assert_round_trip(text, &PROSE);
}

#[test]
fn eg_is_a_boundary() {
    let text = "Use tools, e.g. a hammer. Then rest";
    assert_eq!(
        forward(text, &PROSE),
        ["Use tools, e.g.", "a hammer.", "Then rest"]
    );
}

#[test]
fn kotlin_statements_on_lines_and_with_semicolons() {
    let text = "val a = 1\nval b = 2; val c = 3\nprintln(a)\n";
    assert_eq!(
        forward(text, &CODE),
        ["val a = 1", "val b = 2;", "val c = 3", "println(a)"]
    );
    assert_eq!(sentence_end(text, 0, &CODE), 9);
    assert_eq!(sentence_end(text, 9, &CODE), 20);
    assert_eq!(sentence_start(text, 20, &CODE), 10);
    assert_round_trip(text, &CODE);
}

#[test]
fn kotlin_operator_and_open_bracket_continue_a_statement() {
    let text = "val x = 1 +\n    2\nfoo(a,\n    b)\nval y = \"}\"";
    let regions = [(text.find('"').unwrap()..text.len(), RegionKind::String)];
    let ctx = SentenceContext {
        kind: TextKind::Code,
        regions: &regions,
    };
    assert_eq!(
        forward(text, &ctx),
        ["val x = 1 +\n    2", "foo(a,\n    b)", "val y = \"}\""]
    );
}

#[test]
fn kotlin_chained_call_is_one_sentence() {
    let text = "val r = foo()\n    .bar()\n    ?.baz()\n    ?: other\nnext()";
    assert_eq!(
        forward(text, &CODE),
        [
            "val r = foo()\n    .bar()\n    ?.baz()\n    ?: other",
            "next()"
        ]
    );
    assert_round_trip(text, &CODE);
}

#[test]
fn kotlin_closing_brace_ends_a_sentence() {
    let text = "fun f() {\n    a()\n    b()\n}\nval z = 1\nif (x) { y() } else { w() }";
    assert_eq!(
        forward(text, &CODE),
        [
            "fun f() {\n    a()\n    b()\n}",
            "val z = 1",
            "if (x) { y() }",
            "else { w() }"
        ]
    );
    assert_eq!(
        sentence_end(text, 0, &CODE),
        text.find("}\nval").unwrap() + 1
    );
    assert_round_trip(text, &CODE);
}

#[test]
fn comment_region_sentence_runs_across_line_markers() {
    let text = "val a = 1\n// This is a long\n// comment. And more\n// text here.\nval b = 2\n";
    let start = text.find("//").unwrap();
    let end = text.find("\nval b").unwrap();
    let regions = [(start..end, RegionKind::Comment)];
    let ctx = SentenceContext {
        kind: TextKind::Code,
        regions: &regions,
    };
    let first_end = text.find("comment.").unwrap() + "comment.".len();
    assert_eq!(sentence_end(text, 9, &ctx), first_end);
    assert_eq!(sentence_end(text, first_end, &ctx), end);
    assert_eq!(sentence_start(text, first_end, &ctx), start + 3);
    assert_eq!(sentence_start(text, end, &ctx), text.find("And").unwrap());
    assert_eq!(
        forward(text, &ctx),
        [
            "val a = 1",
            "// This is a long\n// comment.",
            "And more\n// text here.",
            "val b = 2"
        ]
    );
}

#[test]
fn markdown_heading_table_fence_and_fenced_code() {
    let text = "# Title\nSome words. More words\nhere.\n| a | b |\n```kotlin\nval a = 1\nfoo()\n  .bar()\n```\n- item one. item two\n";
    assert_eq!(
        forward(text, &MARKDOWN),
        [
            "# Title",
            "Some words.",
            "More words\nhere.",
            "| a | b |",
            "```kotlin",
            "val a = 1",
            "foo()\n  .bar()",
            "```",
            "- item one.",
            "item two"
        ]
    );
    assert_eq!(sentence_end(text, 0, &MARKDOWN), 7);
    assert_round_trip(text, &MARKDOWN);
}

#[test]
fn buffer_start_and_end_stop() {
    for ctx in [&PROSE, &CODE, &MARKDOWN] {
        assert_eq!(sentence_end("", 0, ctx), 0);
        assert_eq!(sentence_start("", 0, ctx), 0);
        assert_eq!(sentence_end("", 5, ctx), 0);
        assert_eq!(sentence_start("", 5, ctx), 0);
        assert_eq!(sentence_end("  \n ", 0, ctx), 4);
        assert_eq!(sentence_start("  \n ", 4, ctx), 0);
        assert_eq!(sentence_end("One. Two.", 99, ctx), 9);
        assert_eq!(sentence_start("One. Two.", 0, ctx), 0);
        assert_eq!(sentence_end("One. Two.  ", 9, ctx), 11);
    }
    assert_eq!(sentence_start("One. Two.", 99, &PROSE), 5);
}

#[test]
fn multibyte_offsets_stay_on_char_boundaries() {
    let text = "Héllo wörld. Ünï ça? 日本語。 Fin";
    let first = "Héllo wörld.".len();
    assert_eq!(sentence_end(text, 0, &PROSE), first);
    // Offset 2 is inside the two-byte 'é'.
    assert_eq!(sentence_end(text, 2, &PROSE), first);
    assert_eq!(sentence_start(text, 2, &PROSE), 0);
    assert_eq!(sentence_start(text, first + 3, &PROSE), first + 1);
    for offset in 0..=text.len() + 2 {
        assert!(text.is_char_boundary(sentence_end(text, offset, &PROSE)));
        assert!(text.is_char_boundary(sentence_start(text, offset, &PROSE)));
    }
    assert_round_trip(text, &PROSE);
}
