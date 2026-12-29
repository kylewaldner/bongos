use crate::id::BlockId;
use crate::merge::{self, MergeOutcome, has_conflict_markers};
use crate::parse;
use crate::placeholder::placeholder_link;
use crate::render::{Rendered, RenderedBlock};
use crate::snapshot::{Snapshot, SnapshotBlock, local_hash};
use crate::types::BlockKind;

fn id(n: u32) -> BlockId {
    format!("{n:032x}").parse().unwrap()
}

fn block(n: u32, kind: &str, markdown: &str, children: Vec<RenderedBlock>) -> RenderedBlock {
    RenderedBlock {
        id: id(n),
        kind: BlockKind::from_type_str(kind),
        markdown: markdown.to_string(),
        lossy: false,
        placeholder: false,
        children,
    }
}

fn para(n: u32, text: &str) -> RenderedBlock {
    block(n, "paragraph", text, Vec::new())
}

fn bullet(n: u32, text: &str, children: Vec<RenderedBlock>) -> RenderedBlock {
    block(n, "bulleted_list_item", &format!("- {text}"), children)
}

fn callout(n: u32, label: &str) -> RenderedBlock {
    RenderedBlock {
        placeholder: true,
        ..block(
            n,
            "callout",
            &placeholder_link("callout", label, &id(n)),
            Vec::new(),
        )
    }
}

/// A page as `render::page` lays it out.
fn page(title: &str, blocks: Vec<RenderedBlock>) -> Rendered {
    let mut markdown = format!("# {title}\n");
    if !blocks.is_empty() {
        let parts: Vec<String> = blocks.iter().map(RenderedBlock::full_markdown).collect();
        markdown.push('\n');
        markdown.push_str(&parts.join("\n\n"));
        markdown.push('\n');
    }
    Rendered { markdown, blocks }
}

fn add_rows(snapshot: &mut Snapshot, blocks: &[RenderedBlock], parent: &str) {
    for block in blocks {
        snapshot.blocks.push(SnapshotBlock {
            id: block.id.to_string(),
            parent: parent.to_string(),
            kind: block.kind.as_type_str().to_string(),
            markdown: block.markdown.clone(),
            hash: String::new(),
            lossy: false,
            opaque: block.placeholder,
            extra: toml::Table::new(),
        });
        add_rows(snapshot, &block.children, block.id.as_str());
    }
}

/// The snapshot of a pull that rendered `pulled` and wrote it to the file.
fn snapshot(pulled: &Rendered) -> Snapshot {
    let mut snapshot = Snapshot::new("https://www.notion.so/p", "p");
    snapshot.title = title_of(pulled);
    snapshot.local_hash = local_hash(&pulled.markdown);
    add_rows(&mut snapshot, &pulled.blocks, "");
    snapshot
}

fn title_of(rendered: &Rendered) -> String {
    rendered.markdown.lines().next().unwrap()[2..].to_string()
}

fn three() -> Vec<RenderedBlock> {
    vec![
        para(1, "Alpha one two three"),
        para(2, "Bravo four five six"),
        para(3, "Charlie seven eight nine"),
    ]
}

fn edit(markdown: &str, from: &str, to: &str) -> String {
    assert!(markdown.contains(from), "{from:?} not in {markdown:?}");
    markdown.replacen(from, to, 1)
}

fn clean(markdown: String, merged: usize) -> MergeOutcome {
    MergeOutcome {
        markdown,
        merged,
        conflicts: 0,
    }
}

#[test]
fn edits_to_different_blocks_merge() {
    let base = page("Page", three());
    let local = edit(
        &base.markdown,
        "Alpha one two three",
        "Alpha one two three four",
    );
    let remote = page(
        "Page",
        vec![
            para(1, "Alpha one two three"),
            para(2, "Bravo four five six"),
            para(3, "Charlie seven eight nine ten"),
        ],
    );
    let expected = edit(
        &remote.markdown,
        "Alpha one two three",
        "Alpha one two three four",
    );
    assert_eq!(
        merge::three_way(&snapshot(&base), &local, &remote),
        clean(expected, 1)
    );
}

#[test]
fn one_block_edited_both_ways_is_a_conflict_with_both_texts() {
    let base = page("Page", three());
    let local = edit(
        &base.markdown,
        "Bravo four five six",
        "Bravo four five six local",
    );
    let remote = page(
        "Page",
        vec![
            para(1, "Alpha one two three"),
            para(2, "Bravo four five six remote"),
            para(3, "Charlie seven eight nine"),
        ],
    );
    let outcome = merge::three_way(&snapshot(&base), &local, &remote);
    assert_eq!(
        outcome.markdown,
        "# Page\n\nAlpha one two three\n\n<<<<<<< local\nBravo four five six local\n=======\n\
         Bravo four five six remote\n>>>>>>> notion\n\nCharlie seven eight nine\n"
    );
    assert_eq!((outcome.merged, outcome.conflicts), (0, 1));
    assert!(has_conflict_markers(&outcome.markdown));
}

#[test]
fn an_edit_already_pushed_is_not_a_conflict() {
    let base = page("Page", three());
    let local = edit(
        &base.markdown,
        "Bravo four five six",
        "Bravo four five six seven",
    );
    let remote = page(
        "Page",
        vec![
            para(1, "Alpha one two three"),
            para(2, "Bravo four five six seven"),
            para(3, "Charlie seven eight nine"),
        ],
    );
    assert_eq!(
        merge::three_way(&snapshot(&base), &local, &remote),
        clean(remote.markdown.clone(), 1)
    );
}

#[test]
fn a_block_added_by_a_partial_push_and_locally_is_one_block() {
    let base = page("Page", three());
    let local = edit(
        &base.markdown,
        "Bravo four five six\n",
        "Bravo four five six\n\nDelta pushed already\n\nEcho not pushed yet\n",
    );
    let remote = page(
        "Page",
        vec![
            para(1, "Alpha one two three"),
            para(2, "Bravo four five six"),
            para(9, "Delta pushed already"),
            para(3, "Charlie seven eight nine"),
        ],
    );
    let expected = edit(
        &remote.markdown,
        "Delta pushed already\n",
        "Delta pushed already\n\nEcho not pushed yet\n",
    );
    let outcome = merge::three_way(&snapshot(&base), &local, &remote);
    assert_eq!(outcome, clean(expected, 2));
    assert_eq!(outcome.markdown.matches("Delta pushed already").count(), 1);
}

#[test]
fn a_remote_removed_block_edited_locally_is_a_conflict() {
    let base = page("Page", three());
    let local = edit(
        &base.markdown,
        "Bravo four five six",
        "Bravo four five six edited",
    );
    let remote = page(
        "Page",
        vec![
            para(1, "Alpha one two three"),
            para(3, "Charlie seven eight nine"),
        ],
    );
    let outcome = merge::three_way(&snapshot(&base), &local, &remote);
    assert_eq!(
        outcome.markdown,
        "# Page\n\nAlpha one two three\n\n<<<<<<< local\nBravo four five six edited\n=======\n\
         >>>>>>> notion\n\nCharlie seven eight nine\n"
    );
    assert_eq!(outcome.conflicts, 1);
}

#[test]
fn a_local_removed_block_edited_remotely_is_a_conflict() {
    let base = page("Page", three());
    let local = edit(&base.markdown, "Bravo four five six\n\n", "");
    let remote = page(
        "Page",
        vec![
            para(1, "Alpha one two three"),
            para(2, "Bravo four five six changed"),
            para(3, "Charlie seven eight nine"),
        ],
    );
    let outcome = merge::three_way(&snapshot(&base), &local, &remote);
    assert_eq!(
        outcome.markdown,
        "# Page\n\nAlpha one two three\n\n<<<<<<< local\n=======\nBravo four five six changed\n\
         >>>>>>> notion\n\nCharlie seven eight nine\n"
    );
    assert_eq!(outcome.conflicts, 1);
}

#[test]
fn both_sides_deleting_a_block_deletes_it() {
    let base = page("Page", three());
    let local = edit(&base.markdown, "Bravo four five six\n\n", "");
    let remote = page(
        "Page",
        vec![
            para(1, "Alpha one two three"),
            para(3, "Charlie seven eight nine"),
        ],
    );
    assert_eq!(
        merge::three_way(&snapshot(&base), &local, &remote),
        clean(remote.markdown.clone(), 0)
    );
}

#[test]
fn placeholders_follow_remote() {
    let base = page(
        "Page",
        vec![
            para(1, "Alpha one two three"),
            callout(5, "Note"),
            callout(6, "Other"),
            para(3, "Charlie seven eight nine"),
        ],
    );
    // One link relabeled, the other deleted; Notion changed the first callout's text.
    let local = edit(
        &base.markdown,
        &placeholder_link("callout", "Note", &id(5)),
        &placeholder_link("callout", "Local label", &id(5)),
    );
    let local = edit(
        &local,
        &format!("{}\n\n", placeholder_link("callout", "Other", &id(6))),
        "",
    );
    let remote = page(
        "Page",
        vec![
            para(1, "Alpha one two three"),
            callout(5, "Notion text"),
            callout(6, "Other"),
            para(3, "Charlie seven eight nine"),
        ],
    );
    assert_eq!(
        merge::three_way(&snapshot(&base), &local, &remote),
        clean(remote.markdown.clone(), 0)
    );
}

#[test]
fn no_local_edits_gives_the_remote_rendering() {
    let base = page(
        "Page",
        vec![
            para(1, "Alpha one two three"),
            bullet(2, "item", vec![bullet(21, "child", Vec::new())]),
            callout(5, "Note"),
            para(3, "Charlie seven eight nine"),
        ],
    );
    let remote = page(
        "Renamed",
        vec![
            para(3, "Charlie seven eight nine and more"),
            para(8, "New in Notion"),
            bullet(
                2,
                "item edited",
                vec![bullet(22, "other child", Vec::new())],
            ),
            callout(5, "Note changed"),
        ],
    );
    let snapshot = snapshot(&base);
    assert_eq!(
        merge::three_way(&snapshot, &base.markdown, &remote),
        clean(remote.markdown.clone(), 0)
    );
    // Without the file hash the block merge reaches the same result.
    let mut unhashed = snapshot;
    unhashed.local_hash.clear();
    assert_eq!(
        merge::three_way(&unhashed, &base.markdown, &remote),
        clean(remote.markdown.clone(), 0)
    );
}

#[test]
fn list_children_merge_recursively() {
    let base = page(
        "Page",
        vec![
            bullet(
                1,
                "parent one",
                vec![
                    bullet(11, "child alpha beta", Vec::new()),
                    bullet(12, "child gamma delta", Vec::new()),
                ],
            ),
            bullet(2, "parent two", Vec::new()),
        ],
    );
    let local = edit(&base.markdown, "child alpha beta", "child alpha beta local");
    let local = edit(&local, "- parent two", "- parent two\n\n- parent three");
    let remote = page(
        "Page",
        vec![
            bullet(
                1,
                "parent one",
                vec![
                    bullet(11, "child alpha beta", Vec::new()),
                    bullet(12, "child gamma delta remote", Vec::new()),
                    bullet(13, "child new", Vec::new()),
                ],
            ),
            bullet(2, "parent two", Vec::new()),
        ],
    );
    let expected = edit(
        &remote.markdown,
        "child alpha beta",
        "child alpha beta local",
    );
    let expected = edit(&expected, "- parent two", "- parent two\n\n- parent three");
    assert_eq!(
        merge::three_way(&snapshot(&base), &local, &remote),
        clean(expected, 2)
    );
}

#[test]
fn a_local_move_keeps_its_position_and_takes_remote_text() {
    let base = page("Page", three());
    let local =
        "# Page\n\nBravo four five six\n\nCharlie seven eight nine\n\nAlpha one two three\n";
    let remote = page(
        "Page",
        vec![
            para(1, "Alpha one two three remote"),
            para(2, "Bravo four five six"),
            para(3, "Charlie seven eight nine"),
        ],
    );
    assert_eq!(
        merge::three_way(&snapshot(&base), local, &remote),
        clean(
            "# Page\n\nBravo four five six\n\nCharlie seven eight nine\n\nAlpha one two three remote\n"
                .to_string(),
            1
        )
    );
}

#[test]
fn the_title_merges_like_a_block() {
    let base = page("Page", three());
    let local = edit(&base.markdown, "# Page", "# Local title");
    let same_remote = page("Page", three());
    let outcome = merge::three_way(&snapshot(&base), &local, &same_remote);
    assert_eq!(outcome, clean(local.clone(), 1));

    let renamed = page("Notion title", three());
    let outcome = merge::three_way(&snapshot(&base), &local, &renamed);
    assert!(outcome.markdown.starts_with(
        "<<<<<<< local\n# Local title\n=======\n# Notion title\n>>>>>>> notion\n\nAlpha"
    ));
    assert_eq!(outcome.conflicts, 1);
}

#[test]
fn conflict_markers_are_found_outside_code_fences() {
    assert!(has_conflict_markers("a\n<<<<<<< local\nb\n"));
    assert!(has_conflict_markers("a\n=======\n"));
    assert!(has_conflict_markers(">>>>>>> notion"));
    assert!(has_conflict_markers("- item\n  <<<<<<< local\n  - child\n"));
    assert!(!has_conflict_markers("# Page\n\nPlain text\n"));
    assert!(!has_conflict_markers(
        "<<<<<<< local copy\n>>>>>>> notion page\n"
    ));
    assert!(!has_conflict_markers("```\n<<<<<<< local\n=======\n```\n"));
    assert!(!has_conflict_markers(
        "~~~~text\n>>>>>>> notion\n~~~\n~~~~\n"
    ));
    assert!(has_conflict_markers("```\ncode\n```\n=======\n"));
}

#[test]
fn escaped_local_text_is_written_byte_for_byte() {
    let base = page("Page", three());
    let local = edit(&base.markdown, "Alpha", "\\- Alpha");
    let local = edit(&local, "Bravo four five six", "Bravo four five six \\*x\\*");
    let local = edit(&local, "Charlie", "1\\. Charlie");
    let local = format!("{local}\n\\`\\`\\` not a fence\n");
    let remote = page("Page", three());
    assert_eq!(
        merge::three_way(&snapshot(&base), &local, &remote),
        clean(local.clone(), 4)
    );
}

#[test]
fn escaped_local_text_is_kept_in_the_conflict_local_half() {
    let base = page("Page", three());
    let local = edit(
        &base.markdown,
        "Bravo four five six",
        "\\`\\`\\` Bravo four five six \\*x\\*",
    );
    let remote = page(
        "Page",
        vec![
            para(1, "Alpha one two three"),
            para(2, "Bravo four five six remote"),
            para(3, "Charlie seven eight nine"),
        ],
    );
    let outcome = merge::three_way(&snapshot(&base), &local, &remote);
    assert_eq!(
        outcome.markdown,
        "# Page\n\nAlpha one two three\n\n<<<<<<< local\n\\`\\`\\` Bravo four five six \\*x\\*\n=======\nBravo four five six remote\n>>>>>>> notion\n\nCharlie seven eight nine\n"
    );
    assert_eq!((outcome.merged, outcome.conflicts), (0, 1));
    assert!(has_conflict_markers(&outcome.markdown));
}

#[test]
fn nested_local_items_keep_their_spelling() {
    let children = || vec![bullet(11, "child alpha beta", Vec::new())];
    let base = page("Page", vec![bullet(1, "parent one two", children())]);
    let local = edit(
        &base.markdown,
        "child alpha beta",
        "child alpha beta \\*x\\*",
    );
    let outcome = merge::three_way(
        &snapshot(&base),
        &local,
        &page("Page", vec![bullet(1, "parent one two", children())]),
    );
    assert_eq!(outcome, clean(local.clone(), 1));

    let local = edit(&local, "- parent one two", "* parent one two \\*y\\*");
    let remote = page("Page", vec![bullet(1, "parent one two remote", children())]);
    let outcome = merge::three_way(&snapshot(&base), &local, &remote);
    assert_eq!(
        outcome.markdown,
        "# Page\n\n<<<<<<< local\n* parent one two \\*y\\*\n  - child alpha beta \\*x\\*\n=======\n- parent one two remote\n  - child alpha beta\n>>>>>>> notion\n"
    );
    assert_eq!(outcome.conflicts, 1);
}

#[test]
fn a_local_link_reference_definition_is_kept() {
    let base = page("Page", three());
    let local = edit(&base.markdown, "Alpha one", "Alpha [one][r]");
    let local = edit(&local, "\n\nBravo", "\n\n[r]: https://example.com\n\nBravo");
    let remote = page("Page", three());
    let expected = edit(&base.markdown, "Alpha one", "Alpha [one][r]");
    let expected = format!("{expected}\n[r]: https://example.com\n");
    assert_eq!(
        merge::three_way(&snapshot(&base), &local, &remote),
        clean(expected, 1)
    );
}

#[test]
fn an_unchanged_title_with_extra_spaces_is_not_a_local_edit() {
    let base = page("Two  spaces", three());
    let local = edit(&base.markdown, "Alpha one", "Alpha one more");
    let remote = page("Two  spaces", three());
    assert_eq!(
        merge::three_way(&snapshot(&base), &local, &remote),
        clean(local.clone(), 1)
    );
}

#[test]
fn local_items_with_a_wide_marker_keep_their_children_nested() {
    let children = || vec![bullet(11, "child alpha beta", Vec::new())];
    let base = page("Page", vec![bullet(1, "parent one two", children())]);
    let remote = page("Page", vec![bullet(1, "parent one two", children())]);
    let local = edit(
        &base.markdown,
        "- parent one two\n  - child",
        "-   parent one two *y*\n    - child",
    );
    let outcome = merge::three_way(&snapshot(&base), &local, &remote);
    assert_eq!(
        outcome,
        clean(
            "# Page\n\n-   parent one two *y*\n    - child alpha beta\n".to_string(),
            1
        )
    );
    let merged = parse::document(&outcome.markdown).blocks;
    assert_eq!(merged.len(), 1);
    assert_eq!(merged[0].children.len(), 1);

    let local = format!("{}\n10. parent ten\n    - kid one\n", base.markdown);
    let outcome = merge::three_way(&snapshot(&base), &local, &remote);
    assert_eq!(outcome, clean(local, 1));
    let merged = parse::document(&outcome.markdown).blocks;
    assert_eq!(merged.len(), 2);
    assert_eq!(merged[1].children.len(), 1);
}

#[test]
fn a_local_indented_code_block_stays_code() {
    let base = page("Page", three());
    let local = format!("{}\n    a\n    *b*\n", base.markdown);
    let outcome = merge::three_way(&snapshot(&base), &local, &page("Page", three()));
    assert_eq!(outcome, clean(local, 1));
    let merged = parse::document(&outcome.markdown).blocks;
    assert_eq!(merged[3].kind, BlockKind::Code);
}

#[test]
fn a_backtick_line_with_a_backtick_in_its_info_string_is_not_a_fence() {
    assert!(has_conflict_markers("```a`b\n<<<<<<< local\n"));
    assert!(has_conflict_markers("``` x ```\n=======\n"));
    assert!(!has_conflict_markers("~~~a`b\n=======\n~~~\n"));
}

// Result pins for the merge's matching of local and remote additions in one gap (`lcs`): each
// local block here is `Hello _world_` or `Hello *world*`, which are the same text; the one the
// remote addition pairs with comes out in the remote spelling, the other keeps its own.
fn gap_merge(local_added: &str) -> String {
    let base = page("Page", three());
    let local = edit(
        &base.markdown,
        "Bravo four five six\n",
        &format!("Bravo four five six\n\n{local_added}"),
    );
    let remote = page(
        "Page",
        vec![
            para(1, "Alpha one two three"),
            para(2, "Bravo four five six"),
            para(9, "Hello *world*"),
            para(3, "Charlie seven eight nine"),
        ],
    );
    let outcome = merge::three_way(&snapshot(&base), &local, &remote);
    assert_eq!(outcome.conflicts, 0);
    outcome.markdown
}

#[test]
fn gap_additions_pair_the_first_equal_local_block_with_the_remote_one() {
    // Local additions [y, A, B] against the remote [W]: A is the pair (index 1, 0).
    assert_eq!(
        gap_merge("y\n\nHello _world_\n\nHello *world*\n"),
        "# Page\n\nAlpha one two three\n\nBravo four five six\n\ny\n\nHello *world*\n\nHello *world*\n\nCharlie seven eight nine\n"
    );
    // Local additions [A, B] against [W]: A is the pair (0, 0).
    assert_eq!(
        gap_merge("Hello _world_\n\nHello *world*\n"),
        "# Page\n\nAlpha one two three\n\nBravo four five six\n\nHello *world*\n\nHello *world*\n\nCharlie seven eight nine\n"
    );
}
