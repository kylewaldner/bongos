//! `parse::document`, built from the Markdown model's block view, against the walker it replaced
//! (`legacy::document`): every text gives the same document, blocks, ranges and placeholders.

use crate::id::BlockId;
use crate::legacy;
use crate::parse::{self, ParsedDoc};
use crate::placeholder::placeholder_link;

const ID_A: &str = "0123456789abcdef0123456789abcdef";
const ID_B: &str = "fedcba9876543210fedcba9876543210";

/// The source of every test file of the crate: each string literal in them is a text to check.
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

#[track_caller]
fn assert_same(text: &str) {
    let new: ParsedDoc = parse::document(text);
    let old: ParsedDoc = legacy::document(text);
    assert_eq!(new, old, "the block view parses {text:?} differently");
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

#[test]
fn every_fixture_text_of_the_crate_parses_the_same() {
    let mut count = 0;
    for source in TEST_SOURCES {
        for text in string_literals(source) {
            assert_same(&text);
            count += 1;
        }
    }
    assert!(count > 200, "only {count} literals found");
}

#[test]
fn edge_texts_parse_the_same() {
    for text in edge_texts() {
        assert_same(&text);
    }
}

#[test]
fn the_empty_document_is_empty() {
    let doc = parse::document("");
    assert_eq!(doc, legacy::document(""));
    assert!(doc.blocks.is_empty() && doc.loose_source.is_empty() && doc.title.is_none());
}

#[test]
fn placeholder_lines_keep_their_ids_and_sources() {
    let a = placeholder("callout", "Heads [up]", ID_A);
    let b = placeholder("synced block", "x", ID_B);
    let text = format!("intro\n\n{a}\n\n- item\n\n{b}\n");
    let doc = parse::document(&text);
    assert_eq!(doc, legacy::document(&text));
    let ids: Vec<_> = doc
        .blocks
        .iter()
        .filter_map(|block| block.placeholder.clone())
        .collect();
    assert_eq!(ids, vec![id(ID_A), id(ID_B)]);
    assert_eq!(doc.blocks[1].source, a);
    assert_eq!(doc.blocks[3].source, b);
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

#[test]
fn generated_texts_parse_the_same() {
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
    for round in 0..600 {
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
        let new = parse::document(&text);
        let old = legacy::document(&text);
        assert_eq!(new, old, "round {round}: {text:?}");
    }
}
