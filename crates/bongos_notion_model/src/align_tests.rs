use crate::align::{self, BaseBlock, Entry};
use crate::id::BlockId;
use crate::parse::{self, LocalBlock};
use crate::placeholder::placeholder_link;
use crate::snapshot::{Snapshot, SnapshotBlock};

fn id(n: u32) -> BlockId {
    format!("{n:032x}").parse().unwrap()
}

/// Base blocks from snapshot rows of `(id, parent id or 0 for the page, kind, markdown)`.
fn base(rows: &[(u32, u32, &str, &str)]) -> Vec<BaseBlock> {
    let mut snapshot = Snapshot::new("https://www.notion.so/p", "p");
    for &(n, parent, kind, markdown) in rows {
        snapshot.blocks.push(SnapshotBlock {
            id: id(n).to_string(),
            parent: if parent == 0 {
                String::new()
            } else {
                id(parent).to_string()
            },
            kind: kind.to_string(),
            markdown: markdown.to_string(),
            hash: String::new(),
            lossy: false,
            opaque: false,
            extra: toml::Table::new(),
        });
    }
    BaseBlock::tree(&snapshot)
}

fn local(markdown: &str) -> Vec<LocalBlock> {
    parse::document(markdown).blocks
}

/// Each entry as `<kind> <base id number>@<local index>`.
fn shape(alignment: &[Entry]) -> Vec<String> {
    alignment
        .iter()
        .map(|entry| {
            let (name, id, local) = match entry {
                Entry::Same { id, local, .. } => ("same", Some(id), Some(local)),
                Entry::Edited { id, local, .. } => ("edited", Some(id), Some(local)),
                Entry::Moved { id, local, .. } => ("moved", Some(id), Some(local)),
                Entry::Removed { id, .. } => ("removed", Some(id), None),
                Entry::Kept { id, .. } => ("kept", Some(id), None),
                Entry::Added { local } => ("added", None, Some(local)),
            };
            let mut out = name.to_string();
            if let Some(id) = id {
                let n = u32::from_str_radix(id.as_str(), 16).unwrap();
                out.push_str(&format!(" {n}"));
            }
            if let Some(local) = local {
                out.push_str(&format!("@{local}"));
            }
            out
        })
        .collect()
}

#[test]
fn reformatting_and_respelling_align_same() {
    let base = base(&[
        (1, 0, "paragraph", "Some *italic* text"),
        (2, 0, "bulleted_list_item", "- item"),
        (3, 0, "numbered_list_item", "1. two"),
        (4, 0, "paragraph", "Plain words here"),
    ]);
    let local = local("Some   _italic_\ntext\n\n* item\n\n2. two\n\nPlain   words here\n");
    assert_eq!(
        shape(&align::r#match(&base, &local)),
        vec!["same 1@0", "same 2@1", "same 3@2", "same 4@3"]
    );
}

#[test]
fn one_edited_paragraph_is_edited() {
    let base = base(&[
        (1, 0, "paragraph", "Alpha beta gamma"),
        (2, 0, "paragraph", "The quick brown fox jumps over the dog"),
        (3, 0, "paragraph", "Last one"),
    ]);
    let local = local("Alpha beta gamma\n\nThe quick brown fox leaps over the dog\n\nLast one\n");
    assert_eq!(
        shape(&align::match_blocks(&base, &local)),
        vec!["same 1@0", "edited 2@1", "same 3@2"]
    );
}

#[test]
fn duplicate_paragraphs_pair_in_order() {
    let base = base(&[
        (1, 0, "paragraph", "Same text"),
        (2, 0, "paragraph", "Same text"),
        (3, 0, "paragraph", "Other"),
        (4, 0, "paragraph", "Same text"),
    ]);
    let local = local("Same text\n\nSame text\n\nOther\n\nSame text\n");
    assert_eq!(
        shape(&align::match_blocks(&base, &local)),
        vec!["same 1@0", "same 2@1", "same 3@2", "same 4@3"]
    );
}

#[test]
fn a_split_is_edited_then_added() {
    let base = base(&[
        (1, 0, "paragraph", "Intro"),
        (2, 0, "paragraph", "one two three four five six"),
        (3, 0, "paragraph", "Outro"),
    ]);
    let local = local("Intro\n\none two three\n\nfour five six\n\nOutro\n");
    assert_eq!(
        shape(&align::match_blocks(&base, &local)),
        vec!["same 1@0", "edited 2@1", "added@2", "same 3@3"]
    );
}

#[test]
fn a_merge_is_edited_then_removed() {
    let base = base(&[
        (1, 0, "paragraph", "Intro"),
        (2, 0, "paragraph", "one two three"),
        (3, 0, "paragraph", "four five six"),
        (4, 0, "paragraph", "Outro"),
    ]);
    let local = local("Intro\n\none two three four five six\n\nOutro\n");
    assert_eq!(
        shape(&align::match_blocks(&base, &local)),
        vec!["same 1@0", "edited 2@1", "removed 3", "same 4@2"]
    );
}

#[test]
fn a_block_at_a_new_position_is_moved() {
    let base = base(&[
        (1, 0, "paragraph", "Alpha one"),
        (2, 0, "paragraph", "Bravo two"),
        (3, 0, "paragraph", "Charlie three"),
    ]);
    let local = local("Bravo two\n\nCharlie three\n\nAlpha one\n");
    assert_eq!(
        shape(&align::match_blocks(&base, &local)),
        vec!["same 2@0", "same 3@1", "moved 1@2"]
    );
}

#[test]
fn a_kind_change_or_a_wider_table_is_removed_and_added() {
    let base = base(&[
        (1, 0, "paragraph", "Title words here"),
        (2, 0, "paragraph", "Keep"),
        (3, 0, "table", "| a | b |\n| --- | --- |\n| 1 | 2 |"),
    ]);
    let wider =
        local("## Title words here\n\nKeep\n\n| a | b | c |\n| --- | --- | --- |\n| 1 | 2 | 3 |\n");
    assert_eq!(
        shape(&align::match_blocks(&base, &wider)),
        vec!["removed 1", "added@0", "same 2@1", "removed 3", "added@2"]
    );

    // The same edit without the new column pairs.
    let narrow = local("| a | b |\n| --- | --- |\n| 1 | 9 |\n");
    assert_eq!(
        shape(&align::match_blocks(&base[2..], &narrow)),
        vec!["edited 3@0"]
    );
}

#[test]
fn an_exact_copy_elsewhere_is_moved_not_edited() {
    let base = base(&[
        (1, 0, "paragraph", "Alpha one"),
        (2, 0, "paragraph", "The quick brown fox jumps over the dog"),
        (3, 0, "paragraph", "Bravo two"),
    ]);
    let local = local(
        "Alpha one\n\nThe quick brown fox leaps over the dog\n\nBravo two\n\nThe quick brown fox jumps over the dog\n",
    );
    assert_eq!(
        shape(&align::match_blocks(&base, &local)),
        vec!["same 1@0", "added@1", "same 3@2", "moved 2@3"]
    );
}

#[test]
fn an_edit_pairs_with_the_most_similar_block() {
    let base = base(&[
        (1, 0, "paragraph", "Intro"),
        (2, 0, "paragraph", "the cat sat"),
        (3, 0, "paragraph", "the cat sat on the mat today"),
        (4, 0, "paragraph", "Outro"),
    ]);
    let local = local("Intro\n\nthe cat sat on the mat today!\n\nOutro\n");
    assert_eq!(
        shape(&align::match_blocks(&base, &local)),
        vec!["same 1@0", "removed 2", "edited 3@1", "same 4@2"]
    );
}

#[test]
fn moved_duplicates_pair_in_order() {
    let base = base(&[
        (1, 0, "paragraph", "Dup text"),
        (2, 0, "paragraph", "Dup text"),
        (3, 0, "paragraph", "Alpha one"),
        (4, 0, "paragraph", "Bravo two"),
    ]);
    let local = local("Alpha one\n\nBravo two\n\nDup text\n\nDup text\n");
    assert_eq!(
        shape(&align::match_blocks(&base, &local)),
        vec!["same 3@0", "same 4@1", "moved 1@2", "moved 2@3"]
    );
}

#[test]
fn a_base_placeholder_is_never_edited_or_moved() {
    let link = placeholder_link("callout", "Note here", &id(5));
    let base = base(&[
        (1, 0, "paragraph", "Intro text"),
        (5, 0, "paragraph", &link),
        (2, 0, "paragraph", "End text"),
    ]);
    // The link with a word after it is a plain paragraph, nearly the same words.
    let local = local(&format!("Intro text\n\n{link} extra\n\nEnd text\n"));
    assert!(local[1].placeholder.is_none());
    assert_eq!(
        shape(&align::match_blocks(&base, &local)),
        vec!["same 1@0", "kept 5", "added@1", "same 2@2"]
    );
}

#[test]
fn a_placeholder_link_to_an_unknown_block_is_added() {
    let base = base(&[
        (1, 0, "paragraph", "Intro text"),
        (
            5,
            0,
            "callout",
            &placeholder_link("callout", "Note", &id(5)),
        ),
    ]);
    let unknown = placeholder_link("callout", "Note", &id(9));
    let local = local(&format!("Intro text\n\n{unknown}\n"));
    assert_eq!(
        shape(&align::match_blocks(&base, &local)),
        vec!["same 1@0", "kept 5", "added@1"]
    );
}

#[test]
fn tables_without_outer_pipes_pair_by_width() {
    let base = base(&[(3, 0, "table", "a | b\n--- | ---\n1 | 2")]);
    let same_width = local("| a | b |\n| --- | --- |\n| 1 | 9 |\n");
    assert_eq!(
        shape(&align::match_blocks(&base, &same_width)),
        vec!["edited 3@0"]
    );
    let wider = local("a | b | c\n--- | --- | ---\n1 | 2 | 3\n");
    assert_eq!(
        shape(&align::match_blocks(&base, &wider)),
        vec!["removed 3", "added@0"]
    );
}

#[test]
fn placeholders_anchor_by_id() {
    let callout = placeholder_link("callout", "Note", &id(5));
    let toggle = placeholder_link("toggle", "More", &id(6));
    let base = base(&[
        (1, 0, "paragraph", "Intro text"),
        (5, 0, "callout", &callout),
        (2, 0, "paragraph", "Middle text"),
        (6, 0, "toggle", &toggle),
        (3, 0, "paragraph", "End text"),
    ]);
    // The callout's link moves to the end with a new label; the toggle's link is deleted.
    let edited_link = placeholder_link("callout", "Renamed label", &id(5));
    let local = local(&format!(
        "Intro text\n\nMiddle text\n\nEnd text\n\n{edited_link}\n"
    ));
    assert_eq!(
        shape(&align::match_blocks(&base, &local)),
        vec!["same 1@0", "same 2@1", "kept 6", "same 3@2", "same 5@3"]
    );
}

#[test]
fn an_empty_side_removes_or_adds_everything() {
    let callout = placeholder_link("callout", "Note", &id(5));
    let base = base(&[
        (1, 0, "paragraph", "Intro text"),
        (5, 0, "callout", &callout),
        (2, 0, "paragraph", "End text"),
    ]);
    assert_eq!(
        shape(&align::match_blocks(&base, &[])),
        vec!["removed 1", "kept 5", "removed 2"]
    );
    let local = local("Intro text\n\nEnd text\n");
    assert_eq!(
        shape(&align::match_blocks(&[], &local)),
        vec!["added@0", "added@1"]
    );
}

#[test]
fn list_children_align_recursively() {
    let base = base(&[
        (1, 0, "bulleted_list_item", "- parent one"),
        (11, 1, "bulleted_list_item", "- child a"),
        (12, 1, "bulleted_list_item", "- child b"),
        (2, 0, "bulleted_list_item", "- parent two"),
    ]);
    let local = local(
        "- parent one renamed\n  - child a\n  - child b changed text here\n  - child c\n- parent two\n",
    );
    let alignment = align::match_blocks(&base, &local);
    assert_eq!(shape(&alignment), vec!["edited 1@0", "same 2@1"]);
    assert_eq!(
        shape(alignment[0].children()),
        vec!["same 11@0", "edited 12@1", "added@2"]
    );
    assert!(alignment[1].children().is_empty());
}

// Result pins for the anchoring matcher (`lcs`): it trims the common prefix and suffix first, so
// on a tie it pairs the later duplicate, where a plain table walk pairs the first.
#[test]
fn anchors_pair_the_trimmed_suffix_on_a_tie_and_the_first_when_nothing_trims() {
    // Base [y, x, x] against local [x]: the common suffix is trimmed first, pairing base 3.
    let three = base(&[
        (1, 0, "paragraph", "Yankee"),
        (2, 0, "paragraph", "Xray"),
        (3, 0, "paragraph", "Xray"),
    ]);
    assert_eq!(
        shape(&align::match_blocks(&three, &local("Xray\n"))),
        vec!["removed 1", "removed 2", "same 3@0"]
    );
    // Base [x, x] against local [x]: the common prefix is trimmed first, pairing base 1.
    let two = base(&[(1, 0, "paragraph", "Xray"), (2, 0, "paragraph", "Xray")]);
    assert_eq!(
        shape(&align::match_blocks(&two, &local("Xray\n"))),
        vec!["same 1@0", "removed 2"]
    );
    // Nothing to trim, and the longest common subsequence is not the prefix: base [a, b] against
    // local [b, a, b] pairs (0, 1) and (1, 2).
    let ab = base(&[(1, 0, "paragraph", "Alpha"), (2, 0, "paragraph", "Bravo")]);
    assert_eq!(
        shape(&align::match_blocks(
            &ab,
            &local("Bravo\n\nAlpha\n\nBravo\n")
        )),
        vec!["added@0", "same 1@1", "same 2@2"]
    );
}
