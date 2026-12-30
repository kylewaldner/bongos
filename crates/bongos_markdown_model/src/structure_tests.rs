use crate::{
    Alignment, CodeBlockStyle, InlineRun, ListKind, Node, NodeKind, Structure, parse,
    parse_with_structure, structure,
};

fn slice<'a>(text: &'a str, node: &Node) -> &'a str {
    &text[node.range.clone()]
}

fn kinds(nodes: &[Node]) -> Vec<NodeKind> {
    nodes.iter().map(|node| node.kind.clone()).collect()
}

fn items(tree: &Structure) -> Vec<&Node> {
    tree.nodes()
        .filter(|node| matches!(node.kind, NodeKind::ListItem { .. }))
        .collect()
}

#[test]
fn every_block_kind_has_its_node() {
    let text = "# h\n\npara\n\n> q\n\n- a\n\n```rs\nx\n```\n\n    code\n\n---\n\n\
        | a | b |\n|:-|-:|\n| 1 | 2 |\n\n<div>\nx\n</div>\n\nSetext\n===\n";
    let tree = structure(text);
    let blocks = tree.blocks();
    assert_eq!(
        kinds(blocks),
        vec![
            NodeKind::Heading {
                level: 1,
                setext: false
            },
            NodeKind::Paragraph,
            NodeKind::BlockQuote,
            NodeKind::List {
                kind: ListKind::Bullet,
                tight: true
            },
            NodeKind::CodeBlock(CodeBlockStyle::Fenced { info: "rs".into() }),
            NodeKind::CodeBlock(CodeBlockStyle::Indented),
            NodeKind::ThematicBreak,
            NodeKind::Table {
                alignments: vec![Alignment::Left, Alignment::Right]
            },
            NodeKind::HtmlBlock,
            NodeKind::Heading {
                level: 1,
                setext: true
            },
        ]
    );
    let slices: Vec<&str> = blocks.iter().map(|node| slice(text, node)).collect();
    assert_eq!(
        slices,
        vec![
            "# h",
            "para",
            "> q",
            "- a",
            "```rs\nx\n```",
            "code",
            "---",
            "| a | b |\n|:-|-:|\n| 1 | 2 |",
            "<div>\nx\n</div>",
            "Setext\n===",
        ]
    );
    assert_eq!(kinds(&blocks[2].children), vec![NodeKind::Paragraph]);
    assert_eq!(slice(text, &blocks[2].children[0]), "q");
    assert_eq!(
        kinds(&blocks[3].children),
        vec![NodeKind::ListItem { task: None }]
    );
    let table = &blocks[7];
    assert_eq!(
        kinds(&table.children),
        vec![
            NodeKind::TableHead {
                cells: vec![text.find("a |").unwrap()..text.find("a |").unwrap() + 1, {
                    let b = text.find("b |").unwrap();
                    b..b + 1
                }]
            },
            NodeKind::TableRow {
                cells: vec![
                    {
                        let one = text.find("1 |").unwrap();
                        one..one + 1
                    },
                    {
                        let two = text.find("2 |").unwrap();
                        two..two + 1
                    }
                ]
            },
        ]
    );
    for node in tree.nodes() {
        if !matches!(
            node.kind,
            NodeKind::Paragraph | NodeKind::Heading { .. } | NodeKind::ListItem { .. }
        ) {
            assert!(node.inlines.is_empty());
        }
        if !matches!(
            node.kind,
            NodeKind::TableHead { .. } | NodeKind::TableRow { .. }
        ) {
            assert!(node.cell_inlines.is_empty());
        }
        if !matches!(node.kind, NodeKind::ListItem { .. }) {
            assert_eq!(node.marker, None);
            assert_eq!(node.content_column, None);
        }
    }
    for level in 1..=6u8 {
        let text = format!("{} t", "#".repeat(level as usize));
        assert_eq!(
            kinds(structure(&text).blocks()),
            vec![NodeKind::Heading {
                level,
                setext: false
            }]
        );
    }
    assert_eq!(
        kinds(structure("T\n---\n").blocks()),
        vec![NodeKind::Heading {
            level: 2,
            setext: true
        }]
    );
}

#[test]
fn nested_lists_have_depth_marker_and_content_column() {
    let text = "- a\n  - b\n    1. c\n- d\n";
    let tree = structure(text);
    let list = &tree.blocks()[0];
    assert_eq!(list.list_depth, 0);
    assert_eq!(
        list.kind,
        NodeKind::List {
            kind: ListKind::Bullet,
            tight: true
        }
    );
    let found: Vec<(&str, usize, &str, usize)> = items(&tree)
        .into_iter()
        .map(|item| {
            let marker = item.marker.as_ref().expect("marker");
            (
                slice(text, item),
                item.list_depth,
                marker.text(text),
                item.content_column.expect("content column"),
            )
        })
        .collect();
    assert_eq!(
        found,
        vec![
            ("- a\n  - b\n    1. c", 1, "-", 2),
            ("- b\n    1. c", 2, "-", 4),
            ("1. c", 3, "1.", 7),
            ("- d", 1, "-", 2),
        ]
    );
    let lists: Vec<(NodeKind, usize)> = tree
        .nodes()
        .filter(|node| matches!(node.kind, NodeKind::List { .. }))
        .map(|node| (node.kind.clone(), node.list_depth))
        .collect();
    assert_eq!(
        lists,
        vec![
            (
                NodeKind::List {
                    kind: ListKind::Bullet,
                    tight: true
                },
                0
            ),
            (
                NodeKind::List {
                    kind: ListKind::Bullet,
                    tight: true
                },
                1
            ),
            (
                NodeKind::List {
                    kind: ListKind::Ordered { start: 1 },
                    tight: true
                },
                2
            ),
        ]
    );
}

#[test]
fn list_kinds_markers_and_tasks() {
    let tree = structure("- a\n\n- b\n");
    assert_eq!(
        tree.blocks()[0].kind,
        NodeKind::List {
            kind: ListKind::Bullet,
            tight: false
        }
    );

    let text = "3) x\n4) y\n";
    let tree = structure(text);
    assert_eq!(
        tree.blocks()[0].kind,
        NodeKind::List {
            kind: ListKind::Ordered { start: 3 },
            tight: true
        }
    );
    let markers: Vec<(&str, Option<usize>)> = items(&tree)
        .iter()
        .map(|item| {
            (
                item.marker.as_ref().unwrap().text(text),
                item.content_column,
            )
        })
        .collect();
    assert_eq!(markers, vec![("3)", Some(3)), ("4)", Some(3))]);

    // Five spaces or more after the marker start indented code: content one past the marker.
    let text = "*      code\n";
    let item = items(&structure(text))[0].clone();
    assert_eq!(item.marker.as_ref().unwrap().range, 0..1);
    assert_eq!(item.content_column, Some(2));

    let text = "> - a\n";
    let item = items(&structure(text))[0].clone();
    assert_eq!(item.marker.as_ref().unwrap().range, 2..3);
    assert_eq!(item.content_column, Some(4));
    assert_eq!(item.list_depth, 1);

    let text = "- [x] t\n- [ ] u\n+ v\n";
    let tasks: Vec<NodeKind> = items(&structure(text))
        .iter()
        .map(|item| item.kind.clone())
        .collect();
    assert_eq!(
        tasks,
        vec![
            NodeKind::ListItem { task: Some(true) },
            NodeKind::ListItem { task: Some(false) },
            NodeKind::ListItem { task: None },
        ]
    );
}

#[test]
fn fenced_and_indented_code_blocks() {
    let text = "~~~ py extra\ncode\n~~~\n\n```\nbare\n```\n\n    a\n    b\n";
    let tree = structure(text);
    assert_eq!(
        kinds(tree.blocks()),
        vec![
            NodeKind::CodeBlock(CodeBlockStyle::Fenced {
                info: "py extra".into()
            }),
            NodeKind::CodeBlock(CodeBlockStyle::Fenced {
                info: String::new()
            }),
            NodeKind::CodeBlock(CodeBlockStyle::Indented),
        ]
    );
    assert_eq!(slice(text, &tree.blocks()[0]), "~~~ py extra\ncode\n~~~");
    assert_eq!(slice(text, &tree.blocks()[1]), "```\nbare\n```");
    assert!(slice(text, &tree.blocks()[2]).ends_with("a\n    b"));

    // An unterminated fence runs to the end of the text.
    let text = "```\nopen\n";
    assert_eq!(slice(text, &structure(text).blocks()[0]), "```\nopen");
}

#[test]
fn tables_have_cells_per_row_and_alignments() {
    let text = "| a | b |\n|---|:-:|\n| 1 |  |\n";
    let tree = structure(text);
    let table = &tree.blocks()[0];
    assert_eq!(
        table.kind,
        NodeKind::Table {
            alignments: vec![Alignment::None, Alignment::Center]
        }
    );
    let rows: Vec<Vec<&str>> = table
        .children
        .iter()
        .map(|row| match &row.kind {
            NodeKind::TableHead { cells } | NodeKind::TableRow { cells } => {
                cells.iter().map(|cell| &text[cell.clone()]).collect()
            }
            kind => panic!("not a row: {kind:?}"),
        })
        .collect();
    assert_eq!(rows, vec![vec!["a", "b"], vec!["1", ""]]);
    assert!(matches!(table.children[0].kind, NodeKind::TableHead { .. }));
    assert!(matches!(table.children[1].kind, NodeKind::TableRow { .. }));
    assert_eq!(slice(text, &table.children[0]), "| a | b |");
    assert_eq!(slice(text, &table.children[1]), "| 1 |  |");

    let text = "a | b\n--|--\n1 | 2\n";
    let table = structure(text).blocks()[0].clone();
    let NodeKind::TableRow { cells } = &table.children[1].kind else {
        panic!("{table:?}")
    };
    let cells: Vec<&str> = cells.iter().map(|cell| &text[cell.clone()]).collect();
    assert_eq!(cells, vec!["1", "2"]);
}

#[test]
fn empty_text_has_no_blocks() {
    assert_eq!(structure(""), Structure::default());
    assert!(structure("\n\n  \n").blocks().is_empty());
}

#[test]
fn crlf_ranges_leave_out_the_line_endings() {
    let text = "# h\r\n\r\n- a\r\n  - b\r\n\r\n```\r\nx\r\n```\r\n";
    let tree = structure(text);
    let slices: Vec<&str> = tree.blocks().iter().map(|node| slice(text, node)).collect();
    assert_eq!(slices, vec!["# h", "- a\r\n  - b", "```\r\nx\r\n```"]);
    let found: Vec<(&str, usize)> = items(&tree)
        .iter()
        .map(|item| (slice(text, item), item.content_column.unwrap()))
        .collect();
    assert_eq!(found, vec![("- a\r\n  - b", 2), ("- b", 4)]);
    assert_eq!(
        tree.blocks()[2].kind,
        NodeKind::CodeBlock(CodeBlockStyle::Fenced {
            info: String::new()
        })
    );
}

/// Every text the crate's other tests parse.
const FIXTURES: &[&str] = &[
    "**b**",
    "_i_",
    "~~s~~",
    "`c`",
    "[t](u)",
    "<https://x.y>",
    "![a b](p.png)",
    "- [ ] a\n- [x] b\n* c\n1. d\n",
    "```rust\nlet x = 1;\n```\n",
    "~~~\nabc",
    "| a | b |\n|---|---|\n| 1 | 2 |\n",
    "<b>x</b>\n",
    "a <b>x</b> c",
    "text[^1]\n\n[^1]: note\n",
    "see [ref] and [text][ref]\n\n[ref]: http://x.y\n",
    "$x^2$ and $$y$$",
    "Title\n=====\n",
    "\"a\" -- b...",
    "\"a\" -- *b*...",
    "# é title\n\nsome **bold é** and _it_ and ~~日本語~~ `code`\n",
    "> quote é\n> > nested 日本語\n> more\n\n- a\n  - b\n1. c\n",
    "# crlf\r\n\r\n**b**\r\n\r\n> q\r\n> r\r\n\r\n- [x] done\r\n- [ ] todo\r\n",
    "```rust\r\nfn é() {}\r\n```\r\n\r\ntext\r\n",
    "| é | 日本語 |\r\n|---|---|\r\n| **a** | `b` |\r\n",
    "[日本語](http://é.x) ![alt é](i.png) <https://x.y> ---\n",
    "- > quoted in list\n  > again\n\n***both*** __s__ ~one~\n",
    "```\nunterminated é\n",
    "",
    "plain text\n",
    "a **b** c",
    "see [t](u) x",
    "# one\n## two\n",
    "**a** and _b_ and `c`",
    "text\n```\ncode\n```\nafter",
    "# Tïtle **bold** é\n\n\
        some _it_ ~~日本~~ `code` [li**nk**](http://x.y) <https://a.b> ![img](p.png)\n\n\
        > quote **q**\n> more\n\n\
        - [ ] todo\n- [x] done\n* star\n1. one\n\n\
        ---\n\n\
        ```rust\nfn é() {}\n```\n\n\
        | a | 日 |\n|---|---|\n| **1** | 2 |\n\n\
        # crlf\r\n\r\n**b**\r\n",
    "x ![a](ok.png) ![b](bad.png) y",
    "**a** **b**",
    "plain text",
    "- a\n- [x] b\n- [ ] c\n1. d\n2. [x] e\n\n> q\n\n---\n\n| a | b |\n|---|---|\n| 1 | 2 |\n\nend",
    "- [ ] a\n* [x] b\n1. [X] c\n",
    "plain\n- item\n- [ ] task\n  continued\n",
    "a\n  \n",
    "para\nnext",
    "| a | b |\n|---|---|\n| 1 |  |\n",
    "plain\n",
    "x\n\n| a | b |\n|---|---|\n| 1 | 2 |\n",
    "x\n\n| a \\| b | c |\n|---|---|\n| 1 | 2 |\n",
    "intro line\n\n# Title **bold**\n\n- [ ] task *it*\n- item\n1. one\n\n\
        > quote [l](http://x.y)\n\n| a | b |\n|---|---|\n| 1 | 2 |\n\n```\ncode\n```\n\
        ![img](p.png) tail\n\n---\nlast **b** line\n",
    "- one\n- two\n  - two a\n  - two b\n- three\n",
    "# Doc\n\n## A\n\nalpha\n\n### A1\n\nsub\n\n## B\n\nbeta\n",
    "intro\n\nsome words\n\n| a | b |\n|---|---|\n| 1 | 2 |\n\nend",
    "- one\n- two\n  - nested\n\npara",
    "first\n\nsecond\n\nthird\n\nfourth\n",
    "para\n\n```\ncode\n```\n\n| x |\n|---|\n| 1 |\n",
    "first\r\n\r\nsecond\r\n",
    "- a\r- b",
    "one\r\rtwo",
    "    indented code",
    "- \u{1f600} smile",
];

/// The pieces generated texts are made of.
const TOKENS: &[&str] = &[
    "#",
    "# ",
    "## ",
    "-",
    "- ",
    "*",
    "* ",
    "+ ",
    "1.",
    "1. ",
    "2) ",
    ">",
    "> ",
    "`",
    "```",
    "~~~",
    "|",
    " | ",
    "|---|",
    ":-:",
    "---",
    "~~",
    "**",
    "_",
    "\n",
    "\n",
    "\n\n",
    "\r\n",
    " ",
    "  ",
    "    ",
    "\t",
    "text",
    "word é",
    "日本",
    "[x] ",
    "[ ] ",
    "[l](u)",
    "![i](u)",
    "<b>",
    "</b>",
    "<div>",
    "<https://x.y>",
    "\\|",
    "===",
];

/// A small seeded generator (xorshift64*), so the generated cases are the same on every run.
struct Rng(u64);

impl Rng {
    fn next(&mut self, below: usize) -> usize {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        (self.0.wrapping_mul(0x2545_f491_4f6c_dd1d) >> 33) as usize % below
    }
}

fn generated(count: usize) -> Vec<String> {
    let mut rng = Rng(0x5eed_1717_d11d_0017);
    (0..count)
        .map(|_| {
            let len = 1 + rng.next(40);
            (0..len).map(|_| TOKENS[rng.next(TOKENS.len())]).collect()
        })
        .collect()
}

fn check_tree(text: &str, nodes: &[Node], within: std::ops::Range<usize>) {
    let mut previous = within.start;
    for node in nodes {
        assert!(
            node.range.start <= node.range.end && node.range.end <= text.len(),
            "{text:?} {node:?}"
        );
        assert!(
            within.start <= node.range.start && node.range.end <= within.end,
            "child outside parent: {text:?} {node:?}"
        );
        assert!(node.range.start >= previous, "in order: {text:?} {node:?}");
        previous = node.range.start;
        assert!(text.is_char_boundary(node.range.start) && text.is_char_boundary(node.range.end));
        if let Some(marker) = &node.marker {
            assert!(
                node.range.start <= marker.range.start && marker.range.end <= node.range.end,
                "{text:?} {node:?}"
            );
        }
        check_tree(text, &node.children, node.range.clone());
    }
}

/// FNV-1a over `bytes`, folded into `hash`: a digest that is the same on every platform and run.
fn fnv1a(mut hash: u64, bytes: &[u8]) -> u64 {
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// The digest of the indexes of the fixtures and the 400 generated texts, from the index builder
/// that `parse` replaced when its walk was shared with the block structure.
const INDEX_DIGEST: u64 = 0x45a7_fef4_525d_fa7c;

#[test]
fn parse_gives_the_pinned_index_on_fixtures_and_generated_texts() {
    let texts: Vec<String> = FIXTURES
        .iter()
        .map(|text| text.to_string())
        .chain(generated(400))
        .collect();
    let mut hash = 0xcbf2_9ce4_8422_2325;
    for text in &texts {
        let index = parse(text);
        hash = fnv1a(hash, format!("{index:?}\n").as_bytes());
        let (both_index, both_tree) = parse_with_structure(text);
        assert_eq!(both_index, index, "{text:?}");
        let tree = structure(text);
        assert_eq!(both_tree, tree, "{text:?}");
        check_tree(text, tree.blocks(), 0..text.len());
    }
    assert_eq!(
        hash, INDEX_DIGEST,
        "a text indexes differently; find it by comparing against the commit that wrote the digest"
    );
}

fn text_run(text: &str, source: &str, needle: &str) -> InlineRun {
    let start = source.find(needle).expect("needle in source");
    InlineRun::Text {
        range: start..start + needle.len(),
        text: text.to_string(),
    }
}

/// The inline runs of the first node of the given kind of `source`.
fn first_inlines(source: &str) -> Vec<InlineRun> {
    structure(source).blocks()[0].inlines.clone()
}

#[test]
fn text_run_is_plain_text() {
    assert_eq!(
        first_inlines("hello world"),
        vec![text_run("hello world", "hello world", "hello world")]
    );
}

#[test]
fn code_run_holds_the_span_content() {
    let source = "a `b c` d";
    assert_eq!(
        first_inlines(source),
        vec![
            text_run("a ", source, "a "),
            InlineRun::Code {
                range: 2..7,
                text: "b c".into()
            },
            text_run(" d", source, " d"),
        ]
    );
}

#[test]
fn strong_run_has_children() {
    let source = "x **bold** y";
    let runs = first_inlines(source);
    assert_eq!(
        runs[1],
        InlineRun::Strong {
            range: 2..10,
            children: vec![text_run("bold", source, "bold")]
        }
    );
}

#[test]
fn emphasis_run_has_children() {
    let source = "x *it* y";
    assert_eq!(
        first_inlines(source)[1],
        InlineRun::Emphasis {
            range: 2..6,
            children: vec![text_run("it", source, "it")]
        }
    );
}

#[test]
fn strikethrough_run_has_children() {
    let source = "x ~~gone~~ y";
    assert_eq!(
        first_inlines(source)[1],
        InlineRun::Strikethrough {
            range: 2..10,
            children: vec![text_run("gone", source, "gone")]
        }
    );
}

#[test]
fn link_run_has_dest_title_and_children() {
    let source = "see [the *docs*](http://a.b/c \"T\") now";
    let runs = first_inlines(source);
    let InlineRun::Link {
        range,
        dest,
        title,
        children,
    } = &runs[1]
    else {
        panic!("expected a link, got {:?}", runs[1]);
    };
    assert_eq!(&source[range.clone()], "[the *docs*](http://a.b/c \"T\")");
    assert_eq!(dest, "http://a.b/c");
    assert_eq!(title, "T");
    assert_eq!(children.len(), 2);
    assert_eq!(children[0], text_run("the ", source, "the "));
    assert!(matches!(children[1], InlineRun::Emphasis { .. }));
}

#[test]
fn image_run_has_alt_children() {
    let source = "![alt text](p.png)";
    assert_eq!(
        first_inlines(source),
        vec![InlineRun::Image {
            range: 0..source.len(),
            dest: "p.png".into(),
            title: String::new(),
            children: vec![text_run("alt text", source, "alt text")]
        }]
    );
}

#[test]
fn soft_break_run() {
    let source = "one\ntwo";
    assert_eq!(
        first_inlines(source),
        vec![
            text_run("one", source, "one"),
            InlineRun::SoftBreak { range: 3..4 },
            text_run("two", source, "two"),
        ]
    );
}

#[test]
fn hard_break_runs_from_spaces_and_backslash() {
    for source in ["one  \ntwo", "one\\\ntwo"] {
        let runs = first_inlines(source);
        assert_eq!(runs.len(), 3, "{source:?}: {runs:?}");
        assert!(matches!(runs[1], InlineRun::HardBreak { .. }));
        assert_eq!(runs[0], text_run("one", source, "one"));
        assert_eq!(runs[2], text_run("two", source, "two"));
    }
}

#[test]
fn inline_html_run() {
    let source = "a <b>x</b> c";
    let runs = first_inlines(source);
    assert_eq!(
        runs[1],
        InlineRun::Html {
            range: 2..5,
            html: "<b>".into()
        }
    );
    assert_eq!(
        runs[3],
        InlineRun::Html {
            range: 6..10,
            html: "</b>".into()
        }
    );
}

#[test]
fn escapes_and_entities_are_decoded_into_one_text_run() {
    let source = "a\\*b &amp; &copy;";
    let runs = first_inlines(source);
    assert_eq!(
        runs,
        vec![InlineRun::Text {
            range: 0..source.len(),
            text: "a*b & \u{a9}".into()
        }]
    );
}

#[test]
fn runs_nest() {
    let source = "**a *b `c` d* e**";
    let runs = first_inlines(source);
    assert_eq!(runs.len(), 1);
    let InlineRun::Strong { children, range } = &runs[0] else {
        panic!("{runs:?}");
    };
    assert_eq!(*range, 0..source.len());
    assert_eq!(children.len(), 3);
    let InlineRun::Emphasis { children, .. } = &children[1] else {
        panic!("{children:?}");
    };
    assert_eq!(children.len(), 3);
    assert_eq!(
        children[1],
        InlineRun::Code {
            range: 7..10,
            text: "c".into()
        }
    );
}

#[test]
fn code_and_html_blocks_have_no_runs() {
    let tree = structure("```\n*x*\n```\n\n<div>\n*y*\n</div>\n\n    z\n");
    for node in tree.nodes() {
        assert!(node.inlines.is_empty(), "{:?}", node.kind);
    }
}

#[test]
fn tight_list_items_hold_runs_directly() {
    let source = "- a *b*\n  - c\n- d\n";
    let tree = structure(source);
    let found: Vec<(usize, Vec<InlineRun>)> = items(&tree)
        .into_iter()
        .map(|item| (item.list_depth, item.inlines.clone()))
        .collect();
    assert_eq!(found.len(), 3);
    assert_eq!(found[0].0, 1);
    assert_eq!(found[0].1.len(), 2);
    assert_eq!(found[0].1[0], text_run("a ", source, "a "));
    assert!(matches!(found[0].1[1], InlineRun::Emphasis { .. }));
    assert_eq!(found[1], (2, vec![text_run("c", source, "c")]));
    assert_eq!(found[2], (1, vec![text_run("d", source, "d")]));
}

#[test]
fn loose_list_items_hold_runs_in_paragraphs() {
    let source = "- a\n\n  - b\n\n  - e\n\n- c\n";
    let tree = structure(source);
    for item in items(&tree) {
        assert!(item.inlines.is_empty());
    }
    let paragraphs: Vec<Vec<InlineRun>> = tree
        .nodes()
        .filter(|node| node.kind == NodeKind::Paragraph)
        .map(|node| node.inlines.clone())
        .collect();
    assert_eq!(
        paragraphs,
        vec![
            vec![text_run("a", source, "a")],
            vec![text_run("b", source, "b")],
            vec![text_run("e", source, "e")],
            vec![text_run("c", source, "c")],
        ]
    );
}

#[test]
fn headings_and_block_quotes_hold_runs() {
    let source = "# *h* t\n\n> q **s**\n\nSetext `c`\n===\n";
    let tree = structure(source);
    let heading = &tree.blocks()[0];
    assert!(matches!(heading.inlines[0], InlineRun::Emphasis { .. }));
    assert_eq!(heading.inlines[1], text_run(" t", source, " t"));
    let quote = &tree.blocks()[1];
    assert!(quote.inlines.is_empty());
    let para = &quote.children[0];
    assert_eq!(para.inlines[0], text_run("q ", source, "q "));
    assert!(matches!(para.inlines[1], InlineRun::Strong { .. }));
    let setext = &tree.blocks()[2];
    assert_eq!(setext.inlines[0], text_run("Setext ", source, "Setext "));
    assert!(matches!(setext.inlines[1], InlineRun::Code { .. }));
}

#[test]
fn table_cells_hold_runs() {
    let source = "| a *b* | `c` |\n|---|---|\n| d | **e** &amp; |\n";
    let tree = structure(source);
    let table = &tree.blocks()[0];
    let head = &table.children[0];
    let row = &table.children[1];
    assert!(head.inlines.is_empty() && row.inlines.is_empty());
    let NodeKind::TableHead { cells } = &head.kind else {
        panic!()
    };
    assert_eq!(head.cell_inlines.len(), cells.len());
    assert_eq!(head.cell_inlines[0].len(), 2);
    assert_eq!(head.cell_inlines[0][0], text_run("a ", source, "a "));
    assert!(matches!(
        head.cell_inlines[0][1],
        InlineRun::Emphasis { .. }
    ));
    assert!(matches!(head.cell_inlines[1][0], InlineRun::Code { .. }));
    let NodeKind::TableRow { cells } = &row.kind else {
        panic!()
    };
    assert_eq!(row.cell_inlines.len(), cells.len());
    assert_eq!(row.cell_inlines[0], vec![text_run("d", source, "d")]);
    assert!(matches!(row.cell_inlines[1][0], InlineRun::Strong { .. }));
    assert!(matches!(
        &row.cell_inlines[1][1],
        InlineRun::Text { text, .. } if text == " &"
    ));
}

fn check_ranges(source: &str, runs: &[InlineRun]) {
    for run in runs {
        let range = run.range();
        assert!(range.start <= range.end && range.end <= source.len());
        assert!(
            source.is_char_boundary(range.start) && source.is_char_boundary(range.end),
            "{run:?}"
        );
        check_ranges(source, run.children());
    }
}

#[test]
fn every_run_range_is_on_char_boundaries() {
    let source = "# h\u{e9}llo *\u{4e16}\u{754c}*\n\n\
        caf\u{e9} **b\u{f6}ld** `c\u{e0}` [l\u{fc}](u \"t\u{e9}\") ![\u{e4}](i)\\\n\
        x &copy; \u{1f600} <i>y</i>  \nz ~~s~~\n\n\
        - \u{e9} *a*\n- b\n\n| \u{e9} | *b* |\n|-|-|\n| \u{1f600} | `c` |\n";
    let tree = structure(source);
    let mut seen = 0;
    for node in tree.nodes() {
        check_ranges(source, &node.inlines);
        for cell in &node.cell_inlines {
            check_ranges(source, cell);
        }
        seen += node.inlines.len() + node.cell_inlines.iter().map(Vec::len).sum::<usize>();
    }
    assert!(seen > 15, "{seen}");
}

#[test]
fn code_blocks_hold_their_text() {
    let source = "```rust\nlet a = 1;\n\n*b*\n```\n\n    indented\n      more\n\n\
        > ```\n> quoted\n> ```\n\n- item\n\n  ```\n  in item\n  ```\n\n```\n```\n";
    let tree = structure(source);
    let code: Vec<&str> = tree
        .nodes()
        .filter(|node| matches!(node.kind, NodeKind::CodeBlock(_)))
        .map(|node| node.code_text.as_str())
        .collect();
    assert_eq!(
        code,
        vec![
            "let a = 1;\n\n*b*\n",
            "indented\n  more\n",
            "quoted\n",
            "in item\n",
            ""
        ]
    );
    for node in tree.nodes() {
        if !matches!(node.kind, NodeKind::CodeBlock(_)) {
            assert!(node.code_text.is_empty(), "{:?}", node.kind);
        }
    }
}

#[test]
fn code_text_keeps_unicode_and_ends_lines_with_newlines() {
    let tree = structure("```\n\u{65e5}\u{672c} \u{1f389}\r\nx\r\n```\r\n");
    assert_eq!(
        tree.blocks()[0].code_text,
        "\u{65e5}\u{672c} \u{1f389}\nx\n"
    );
}

/// The task marker ranges of `source`'s nodes, with each holder's kind.
fn task_markers(source: &str) -> Vec<(NodeKind, &str)> {
    structure(source)
        .nodes()
        .filter_map(|node| {
            let range = node.task_marker.clone()?;
            Some((node.kind.clone(), &source[range]))
        })
        .collect()
}

#[test]
fn a_tight_task_item_holds_its_own_check_box() {
    let source = "- [x] a\n- [ ] b\n- c\n";
    assert_eq!(
        task_markers(source),
        vec![
            (NodeKind::ListItem { task: Some(true) }, "[x]"),
            (NodeKind::ListItem { task: Some(false) }, "[ ]"),
        ]
    );
}

#[test]
fn a_loose_task_item_s_check_box_is_in_its_paragraph() {
    let source = "- [x] a\n\n- [ ] b\n";
    assert_eq!(
        task_markers(source),
        vec![(NodeKind::Paragraph, "[x]"), (NodeKind::Paragraph, "[ ]")]
    );
    // The item still says it is a task.
    let tree = structure(source);
    let found: Vec<NodeKind> = items(&tree)
        .into_iter()
        .map(|item| item.kind.clone())
        .collect();
    assert_eq!(
        found,
        vec![
            NodeKind::ListItem { task: Some(true) },
            NodeKind::ListItem { task: Some(false) }
        ]
    );
}

#[test]
fn a_blank_task_item_holds_its_check_box_even_in_a_loose_list() {
    let source = "- [ ]\n\n  - child\n";
    let markers = task_markers(source);
    assert_eq!(
        markers,
        vec![(NodeKind::ListItem { task: Some(false) }, "[ ]")]
    );
}
