//! Expectations for `parse::document`. The documents in `test-fixtures/parse-expectations.jsonl`
//! (one per line: a text and its document as `doc_json` writes it) were written by the walker over
//! parser events that the block view replaced, and every text must still give exactly that
//! document.
//! The seeded generated texts are pinned by a digest of their documents, and every text is also
//! checked against invariants that need no oracle.

use serde_json::{Map, Value, json};

use crate::api::ApiError;
use crate::id::BlockId;
use crate::parse::{self, LocalBlock, MAX_RICH_TEXT_CHARS, MAX_RICH_TEXT_ITEMS, ParsedDoc};
use crate::placeholder::placeholder_link;
use crate::types::{BlockKind, RichText};

const ID_A: &str = "0123456789abcdef0123456789abcdef";
const ID_B: &str = "fedcba9876543210fedcba9876543210";

/// The texts of the expectations, each with its document as `doc_json` writes it.
const EXPECTATIONS: &str = include_str!("../test-fixtures/parse-expectations.jsonl");

/// The digest (`digest`, over the `Debug` of each document) of the documents of
/// `generated_texts`, from the walker the block view replaced.
const GENERATED_DIGEST: u64 = 0x292f_abea_4437_7d39;

/// The source of every test file of the crate when the expectations were written: each string
/// literal in them was a text.
const TEST_SOURCES: &[&str] = &[
    include_str!("align_tests.rs"),
    include_str!("api_tests.rs"),
    include_str!("diff_tests.rs"),
    include_str!("fake_tests.rs"),
    include_str!("id_tests.rs"),
    include_str!("merge_tests.rs"),
    include_str!("parse_tests.rs"),
    include_str!("placeholder_tests.rs"),
    include_str!("render_tests.rs"),
    include_str!("snapshot_tests.rs"),
    include_str!("types_tests.rs"),
];

fn id(text: &str) -> BlockId {
    text.parse().unwrap()
}

fn placeholder(type_words: &str, label: &str, id_text: &str) -> String {
    placeholder_link(type_words, label, &id(id_text))
}

/// The string literals of a Rust source, escapes resolved. A literal it misreads is still a text
/// to check, so it only needs to be close.
fn string_literals(source: &str) -> Vec<String> {
    let chars: Vec<char> = source.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        match chars[i] {
            '/' if chars.get(i + 1) == Some(&'/') => {
                while i < chars.len() && chars[i] != '\n' {
                    i += 1;
                }
            }
            '\'' => {
                // A char literal ('x', '\n', '\''); anything else is a lifetime.
                if chars.get(i + 1) == Some(&'\\') {
                    i += 2;
                    while i < chars.len() && chars[i] != '\'' {
                        i += 1;
                    }
                    i += 1;
                } else if chars.get(i + 2) == Some(&'\'') {
                    i += 3;
                } else {
                    i += 1;
                }
            }
            'r' if matches!(chars.get(i + 1), Some('"' | '#'))
                && (i == 0 || !(chars[i - 1].is_alphanumeric() || chars[i - 1] == '_')) =>
            {
                let mut j = i + 1;
                let mut hashes = 0;
                while chars.get(j) == Some(&'#') {
                    hashes += 1;
                    j += 1;
                }
                if chars.get(j) != Some(&'"') {
                    i += 1;
                    continue;
                }
                j += 1;
                let start = j;
                loop {
                    if j >= chars.len() {
                        break;
                    }
                    if chars[j] == '"' && (1..=hashes).all(|k| chars.get(j + k) == Some(&'#')) {
                        break;
                    }
                    j += 1;
                }
                out.push(chars[start..j.min(chars.len())].iter().collect());
                i = j + 1 + hashes;
            }
            '"' => {
                let mut text = String::new();
                i += 1;
                while i < chars.len() && chars[i] != '"' {
                    if chars[i] == '\\' {
                        i += 1;
                        match chars.get(i) {
                            Some('n') => text.push('\n'),
                            Some('t') => text.push('\t'),
                            Some('r') => text.push('\r'),
                            Some('0') => text.push('\0'),
                            Some('u') => {
                                let close = (i..chars.len()).find(|&k| chars[k] == '}');
                                if let Some(close) = close {
                                    let hex: String = chars[i + 2..close].iter().collect();
                                    if let Some(c) =
                                        u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32)
                                    {
                                        text.push(c);
                                    }
                                    i = close;
                                }
                            }
                            Some('\n') => {
                                while chars.get(i + 1).is_some_and(|c| c.is_whitespace()) {
                                    i += 1;
                                }
                            }
                            Some(&c) => text.push(c),
                            None => {}
                        }
                    } else {
                        text.push(chars[i]);
                    }
                    i += 1;
                }
                out.push(text);
            }
            _ => {}
        }
        i += 1;
    }
    out
}

/// Hand-written texts at the edges of the block view.
fn edge_texts() -> Vec<String> {
    let a = placeholder("callout", "Heads [up]", ID_A);
    let b = placeholder("synced block", "", ID_B);
    let mut texts: Vec<String> = [
        "",
        "\n",
        "\n\n\n",
        "   ",
        " \t \n",
        "x",
        "trailing text without newline",
        "# Title",
        "# Title\n",
        "\n\n# Title\n\nbody",
        "#Title\n",
        "# T\n# T2\n",
        "## not a title\n",
        "Setext one\n===\n\nSetext two\n---\n",
        "Setext\n=====\nbody\n",
        "# h1 #\n## h2 ##\n### h3\n#### h4\n##### h5\n###### h6\n####### seven\n",
        "  # indented heading\n",
        "#\n",
        "- a\n- b\n- c\n",
        "- a\n\n- b\n\n- c\n",
        "- a\n  - b\n    - c\n      - d\n  - e\n- f\n",
        "1. one\n2. two\n   1. nested\n   2. nested\n3. three\n",
        "3) three\n4) four\n",
        "10. ten\n    - kid\n",
        "- [ ] open\n- [x] done\n- [X] done too\n",
        "- [ ] open\n\n- [x] loose done\n",
        "- [ ] task\n  - [x] nested task\n  - plain\n",
        "1. [ ] numbered task\n",
        "- [ ]\n- [x]\n",
        "- a\n\n  second paragraph\n- b\n",
        "- a\n  ```rust\n  let x = 1;\n  ```\n- b\n",
        "- a\n\n      indented code\n",
        "- a\n  > quote in item\n",
        "- a\n  # heading in item\n",
        "- a\n  ---\n",
        "- a\n  <div>html</div>\n",
        "- a\n  | t | u |\n  | - | - |\n  | 1 | 2 |\n",
        "- a\n\n  - b\n\n  after\n",
        "- a *x*\n\n  - b\n\n  ![](https://example.com/i.png)\n",
        "-\n  a\n",
        "-\n",
        "- \n- x\n",
        "-      code item\n",
        "-\ttab item\n",
        "\t- tab indented\n",
        "- a\n\t- tab nested\n",
        "* star\n+ plus\n- dash\n",
        "```\nplain\n```\n",
        "```rust\nfn main() {}\n```\n",
        "```py title=\"x\"\nprint(1)\n```\n",
        "~~~ts\nlet a = 1;\n~~~\n",
        "```js,ignore\nx\n```\n",
        "```{kotlin}\nval a = 1\n```\n",
        "````\n```\nnested fence\n```\n````\n",
        "```\nunclosed fence\n",
        "```\n```\n",
        "    indented code\n    *b*\n",
        "\tindented with a tab\n",
        "    a\n\n    b\n",
        "| a | b |\n| --- | --- |\n| 1 | 2 |\n",
        "| left | center | right | none |\n|:---|:---:|---:|---|\n| 1 | 2 | 3 | 4 |\n",
        "|  |  |\n| --- | --- |\n| 1 | 2 |\n",
        "| a |\n| - |\n| 1 | 2 | 3 |\n",
        "a | b\n- | -\n1 | 2\n",
        "| a | b |\n| --- | --- |\n| **bold** | `code` |\n| [l](https://x.y) | ~~s~~ |\n",
        "| a \\| b | c |\n| --- | --- |\n",
        "> quote\n",
        "> one\n>\n> two\n",
        "> - a\n> - b\n",
        "> # heading\n",
        "> > nested\n",
        "> lazy\ncontinuation\n",
        ">\n",
        "<div>hello</div>\n\nafter\n",
        "<div>\n\n*md*\n\n</div>\n",
        "<!-- comment -->\n",
        "<pre>\nx\n</pre>\n",
        "---\n",
        "***\n___\n- - -\n",
        "a\n---\n",
        "  ---  \n",
        "a  \nb\\\nc\n",
        "a **b** _c_ ~~d~~ `e` [f](https://example.com/x)\n",
        "![the cat](https://example.com/cat.png)\n",
        "![](https://example.com/cat.png)\n",
        "see ![x](https://example.com/x.png) here\n",
        "![a](https://x.y/a.png)![b](https://x.y/b.png)\n",
        "[![img](https://x.y/i.png)](https://x.y)\n",
        "[r]: https://example.com\n",
        "x [r]\n\n[r]: https://example.com\n\"t\"\n",
        "text[^1]\n\n[^1]: note\n",
        "one\r\ntwo\r\n\r\n- a\r\n  - b\r\n\r\n```\r\ncode\r\n```\r\n",
        "| a |\r\n| - |\r\n| 1 |\r\n",
        "> q\r\n> r\r\n",
        "    code\r\n    more\r\n",
        "a\rb\r\rc",
        "\tleading tab paragraph\n",
        "a\tb\tc\n",
        "- é\n  - ü\n",
        "日本語の段落\n\n# 見出し\n",
        "emoji 🎉 **bold 🚀**\n",
        "| ü | é |\n| - | - |\n| 日本 | 🎉 |\n",
        "```\n日本語\n```\n",
        "&amp; &lt; &#35; \\* \\#\n",
        "<span>inline html</span> text\n",
        "<https://example.com> and <me@example.com>\n",
        // Loose task items with nested lists.
        "- [ ] a\n\n  - b\n  - c\n\n- [x] d\n",
        "- [x] loose\n\n  - [ ] nested task\n\n  after\n",
        "1. [x] one\n\n   1. [ ] two\n\n      - three\n",
        // A blank task item with children.
        "- [ ]\n  - child\n",
        "- [x]\n  child text\n",
        "- [ ] \n  ```\n  code\n  ```\n",
        "- [ ]\n\n  - loose child\n",
        // HTML blocks and tables inside block quotes.
        "> <div>x</div>\n",
        "> a\n>\n> <div>\n> b\n> </div>\n",
        "> | a | b |\n> | - | - |\n> | 1 | 2 |\n",
        "> > | a |\n> > | - |\n> > | 1 |\n",
        "- a\n  > <!-- c -->\n",
        // Lists nested deeper than four levels.
        "- 1\n  - 2\n    - 3\n      - 4\n        - 5\n          - 6\n            - 7\n",
        "1. a\n   1. b\n      1. c\n         1. d\n            1. e\n               1. f\n",
        "- 1\n\n  - 2\n\n    - 3\n\n      - 4\n\n        - [x] 5\n\n          - 6\n",
        "> - 1\n>   - 2\n>     - 3\n>       - 4\n>         - 5\n",
    ]
    .into_iter()
    .map(str::to_string)
    .collect();
    texts.extend([
        a.clone(),
        format!("{a}\n"),
        format!("{a}\n{b}\n"),
        format!("{a}\n\n{b}\n"),
        format!("para\n\n{a}\n\n- item\n\n{b}\n\n```\ncode\n```\n"),
        format!("# Title\n\n{a}\n"),
        format!("> {a}\n"),
        format!("- {a}\n"),
        format!("  {a}  \n"),
        format!("{a}\nlazy text\n"),
        format!("{a}\r\n\r\n{b}\r\n"),
        format!("| {a} |\n| - |\n"),
        format!("\n\n{a}\n\n\n"),
    ]);
    texts
}

/// A small deterministic generator (xorshift64*), so the property test is the same every run.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }

    fn pick<'a>(&mut self, items: &[&'a str]) -> &'a str {
        items[self.below(items.len())]
    }
}

/// The seeded texts of the property test: fragments of every construct, indented into items and
/// quotes, joined by every kind of line ending.
fn generated_texts() -> Vec<String> {
    let a = placeholder("callout", "Heads [up]", ID_A);
    let b = placeholder("toggle", "b", ID_B);
    let placeholders = [a.as_str(), b.as_str()];
    let fragments = [
        "para",
        "two words  here",
        "**bold** _it_ ~~s~~ `c`",
        "[link](https://x.y/z)",
        "![img](https://x.y/i.png)",
        "# Title",
        "## h2",
        "#### h4",
        "Setext\n===",
        "Under\n---",
        "- item",
        "- [ ] task",
        "- [x] done",
        "1. one",
        "2) two",
        "* star",
        "- a\n  - b",
        "- a\n\n  more",
        "-",
        "> quote",
        "> - q item",
        ">",
        "```rust\nlet x = 1;\n```",
        "~~~\nraw\n~~~",
        "```",
        "    indented",
        "\tcode",
        "| a | b |\n| :- | -: |\n| 1 | 2 |",
        "|  |\n| - |\n| x |",
        "<div>html</div>",
        "<!-- c -->",
        "---",
        "***",
        "[r]: https://example.com",
        "日本 🎉 é",
        "trailing  ",
        "a\\\nb",
        "",
    ];
    let separators = ["\n", "\n\n", "\r\n", "\r\n\r\n", "\n\n\n", " "];
    let indents = ["", "", "", " ", "  ", "   ", "    ", "\t", "> ", "- "];
    let mut rng = Rng(0x5EED_B0B0_1234_5678);
    let mut texts = Vec::new();
    for _ in 0..600 {
        let mut text = String::new();
        let pieces = 1 + rng.below(8);
        for _ in 0..pieces {
            let indent = rng.pick(&indents);
            let fragment = if rng.below(5) == 0 {
                rng.pick(&placeholders)
            } else {
                rng.pick(&fragments)
            };
            // Indent every line of the fragment, so nesting reaches inside items and quotes.
            for (index, line) in fragment.split('\n').enumerate() {
                if index > 0 {
                    text.push('\n');
                }
                text.push_str(indent);
                text.push_str(line);
            }
            text.push_str(rng.pick(&separators));
        }
        if rng.below(3) == 0 {
            // Drop the final line ending: text without a newline at the end.
            let trimmed = text.trim_end_matches(['\n', '\r']).len();
            text.truncate(trimmed);
        }
        texts.push(text);
    }
    texts
}

/// `items` as JSON: a plain item as its text, any other with only the fields that differ from
/// plain text.
fn rich_json(items: &[RichText]) -> Value {
    let items = items.iter().map(|item| {
        let plain = RichText::plain(item.text.clone());
        if *item == plain {
            return Value::String(item.text.clone());
        }
        let mut object = Map::new();
        object.insert("text".into(), json!(item.text));
        let annotations = &item.annotations;
        for (name, on) in [
            ("bold", annotations.bold),
            ("italic", annotations.italic),
            ("strikethrough", annotations.strikethrough),
            ("underline", annotations.underline),
            ("code", annotations.code),
        ] {
            if on {
                object.insert(name.into(), json!(true));
            }
        }
        if annotations.color != plain.annotations.color {
            object.insert("color".into(), json!(annotations.color));
        }
        if let Some(href) = &item.href {
            object.insert("href".into(), json!(href));
        }
        if item.kind != plain.kind {
            object.insert("kind".into(), json!(format!("{:?}", item.kind)));
        }
        Value::Object(object)
    });
    Value::Array(items.collect())
}

/// `block` as JSON, every field that is not empty or the default; `source` only when it is not
/// `text_key`.
fn block_json(block: &LocalBlock) -> Value {
    let mut object = Map::new();
    object.insert("kind".into(), json!(format!("{:?}", block.kind)));
    if !block.rich_text.is_empty() {
        object.insert("text".into(), rich_json(&block.rich_text));
    }
    if let Some(id) = &block.placeholder {
        object.insert("placeholder".into(), json!(id.as_str()));
    }
    object.insert("key".into(), json!(block.text_key));
    if block.source != block.text_key {
        object.insert("source".into(), json!(block.source));
    }
    if let Some(checked) = block.checked {
        object.insert("checked".into(), json!(checked));
    }
    if let Some(language) = &block.language {
        object.insert("language".into(), json!(language));
    }
    if let Some(url) = &block.url {
        object.insert("url".into(), json!(url));
    }
    if !block.caption.is_empty() {
        object.insert("caption".into(), rich_json(&block.caption));
    }
    if let Some(width) = block.table_width {
        object.insert("width".into(), json!(width));
    }
    if block.has_column_header {
        object.insert("header".into(), json!(true));
    }
    if !block.cells.is_empty() {
        let cells: Vec<Value> = block.cells.iter().map(|cell| rich_json(cell)).collect();
        object.insert("cells".into(), Value::Array(cells));
    }
    if !block.children.is_empty() {
        let children: Vec<Value> = block.children.iter().map(block_json).collect();
        object.insert("children".into(), Value::Array(children));
    }
    Value::Object(object)
}

/// `doc` as JSON: every field of it and of its blocks, written compactly (see `block_json`).
fn doc_json(doc: &ParsedDoc) -> Value {
    let mut object = Map::new();
    if let Some(title) = &doc.title {
        object.insert("title".into(), json!(title));
    }
    if let Some(source) = &doc.title_source {
        object.insert("title_source".into(), json!(source));
    }
    let blocks: Vec<Value> = doc.blocks.iter().map(block_json).collect();
    object.insert("blocks".into(), Value::Array(blocks));
    if !doc.loose_source.is_empty() {
        object.insert("loose".into(), json!(doc.loose_source));
    }
    Value::Object(object)
}

/// FNV-1a over `bytes`, folded into `hash`: a digest that is the same on every platform and run.
fn fnv1a(mut hash: u64, bytes: &[u8]) -> u64 {
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// The digest of the documents of `texts`.
fn digest(texts: &[String], document: impl Fn(&str) -> ParsedDoc) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325;
    for text in texts {
        hash = fnv1a(hash, format!("{:?}\n", document(text)).as_bytes());
    }
    hash
}

/// The texts of the expectations with the document each one must give.
fn expectations() -> Vec<(String, Value)> {
    EXPECTATIONS
        .lines()
        .map(|line| {
            let mut record: Value = serde_json::from_str(line).unwrap();
            let text = record["text"].as_str().unwrap().to_string();
            (text, record["doc"].take())
        })
        .collect()
}

#[test]
fn every_text_gives_its_expected_document() {
    let expectations = expectations();
    assert!(expectations.len() > 700, "{}", expectations.len());
    for (text, expected) in &expectations {
        let doc = doc_json(&parse::document(text));
        assert_eq!(&doc, expected, "{text:?}");
    }
}

#[test]
fn the_expectations_cover_every_edge_text_and_test_literal() {
    let texts: std::collections::HashSet<String> =
        expectations().into_iter().map(|(text, _)| text).collect();
    for text in edge_texts() {
        assert!(texts.contains(&text), "{text:?}");
    }
    let literals: usize = TEST_SOURCES
        .iter()
        .map(|source| string_literals(source).len())
        .sum();
    assert!(literals > 200, "only {literals} literals found");
}

#[test]
fn generated_texts_give_the_documents_of_their_digest() {
    assert_eq!(
        digest(&generated_texts(), parse::document),
        GENERATED_DIGEST,
        "a generated text parses differently; find it by comparing against the commit that wrote \
         the digest"
    );
}

/// The plain text of `items`.
fn plain(items: &[RichText]) -> String {
    items.iter().map(|item| &*item.text).collect()
}

/// Checks `block` and its children against what every parsed block must hold.
#[track_caller]
fn check_block(text: &str, block: &LocalBlock) {
    for items in std::iter::once(&block.rich_text)
        .chain(std::iter::once(&block.caption))
        .chain(&block.cells)
    {
        assert!(
            items.iter().all(|item| !item.text.is_empty()),
            "an empty rich-text item: {text:?} {block:?}"
        );
    }
    if block.placeholder.is_some() {
        assert_eq!(block.source, block.text_key, "{text:?}");
    }
    if let Some(width) = block.table_width {
        for row in &block.children {
            assert_eq!(row.cells.len(), width, "{text:?}");
        }
    }
    // No text is lost on the way to a request.
    let request = block.to_new_block().unwrap();
    assert_eq!(
        plain(&request.rich_text),
        plain(&block.rich_text),
        "{text:?}"
    );
    assert_eq!(plain(&request.caption), plain(&block.caption), "{text:?}");
    assert_eq!(request.cells.len(), block.cells.len(), "{text:?}");
    for (sent, cell) in request.cells.iter().zip(&block.cells) {
        assert_eq!(plain(sent), plain(cell), "{text:?}");
    }
    for child in &block.children {
        check_block(text, child);
    }
}

/// Checks `doc`, the document of `text`, against what every document must hold.
#[track_caller]
fn check_doc(text: &str, doc: &ParsedDoc) {
    assert_eq!(doc.title.is_some(), doc.title_source.is_some(), "{text:?}");
    for loose in &doc.loose_source {
        assert!(!loose.is_empty() && loose.trim() == loose, "{text:?}");
    }
    for block in &doc.blocks {
        check_block(text, block);
    }
}

#[test]
fn every_text_gives_a_well_formed_document() {
    let texts: Vec<String> = expectations()
        .into_iter()
        .map(|(text, _)| text)
        .chain(generated_texts())
        .collect();
    for text in &texts {
        check_doc(text, &parse::document(text));
    }
}

#[test]
fn the_empty_document_is_empty() {
    let doc = parse::document("");
    assert!(doc.blocks.is_empty() && doc.loose_source.is_empty() && doc.title.is_none());
}

#[test]
fn placeholder_lines_keep_their_ids_and_sources() {
    let a = placeholder("callout", "Heads [up]", ID_A);
    let b = placeholder("synced block", "x", ID_B);
    let text = format!("intro\n\n{a}\n\n- item\n\n{b}\n");
    let doc = parse::document(&text);
    let ids: Vec<_> = doc
        .blocks
        .iter()
        .filter_map(|block| block.placeholder.clone())
        .collect();
    assert_eq!(ids, vec![id(ID_A), id(ID_B)]);
    assert_eq!(doc.blocks[1].source, a);
    assert_eq!(doc.blocks[3].source, b);
}

fn kinds(blocks: &[LocalBlock]) -> Vec<BlockKind> {
    blocks.iter().map(|block| block.kind.clone()).collect()
}

#[test]
fn a_loose_task_item_is_a_bulleted_item_and_keeps_its_nested_list() {
    let doc = parse::document("- [ ] a\n\n  - b\n  - c\n\n- [x] d\n");
    assert_eq!(
        kinds(&doc.blocks),
        vec![BlockKind::BulletedListItem, BlockKind::BulletedListItem]
    );
    assert_eq!(doc.blocks[0].checked, None);
    assert_eq!(plain(&doc.blocks[0].rich_text), "a");
    assert_eq!(
        kinds(&doc.blocks[0].children),
        vec![BlockKind::BulletedListItem, BlockKind::BulletedListItem]
    );
    assert_eq!(plain(&doc.blocks[1].rich_text), "d");
}

#[test]
fn a_tight_task_item_is_a_to_do() {
    let doc = parse::document("- [x] done\n  - kid\n");
    assert_eq!(kinds(&doc.blocks), vec![BlockKind::ToDo]);
    assert_eq!(doc.blocks[0].checked, Some(true));
    assert_eq!(plain(&doc.blocks[0].rich_text), "done");
    assert_eq!(plain(&doc.blocks[0].children[0].rich_text), "kid");
}

#[test]
fn a_blank_task_item_keeps_its_children() {
    let doc = parse::document("- [ ]\n  - child\n");
    assert_eq!(kinds(&doc.blocks), vec![BlockKind::ToDo]);
    assert_eq!(doc.blocks[0].checked, Some(false));
    assert!(doc.blocks[0].rich_text.is_empty());
    assert_eq!(plain(&doc.blocks[0].children[0].rich_text), "child");
}

#[test]
fn html_inside_a_quote_is_a_quote_of_its_source() {
    // The HTML block is a paragraph of its source (the quote markers of its inner lines
    // included), so the quote holds only paragraphs.
    let doc = parse::document("> a\n>\n> <div>\n> b\n> </div>\n");
    assert_eq!(kinds(&doc.blocks), vec![BlockKind::Quote]);
    assert_eq!(plain(&doc.blocks[0].rich_text), "a <div> > b > </div>");
}

#[test]
fn a_table_inside_a_quote_is_a_paragraph_of_its_source() {
    let text = "> | a | b |\n> | - | - |\n> | 1 | 2 |\n";
    let doc = parse::document(text);
    assert_eq!(kinds(&doc.blocks), vec![BlockKind::Paragraph]);
    assert_eq!(
        plain(&doc.blocks[0].rich_text),
        "> | a | b | > | - | - | > | 1 | 2 |"
    );
    assert_eq!(doc.blocks[0].source, text.trim_end());
}

#[test]
fn lists_nest_deeper_than_four_levels() {
    let doc = parse::document(
        "- 1\n  - 2\n    - 3\n      - 4\n        - 5\n          - 6\n            - 7\n",
    );
    let mut level = &doc.blocks;
    for depth in 1..=7 {
        assert_eq!(level.len(), 1, "depth {depth}");
        assert_eq!(plain(&level[0].rich_text), depth.to_string());
        level = &level[0].children;
    }
    assert!(level.is_empty());
}

/// A paragraph block of `text` as one plain item.
fn paragraph(text: &str) -> LocalBlock {
    LocalBlock::with_text(BlockKind::Paragraph, vec![RichText::plain(text)])
}

/// The texts of the request `block` becomes.
fn sent_texts(block: &LocalBlock) -> Vec<String> {
    let request = block.to_new_block().unwrap();
    request
        .rich_text
        .into_iter()
        .map(|item| item.text)
        .collect()
}

#[test]
fn rich_text_of_exactly_the_limit_is_one_item() {
    let text = "a".repeat(MAX_RICH_TEXT_CHARS);
    assert_eq!(sent_texts(&paragraph(&text)), vec![text]);
}

#[test]
fn rich_text_one_past_the_limit_splits_into_two_items() {
    let text = "a".repeat(MAX_RICH_TEXT_CHARS) + "b";
    let sent = sent_texts(&paragraph(&text));
    assert_eq!(sent, vec!["a".repeat(MAX_RICH_TEXT_CHARS), "b".to_string()]);
}

#[test]
fn rich_text_splits_at_every_multiple_of_the_limit_and_keeps_formatting() {
    let text: String = (0..2 * MAX_RICH_TEXT_CHARS + 1)
        .map(|index| char::from(b'a' + (index % 26) as u8))
        .collect();
    let mut item = RichText::plain(text.clone());
    item.annotations.bold = true;
    item.href = Some("https://example.com".into());
    let block = LocalBlock::with_text(BlockKind::Paragraph, vec![item.clone()]);
    let request = block.to_new_block().unwrap();
    let lengths: Vec<usize> = request
        .rich_text
        .iter()
        .map(|part| part.text.chars().count())
        .collect();
    assert_eq!(lengths, vec![MAX_RICH_TEXT_CHARS, MAX_RICH_TEXT_CHARS, 1]);
    assert_eq!(plain(&request.rich_text), text);
    for part in &request.rich_text {
        assert_eq!(part.annotations, item.annotations);
        assert_eq!(part.href, item.href);
    }
}

#[test]
fn rich_text_splits_by_characters_not_bytes() {
    // Two-, three- and four-byte characters across the limit: no character is cut in two.
    for c in ['\u{e9}', '\u{65e5}', '\u{1f389}'] {
        let text: String = std::iter::repeat_n(c, MAX_RICH_TEXT_CHARS + 1).collect();
        let sent = sent_texts(&paragraph(&text));
        assert_eq!(sent.len(), 2, "{c:?}");
        assert_eq!(sent[0].chars().count(), MAX_RICH_TEXT_CHARS, "{c:?}");
        assert_eq!(sent[1], c.to_string());
        assert_eq!(sent.concat(), text);
    }
    let mixed = "a".repeat(MAX_RICH_TEXT_CHARS - 1) + "\u{1f389}\u{e9}";
    let sent = sent_texts(&paragraph(&mixed));
    assert_eq!(
        sent,
        vec![
            "a".repeat(MAX_RICH_TEXT_CHARS - 1) + "\u{1f389}",
            "\u{e9}".to_string()
        ]
    );
}

fn items(count: usize) -> Vec<RichText> {
    (0..count)
        .map(|index| {
            let mut item = RichText::plain(format!("item {index} "));
            item.annotations.bold = index % 2 == 0;
            item
        })
        .collect()
}

#[test]
fn a_block_of_exactly_the_item_limit_is_sent() {
    let block = LocalBlock::with_text(BlockKind::Paragraph, items(MAX_RICH_TEXT_ITEMS));
    let request = block.to_new_block().unwrap();
    assert_eq!(request.rich_text, block.rich_text);
}

#[test]
fn a_block_one_past_the_item_limit_is_refused() {
    let block = LocalBlock::with_text(BlockKind::Paragraph, items(MAX_RICH_TEXT_ITEMS + 1));
    assert!(matches!(block.to_new_block(), Err(ApiError::Validation(_))));
    // Splitting a long item can push a block over the limit too.
    let mut items = items(MAX_RICH_TEXT_ITEMS - 1);
    items.push(RichText::plain("x".repeat(MAX_RICH_TEXT_CHARS + 1)));
    let block = LocalBlock::with_text(BlockKind::Paragraph, items);
    assert!(matches!(block.to_new_block(), Err(ApiError::Validation(_))));
    // A refused child refuses its parent, before any request.
    let mut parent = LocalBlock::with_text(BlockKind::BulletedListItem, Vec::new());
    parent.children = vec![LocalBlock::with_text(
        BlockKind::Paragraph,
        self::items(MAX_RICH_TEXT_ITEMS + 1),
    )];
    assert!(parse::to_new_blocks(&[parent]).is_err());
}

#[test]
fn long_markdown_text_reaches_the_request_whole() {
    let words: Vec<String> = (0..1500).map(|index| format!("w\u{e9}{index}")).collect();
    let text = words.join(" ");
    let doc = parse::document(&format!("{text}\n\n- **{text}**\n\n| {text} |\n| - |\n"));
    let blocks = parse::to_new_blocks(&doc.blocks).unwrap();
    assert_eq!(blocks.len(), 3);
    assert!(blocks[0].rich_text.len() > 1);
    assert_eq!(plain(&blocks[0].rich_text), text);
    assert_eq!(plain(&blocks[1].rich_text), text);
    assert!(blocks[1].rich_text.iter().all(|item| item.annotations.bold));
    assert_eq!(plain(&blocks[2].children[0].cells[0]), text);
    for item in blocks.iter().flat_map(|block| &block.rich_text) {
        assert!(item.text.chars().count() <= MAX_RICH_TEXT_CHARS);
    }
}
