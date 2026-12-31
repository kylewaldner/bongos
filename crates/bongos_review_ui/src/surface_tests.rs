//! Tests of the all-files diff, the collapsed files and the places the diff reveals.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use anyhow::Result;
use bongos_review_model::{PrFile, Side};
use futures::FutureExt as _;
use futures::future::LocalBoxFuture;
use gpui::{Entity, TestAppContext};
use language::Point;

use crate::diff::{BlobPair, DiffSurface, FileSource, FileState, SideText};
use crate::diff_tests::{modified, surface};
use crate::surface::{
    HunkRows, HunkSummary, RevealTarget, fold_row_text, hunk_rows, hunk_summaries,
    left_line_to_head,
};
use bongos_review::collapse::{CollapsePolicy, CollapseReason};

/// Blobs by path, with a record of the reads.
struct FakeSource {
    pairs: HashMap<String, BlobPair>,
    generated: HashSet<String>,
    reads: Rc<RefCell<Vec<String>>>,
}

impl FileSource for FakeSource {
    fn blob_pair(&self, file: PrFile) -> LocalBoxFuture<'static, Result<BlobPair>> {
        self.reads.borrow_mut().push(file.path.clone());
        let pair = self.pairs.get(&file.path).cloned();
        async move { pair.ok_or_else(|| anyhow::anyhow!("no blobs for {}", file.path)) }
            .boxed_local()
    }

    fn generated(&self, _paths: Vec<String>) -> LocalBoxFuture<'static, HashSet<String>> {
        let generated = self.generated.clone();
        async move { generated }.boxed_local()
    }
}

pub(crate) fn pair(base: &str, head: &str) -> BlobPair {
    BlobPair {
        base: SideText::Text(base.to_string()),
        head: SideText::Text(head.to_string()),
    }
}

pub(crate) fn install_source(
    surface: &Entity<DiffSurface>,
    pairs: Vec<(&str, BlobPair)>,
    generated: &[&str],
    cx: &mut gpui::VisualTestContext,
) -> Rc<RefCell<Vec<String>>> {
    let reads = Rc::new(RefCell::new(Vec::new()));
    let source = FakeSource {
        pairs: pairs
            .into_iter()
            .map(|(path, pair)| (path.to_string(), pair))
            .collect(),
        generated: generated.iter().map(|path| path.to_string()).collect(),
        reads: reads.clone(),
    };
    surface.update(cx, |surface, _| surface.set_source(Rc::new(source)));
    reads
}

fn small_files(count: usize) -> (Vec<PrFile>, Vec<(String, BlobPair)>) {
    let mut files = Vec::new();
    let mut pairs = Vec::new();
    for index in 0..count {
        let path = format!("f{index}.txt");
        files.push(modified(&path));
        pairs.push((
            path,
            pair(
                &format!("line {index}\nold\n"),
                &format!("line {index}\nnew\n"),
            ),
        ));
    }
    (files, pairs)
}

fn text_of(surface: &Entity<DiffSurface>, cx: &mut gpui::VisualTestContext) -> String {
    cx.update(|_, cx| surface.read(cx).multibuffer().read(cx).snapshot(cx).text())
}

#[gpui::test]
async fn all_files_loads_the_eager_count_and_then_stops(cx: &mut TestAppContext) {
    let (surface, cx) = surface(cx).await;
    let (files, pairs) = small_files(6);
    let reads = install_source(
        &surface,
        pairs.iter().map(|(p, b)| (p.as_str(), b.clone())).collect(),
        &[],
        cx,
    );
    let policy = CollapsePolicy::new(3, 1500, 1_048_576, &[]);
    surface.update_in(cx, |surface, window, cx| {
        surface.show_all(files, policy, window, cx)
    });
    cx.run_until_parked();

    assert_eq!(
        *reads.borrow(),
        vec!["f0.txt".to_string(), "f1.txt".into(), "f2.txt".into()]
    );
    cx.update(|_, cx| {
        let surface = surface.read(cx);
        for index in 0..3 {
            assert_eq!(
                surface.file_state(&format!("f{index}.txt")),
                Some(&FileState::Loaded)
            );
        }
        for index in 3..6 {
            assert_eq!(
                surface.file_state(&format!("f{index}.txt")),
                Some(&FileState::Unloaded)
            );
        }
    });
    let text = text_of(&surface, cx);
    assert!(text.contains("new"), "{text}");
    assert!(text.contains("not loaded yet, RET loads it"), "{text}");

    // A later file loads when asked for.
    surface.update_in(cx, |surface, window, cx| {
        surface.load_file("f4.txt", window, cx)
    });
    cx.run_until_parked();
    assert_eq!(reads.borrow().len(), 4);
    cx.update(|_, cx| {
        assert_eq!(
            surface.read(cx).file_state("f4.txt"),
            Some(&FileState::Loaded)
        );
    });
}

#[gpui::test]
async fn big_and_generated_files_start_collapsed_and_ret_loads_them(cx: &mut TestAppContext) {
    let (surface, cx) = surface(cx).await;
    let mut big = modified("big.rs");
    big.added = 1000;
    big.removed = 1000;
    let lock = modified("Cargo.lock");
    let attr = modified("gen.txt");
    let plain = modified("plain.rs");
    let files = vec![big, lock, attr, plain];
    let reads = install_source(
        &surface,
        vec![
            ("big.rs", pair("a\nb\n", "a\nc\n")),
            ("Cargo.lock", pair("x\n", "y\n")),
            ("gen.txt", pair("x\n", "y\n")),
            ("plain.rs", pair("p\n", "q\n")),
        ],
        &["gen.txt"],
        cx,
    );
    let policy = CollapsePolicy::new(10, 1500, 1_048_576, &["*.lock".to_string()]);
    surface.update_in(cx, |surface, window, cx| {
        surface.show_all(files, policy, window, cx)
    });
    cx.run_until_parked();

    // Collapsed files were not read.
    assert_eq!(*reads.borrow(), vec!["plain.rs".to_string()]);
    cx.update(|_, cx| {
        let surface = surface.read(cx);
        assert_eq!(
            surface.file_state("big.rs"),
            Some(&FileState::Collapsed(CollapseReason::Lines(2000)))
        );
        assert_eq!(
            surface.file_state("Cargo.lock"),
            Some(&FileState::Collapsed(CollapseReason::Generated))
        );
        assert_eq!(
            surface.file_state("gen.txt"),
            Some(&FileState::Collapsed(CollapseReason::Generated))
        );
        assert_eq!(surface.file_state("plain.rs"), Some(&FileState::Loaded));
    });
    assert!(text_of(&surface, cx).contains("2,000 lines changed, RET loads it"));

    // RET with the cursor on a placeholder loads that file, and only that one.
    for path in ["big.rs", "Cargo.lock"] {
        surface.update_in(cx, |surface, window, cx| {
            let target = RevealTarget {
                file: path.to_string(),
                line: None,
                side: Side::Right,
                hunk: None,
            };
            surface.place_cursor(&target, window, cx).unwrap();
            assert_eq!(surface.cursor(cx).unwrap().0, path);
            surface.load_at_cursor(window, cx);
        });
        cx.run_until_parked();
        cx.update(|_, cx| {
            let surface = surface.read(cx);
            assert_eq!(surface.file_state(path), Some(&FileState::Loaded));
            assert_eq!(surface.hunks(path).len(), 1);
            // The cursor is back at the start of the file.
            assert_eq!(surface.cursor(cx), Some((path.to_string(), Point::zero())));
        });
    }
    cx.update(|_, cx| {
        assert_eq!(
            surface.read(cx).file_state("gen.txt"),
            Some(&FileState::Collapsed(CollapseReason::Generated))
        );
    });
    assert_eq!(reads.borrow().len(), 3);
}

/// 60 lines with a change at every tenth line from the fifth: six separate hunks.
fn six_hunks() -> BlobPair {
    let base: Vec<String> = (1..=60).map(|line| format!("line {line}")).collect();
    let head: Vec<String> = (1..=60)
        .map(|line| {
            if line % 10 == 5 {
                format!("changed {line}")
            } else {
                format!("line {line}")
            }
        })
        .collect();
    pair(&(base.join("\n") + "\n"), &(head.join("\n") + "\n"))
}

#[gpui::test]
async fn reveal_puts_the_cursor_on_a_line_and_on_a_hunk(cx: &mut TestAppContext) {
    let (surface, cx) = surface(cx).await;
    let file = modified("six.txt");
    let reads = install_source(&surface, vec![("six.txt", six_hunks())], &[], cx);
    // Nothing loads on its own: the reveals load the file.
    let policy = CollapsePolicy::new(0, 1500, 1_048_576, &[]);
    surface.update_in(cx, |surface, window, cx| {
        surface.show_all(vec![file.clone()], policy, window, cx)
    });
    cx.run_until_parked();
    assert!(reads.borrow().is_empty());

    let target = |line, side, hunk| RevealTarget {
        file: "six.txt".to_string(),
        line,
        side,
        hunk,
    };
    surface.update_in(cx, |surface, window, cx| {
        surface
            .reveal(file.clone(), target(None, Side::Right, Some(3)), window, cx)
            .unwrap();
    });
    cx.run_until_parked();
    assert_eq!(reads.borrow().len(), 1);
    cx.update(|_, cx| {
        let surface = surface.read(cx);
        let hunks = surface.hunks("six.txt");
        assert_eq!(hunks.len(), 6);
        assert_eq!(
            hunks[3],
            HunkSummary {
                index: 3,
                old_range: 35..36,
                new_range: 35..36
            }
        );
        // Hunk 3 is the line 35.
        assert_eq!(
            surface.cursor(cx),
            Some(("six.txt".to_string(), Point::new(34, 0)))
        );
    });

    // A line of the head, now that the file is loaded.
    surface.update_in(cx, |surface, window, cx| {
        surface
            .reveal(
                file.clone(),
                target(Some(25), Side::Right, None),
                window,
                cx,
            )
            .unwrap();
    });
    cx.update(|_, cx| {
        assert_eq!(
            surface.read(cx).cursor(cx),
            Some(("six.txt".to_string(), Point::new(24, 0)))
        );
    });

    // A line of the base maps to the head: the removed line 15 shows at its hunk.
    surface.update_in(cx, |surface, window, cx| {
        surface
            .reveal(file.clone(), target(Some(15), Side::Left, None), window, cx)
            .unwrap();
    });
    cx.update(|_, cx| {
        assert_eq!(
            surface.read(cx).cursor(cx),
            Some(("six.txt".to_string(), Point::new(14, 0)))
        );
    });

    // A hunk that does not exist is an error and moves nothing.
    let error = surface.update_in(cx, |surface, window, cx| {
        surface.reveal(file.clone(), target(None, Side::Right, Some(9)), window, cx)
    });
    assert!(error.is_err());
}

#[test]
fn hunk_summaries_count_lines_of_both_sides() {
    let base = "a\nb\nc\nd\n";
    // Row 1 of the head replaced the line "b".
    let hunks = hunk_summaries(base, [((1, 0)..(3, 0), 2..4)]);
    assert_eq!(
        hunks,
        vec![HunkSummary {
            index: 0,
            old_range: 2..3,
            new_range: 2..4
        }]
    );
    // Lines only added: an empty old range; lines only removed: an empty new range.
    let hunks = hunk_summaries(base, [((2, 0)..(3, 0), 4..4), ((3, 0)..(3, 0), 6..8)]);
    assert_eq!(hunks[0].old_range, 3..3);
    assert_eq!(hunks[0].new_range, 3..4);
    assert_eq!(hunks[1].old_range, 4..5);
    assert_eq!(hunks[1].new_range, 4..4);
}

#[test]
fn a_base_line_maps_to_the_head_through_the_hunks_before_it() {
    let hunks = vec![HunkSummary {
        index: 0,
        old_range: 2..3,
        new_range: 2..4,
    }];
    assert_eq!(left_line_to_head(&hunks, 1), 1);
    assert_eq!(left_line_to_head(&hunks, 2), 2);
    assert_eq!(left_line_to_head(&hunks, 3), 4);
    assert_eq!(left_line_to_head(&hunks, 10), 11);
    assert_eq!(left_line_to_head(&[], 7), 7);
}

#[test]
fn hunk_rows_count_both_sides_and_the_hidden_lines_after() {
    let hunks = vec![
        HunkSummary {
            index: 0,
            old_range: 2..4,
            new_range: 2..3,
        },
        HunkSummary {
            index: 1,
            old_range: 17..18,
            new_range: 16..18,
        },
    ];
    let rows = hunk_rows(&hunks, &[1..6, 13..21], 30);
    assert_eq!(
        rows,
        vec![
            HunkRows {
                header: "@@ -1,6 +1,5 @@".to_string(),
                folded_after: 7,
            },
            HunkRows {
                header: "@@ -14,7 +13,8 @@".to_string(),
                folded_after: 10,
            },
        ]
    );
    assert_eq!(fold_row_text(6), "⋯ 6 unchanged lines (RET to expand)");
    assert_eq!(fold_row_text(1), "⋯ 1 unchanged line (RET to expand)");
}
