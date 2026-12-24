//! Tests of the comparison of the page in Notion with the base snapshot, the text of the diff
//! buffer and the read-only buffer that shows it.

use bongos_notion_model::snapshot::block_hash;
use bongos_notion_model::{Block, Snapshot, SnapshotBlock};
use editor::Editor;
use gpui::TestAppContext;
use serde_json::{Value, json};

use crate::actions_tests::workspace_with_actions;
use crate::diff_view::{RemoteChanges, diff_text, diff_title, open_diff_view, remote_changes};

fn id(n: u32) -> String {
    format!("{n:032x}")
}

fn paragraph(n: u32, text: &str) -> Value {
    json!({
        "object": "block",
        "id": id(n),
        "type": "paragraph",
        "last_edited_time": "2020-01-01T00:00:00.000Z",
        "has_children": false,
        "paragraph": {
            "rich_text": [{"type": "text", "text": {"content": text}, "plain_text": text}]
        }
    })
}

fn image(n: u32, url: &str, expiry: &str) -> Value {
    json!({
        "object": "block",
        "id": id(n),
        "type": "image",
        "last_edited_time": "2020-01-01T00:00:00.000Z",
        "has_children": false,
        "image": {
            "caption": [],
            "type": "file",
            "file": {"url": url, "expiry_time": expiry}
        }
    })
}

fn blocks(values: &[Value]) -> Vec<Block> {
    values
        .iter()
        .map(|value| Block::from_json(value).unwrap())
        .collect()
}

fn record(snapshot: &mut Snapshot, parent: &str, blocks: &[Block]) {
    for block in blocks {
        snapshot.blocks.push(SnapshotBlock {
            id: block.id.to_string(),
            parent: parent.to_string(),
            kind: block.kind.as_type_str().to_string(),
            markdown: block
                .rich_text
                .iter()
                .map(|part| part.text.clone())
                .collect(),
            hash: block_hash(block),
            lossy: false,
            opaque: false,
            extra: Default::default(),
        });
        record(snapshot, block.id.as_str(), &block.children);
    }
}

fn base_of(blocks: &[Block]) -> Snapshot {
    let mut snapshot = Snapshot::new("https://notion.so/page", "page");
    record(&mut snapshot, "", blocks);
    snapshot
}

fn ids(blocks: &[crate::diff_view::BlockSummary]) -> Vec<String> {
    blocks.iter().map(|block| block.id.clone()).collect()
}

fn three() -> Vec<Value> {
    vec![
        paragraph(1, "one"),
        paragraph(2, "two"),
        paragraph(3, "three"),
    ]
}

#[test]
fn equal_trees_have_no_changes() {
    let base = blocks(&three());
    let changes = remote_changes(&base_of(&base), &base);
    assert!(changes.is_empty(), "{changes:?}");
    assert_eq!(changes, RemoteChanges::default());
}

#[test]
fn an_image_whose_signed_url_alone_changed_is_equal() {
    let before = blocks(&[
        paragraph(1, "one"),
        image(2, "https://s3/a?sig=1", "2020-01-01T01:00:00.000Z"),
    ]);
    let after = blocks(&[
        paragraph(1, "one"),
        image(2, "https://s3/b?sig=2", "2020-01-01T02:00:00.000Z"),
    ]);
    assert!(remote_changes(&base_of(&before), &after).is_empty());
}

#[test]
fn an_edited_block_is_changed() {
    let base = base_of(&blocks(&three()));
    let mut edited = three();
    edited[1] = paragraph(2, "two, edited");
    let changes = remote_changes(&base, &blocks(&edited));
    assert_eq!(ids(&changes.changed), [id(2)]);
    assert!(changes.added.is_empty() && changes.removed.is_empty() && changes.moved.is_empty());
    assert_eq!(changes.changed[0].excerpt, "two, edited");
}

#[test]
fn an_added_block_is_added() {
    let base = base_of(&blocks(&three()));
    let mut more = three();
    more.insert(1, paragraph(4, "four"));
    let changes = remote_changes(&base, &blocks(&more));
    assert_eq!(ids(&changes.added), [id(4)]);
    assert!(changes.changed.is_empty() && changes.removed.is_empty() && changes.moved.is_empty());
}

#[test]
fn a_removed_block_is_removed() {
    let base = base_of(&blocks(&three()));
    let mut fewer = three();
    fewer.remove(0);
    let changes = remote_changes(&base, &blocks(&fewer));
    assert_eq!(ids(&changes.removed), [id(1)]);
    assert_eq!(changes.removed[0].excerpt, "one");
    assert!(changes.changed.is_empty() && changes.added.is_empty() && changes.moved.is_empty());
}

#[test]
fn a_reordered_block_is_moved_and_only_it() {
    let base = base_of(&blocks(&three()));
    let mut moved = three();
    let last = moved.pop().unwrap();
    moved.insert(0, last);
    let changes = remote_changes(&base, &blocks(&moved));
    assert_eq!(ids(&changes.moved), [id(3)]);
    assert!(changes.changed.is_empty() && changes.added.is_empty() && changes.removed.is_empty());
}

#[test]
fn a_block_under_another_parent_is_moved() {
    let base = base_of(&blocks(&[
        json!({
            "object": "block", "id": id(1), "type": "bulleted_list_item",
            "last_edited_time": "2020-01-01T00:00:00.000Z", "has_children": false,
            "bulleted_list_item": {"rich_text": []}
        }),
        paragraph(2, "two"),
    ]));
    let parent = json!({
        "object": "block", "id": id(1), "type": "bulleted_list_item",
        "last_edited_time": "2020-01-01T00:00:00.000Z", "has_children": true,
        "bulleted_list_item": {"rich_text": []}
    });
    let mut parent = Block::from_json(&parent).unwrap();
    parent.children = blocks(&[paragraph(2, "two")]);
    let remote = vec![parent];
    let changes = remote_changes(&base, &remote);
    assert_eq!(ids(&changes.moved), [id(2)]);
}

#[test]
fn the_subtree_of_a_placeholder_is_not_compared() {
    let bullet = json!({
        "object": "block", "id": id(1), "type": "bulleted_list_item",
        "last_edited_time": "2020-01-01T00:00:00.000Z", "has_children": true,
        "bulleted_list_item": {"rich_text": []}
    });
    let mut bullet = Block::from_json(&bullet).unwrap();
    let mut base = base_of(&[bullet.clone()]);
    base.blocks[0].opaque = true;
    bullet.children = blocks(&[paragraph(2, "Nested child")]);
    assert!(remote_changes(&base, &[bullet.clone()]).is_empty());

    // The placeholder itself is still compared.
    bullet.raw["bulleted_list_item"] = json!({"rich_text": [{"type": "text",
        "text": {"content": "edited"}, "plain_text": "edited"}]});
    let changes = remote_changes(&base, &[bullet]);
    assert_eq!(ids(&changes.changed), [id(1)]);
    assert!(changes.added.is_empty());
}

#[test]
fn the_text_names_every_block_under_its_heading() {
    let remote = RemoteChanges {
        changed: vec![summary(&id(1), "paragraph", "edited words")],
        added: vec![summary(&id(2), "heading_1", "New")],
        removed: vec![summary(&id(3), "paragraph", "")],
        moved: vec![summary(&id(4), "paragraph", "moved")],
        ..RemoteChanges::default()
    };
    let text = diff_text(&remote, &["Intro".to_string()]);
    let expected = format!(
        "remote changed\n  {} (paragraph): edited words\n\n\
         remote added\n  {} (heading_1): New\n\n\
         remote removed\n  {} (paragraph)\n\n\
         remote moved\n  {} (paragraph): moved\n\n\
         local changes\n  Intro\n\n",
        id(1),
        id(2),
        id(3),
        id(4)
    );
    assert_eq!(text, expected);
    let empty = diff_text(&RemoteChanges::default(), &[]);
    assert_eq!(empty.matches("(none)").count(), 5);
    assert_eq!(diff_title("Spec"), "*Notion diff: Spec*");
}

fn summary(id: &str, kind: &str, excerpt: &str) -> crate::diff_view::BlockSummary {
    crate::diff_view::BlockSummary {
        id: id.to_string(),
        kind: kind.to_string(),
        excerpt: excerpt.to_string(),
    }
}

#[gpui::test]
async fn the_diff_buffer_is_read_only_and_names_each_changed_block(cx: &mut TestAppContext) {
    let (workspace, cx) = workspace_with_actions(cx).await;
    let remote = RemoteChanges {
        changed: vec![summary(&id(1), "paragraph", "edited words")],
        added: vec![summary(&id(2), "heading_1", "New")],
        removed: vec![summary(&id(3), "paragraph", "gone")],
        moved: Vec::new(),
        ..RemoteChanges::default()
    };
    let local = vec!["paragraph two edited".to_string()];
    workspace.update_in(cx, |workspace, window, cx| {
        open_diff_view("Spec", &remote, &local, workspace, window, cx)
    });
    cx.run_until_parked();
    workspace.read_with(cx, |workspace, cx| {
        let editor = workspace
            .active_item_as::<Editor>(cx)
            .expect("the diff buffer is the active item");
        let editor = editor.read(cx);
        assert!(editor.read_only(cx));
        assert_eq!(editor.buffer().read(cx).title(cx), "*Notion diff: Spec*");
        let text = editor.text(cx);
        for needed in [
            "remote changed",
            "remote added",
            "remote removed",
            "local changes",
            &id(1),
            &id(2),
            &id(3),
            "edited words",
            "paragraph two edited",
        ] {
            assert!(text.contains(needed), "{needed:?} in {text:?}");
        }
    });
}
