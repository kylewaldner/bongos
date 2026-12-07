use serde_json::{Value, json};

use crate::api::ApiError;
use crate::parse::{self, LocalBlock, MAX_RICH_TEXT_CHARS};
use crate::placeholder::placeholder_link;
use crate::render;
use crate::types::{Block, BlockKind};

const ID: &str = "0123456789abcdef0123456789abcdef";

fn blocks(markdown: &str) -> Vec<LocalBlock> {
    parse::document(markdown).blocks
}

fn only(markdown: &str) -> LocalBlock {
    let mut parsed = blocks(markdown);
    assert_eq!(parsed.len(), 1, "{parsed:#?}");
    parsed.remove(0)
}

fn text_json(content: &str, annotations: Value) -> Value {
    json!({
        "type": "text",
        "text": { "content": content },
        "plain_text": content,
        "annotations": annotations,
    })
}

/// What `render` writes for a block of `type_str` with `object` as its type object.
fn rendered(type_str: &str, object: Value) -> String {
    let block = Block::from_json(&json!({
        "id": ID,
        "type": type_str,
        type_str: object,
    }))
    .unwrap();
    render::render_block(&block, 0).markdown
}

fn plain(content: &str) -> Value {
    text_json(content, json!({}))
}

fn texts(block: &LocalBlock) -> Vec<&str> {
    block.rich_text.iter().map(|item| &*item.text).collect()
}

#[test]
fn title_is_the_first_level_one_atx_heading() {
    let parsed = parse::document("\n# My page\n\nbody\n");
    assert_eq!(parsed.title.as_deref(), Some("My page"));
    assert_eq!(parsed.blocks.len(), 1);
    assert_eq!(parsed.blocks[0].kind, BlockKind::Paragraph);
}

#[test]
fn no_title_when_the_heading_is_not_first_or_not_level_one() {
    let parsed = parse::document("intro\n\n# Later\n");
    assert_eq!(parsed.title, None);
    assert_eq!(parsed.blocks.len(), 2);
    assert_eq!(parse::document("## Two\n").title, None);
    assert_eq!(parse::document("Setext\n=====\n").title, None);
}

#[test]
fn paragraphs_and_headings() {
    let parsed = blocks("one\n\n# h1\n\n## h2\n\n### h3\n\n#### h4\n\n###### h6\n");
    let kinds: Vec<_> = parsed.iter().map(|block| block.kind.clone()).collect();
    assert_eq!(
        kinds,
        vec![
            BlockKind::Paragraph,
            BlockKind::Heading1,
            BlockKind::Heading2,
            BlockKind::Heading3,
            BlockKind::Heading3,
            BlockKind::Heading3,
        ]
    );
}

#[test]
fn inline_annotations_and_links() {
    let block = only("a **b** _c_ ~~d~~ `e` [f](https://example.com/x)");
    assert_eq!(
        texts(&block),
        vec!["a ", "b", " ", "c", " ", "d", " ", "e", " ", "f"]
    );
    let items = &block.rich_text;
    assert!(items[1].annotations.bold);
    assert!(items[3].annotations.italic);
    assert!(items[5].annotations.strikethrough);
    assert!(items[7].annotations.code);
    assert_eq!(items[9].href.as_deref(), Some("https://example.com/x"));
    assert!(!items[0].annotations.bold && items[0].href.is_none());
}

#[test]
fn lists_quotes_dividers() {
    let parsed = blocks("- a\n\n1. b\n\n> q\n\n---\n");
    let kinds: Vec<_> = parsed.iter().map(|block| block.kind.clone()).collect();
    assert_eq!(
        kinds,
        vec![
            BlockKind::BulletedListItem,
            BlockKind::NumberedListItem,
            BlockKind::Quote,
            BlockKind::Divider,
        ]
    );
}

#[test]
fn nested_lists_become_children() {
    let block = only("- a\n  - b\n    1. c\n  - d\n");
    assert_eq!(texts(&block), vec!["a"]);
    assert_eq!(block.children.len(), 2);
    assert_eq!(texts(&block.children[0]), vec!["b"]);
    assert_eq!(
        block.children[0].children[0].kind,
        BlockKind::NumberedListItem
    );
    assert_eq!(block.text_key, "- a");
}

#[test]
fn task_list_gives_to_do_with_checked() {
    let parsed = blocks("- [ ] open\n- [x] done\n");
    assert_eq!(parsed.len(), 2);
    assert_eq!(parsed[0].kind, BlockKind::ToDo);
    assert_eq!(parsed[0].checked, Some(false));
    assert_eq!(parsed[1].kind, BlockKind::ToDo);
    assert_eq!(parsed[1].checked, Some(true));
    assert_eq!(texts(&parsed[1]), vec!["done"]);
    assert_eq!(parsed[1].text_key, "- [x] done");
}

#[test]
fn code_block_has_language_and_body() {
    let block = only("```rust\nfn main() {}\n```\n");
    assert_eq!(block.kind, BlockKind::Code);
    assert_eq!(block.language.as_deref(), Some("rust"));
    assert_eq!(texts(&block), vec!["fn main() {}"]);
    let unknown = only("```nonsense\nx\n```\n");
    assert_eq!(unknown.language.as_deref(), Some("plain text"));
    assert_eq!(
        only("```\nx\n```\n").language.as_deref(),
        Some("plain text")
    );
}

#[test]
fn code_text_key_matches_render() {
    let block = only("```py\na\n\nb\n```\n");
    assert_eq!(block.language.as_deref(), Some("python"));
    let expected = rendered(
        "code",
        json!({ "language": "python", "rich_text": [plain("a\n\nb")] }),
    );
    assert_eq!(block.text_key, expected);
}

#[test]
fn image_paragraph_is_an_image_block() {
    let block = only("![the cat](https://example.com/cat.png)\n");
    assert_eq!(block.kind, BlockKind::Image);
    assert_eq!(block.url.as_deref(), Some("https://example.com/cat.png"));
    assert_eq!(block.caption.len(), 1);
    assert_eq!(block.caption[0].text, "the cat");
    assert_eq!(block.text_key, "![the cat](https://example.com/cat.png)");
    let mixed = only("see ![x](https://example.com/x.png) here");
    assert_eq!(mixed.kind, BlockKind::Paragraph);
}

#[test]
fn table_has_header_and_rows() {
    let block = only("| a | b |\n| --- | --- |\n| 1 | 2 |\n| 3 | 4 |\n");
    assert_eq!(block.kind, BlockKind::Table);
    assert!(block.has_column_header);
    assert_eq!(block.table_width, Some(2));
    assert_eq!(block.children.len(), 3);
    assert!(
        block
            .children
            .iter()
            .all(|row| row.kind == BlockKind::TableRow)
    );
    assert_eq!(block.children[1].cells[0][0].text, "1");
    assert_eq!(
        block.text_key,
        "| a | b |\n| --- | --- |\n| 1 | 2 |\n| 3 | 4 |"
    );
}

#[test]
fn table_with_an_empty_header_has_no_column_header() {
    let block = only("|  |  |\n| --- | --- |\n| 1 | 2 |\n");
    assert!(!block.has_column_header);
    assert_eq!(block.children.len(), 1);
    assert_eq!(block.text_key, "|  |  |\n| --- | --- |\n| 1 | 2 |");
}

#[test]
fn placeholder_line_parses_with_its_id() {
    let link = placeholder_link("callout", "Heads [up]", &ID.parse().unwrap());
    let block = only(&format!("{link}\n"));
    assert_eq!(block.placeholder, Some(ID.parse().unwrap()));
    assert_eq!(block.text_key, link);
    assert_eq!(block.kind, BlockKind::Paragraph);
}

#[test]
fn placeholder_text_key_matches_render() {
    let block = Block::from_json(&json!({
        "id": ID,
        "type": "callout",
        "callout": { "rich_text": [plain("Heads up")] },
    }))
    .unwrap();
    let rendered = render::render_block(&block, 0);
    assert!(rendered.placeholder);
    let parsed = only(&rendered.markdown);
    assert_eq!(parsed.placeholder, Some(ID.parse().unwrap()));
    assert_eq!(parsed.text_key, rendered.markdown);
}

#[test]
fn spelling_differences_share_a_text_key() {
    let italic = rendered(
        "paragraph",
        json!({ "rich_text": [text_json("x", json!({ "italic": true }))] }),
    );
    assert_eq!(only("_x_").text_key, italic);
    assert_eq!(only("*x*").text_key, italic);

    let bullet = rendered(
        "bulleted_list_item",
        json!({ "rich_text": [plain("item")] }),
    );
    assert_eq!(only("* item").text_key, bullet);
    assert_eq!(only("- item").text_key, bullet);
    assert_eq!(only("+ item").text_key, bullet);

    let heading = rendered("heading_3", json!({ "rich_text": [plain("h")] }));
    assert_eq!(only("#### h").text_key, heading);
    assert_eq!(only("### h").text_key, heading);

    let numbered = rendered("numbered_list_item", json!({ "rich_text": [plain("n")] }));
    assert_eq!(only("2. n").text_key, numbered);
    assert_eq!(only("1. n").text_key, numbered);
}

#[test]
fn whitespace_only_differences_share_a_text_key() {
    let expected = rendered("paragraph", json!({ "rich_text": [plain("a b c")] }));
    assert_eq!(only("a b c").text_key, expected);
    assert_eq!(only("  a   b\tc  ").text_key, expected);
    assert_eq!(only("a\nb\n   c").text_key, expected);
    let bold = rendered(
        "paragraph",
        json!({ "rich_text": [plain("x "), text_json("y", json!({ "bold": true }))] }),
    );
    assert_eq!(only("x   **y**  ").text_key, bold);
}

#[test]
fn html_falls_back_to_a_paragraph() {
    let parsed = blocks("<div>hello</div>\n\nafter\n");
    assert_eq!(parsed.len(), 2);
    assert_eq!(parsed[0].kind, BlockKind::Paragraph);
    assert_eq!(texts(&parsed[0]), vec!["<div>hello</div>"]);
    assert_eq!(texts(&parsed[1]), vec!["after"]);
}

#[test]
fn quote_of_non_paragraphs_falls_back_to_a_paragraph() {
    let parsed = blocks("> - a\n> - b\n\nafter\n");
    assert_eq!(parsed.len(), 2);
    assert_eq!(parsed[0].kind, BlockKind::Paragraph);
    assert_eq!(texts(&parsed[1]), vec!["after"]);
}

#[test]
fn a_long_paragraph_splits_into_items_of_at_most_2000_characters() {
    let long = "é".repeat(4500);
    let parsed = blocks(&long);
    let new_blocks = parse::to_new_blocks(&parsed).unwrap();
    let lengths: Vec<usize> = new_blocks[0]
        .rich_text
        .iter()
        .map(|item| item.text.chars().count())
        .collect();
    assert_eq!(lengths, vec![MAX_RICH_TEXT_CHARS, MAX_RICH_TEXT_CHARS, 500]);
    let joined: String = new_blocks[0]
        .rich_text
        .iter()
        .map(|item| &*item.text)
        .collect();
    assert_eq!(joined, long);
}

#[test]
fn more_than_100_rich_text_items_is_refused() {
    let many = (0..101)
        .map(|n| format!("**{n}** x"))
        .collect::<Vec<_>>()
        .join(" ");
    let parsed = blocks(&many);
    assert!(parsed[0].rich_text.len() > 100);
    assert!(matches!(
        parse::to_new_blocks(&parsed),
        Err(ApiError::Validation(_))
    ));
    let few = blocks("**a** b");
    assert!(parse::to_new_blocks(&few).is_ok());
}

#[test]
fn new_blocks_carry_kind_fields_and_children() {
    let parsed = blocks("- [x] done\n  - sub\n\n```rust\nx\n```\n\n| a |\n| --- |\n| 1 |\n");
    let new_blocks = parse::to_new_blocks(&parsed).unwrap();
    assert_eq!(new_blocks.len(), 3);
    assert_eq!(new_blocks[0].kind, BlockKind::ToDo);
    assert_eq!(new_blocks[0].checked, Some(true));
    assert_eq!(new_blocks[0].children.len(), 1);
    assert_eq!(new_blocks[1].language.as_deref(), Some("rust"));
    assert_eq!(new_blocks[2].kind, BlockKind::Table);
    assert!(new_blocks[2].has_column_header);
    assert_eq!(new_blocks[2].table_width, Some(1));
    assert_eq!(new_blocks[2].children.len(), 2);
    assert_eq!(new_blocks[2].children[1].cells[0][0].text, "1");
}

#[test]
fn blocks_keep_their_source_spelling() {
    let doc = parse::document(
        "# T  *x*\n\n\\*x\\*\n\n#### h\n\n- a\n  more\n  - b\n    c\n\n[r]: https://example.com\n\n---\n",
    );
    assert_eq!(doc.title_source.as_deref(), Some("# T  *x*"));
    assert_eq!(doc.blocks[0].source, "\\*x\\*");
    assert_eq!(doc.blocks[0].text_key, "*x*");
    assert_eq!(doc.blocks[1].source, "#### h");
    assert_eq!(doc.blocks[2].source, "- a\n  more");
    assert_eq!(doc.blocks[2].children[0].source, "- b\n  c");
    assert_eq!(doc.blocks[3].source, "---");
    assert_eq!(
        doc.loose_source,
        vec!["[r]: https://example.com".to_string()]
    );
}

#[test]
fn an_item_with_text_after_a_nested_block_keeps_its_text_key_as_source() {
    let item = only("- a\n\n  - b\n\n  after\n");
    assert_eq!(item.source, item.text_key);
}

#[test]
fn an_item_source_gives_the_column_its_children_belong_at() {
    let item = only("-   parent\n    - child\n");
    assert_eq!(item.source, "-   parent");
    assert_eq!(item.children.len(), 1);
    assert_eq!(parse::list_content_column(&item.source), 4);

    let item = only("10. parent\n    - child\n");
    assert_eq!(item.source, "10. parent");
    assert_eq!(item.children.len(), 1);
    assert_eq!(parse::list_content_column(&item.source), 4);

    assert_eq!(parse::list_content_column("1) x"), 3);
    assert_eq!(parse::list_content_column("- [ ] x"), 2);
    assert_eq!(parse::list_content_column("-      code"), 2);
    assert_eq!(parse::list_content_column("-"), 2);
}

#[test]
fn an_indented_code_block_keeps_its_indent_in_its_source() {
    let block = only("    a\n    *b*\n");
    assert_eq!(block.kind, BlockKind::Code);
    assert_eq!(block.source, "    a\n    *b*");
    assert_eq!(only(&block.source).kind, BlockKind::Code);

    let item = only("- a\n\n      code\n      *b*\n");
    assert_eq!(item.children[0].kind, BlockKind::Code);
    assert_eq!(item.children[0].source, "    code\n    *b*");
}

#[test]
fn an_item_with_more_than_blocks_after_a_nested_block_keeps_its_text_key_as_source() {
    for markdown in [
        "- a *x*\n\n  - b\n\n  ![](https://example.com/i.png)\n",
        "- a *x*\n\n  - b\n\n  [r]: https://example.com\n",
    ] {
        let item = only(markdown);
        assert_eq!(item.source, item.text_key, "{markdown:?}");
    }
    let item = only("- a *x*\n\n  - b\n\n  ---\n");
    assert_eq!(item.source, "- a *x*");
}

#[test]
fn tabs_and_crlf_line_endings_in_source() {
    let item = only("-\ta *x*\n");
    assert_eq!(item.source, item.text_key);
    let item = only("- a\r\n  more\r\n");
    assert_eq!(item.source, "- a\n  more");
    let doc = parse::document("x [r]\r\n\r\n[r]: https://example.com\r\n\"t\"\r\n");
    assert!(doc.loose_source.iter().all(|gap| !gap.contains('\r')));
}
