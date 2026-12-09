use serde_json::{Value, json};

use crate::id::BlockId;
use crate::placeholder::parse_placeholder;
use crate::render::{self, MAX_DEPTH};
use crate::types::{Block, BlockKind, Page};

fn block_id(n: u32) -> String {
    format!("{n:032x}")
}

/// A block from its JSON, with `children` (a JSON array under that key) parsed recursively.
fn parse_block(value: &Value) -> Block {
    let mut block = Block::from_json(value).unwrap();
    if let Some(children) = value
        .get("children")
        .and_then(Value::as_array)
        .filter(|children| !children.is_empty())
    {
        block.children = children.iter().map(parse_block).collect();
        block.has_children = true;
    }
    block
}

fn text(content: &str) -> Value {
    json!({ "type": "text", "text": { "content": content }, "plain_text": content })
}

fn paragraph_of(n: u32, items: Vec<Value>) -> Block {
    parse_block(&json!({
        "id": block_id(n),
        "type": "paragraph",
        "paragraph": { "rich_text": items },
    }))
}

fn bullet(n: u32, content: &str, children: Vec<Value>) -> Value {
    json!({
        "id": block_id(n),
        "type": "bulleted_list_item",
        "bulleted_list_item": { "rich_text": [text(content)] },
        "children": children,
    })
}

fn page_titled(title: &str) -> Page {
    Page::from_json(&json!({
        "id": block_id(0xfeed),
        "properties": { "Name": { "type": "title", "title": [text(title)] } },
    }))
    .unwrap()
}

#[test]
fn the_fixture_page_renders_to_the_expected_file() {
    let fixture: Value = serde_json::from_str(include_str!("../test-fixtures/render-page.json"))
        .expect("fixture is JSON");
    let page = Page::from_json(&fixture["page"]).unwrap();
    let blocks: Vec<Block> = fixture["blocks"]
        .as_array()
        .unwrap()
        .iter()
        .map(parse_block)
        .collect();
    let rendered = render::page(&page, &blocks);
    assert_eq!(
        rendered.markdown,
        include_str!("../test-fixtures/render-page.md")
    );
    assert_eq!(rendered.blocks.len(), blocks.len());
    assert!(!rendered.blocks[0].placeholder);
    assert!(rendered.blocks[10].placeholder);
    assert!(rendered.blocks.iter().all(|block| !block.lossy));
    assert_eq!(rendered.blocks[2].children.len(), 2);
    assert_eq!(rendered.blocks[2].markdown, "- one");
}

#[test]
fn an_empty_page_is_only_its_title() {
    let rendered = render::page(&page_titled("Empty"), &[]);
    assert_eq!(rendered.markdown, "# Empty\n");
    assert!(rendered.blocks.is_empty());
}

#[test]
fn every_opaque_kind_renders_one_placeholder_link_with_its_id() {
    let kinds = [
        "callout",
        "toggle",
        "child_page",
        "child_database",
        "synced_block",
        "column_list",
        "embed",
        "bookmark",
        "equation",
        "file",
        "pdf",
        "video",
        "audio",
        "link_preview",
        "link_to_page",
        "table_of_contents",
        "breadcrumb",
        "unsupported",
        "some_future_type",
    ];
    for (index, kind) in kinds.iter().enumerate() {
        let id = block_id(index as u32 + 1);
        let block = parse_block(&json!({
            "id": id,
            "type": kind,
            *kind: { "rich_text": [text("label")], "title": "label" },
            "has_children": true,
            "children": [{
                "id": block_id(1000 + index as u32),
                "type": "paragraph",
                "paragraph": { "rich_text": [text("hidden")] },
            }],
        }));
        let rendered = render::render_block(&block, 0);
        assert!(rendered.placeholder, "{kind}");
        assert!(rendered.children.is_empty(), "{kind}");
        assert!(!rendered.markdown.contains('\n'), "{kind}");
        assert!(!rendered.markdown.contains("hidden"), "{kind}");
        let parsed: BlockId = parse_placeholder(&rendered.markdown)
            .unwrap_or_else(|| panic!("{kind} is not one placeholder link"));
        assert_eq!(parsed.as_str(), id, "{kind}");
    }
}

#[test]
fn a_notion_hosted_image_is_a_placeholder() {
    let block = parse_block(&json!({
        "id": block_id(1),
        "type": "image",
        "image": { "type": "file", "file": { "url": "https://files.example/expiring" }, "caption": [] },
    }));
    let rendered = render::render_block(&block, 0);
    assert!(rendered.placeholder);
    assert!(!rendered.markdown.contains("expiring"));
}

#[test]
fn a_toggleable_heading_is_a_placeholder() {
    let block = parse_block(&json!({
        "id": block_id(1),
        "type": "heading_2",
        "heading_2": { "is_toggleable": true, "rich_text": [text("Folded")] },
    }));
    assert!(render::render_block(&block, 0).placeholder);
}

#[test]
fn a_colored_paragraph_is_lossy_but_keeps_its_text() {
    let mut colored = text("red words");
    colored["annotations"] = json!({ "color": "red" });
    let rendered = render::render_block(&paragraph_of(1, vec![colored]), 0);
    assert_eq!(rendered.markdown, "red words");
    assert!(rendered.lossy);
    assert!(!rendered.placeholder);
}

#[test]
fn an_underlined_paragraph_is_lossy() {
    let mut underlined = text("under");
    underlined["annotations"] = json!({ "underline": true });
    let rendered = render::render_block(&paragraph_of(1, vec![underlined]), 0);
    assert_eq!(rendered.markdown, "under");
    assert!(rendered.lossy);
}

#[test]
fn a_default_color_paragraph_is_not_lossy() {
    let mut item = text("fine");
    item["annotations"] = json!({ "bold": true, "color": "default" });
    let rendered = render::render_block(&paragraph_of(1, vec![item]), 0);
    assert_eq!(rendered.markdown, "**fine**");
    assert!(!rendered.lossy);
}

#[test]
fn a_mention_renders_as_at_name_and_is_lossy() {
    let mention = json!({
        "type": "mention",
        "mention": { "type": "page", "page": { "id": block_id(9) } },
        "plain_text": "Roadmap",
        "href": "https://www.notion.so/Roadmap",
    });
    let user = json!({
        "type": "mention",
        "mention": { "type": "user", "user": { "id": block_id(10) } },
        "plain_text": "@Ada",
    });
    let rendered = render::render_block(
        &paragraph_of(1, vec![text("see "), mention, text(" and "), user]),
        0,
    );
    assert_eq!(rendered.markdown, "see @Roadmap and @Ada");
    assert!(rendered.lossy);
}

#[test]
fn an_inline_equation_keeps_its_text_and_is_lossy() {
    let equation = json!({
        "type": "equation",
        "equation": { "expression": "x^2" },
        "plain_text": "x^2",
    });
    let rendered = render::render_block(&paragraph_of(1, vec![equation]), 0);
    assert_eq!(rendered.markdown, "$x^2$");
    assert!(rendered.lossy);
}

#[test]
fn nested_lists_indent_two_spaces_per_level() {
    let nested = bullet(
        1,
        "top",
        vec![bullet(2, "middle", vec![bullet(3, "bottom", vec![])])],
    );
    let page = render::page(&page_titled("Lists"), &[parse_block(&nested)]);
    assert_eq!(
        page.markdown,
        "# Lists\n\n- top\n  - middle\n    - bottom\n"
    );
    let top = &page.blocks[0];
    assert_eq!(top.markdown, "- top");
    assert_eq!(top.children[0].children[0].markdown, "- bottom");
}

#[test]
fn a_list_item_with_a_non_list_child_is_a_placeholder() {
    let item = parse_block(&json!({
        "id": block_id(1),
        "type": "bulleted_list_item",
        "bulleted_list_item": { "rich_text": [text("item")] },
        "children": [{
            "id": block_id(2),
            "type": "paragraph",
            "paragraph": { "rich_text": [text("loose")] },
        }],
    }));
    let rendered = render::render_block(&item, 0);
    assert!(rendered.placeholder);
    assert!(!rendered.markdown.contains("loose"));
}

#[test]
fn a_table_renders_with_its_header() {
    let row = |n: u32, cells: [&str; 2]| {
        json!({
            "id": block_id(n),
            "type": "table_row",
            "table_row": { "cells": [[text(cells[0])], [text(cells[1])]] },
        })
    };
    let table = |header: bool| {
        parse_block(&json!({
            "id": block_id(1),
            "type": "table",
            "table": { "table_width": 2, "has_column_header": header },
            "children": [row(2, ["Name", "Qty"]), row(3, ["a|b", "3"])],
        }))
    };
    let with_header = render::render_block(&table(true), 0);
    assert_eq!(
        with_header.markdown,
        "| Name | Qty |\n| --- | --- |\n| a\\|b | 3 |"
    );
    let without_header = render::render_block(&table(false), 0);
    assert_eq!(
        without_header.markdown,
        "|  |  |\n| --- | --- |\n| Name | Qty |\n| a\\|b | 3 |"
    );
    assert!(!with_header.placeholder);
}

#[test]
fn nesting_deeper_than_the_limit_becomes_a_placeholder() {
    // Depth 0 is the top level, so this chain has MAX_DEPTH + 2 levels.
    let mut value = bullet(100 + MAX_DEPTH as u32 + 1, "deepest", vec![]);
    for level in (0..=MAX_DEPTH as u32).rev() {
        value = bullet(100 + level, &format!("level {level}"), vec![value]);
    }
    let rendered = render::render_block(&parse_block(&value), 0);
    let mut current = &rendered;
    for _ in 0..MAX_DEPTH {
        assert!(!current.placeholder);
        current = &current.children[0];
    }
    assert!(!current.placeholder, "depth {MAX_DEPTH} still renders");
    let too_deep = &current.children[0];
    assert!(too_deep.placeholder);
    assert_eq!(
        parse_placeholder(&too_deep.markdown).unwrap().as_str(),
        block_id(100 + MAX_DEPTH as u32 + 1)
    );
}

#[test]
fn an_unknown_code_language_becomes_plain_text() {
    let code = |language: &str| {
        parse_block(&json!({
            "id": block_id(1),
            "type": "code",
            "code": { "language": language, "rich_text": [text("a = 1")] },
        }))
    };
    assert_eq!(
        render::render_block(&code("klingon"), 0).markdown,
        "```plain text\na = 1\n```"
    );
    assert_eq!(
        render::render_block(&code("python"), 0).markdown,
        "```python\na = 1\n```"
    );
}

#[test]
fn a_code_block_holding_a_fence_gets_a_longer_one() {
    let block = parse_block(&json!({
        "id": block_id(1),
        "type": "code",
        "code": { "language": "markdown", "rich_text": [text("```\nx\n```")] },
    }));
    assert_eq!(
        render::render_block(&block, 0).markdown,
        "````markdown\n```\nx\n```\n````"
    );
}

#[test]
fn a_non_list_block_with_children_is_a_placeholder() {
    for kind in ["paragraph", "quote", "heading_1"] {
        let block = parse_block(&json!({
            "id": block_id(1),
            "type": kind,
            kind: { "rich_text": [text("parent")] },
            "children": [{
                "id": block_id(2),
                "type": "paragraph",
                "paragraph": { "rich_text": [text("child")] },
            }],
        }));
        let rendered = render::render_block(&block, 0);
        assert!(rendered.placeholder, "{kind}");
        assert!(!rendered.markdown.contains("child"), "{kind}");
    }
}

#[test]
fn block_markdown_joins_siblings_with_a_blank_line() {
    let blocks = [
        paragraph_of(1, vec![text("one")]),
        paragraph_of(2, vec![text("two")]),
    ];
    assert_eq!(render::block_markdown(&blocks), "one\n\ntwo");
    assert_eq!(blocks[0].kind, BlockKind::Paragraph);
}

#[test]
fn rendering_is_repeatable() {
    let block = parse_block(&bullet(1, "x", vec![bullet(2, "y", vec![])]));
    assert_eq!(
        render::render_block(&block, 0),
        render::render_block(&block, 0)
    );
}
