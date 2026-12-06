//! Renders a Notion page to markdown, and keeps what the later snapshot and merge steps need to
//! know about each block.
//!
//! A page renders as `# <title>`, a blank line, then one markdown block per top-level Notion block,
//! separated by one blank line. Only the block types bongos can write back are rendered. Every
//! other block, and every block this renderer cannot show faithfully, is one placeholder
//! paragraph (see `placeholder`) and its children are never rendered.
//!
//! Choices worth knowing:
//! - A table whose `has_column_header` is false gets an empty header row, so the markdown stays a
//!   valid table.
//! - A list item renders its children (indented two spaces) only when every child is itself a
//!   list item; a list item with any other child is a placeholder.
//! - Nesting deeper than `MAX_DEPTH` (top-level blocks are depth 0) is a placeholder.
//! - Underline, a non-default color, a mention and an inline equation keep their text but mark the
//!   block `lossy`.
//!
//! Everything here is pure: no I/O, no clock.

use serde_json::Value;

use crate::id::BlockId;
use crate::placeholder::placeholder_link;
use crate::types::{Block, BlockKind, Page, RichText, RichTextKind};

/// The deepest nesting that still renders; a block below it is a placeholder.
pub const MAX_DEPTH: usize = 8;

/// The language written when a code block's language is not one Notion names.
pub const UNKNOWN_CODE_LANGUAGE: &str = "plain text";

/// Notion's code languages, as the API spells them.
pub(crate) const CODE_LANGUAGES: &[&str] = &[
    "abap",
    "abc",
    "agda",
    "arduino",
    "ascii art",
    "assembly",
    "bash",
    "basic",
    "bnf",
    "c",
    "c#",
    "c++",
    "clojure",
    "coffeescript",
    "coq",
    "css",
    "dart",
    "dhall",
    "diff",
    "docker",
    "ebnf",
    "elixir",
    "elm",
    "erlang",
    "f#",
    "flow",
    "fortran",
    "gherkin",
    "glsl",
    "go",
    "graphql",
    "groovy",
    "haskell",
    "hcl",
    "html",
    "idris",
    "java",
    "java/c/c++/c#",
    "javascript",
    "json",
    "julia",
    "kotlin",
    "latex",
    "less",
    "lisp",
    "livescript",
    "llvm ir",
    "lua",
    "makefile",
    "markdown",
    "markup",
    "mathematica",
    "matlab",
    "mermaid",
    "nix",
    "notion formula",
    "objective-c",
    "ocaml",
    "pascal",
    "perl",
    "php",
    "plain text",
    "powershell",
    "prolog",
    "protobuf",
    "purescript",
    "python",
    "r",
    "racket",
    "reason",
    "ruby",
    "rust",
    "sass",
    "scala",
    "scheme",
    "scss",
    "shell",
    "smalltalk",
    "solidity",
    "sql",
    "swift",
    "toml",
    "typescript",
    "vb.net",
    "verilog",
    "vhdl",
    "visual basic",
    "webassembly",
    "xml",
    "yaml",
];

/// One block's rendering, with the facts the merge needs.
#[derive(Clone, Debug, PartialEq)]
pub struct RenderedBlock {
    pub id: BlockId,
    pub kind: BlockKind,
    /// This block's own markdown, without indentation and without its list children: the base
    /// text for diffing. A table is all its rows; a code block is the whole fence.
    pub markdown: String,
    /// Text was kept but some formatting could not be.
    pub lossy: bool,
    /// The markdown is a placeholder link; the block is kept as it is.
    pub placeholder: bool,
    /// Rendered list children; empty for every other block.
    pub children: Vec<RenderedBlock>,
}

impl RenderedBlock {
    /// The block and its children as they appear in the page: children follow, indented two
    /// spaces.
    pub fn full_markdown(&self) -> String {
        let mut out = self.markdown.clone();
        for child in &self.children {
            for line in child.full_markdown().split('\n') {
                out.push_str("\n  ");
                out.push_str(line);
            }
        }
        out
    }
}

/// A rendered page.
#[derive(Clone, Debug, PartialEq)]
pub struct Rendered {
    pub markdown: String,
    /// One entry per top-level block, in order.
    pub blocks: Vec<RenderedBlock>,
}

/// Renders a page with its top-level blocks (children attached).
pub fn page(page: &Page, blocks: &[Block]) -> Rendered {
    let rendered = render_blocks(blocks);
    let mut markdown = format!("# {}\n", page.title);
    if !rendered.is_empty() {
        markdown.push('\n');
        markdown.push_str(&join_blocks(&rendered));
        markdown.push('\n');
    }
    Rendered {
        markdown,
        blocks: rendered,
    }
}

/// Renders sibling blocks, each as `RenderedBlock`, starting at depth 0.
pub fn render_blocks(blocks: &[Block]) -> Vec<RenderedBlock> {
    blocks.iter().map(|block| render_block(block, 0)).collect()
}

/// Sibling blocks as markdown, separated by one blank line, with no title.
pub fn block_markdown(blocks: &[Block]) -> String {
    join_blocks(&render_blocks(blocks))
}

/// Renders one block (and its list children) as it would appear at the top level.
pub fn render_block(block: &Block, depth: usize) -> RenderedBlock {
    if depth > MAX_DEPTH {
        return placeholder_block(block);
    }
    let has_children = block.has_children || !block.children.is_empty();
    let text = || inline(&block.rich_text);
    let simple = |markdown: String, lossy: bool| RenderedBlock {
        id: block.id.clone(),
        kind: block.kind.clone(),
        markdown,
        lossy,
        placeholder: false,
        children: Vec::new(),
    };
    let prefixed = |prefix: &str| {
        let (text, lossy) = text();
        simple(format!("{prefix}{text}"), lossy)
    };
    match &block.kind {
        _ if has_children && !is_list_item(&block.kind) && block.kind != BlockKind::Table => {
            placeholder_block(block)
        }
        BlockKind::Paragraph => prefixed(""),
        BlockKind::Heading1 | BlockKind::Heading2 | BlockKind::Heading3 => {
            let (key, prefix) = match block.kind {
                BlockKind::Heading1 => ("heading_1", "# "),
                BlockKind::Heading2 => ("heading_2", "## "),
                _ => ("heading_3", "### "),
            };
            let toggleable = block.raw[key]["is_toggleable"].as_bool() == Some(true);
            if toggleable {
                placeholder_block(block)
            } else {
                prefixed(prefix)
            }
        }
        BlockKind::Quote => prefixed("> "),
        BlockKind::BulletedListItem | BlockKind::NumberedListItem | BlockKind::ToDo => {
            let prefix = match block.kind {
                BlockKind::BulletedListItem => "- ",
                BlockKind::NumberedListItem => "1. ",
                _ if block.raw["to_do"]["checked"].as_bool() == Some(true) => "- [x] ",
                _ => "- [ ] ",
            };
            let all_lists = block.children.iter().all(|child| is_list_item(&child.kind));
            if !all_lists || (has_children && block.children.is_empty()) {
                return placeholder_block(block);
            }
            let mut item = prefixed(prefix);
            item.children = block
                .children
                .iter()
                .map(|child| render_block(child, depth + 1))
                .collect();
            item
        }
        BlockKind::Code => {
            let language = block.raw["code"]["language"].as_str().unwrap_or_default();
            let language = if CODE_LANGUAGES.contains(&language) {
                language
            } else {
                UNKNOWN_CODE_LANGUAGE
            };
            let body: String = block.rich_text.iter().map(|item| &*item.text).collect();
            let longest_run = longest_backtick_run(&body);
            let fence = "`".repeat(longest_run.max(2) + 1);
            simple(format!("{fence}{language}\n{body}\n{fence}"), false)
        }
        BlockKind::Divider => simple("---".to_string(), false),
        BlockKind::Image => match external_image_url(&block.raw) {
            Some(url) => {
                let caption = caption_text(&block.raw["image"]["caption"]);
                simple(format!("![{caption}]({url})"), false)
            }
            None => placeholder_block(block),
        },
        BlockKind::Table => render_table(block),
        _ => placeholder_block(block),
    }
}

fn join_blocks(blocks: &[RenderedBlock]) -> String {
    blocks
        .iter()
        .map(RenderedBlock::full_markdown)
        .collect::<Vec<_>>()
        .join("\n\n")
}

fn is_list_item(kind: &BlockKind) -> bool {
    matches!(
        kind,
        BlockKind::BulletedListItem | BlockKind::NumberedListItem | BlockKind::ToDo
    )
}

fn placeholder_block(block: &Block) -> RenderedBlock {
    let type_words = block.kind.as_type_str().replace('_', " ");
    let type_key = block.kind.as_type_str();
    let label = if block.rich_text.is_empty() {
        block.raw[type_key]["title"]
            .as_str()
            .unwrap_or_default()
            .to_string()
    } else {
        block.rich_text.iter().map(|item| &*item.text).collect()
    };
    RenderedBlock {
        id: block.id.clone(),
        kind: block.kind.clone(),
        markdown: placeholder_link(&type_words, &label, &block.id),
        lossy: false,
        placeholder: true,
        children: Vec::new(),
    }
}

/// The url of an image Notion does not host; a Notion-hosted file url expires.
fn external_image_url(raw: &Value) -> Option<&str> {
    let image = &raw["image"];
    if image["type"].as_str() != Some("external") {
        return None;
    }
    image["external"]["url"].as_str()
}

fn caption_text(caption: &Value) -> String {
    let Some(items) = caption.as_array() else {
        return String::new();
    };
    items
        .iter()
        .filter_map(|item| RichText::from_json(item).ok())
        .map(|item| item.text)
        .collect::<String>()
        .replace(['[', ']', '\n', '\r'], " ")
}

fn render_table(block: &Block) -> RenderedBlock {
    let rows_ok = !block.children.is_empty()
        && block
            .children
            .iter()
            .all(|row| row.kind == BlockKind::TableRow);
    if !rows_ok {
        return placeholder_block(block);
    }
    let mut lossy = false;
    let rows: Vec<Vec<String>> = block
        .children
        .iter()
        .map(|row| {
            let cells = row.raw["table_row"]["cells"].as_array();
            cells
                .into_iter()
                .flatten()
                .map(|cell| {
                    let items: Vec<RichText> = cell
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|item| RichText::from_json(item).ok())
                        .collect();
                    let (text, cell_lossy) = inline(&items);
                    lossy |= cell_lossy;
                    text.replace('|', "\\|").replace(['\n', '\r'], " ")
                })
                .collect()
        })
        .collect();
    let width = rows
        .iter()
        .map(Vec::len)
        .max()
        .unwrap_or(0)
        .max(block.raw["table"]["table_width"].as_u64().unwrap_or(0) as usize)
        .max(1);
    let line = |cells: &[String]| {
        let mut padded: Vec<&str> = cells.iter().map(String::as_str).collect();
        padded.resize(width, "");
        format!("| {} |", padded.join(" | "))
    };
    let has_header = block.raw["table"]["has_column_header"].as_bool() == Some(true);
    let mut lines = Vec::new();
    let body_start = if has_header {
        lines.push(line(&rows[0]));
        1
    } else {
        lines.push(line(&[]));
        0
    };
    lines.push(format!("| {} |", vec!["---"; width].join(" | ")));
    lines.extend(rows[body_start..].iter().map(|row| line(row)));
    RenderedBlock {
        id: block.id.clone(),
        kind: block.kind.clone(),
        markdown: lines.join("\n"),
        lossy,
        placeholder: false,
        children: Vec::new(),
    }
}

fn longest_backtick_run(text: &str) -> usize {
    let mut longest = 0;
    let mut run = 0;
    for c in text.chars() {
        if c == '`' {
            run += 1;
            longest = longest.max(run);
        } else {
            run = 0;
        }
    }
    longest
}

/// Rich text as inline markdown, and whether any formatting was lost.
fn inline(items: &[RichText]) -> (String, bool) {
    let mut out = String::new();
    let mut lossy = false;
    for item in items {
        if item.annotations.underline || item.annotations.color != "default" {
            lossy = true;
        }
        match item.kind {
            RichTextKind::Mention => {
                lossy = true;
                if !item.text.starts_with('@') {
                    out.push('@');
                }
                out.push_str(&item.text);
                continue;
            }
            RichTextKind::Equation => {
                lossy = true;
                out.push('$');
                out.push_str(&item.text);
                out.push('$');
                continue;
            }
            RichTextKind::Text => {}
        }
        let mut text = item.text.clone();
        if item.annotations.code {
            let fence = "`".repeat(longest_backtick_run(&text) + 1);
            let pad = if text.starts_with('`') || text.ends_with('`') {
                " "
            } else {
                ""
            };
            text = format!("{fence}{pad}{text}{pad}{fence}");
        }
        if item.annotations.bold {
            text = format!("**{text}**");
        }
        if item.annotations.italic {
            text = format!("*{text}*");
        }
        if item.annotations.strikethrough {
            text = format!("~~{text}~~");
        }
        if let Some(href) = &item.href {
            text = format!("[{text}]({href})");
        }
        out.push_str(&text);
    }
    (out, lossy)
}
