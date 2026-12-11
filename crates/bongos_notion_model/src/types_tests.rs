use serde_json::{Value, json};

use crate::id::PageId;
use crate::types::{Block, BlockKind, Page, ParentRef, ParseError, RichText, RichTextKind};

const BLOCKS: &str = include_str!("../test-fixtures/blocks.json");
const PAGE: &str = include_str!("../test-fixtures/page.json");

fn fixture_blocks() -> Vec<Value> {
    serde_json::from_str(BLOCKS).unwrap()
}

fn block_of(type_str: &str) -> Block {
    let value = fixture_blocks()
        .into_iter()
        .find(|block| block["type"] == type_str)
        .unwrap_or_else(|| panic!("no fixture block of type {type_str}"));
    Block::from_json(&value).unwrap()
}

#[test]
fn every_fixture_block_parses_with_the_expected_kind() {
    let expected = [
        ("paragraph", BlockKind::Paragraph, true),
        ("heading_1", BlockKind::Heading1, true),
        ("heading_2", BlockKind::Heading2, true),
        ("heading_3", BlockKind::Heading3, true),
        ("bulleted_list_item", BlockKind::BulletedListItem, true),
        ("numbered_list_item", BlockKind::NumberedListItem, true),
        ("to_do", BlockKind::ToDo, true),
        ("quote", BlockKind::Quote, true),
        ("code", BlockKind::Code, true),
        ("divider", BlockKind::Divider, true),
        ("image", BlockKind::Image, true),
        ("table", BlockKind::Table, true),
        ("table_row", BlockKind::TableRow, true),
        ("callout", BlockKind::Callout, false),
        ("toggle", BlockKind::Toggle, false),
        ("child_page", BlockKind::ChildPage, false),
        ("child_database", BlockKind::ChildDatabase, false),
        ("synced_block", BlockKind::SyncedBlock, false),
        ("column_list", BlockKind::ColumnList, false),
        ("column", BlockKind::Column, false),
        ("embed", BlockKind::Embed, false),
        ("bookmark", BlockKind::Bookmark, false),
        ("equation", BlockKind::Equation, false),
        ("file", BlockKind::File, false),
        ("pdf", BlockKind::Pdf, false),
        ("video", BlockKind::Video, false),
        ("audio", BlockKind::Audio, false),
        ("link_preview", BlockKind::LinkPreview, false),
        ("link_to_page", BlockKind::LinkToPage, false),
        ("table_of_contents", BlockKind::TableOfContents, false),
        ("breadcrumb", BlockKind::Breadcrumb, false),
        ("unsupported", BlockKind::Unsupported, false),
        ("ai_block", BlockKind::Other("ai_block".into()), false),
    ];
    let blocks = fixture_blocks();
    assert_eq!(blocks.len(), expected.len());
    for (value, (type_str, kind, writable)) in blocks.iter().zip(expected) {
        let block = Block::from_json(value).unwrap();
        assert_eq!(block.kind, kind, "{type_str}");
        assert_eq!(block.kind.as_type_str(), type_str);
        assert_eq!(BlockKind::from_type_str(type_str), kind);
        assert_eq!(block.kind.is_writable(), writable, "{type_str}");
        assert_eq!(&block.raw, value, "{type_str}");
        assert_eq!(block.last_edited_time, "2026-01-02T03:04:00.000Z");
        assert!(block.children.is_empty());
    }
}

#[test]
fn block_ids_are_normalized_and_has_children_is_read() {
    let bullet = block_of("bulleted_list_item");
    assert_eq!(bullet.id.to_string(), "b0000000000040008000000000000005");
    assert!(bullet.has_children);
    assert!(!block_of("paragraph").has_children);
}

#[test]
fn rich_text_items_keep_text_annotations_and_links() {
    let paragraph = block_of("paragraph");
    let items = &paragraph.rich_text;
    assert_eq!(items.len(), 5);

    assert_eq!(items[0], RichText::plain("Plain "));

    let loud = &items[1];
    assert_eq!(loud.text, "loud");
    assert!(loud.annotations.bold);
    assert!(loud.annotations.italic);
    assert!(loud.annotations.strikethrough);
    assert!(loud.annotations.underline);
    assert!(loud.annotations.code);
    assert_eq!(loud.annotations.color, "red");

    assert_eq!(items[2].href.as_deref(), Some("https://example.com/"));
    assert_eq!(items[2].kind, RichTextKind::Text);

    assert_eq!(items[3].kind, RichTextKind::Mention);
    assert_eq!(items[3].text, "Other page");

    assert_eq!(items[4].kind, RichTextKind::Equation);
    assert_eq!(items[4].text, "E=mc^2");
}

#[test]
fn type_specific_fields_stay_reachable_through_raw() {
    assert_eq!(block_of("to_do").raw["to_do"]["checked"], json!(true));
    assert_eq!(block_of("code").raw["code"]["language"], json!("kotlin"));
    let image = block_of("image");
    assert_eq!(
        image.raw["image"]["external"]["url"],
        json!("https://example.com/a.png")
    );
    assert_eq!(
        image.raw["image"]["caption"][0]["plain_text"],
        json!("A caption")
    );
    assert_eq!(block_of("table").raw["table"]["table_width"], json!(2));
    assert_eq!(
        block_of("table_row").raw["table_row"]["cells"][1][0]["plain_text"],
        json!("b")
    );
    assert_eq!(
        block_of("child_page").raw["child_page"]["title"],
        json!("Sub page")
    );
}

#[test]
fn an_unknown_type_is_kept_by_name() {
    let block = block_of("ai_block");
    assert_eq!(block.kind, BlockKind::Other("ai_block".into()));
    assert_eq!(block.raw["ai_block"]["prompt"], json!("summarize"));
    assert!(block.rich_text.is_empty());
}

#[test]
fn malformed_blocks_are_errors() {
    assert_eq!(Block::from_json(&json!([])), Err(ParseError::NotAnObject));
    assert_eq!(
        Block::from_json(&json!({"type": "paragraph"})),
        Err(ParseError::Missing("id"))
    );
    assert_eq!(
        Block::from_json(&json!({"id": "b0000000000040008000000000000005"})),
        Err(ParseError::Missing("type"))
    );
    assert!(matches!(
        Block::from_json(&json!({"id": "nope", "type": "paragraph"})),
        Err(ParseError::Id(_))
    ));
    assert_eq!(
        Block::from_json(&json!({
            "id": "b0000000000040008000000000000005",
            "type": "paragraph",
            "paragraph": {"rich_text": [{"text": {"content": "x"}}]}
        })),
        Err(ParseError::Missing("type"))
    );
}

#[test]
fn rich_text_request_shape() {
    let mut item = RichText::plain("hi");
    item.annotations.bold = true;
    item.href = Some("https://example.com/".into());
    assert_eq!(
        item.to_json(),
        json!({
            "type": "text",
            "text": {"content": "hi", "link": {"url": "https://example.com/"}},
            "annotations": {
                "bold": true, "italic": false, "strikethrough": false,
                "underline": false, "code": false, "color": "default"
            }
        })
    );
    let equation = RichText {
        kind: RichTextKind::Equation,
        ..RichText::plain("x^2")
    };
    assert_eq!(equation.to_json()["equation"], json!({"expression": "x^2"}));
    assert_eq!(RichText::from_json(&item.to_json()).unwrap(), item);
}

#[test]
fn page_reads_title_url_and_parent() {
    let value: Value = serde_json::from_str(PAGE).unwrap();
    let page = Page::from_json(&value).unwrap();
    assert_eq!(page.id.to_string(), "1a2b3c4d5e6f4a7b8c9d0e1f2a3b4c5d");
    assert_eq!(page.title, "Design notes");
    assert_eq!(
        page.url,
        "https://www.notion.so/Design-notes-1a2b3c4d5e6f4a7b8c9d0e1f2a3b4c5d"
    );
    assert_eq!(page.last_edited_time, "2026-01-02T03:04:00.000Z");
    let parent: PageId = "ffffffffffff4fff8fffffffffffffff".parse().unwrap();
    assert_eq!(page.parent, Some(ParentRef::Page(parent)));
}

#[test]
fn page_without_title_or_parent_still_parses() {
    let page = Page::from_json(&json!({
        "id": "1a2b3c4d5e6f4a7b8c9d0e1f2a3b4c5d",
        "parent": {"type": "workspace", "workspace": true},
        "properties": {"Tags": {"type": "multi_select", "multi_select": []}}
    }))
    .unwrap();
    assert_eq!(page.title, "");
    assert_eq!(page.url, "");
    assert_eq!(page.parent, Some(ParentRef::Workspace));
    assert_eq!(
        Page::from_json(&json!({"object": "page"})),
        Err(ParseError::Missing("id"))
    );
}
