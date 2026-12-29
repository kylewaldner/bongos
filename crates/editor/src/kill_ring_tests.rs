use crate::{
    ClipboardSelection, Copy, Cut, KillRingCut, KillRingYank, Paste,
    editor_tests::init_test,
    kill_ring::{self, capture_clipboard, clipboard_item, ignore_clipboard_text},
    test::editor_test_context::EditorTestContext,
};
use bongos_emacs_model::kill_ring::{Entry, EntryKind, Piece};
use gpui::{ClipboardItem, TestAppContext};

fn ring_texts(cx: &mut EditorTestContext) -> Vec<String> {
    cx.update(|_, cx| {
        let Some(ring) = kill_ring::read(cx) else {
            return Vec::new();
        };
        (0..ring.len())
            .filter_map(|ix| ring.get(ix).map(|entry| entry.text.clone()))
            .collect()
    })
}

fn newest(cx: &mut EditorTestContext) -> Option<Entry> {
    cx.update(|_, cx| kill_ring::read(cx).and_then(|ring| ring.newest().cloned()))
}

fn shape(entry: &Entry) -> Vec<(usize, bool)> {
    entry
        .pieces
        .iter()
        .map(|piece| (piece.len, piece.is_entire_line))
        .collect()
}

fn piece(len: usize, is_entire_line: bool) -> Piece {
    Piece {
        len,
        is_entire_line,
        first_line_indent: 0,
        origin: None,
    }
}

#[gpui::test]
async fn test_kill_ring_cut_pushes_and_yank_inserts_newest(cx: &mut TestAppContext) {
    init_test(cx, |_| {});
    let mut cx = EditorTestContext::new(cx).await;

    cx.set_state("ˇone\ntwo\nthree\nend");
    let generation = cx.update(|_, cx| kill_ring::generation(cx));
    for _ in 0..3 {
        cx.update_editor(|e, window, cx| e.kill_ring_cut(&KillRingCut, window, cx));
        cx.update_editor(|e, window, cx| e.kill_ring_cut(&KillRingCut, window, cx));
    }
    cx.assert_editor_state("ˇend");
    assert_eq!(
        ring_texts(&mut cx),
        ["\n", "three", "\n", "two", "\n", "one"]
    );
    assert!(cx.update(|_, cx| kill_ring::generation(cx)) > generation);

    cx.update(|_, cx| kill_ring::update(cx, |ring| *ring = Default::default()));
    cx.set_state("ˇa");
    cx.update_editor(|e, window, cx| e.kill_ring_cut(&KillRingCut, window, cx));
    cx.set_state("ˇb");
    cx.update_editor(|e, window, cx| e.kill_ring_cut(&KillRingCut, window, cx));
    cx.set_state("ˇc");
    cx.update_editor(|e, window, cx| e.kill_ring_cut(&KillRingCut, window, cx));
    assert_eq!(ring_texts(&mut cx), ["c", "b", "a"]);

    cx.set_state("xˇy");
    cx.update_editor(|e, window, cx| e.kill_ring_yank(&KillRingYank, window, cx));
    cx.assert_editor_state("xcˇy");
    assert_eq!(
        cx.read_from_clipboard().and_then(|item| item.text()),
        Some("c".to_string())
    );
}

#[gpui::test]
async fn test_set_kill_ring_text_pushes(cx: &mut TestAppContext) {
    init_test(cx, |_| {});
    let mut cx = EditorTestContext::new(cx).await;

    cx.set_state("ˇ");
    cx.update_editor(|e, _, cx| e.set_kill_ring_text("first", cx));
    cx.update_editor(|e, _, cx| e.set_kill_ring_text("second", cx));
    assert_eq!(ring_texts(&mut cx), ["second", "first"]);
    assert_eq!(newest(&mut cx), Some(Entry::plain("second".to_string())));
    assert_eq!(
        cx.update(|_, cx| kill_ring::yank_text(cx)),
        Some("second".to_string())
    );
}

#[gpui::test]
async fn test_cut_and_copy_push_with_metadata(cx: &mut TestAppContext) {
    init_test(cx, |_| {});
    let mut cx = EditorTestContext::new(cx).await;

    cx.set_state("«one ˇ»two «three ˇ»four");
    cx.update_editor(|e, window, cx| e.cut(&Cut, window, cx));
    let entry = newest(&mut cx).unwrap();
    assert_eq!(entry.text, "one \nthree ");
    assert_eq!(shape(&entry), [(4, false), (6, false)]);
    assert!(!entry.secret);

    cx.set_state("  first\nsecˇond\nthiˇrd");
    cx.update_editor(|e, window, cx| e.copy(&Copy, window, cx));
    let entry = newest(&mut cx).unwrap();
    assert_eq!(entry.text, "second\nthird\n");
    assert_eq!(shape(&entry), [(7, true), (6, true)]);
    assert_eq!(ring_texts(&mut cx).len(), 2);
    assert_eq!(
        cx.read_from_clipboard().and_then(|item| item.text()),
        Some("second\nthird\n".to_string())
    );

    cx.set_state("«  indented\n  block ˇ»");
    cx.update_editor(|e, window, cx| e.copy_and_trim(&crate::CopyAndTrim, window, cx));
    assert_eq!(ring_texts(&mut cx).len(), 3);
    assert_eq!(
        newest(&mut cx).map(|entry| entry.text),
        cx.read_from_clipboard().and_then(|item| item.text())
    );
}

#[gpui::test]
async fn test_masked_editor_pushes_nothing(cx: &mut TestAppContext) {
    init_test(cx, |_| {});
    let mut cx = EditorTestContext::new(cx).await;

    cx.update_editor(|e, _, cx| e.set_kill_ring_text("kept", cx));
    cx.update_editor(|e, _, cx| e.set_masked(true, cx));
    assert!(cx.update_editor(|e, _, cx| e.is_masked(cx)));

    cx.set_state("«secretˇ» rest");
    cx.update_editor(|e, window, cx| e.copy(&Copy, window, cx));
    assert_eq!(ring_texts(&mut cx), ["kept"]);
    assert!(!cx.update(|_, cx| capture_clipboard(cx)));
    assert_eq!(ring_texts(&mut cx), ["kept"]);

    cx.set_state("«hunter2ˇ» rest");
    cx.update_editor(|e, window, cx| e.cut(&Cut, window, cx));
    assert_eq!(ring_texts(&mut cx), ["kept"]);
    assert_eq!(
        cx.read_from_clipboard().and_then(|item| item.text()),
        Some("hunter2".to_string())
    );
    assert!(!cx.update(|_, cx| capture_clipboard(cx)));

    cx.set_state("ˇpassword\nnext");
    cx.update_editor(|e, window, cx| e.kill_ring_cut(&KillRingCut, window, cx));
    assert_eq!(ring_texts(&mut cx), ["kept"]);
    assert_eq!(
        cx.read_from_clipboard().and_then(|item| item.text()),
        Some("hunter2".to_string())
    );
}

#[gpui::test]
async fn test_capture_concealed_clipboard(cx: &mut TestAppContext) {
    init_test(cx, |_| {});
    let mut cx = EditorTestContext::new(cx).await;

    // A password manager's copy is captured as a secret entry.
    cx.write_concealed_to_clipboard(ClipboardItem::new_string("hunter2".to_string()));
    assert!(cx.update(|_, cx| capture_clipboard(cx)));
    let entry = newest(&mut cx).unwrap();
    assert_eq!(entry.text, "hunter2");
    assert!(entry.secret);

    // An ordinary copy that follows is not secret.
    cx.write_to_clipboard(ClipboardItem::new_string("plain".to_string()));
    assert!(cx.update(|_, cx| capture_clipboard(cx)));
    let entry = newest(&mut cx).unwrap();
    assert_eq!(entry.text, "plain");
    assert!(!entry.secret);
    assert_eq!(ring_texts(&mut cx), ["plain", "hunter2"]);
}

#[gpui::test]
async fn test_capture_clipboard(cx: &mut TestAppContext) {
    init_test(cx, |_| {});
    let mut cx = EditorTestContext::new(cx).await;

    // Nothing on the clipboard, then empty text.
    assert!(!cx.update(|_, cx| capture_clipboard(cx)));
    cx.write_to_clipboard(ClipboardItem::new_string(String::new()));
    assert!(!cx.update(|_, cx| capture_clipboard(cx)));
    assert!(ring_texts(&mut cx).is_empty());

    // New text is pushed once; equal to the newest is not pushed again.
    cx.write_to_clipboard(ClipboardItem::new_string("outside".to_string()));
    assert!(cx.update(|_, cx| capture_clipboard(cx)));
    assert!(!cx.update(|_, cx| capture_clipboard(cx)));
    assert_eq!(ring_texts(&mut cx), ["outside"]);

    // Ignored text is not pushed.
    cx.update(|_, cx| ignore_clipboard_text("private", cx));
    cx.write_to_clipboard(ClipboardItem::new_string("private".to_string()));
    assert!(!cx.update(|_, cx| capture_clipboard(cx)));
    assert_eq!(ring_texts(&mut cx), ["outside"]);

    // Metadata written by an editor is kept, with each piece's origin.
    let selections = vec![
        ClipboardSelection {
            len: 2,
            is_entire_line: false,
            first_line_indent: 4,
            file_path: Some("/root/a.rs".into()),
            line_range: Some(3..=3),
        },
        ClipboardSelection {
            len: 3,
            is_entire_line: true,
            first_line_indent: 0,
            file_path: None,
            line_range: None,
        },
    ];
    cx.write_to_clipboard(ClipboardItem::new_string_with_json_metadata(
        "ab\ncd\n".to_string(),
        selections,
    ));
    assert!(cx.update(|_, cx| capture_clipboard(cx)));
    let entry = newest(&mut cx).unwrap();
    assert_eq!(entry.text, "ab\ncd\n");
    assert_eq!(entry.piece_texts(), ["ab", "cd\n"]);
    assert_eq!(entry.pieces[0].first_line_indent, 4);
    let origin = entry.pieces[0].origin.clone().unwrap();
    assert_eq!(origin.path, std::path::PathBuf::from("/root/a.rs"));
    assert_eq!(origin.lines, 3..=3);
    assert!(entry.pieces[1].is_entire_line);
    assert_eq!(entry.pieces[1].origin, None);

    // Metadata that does not fit the text gives one plain piece.
    let selections = vec![ClipboardSelection {
        len: 99,
        is_entire_line: false,
        first_line_indent: 0,
        file_path: None,
        line_range: None,
    }];
    cx.write_to_clipboard(ClipboardItem::new_string_with_json_metadata(
        "short".to_string(),
        selections,
    ));
    assert!(cx.update(|_, cx| capture_clipboard(cx)));
    assert_eq!(newest(&mut cx), Some(Entry::plain("short".to_string())));
}

#[gpui::test]
async fn test_clipboard_item_is_pasted_per_caret(cx: &mut TestAppContext) {
    init_test(cx, |_| {});
    let mut cx = EditorTestContext::new(cx).await;

    let entry = Entry::from_pieces(
        &[
            "one".to_string(),
            "two\nlines".to_string(),
            "three".to_string(),
        ],
        vec![piece(0, false), piece(0, false), piece(0, false)],
    );
    let item = clipboard_item(&entry);
    assert_eq!(kill_ring::entry_from_clipboard(&item), Some(entry));
    cx.write_to_clipboard(item);

    cx.set_state("a ˇ\nb ˇ\nc ˇ");
    cx.update_editor(|e, window, cx| e.paste(&Paste, window, cx));
    cx.assert_editor_state("a oneˇ\nb two\nlinesˇ\nc threeˇ");
}

#[gpui::test]
async fn test_cut_to_end_of_line_pushes_to_ring(cx: &mut TestAppContext) {
    init_test(cx, |_| {});
    let mut cx = EditorTestContext::new(cx).await;

    cx.set_state("one ˇtwo\nthree");
    cx.update_editor(|e, window, cx| {
        e.cut_to_end_of_line(
            &crate::actions::CutToEndOfLine {
                stop_at_newlines: false,
            },
            window,
            cx,
        )
    });
    assert_eq!(ring_texts(&mut cx), ["two"]);

    cx.update_editor(|e, _, cx| e.set_masked(true, cx));
    cx.set_state("ˇsecret\nnext");
    cx.update_editor(|e, window, cx| {
        e.cut_to_end_of_line(
            &crate::actions::CutToEndOfLine {
                stop_at_newlines: false,
            },
            window,
            cx,
        )
    });
    assert_eq!(ring_texts(&mut cx), ["two"]);
}

#[gpui::test]
async fn test_set_kill_ring_text_yanks_one_line_per_caret(cx: &mut TestAppContext) {
    init_test(cx, |_| {});
    let mut cx = EditorTestContext::new(cx).await;

    cx.update_editor(|e, _, cx| e.set_kill_ring_text("a\nb\nc", cx));
    cx.set_state("ˇ1\nˇ2\nˇ3");
    cx.update_editor(|e, window, cx| e.kill_ring_yank(&KillRingYank, window, cx));
    cx.assert_editor_state("aˇ1\nbˇ2\ncˇ3");
}

#[gpui::test]
async fn test_kill_ring_cut_with_nothing_to_cut_pushes_nothing(cx: &mut TestAppContext) {
    init_test(cx, |_| {});
    let mut cx = EditorTestContext::new(cx).await;

    cx.update_editor(|e, _, cx| e.set_kill_ring_text("kept", cx));
    cx.write_to_clipboard(ClipboardItem::new_string("outside".to_string()));
    cx.set_state("ˇ");
    cx.update_editor(|e, window, cx| e.kill_ring_cut(&KillRingCut, window, cx));
    assert_eq!(ring_texts(&mut cx), ["kept"]);
    assert_eq!(
        cx.read_from_clipboard().and_then(|item| item.text()),
        Some("outside".to_string())
    );
}

#[gpui::test]
async fn test_yank_text_reads_the_clipboard_without_capturing(cx: &mut TestAppContext) {
    init_test(cx, |_| {});
    let mut cx = EditorTestContext::new(cx).await;
    let yank_text = |cx: &mut EditorTestContext| cx.update(|_, cx| kill_ring::yank_text(cx));
    let generation = |cx: &mut EditorTestContext| cx.update(|_, cx| kill_ring::generation(cx));

    // Nothing in the ring and nothing on the clipboard.
    assert_eq!(yank_text(&mut cx), None);
    cx.write_to_clipboard(ClipboardItem::new_string(String::new()));
    assert_eq!(yank_text(&mut cx), None);

    // Text from another app is what a yank would insert, though nothing was captured.
    cx.write_to_clipboard(ClipboardItem::new_string("outside".to_string()));
    assert_eq!(yank_text(&mut cx), Some("outside".to_string()));
    assert!(ring_texts(&mut cx).is_empty());
    assert_eq!(generation(&mut cx), 0);

    // Clipboard text equal to the newest entry gives that entry.
    assert!(cx.update(|_, cx| capture_clipboard(cx)));
    let before = generation(&mut cx);
    assert_eq!(yank_text(&mut cx), Some("outside".to_string()));

    // A different clipboard text wins over the newest entry, and the ring stays as it was.
    cx.write_to_clipboard(ClipboardItem::new_string("newer".to_string()));
    assert_eq!(yank_text(&mut cx), Some("newer".to_string()));
    assert_eq!(ring_texts(&mut cx), ["outside"]);
    assert_eq!(generation(&mut cx), before);

    // Ignored text is skipped, and so is empty text.
    cx.update(|_, cx| ignore_clipboard_text("private", cx));
    cx.write_to_clipboard(ClipboardItem::new_string("private".to_string()));
    assert_eq!(yank_text(&mut cx), Some("outside".to_string()));
    cx.write_to_clipboard(ClipboardItem::new_string(String::new()));
    assert_eq!(yank_text(&mut cx), Some("outside".to_string()));
    assert_eq!(ring_texts(&mut cx), ["outside"]);
    assert_eq!(generation(&mut cx), before);
}

#[gpui::test]
async fn test_capture_keeps_the_pieces_of_an_editor_copy(cx: &mut TestAppContext) {
    init_test(cx, |_| {});
    let mut cx = EditorTestContext::new(cx).await;

    // A copy from an editor writes the clipboard with per-caret metadata; once the ring
    // forgot it, capturing that clipboard item restores the pieces.
    cx.set_state("«one ˇ»two «three ˇ»four");
    cx.update_editor(|e, window, cx| e.copy(&Copy, window, cx));
    let copied = newest(&mut cx).unwrap();
    assert_eq!(shape(&copied), [(4, false), (6, false)]);
    cx.update(|_, cx| kill_ring::update(cx, |ring| *ring = Default::default()));
    assert!(ring_texts(&mut cx).is_empty());

    assert!(cx.update(|_, cx| capture_clipboard(cx)));
    let captured = newest(&mut cx).unwrap();
    assert_eq!(captured.text, "one \nthree ");
    assert_eq!(shape(&captured), [(4, false), (6, false)]);
    assert!(!captured.secret);
    assert_eq!(ring_texts(&mut cx).len(), 1);

    // The same item is not captured twice.
    assert!(!cx.update(|_, cx| capture_clipboard(cx)));
    assert_eq!(ring_texts(&mut cx).len(), 1);
}

#[gpui::test]
async fn test_yank_text_unless_secret_skips_secret_text(cx: &mut TestAppContext) {
    init_test(cx, |_| {});
    let mut cx = EditorTestContext::new(cx).await;
    let text =
        |cx: &mut EditorTestContext| cx.update(|_, cx| kill_ring::yank_text_unless_secret(cx));

    // A concealed clipboard text is never offered.
    cx.write_concealed_to_clipboard(ClipboardItem::new_string("hunter2".to_string()));
    assert_eq!(text(&mut cx), None);

    // Once captured it is a secret ring entry, still not offered.
    assert!(cx.update(|_, cx| capture_clipboard(cx)));
    assert_eq!(text(&mut cx), None);

    // Plain text is offered as before.
    cx.write_to_clipboard(ClipboardItem::new_string("plain".to_string()));
    assert_eq!(text(&mut cx).as_deref(), Some("plain"));
    assert!(cx.update(|_, cx| capture_clipboard(cx)));
    assert_eq!(text(&mut cx).as_deref(), Some("plain"));
}

fn rows(rows: &[&str]) -> Vec<String> {
    rows.iter().map(|row| row.to_string()).collect()
}

#[gpui::test]
async fn test_push_rectangle_captures_the_clipboard_first(cx: &mut TestAppContext) {
    init_test(cx, |_| {});
    let mut cx = EditorTestContext::new(cx).await;

    // No ring and no clipboard yet: the push creates the ring.
    assert!(cx.update(|_, cx| kill_ring::read(cx).is_none()));
    cx.update(|_, cx| kill_ring::push_rectangle(&rows(&["", ""]), cx));
    assert_eq!(ring_texts(&mut cx), ["\n"]);
    assert_eq!(newest(&mut cx).unwrap().kind, EntryKind::Rectangle);

    // A text copied in another app becomes its own entry, under the rectangle.
    cx.write_to_clipboard(ClipboardItem::new_string("outside".to_string()));
    cx.update(|_, cx| kill_ring::push_rectangle(&rows(&["ab", "cd"]), cx));
    assert_eq!(ring_texts(&mut cx), ["ab\ncd", "outside", "\n"]);
    let newest = newest(&mut cx).unwrap();
    assert_eq!(newest.kind, EntryKind::Rectangle);
    assert_eq!(newest.rectangle_rows(), ["ab", "cd"]);
    assert_eq!(
        cx.update(|_, cx| kill_ring::read(cx).unwrap().get(1).unwrap().kind),
        EntryKind::Text
    );

    // The clipboard is left as it was.
    assert_eq!(
        cx.read_from_clipboard().and_then(|item| item.text()),
        Some("outside".to_string())
    );
}

#[gpui::test]
async fn test_yank_after_push_rectangle_takes_the_rectangle(cx: &mut TestAppContext) {
    init_test(cx, |_| {});
    let mut cx = EditorTestContext::new(cx).await;

    cx.write_to_clipboard(ClipboardItem::new_string("outside".to_string()));
    cx.update(|_, cx| kill_ring::push_rectangle(&rows(&["ab", "cd"]), cx));
    assert_eq!(
        cx.update(|_, cx| kill_ring::yank_text(cx)),
        Some("ab\ncd".to_string())
    );
    assert!(!cx.update(|_, cx| capture_clipboard(cx)));
    assert_eq!(ring_texts(&mut cx), ["ab\ncd", "outside"]);

    // A later ignore replaces this one, so the clipboard text is offered again.
    cx.update(|_, cx| ignore_clipboard_text("other", cx));
    assert_eq!(
        cx.update(|_, cx| kill_ring::yank_text(cx)),
        Some("outside".to_string())
    );
}

#[gpui::test]
async fn test_yank_text_unless_secret_skips_unpersisted_text(cx: &mut TestAppContext) {
    init_test(cx, |_| {});
    let mut cx = EditorTestContext::new(cx).await;
    cx.update(|_, cx| kill_ring::push_plain_text("kept".to_string(), cx));
    cx.update(|_, cx| kill_ring::push_unpersisted_text("captured".to_string(), cx));
    assert_eq!(
        cx.update(|_, cx| kill_ring::yank_text(cx)).as_deref(),
        Some("captured")
    );
    assert_eq!(
        cx.update(|_, cx| kill_ring::yank_text_unless_secret(cx)),
        None
    );
}

#[gpui::test]
async fn test_yank_after_push_unpersisted_text_takes_the_pushed_text(cx: &mut TestAppContext) {
    init_test(cx, |_| {});
    let mut cx = EditorTestContext::new(cx).await;

    // A kill leaves its text on the clipboard.
    cx.write_to_clipboard(ClipboardItem::new_string("foo".to_string()));
    cx.update(|_, cx| kill_ring::push_unpersisted_text("captured".to_string(), cx));
    assert_eq!(ring_texts(&mut cx), ["captured", "foo"]);
    assert_eq!(
        cx.update(|_, cx| kill_ring::yank_text(cx)).as_deref(),
        Some("captured")
    );
    assert_eq!(
        cx.update(|_, cx| kill_ring::yank_text_unless_secret(cx)),
        None
    );
    assert!(!cx.update(|_, cx| capture_clipboard(cx)));
    // The clipboard is left as it was.
    assert_eq!(
        cx.read_from_clipboard().and_then(|item| item.text()),
        Some("foo".to_string())
    );
}
