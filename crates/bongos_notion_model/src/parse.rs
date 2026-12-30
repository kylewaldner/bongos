//! Parses markdown into the blocks bongos writes to Notion.
//!
//! `document` reads one markdown file: the first ATX level-1 heading on the first non-blank line is
//! the page title, and every other top-level construct becomes a `LocalBlock`. Each block carries a
//! `text_key`: the block rendered back to markdown by `render`, so two spellings of the same block
//! (`_x_` and `*x*`, `* item` and `- item`, `2.` and `1.`, extra whitespace) have the same key.
//!
//! Choices worth knowing:
//! - Whitespace runs in text collapse to one space, and a line break inside a paragraph is a space.
//! - Headings 4 to 6 are `heading_3`.
//! - HTML, footnotes and every other construct bongos cannot write become a paragraph of their
//!   source text.
//! - A block quote of paragraphs is one quote; a block quote of anything else is a paragraph of its
//!   source text.
//! - A table whose header row is empty (what `render` writes for a table without a column header)
//!   has no column header.
//! - `text_key` never includes a block's children; each child has its own.
//! - Each block also keeps its `source`, the file's own spelling, for writing it back unchanged;
//!   source outside every block (link reference definitions) is in `ParsedDoc::loose_source`.
//!
//! Everything here is pure: no I/O, no clock.

use std::ops::Range;

use bongos_markdown_model::{CodeBlockStyle, InlineRun, ListKind, Node, NodeKind};
use serde_json::{Value, json};

use crate::api::{ApiError, NewBlock};
use crate::id::BlockId;
use crate::placeholder::{PLACEHOLDER_SCHEME, parse_placeholder};
use crate::render::{self, CODE_LANGUAGES, UNKNOWN_CODE_LANGUAGE};
use crate::types::{Block, BlockKind, RichText};

/// The most characters Notion accepts in one rich-text item.
pub const MAX_RICH_TEXT_CHARS: usize = 2000;

/// The most rich-text items Notion accepts in one block.
pub const MAX_RICH_TEXT_ITEMS: usize = 100;

/// A parsed markdown file.
#[derive(Clone, Debug, PartialEq)]
pub struct ParsedDoc {
    pub title: Option<String>,
    /// The title's heading line as the file spells it.
    pub title_source: Option<String>,
    pub blocks: Vec<LocalBlock>,
    /// Source text outside every top-level block, such as link reference definitions (which have
    /// no block of their own), one string per run between two blocks, trimmed.
    pub loose_source: Vec<String>,
}

/// One block as the markdown says it.
#[derive(Clone, Debug, PartialEq)]
pub struct LocalBlock {
    pub kind: BlockKind,
    pub rich_text: Vec<RichText>,
    /// Nested list items, or a table's rows.
    pub children: Vec<LocalBlock>,
    /// The Notion block this paragraph stands for, when it is a placeholder link.
    pub placeholder: Option<BlockId>,
    /// The block's own markdown as `render` writes it, whatever spelling the file used.
    pub text_key: String,
    /// The block's own markdown exactly as the file spells it, trailing whitespace trimmed, line
    /// endings made `\n`, without its list children, and with continuation lines dedented by the
    /// column the block starts at (so a nested item reads as if it started the line); an indented
    /// code block keeps its four-space indent. Where the span cannot be trusted to keep its
    /// meaning, `source` is `text_key`: a list item with anything but nested blocks after its first
    /// nested block (text, an image, a link reference definition), a list item with a tab between
    /// its marker and its text, a block with a tab before it on its line or in the indentation
    /// dedenting strips, and an indented code block indented with a tab. A table row's `source` is
    /// also `text_key`. A list item's children belong at `list_content_column(&source)`.
    pub source: String,
    /// To-do state.
    pub checked: Option<bool>,
    /// Code language, in Notion's names.
    pub language: Option<String>,
    /// An image's url.
    pub url: Option<String>,
    /// An image's caption.
    pub caption: Vec<RichText>,
    /// A table's column count.
    pub table_width: Option<usize>,
    pub has_column_header: bool,
    /// A table row's cells.
    pub cells: Vec<Vec<RichText>>,
}

impl LocalBlock {
    pub(crate) fn new(kind: BlockKind) -> LocalBlock {
        LocalBlock {
            kind,
            rich_text: Vec::new(),
            children: Vec::new(),
            placeholder: None,
            text_key: String::new(),
            source: String::new(),
            checked: None,
            language: None,
            url: None,
            caption: Vec::new(),
            table_width: None,
            has_column_header: false,
            cells: Vec::new(),
        }
    }

    pub(crate) fn with_text(kind: BlockKind, rich_text: Vec<RichText>) -> LocalBlock {
        let mut block = LocalBlock::new(kind);
        block.rich_text = rich_text;
        block
    }

    /// Fills in `text_key` from `render`, and `source` with the same until the caller sets it.
    pub(crate) fn keyed(mut self) -> LocalBlock {
        self.text_key = self.render_key();
        self.source = self.text_key.clone();
        self
    }

    fn render_key(&self) -> String {
        let Ok(id) = "0".repeat(32).parse::<BlockId>() else {
            return String::new();
        };
        match self.to_render_block(&id) {
            Some(block) => render::render_block(&block, 0).markdown,
            None => String::new(),
        }
    }

    /// The block as `render` reads it, without list children (a list item with other children
    /// would render as a placeholder).
    fn to_render_block(&self, id: &BlockId) -> Option<Block> {
        let type_str = self.kind.as_type_str();
        let items = |items: &[RichText]| -> Value {
            Value::Array(items.iter().map(RichText::to_json).collect())
        };
        let mut object = json!({});
        let mut children = Vec::new();
        match self.kind {
            BlockKind::ToDo => object["checked"] = json!(self.checked == Some(true)),
            BlockKind::Code => {
                object["language"] = json!(self.language.as_deref().unwrap_or_default());
            }
            BlockKind::Image => {
                object["type"] = json!("external");
                object["external"] = json!({ "url": self.url.as_deref().unwrap_or_default() });
                object["caption"] = items(&self.caption);
            }
            BlockKind::Table => {
                object["has_column_header"] = json!(self.has_column_header);
                object["table_width"] = json!(self.table_width.unwrap_or(0));
                for row in &self.children {
                    children.push(row.to_render_block(id)?);
                }
            }
            BlockKind::TableRow => {
                let cells: Vec<Value> = self.cells.iter().map(|cell| items(cell)).collect();
                object["cells"] = Value::Array(cells);
            }
            _ => {}
        }
        object["rich_text"] = items(&self.rich_text);
        let raw = json!({
            "id": id.as_str(),
            "type": type_str,
            type_str: object,
        });
        let mut block = Block::from_json(&raw).ok()?;
        block.has_children = !children.is_empty();
        block.children = children;
        Some(block)
    }

    /// The request shape of this block and its children; see `to_new_blocks`.
    pub fn to_new_block(&self) -> Result<NewBlock, ApiError> {
        let mut block = NewBlock::new(self.kind.clone());
        block.rich_text = split_rich_text(&self.rich_text)?;
        block.checked = self.checked;
        block.language = self.language.clone();
        block.url = self.url.clone();
        block.caption = split_rich_text(&self.caption)?;
        block.table_width = self.table_width;
        block.has_column_header = self.has_column_header;
        block.cells = self
            .cells
            .iter()
            .map(|cell| split_rich_text(cell))
            .collect::<Result<_, _>>()?;
        block.children = self
            .children
            .iter()
            .map(LocalBlock::to_new_block)
            .collect::<Result<_, _>>()?;
        Ok(block)
    }
}

/// The blocks as requests. A rich-text item longer than 2,000 characters becomes several items;
/// a block that then has more than 100 items is refused here, before any request.
pub fn to_new_blocks(blocks: &[LocalBlock]) -> Result<Vec<NewBlock>, ApiError> {
    blocks.iter().map(LocalBlock::to_new_block).collect()
}

fn split_rich_text(items: &[RichText]) -> Result<Vec<RichText>, ApiError> {
    let mut out = Vec::new();
    for item in items {
        if item.text.chars().count() <= MAX_RICH_TEXT_CHARS {
            out.push(item.clone());
            continue;
        }
        let chars: Vec<char> = item.text.chars().collect();
        for chunk in chars.chunks(MAX_RICH_TEXT_CHARS) {
            let mut part = item.clone();
            part.text = chunk.iter().collect();
            out.push(part);
        }
    }
    if out.len() > MAX_RICH_TEXT_ITEMS {
        return Err(ApiError::Validation(format!(
            "a block has {} rich-text items; Notion accepts at most {MAX_RICH_TEXT_ITEMS}",
            out.len()
        )));
    }
    Ok(out)
}

/// Parses a markdown file into its title and blocks.
///
/// Everything comes from the Markdown model's block view (`bongos_markdown_model::structure`):
/// its nodes give each block's kind, nesting and byte range, and their inline runs give the rich
/// text. Nothing here reads markdown syntax again, except the spans of source kept as they are.
pub fn document(markdown: &str) -> ParsedDoc {
    let structure = bongos_markdown_model::structure(markdown);
    let nodes = structure.blocks();
    let tree = Tree { src: markdown };
    let mut blocks = tree.blocks(nodes);
    // The first block is the title when it is a level-1 ATX heading on the first non-blank line.
    let first_is_title = nodes.first().is_some_and(|node| {
        matches!(
            node.kind,
            NodeKind::Heading {
                level: 1,
                setext: false
            }
        ) && markdown
            .get(..node.range.start)
            .is_some_and(|before| before.trim().is_empty())
    });
    let loose_source = loose_source(markdown, nodes);
    let mut title = None;
    let mut title_source = None;
    if first_is_title && !blocks.is_empty() {
        let heading = blocks.remove(0);
        title = Some(heading.rich_text.iter().map(|item| &*item.text).collect());
        title_source = Some(heading.source);
    }
    ParsedDoc {
        title,
        title_source,
        blocks,
        loose_source,
    }
}

/// The non-blank source between and around the top-level `nodes`.
fn loose_source(markdown: &str, nodes: &[Node]) -> Vec<String> {
    let mut out = Vec::new();
    let mut at = 0;
    let mut push_gap = |from: usize, to: usize| {
        if let Some(gap) = markdown
            .get(from..to)
            .map(str::trim)
            .filter(|gap| !gap.is_empty())
        {
            out.push(gap.replace("\r\n", "\n"));
        }
    };
    for node in nodes {
        if node.range.start > at {
            push_gap(at, node.range.start);
        }
        at = at.max(node.range.end);
    }
    push_gap(at, markdown.len());
    out
}

/// `src[range]` with trailing whitespace trimmed, line endings made `\n`, and each line after the
/// first stripped of up to as many leading spaces as the column `range` starts at. `None` when the
/// span cannot be trusted to keep its meaning: the range is not on character boundaries, or a tab
/// sits before it on its line or in the leading whitespace that dedenting would strip.
pub(crate) fn dedented(src: &str, range: Range<usize>) -> Option<String> {
    let line_start = src
        .get(..range.start)?
        .rfind('\n')
        .map_or(0, |index| index + 1);
    let prefix = src.get(line_start..range.start)?;
    if prefix.contains('\t') {
        return None;
    }
    let column = prefix.chars().count();
    let text = src.get(range)?.trim_end();
    let mut out = String::with_capacity(text.len());
    for (index, line) in text.split('\n').enumerate() {
        let line = line.strip_suffix('\r').unwrap_or(line);
        if index > 0 {
            out.push('\n');
            let spaces = line.chars().take(column).take_while(|&c| c == ' ').count();
            if spaces < column && line[spaces..].starts_with('\t') {
                return None;
            }
            out.push_str(&line[spaces..]);
        } else {
            out.push_str(line);
        }
    }
    Some(out)
}

/// Where an indented code block starting its text at `start` starts its line's indentation:
/// the block view starts the block's range after its four-space indent, which is part of the
/// block's meaning. `None` when the indent is not four spaces (a tab).
pub(crate) fn indented_code_start(src: &str, start: usize) -> Option<usize> {
    let line_start = src.get(..start)?.rfind('\n').map_or(0, |index| index + 1);
    if start == line_start {
        return Some(start);
    }
    let indent_start = start.checked_sub(4)?;
    (indent_start >= line_start && src.get(indent_start..start)? == "    ").then_some(indent_start)
}

/// The column a list item's content starts at, given the item's markdown starting with its marker
/// (`- `, `* `, `+ `, `1. `, `10) `): the column its children must be indented to so they stay
/// inside it. 2 when `markdown` does not start with a list marker.
pub fn list_content_column(markdown: &str) -> usize {
    let first = markdown.split('\n').next().unwrap_or_default();
    let Some(marker) = list_marker_len(first) else {
        return 2;
    };
    let rest = &first[marker..];
    let spaces = rest.chars().take_while(|&c| c == ' ').count();
    if rest.trim().is_empty() || spaces > 4 {
        marker + 1
    } else {
        (marker + spaces.max(1)).max(2)
    }
}

/// The length of the list marker `line` starts with, if it starts with one.
fn list_marker_len(line: &str) -> Option<usize> {
    let digits = line.chars().take_while(char::is_ascii_digit).count();
    if digits == 0 {
        matches!(line.chars().next(), Some('-' | '*' | '+')).then_some(1)
    } else {
        (digits <= 9 && matches!(line[digits..].chars().next(), Some('.' | ')')))
            .then_some(digits + 1)
    }
}

/// Whether a list item's first line has a tab between its marker and its text, which gives its
/// content no fixed column.
pub(crate) fn tab_after_marker(line: &str) -> bool {
    list_marker_len(line).is_some_and(|marker| {
        line[marker..]
            .chars()
            .take_while(|c| c.is_whitespace())
            .any(|c| c == '\t')
    })
}

/// A paragraph of the source text in `range`.
fn source_paragraph(src: &str, range: Range<usize>) -> LocalBlock {
    let source = src.get(range).unwrap_or_default();
    let mut inline = Inline::default();
    inline.push_text(source);
    LocalBlock::with_text(BlockKind::Paragraph, inline.finish()).keyed()
}

/// The rich text of inline `runs`.
fn rich_text(runs: &[InlineRun]) -> Vec<RichText> {
    let mut inline = Inline::default();
    inline.runs(runs);
    inline.finish()
}

/// Whether `runs` hold an image at any depth.
fn has_image(runs: &[InlineRun]) -> bool {
    runs.iter()
        .any(|run| matches!(run, InlineRun::Image { .. }) || has_image(run.children()))
}

/// The source the block view's nodes index into.
struct Tree<'a> {
    src: &'a str,
}

impl Tree<'_> {
    /// The blocks of `nodes`, siblings in the block view.
    fn blocks(&self, nodes: &[Node]) -> Vec<LocalBlock> {
        let mut out = Vec::new();
        for node in nodes {
            match node.kind {
                NodeKind::ThematicBreak => out.push(self.divider(node)),
                _ => self.block(node, &mut out),
            }
        }
        out
    }

    fn divider(&self, node: &Node) -> LocalBlock {
        let mut divider = LocalBlock::new(BlockKind::Divider).keyed();
        if let Some(source) = dedented(self.src, node.range.clone()) {
            divider.source = source;
        }
        divider
    }

    /// Pushes what the block of `node` becomes.
    fn block(&self, node: &Node, out: &mut Vec<LocalBlock>) {
        let range = node.range.clone();
        let first = out.len();
        // A list pushes one block per item; `item` sets each one's source.
        let one_block = !matches!(node.kind, NodeKind::List { .. });
        let source_start = match &node.kind {
            NodeKind::CodeBlock(CodeBlockStyle::Indented) => {
                indented_code_start(self.src, range.start)
            }
            _ => Some(range.start),
        };
        match &node.kind {
            NodeKind::Paragraph => self.paragraph(node, out),
            NodeKind::Heading { level, .. } => {
                let kind = match level {
                    1 => BlockKind::Heading1,
                    2 => BlockKind::Heading2,
                    _ => BlockKind::Heading3,
                };
                out.push(LocalBlock::with_text(kind, rich_text(&node.inlines)).keyed());
            }
            NodeKind::BlockQuote => {
                let inner = self.blocks(&node.children);
                let all_paragraphs = !inner.is_empty()
                    && inner.iter().all(|block| {
                        block.kind == BlockKind::Paragraph && block.placeholder.is_none()
                    });
                if all_paragraphs {
                    let mut inline = Inline::default();
                    for (index, block) in inner.into_iter().enumerate() {
                        if index > 0 {
                            inline.push_text(" ");
                        }
                        inline.items.extend(block.rich_text);
                    }
                    out.push(LocalBlock::with_text(BlockKind::Quote, inline.finish()).keyed());
                } else {
                    out.push(source_paragraph(self.src, range.clone()));
                }
            }
            NodeKind::CodeBlock(style) => out.push(code(node, style)),
            NodeKind::List { kind, .. } => {
                let ordered = matches!(kind, ListKind::Ordered { .. });
                debug_assert!(
                    node.children
                        .iter()
                        .all(|item| matches!(item.kind, NodeKind::ListItem { .. })),
                    "a list holds only items"
                );
                for item in &node.children {
                    if matches!(item.kind, NodeKind::ListItem { .. }) {
                        out.push(self.item(item, ordered));
                    }
                }
            }
            NodeKind::Table { .. } => out.push(table(node)),
            // HTML, and anything else bongos cannot write.
            _ => out.push(source_paragraph(self.src, range.clone())),
        }
        let source = source_start.and_then(|start| dedented(self.src, start..range.end));
        if let (true, Some(source)) = (one_block, source) {
            for block in &mut out[first..] {
                block.source = source.clone();
            }
        }
    }

    fn paragraph(&self, node: &Node, out: &mut Vec<LocalBlock>) {
        if let Some(image) = image_paragraph(node) {
            out.push(image);
            return;
        }
        let items = rich_text(&node.inlines);
        let source = self.src.get(node.range.clone()).unwrap_or_default().trim();
        let placeholder = parse_placeholder(source).or_else(|| {
            let [item] = items.as_slice() else {
                return None;
            };
            let href = item.href.as_deref()?;
            href.strip_prefix(PLACEHOLDER_SCHEME)?.parse().ok()
        });
        let mut block = LocalBlock::with_text(BlockKind::Paragraph, items);
        match placeholder {
            Some(id) => {
                block.placeholder = Some(id);
                block.text_key = source.to_string();
                block.source = source.to_string();
                out.push(block);
            }
            None => out.push(block.keyed()),
        }
    }

    /// A list item, with its nested blocks (other than paragraphs, which are its text) as
    /// children.
    fn item(&self, node: &Node, ordered: bool) -> LocalBlock {
        let range = node.range.clone();
        // Only the item's own check box counts (not the node's `task` alone): one inside its
        // first paragraph (a loose item) is part of the paragraph, whose text leaves it out.
        let checked = match node.kind {
            NodeKind::ListItem { task } if node.task_marker.is_some() => task,
            _ => None,
        };
        // The item's text: the runs it holds directly (a tight item) and its paragraphs (a loose
        // one), in source order, one space between two paragraphs.
        enum Piece<'n> {
            Run(&'n InlineRun),
            Paragraph(&'n Node),
        }
        let mut pieces: Vec<(usize, Piece)> = node
            .inlines
            .iter()
            .map(|run| (run.range().start, Piece::Run(run)))
            .collect();
        let mut children = Vec::new();
        // Where the item's own text ends: the start of its first nested block.
        let mut own_end = None;
        // The source of each nested block, to find text left after the first one.
        let mut child_ranges: Vec<Range<usize>> = Vec::new();
        for child in &node.children {
            if child.kind == NodeKind::Paragraph {
                pieces.push((child.range.start, Piece::Paragraph(child)));
                continue;
            }
            own_end.get_or_insert(child.range.start);
            child_ranges.push(child.range.clone());
            match child.kind {
                NodeKind::ThematicBreak => children.push(self.divider(child)),
                _ => self.block(child, &mut children),
            }
        }
        pieces.sort_by_key(|(start, _)| *start);
        let mut inline = Inline::default();
        let mut paragraphs = 0;
        for (_, piece) in pieces {
            match piece {
                Piece::Run(run) => inline.runs(std::slice::from_ref(run)),
                Piece::Paragraph(paragraph) => {
                    if paragraphs > 0 {
                        inline.push_text(" ");
                    }
                    paragraphs += 1;
                    inline.runs(&paragraph.inlines);
                }
            }
        }
        let kind = match (checked, ordered) {
            (Some(_), _) => BlockKind::ToDo,
            (None, true) => BlockKind::NumberedListItem,
            (None, false) => BlockKind::BulletedListItem,
        };
        let mut block = LocalBlock::with_text(kind, inline.finish());
        block.checked = checked;
        block.children = children;
        let mut block = block.keyed();
        let end = own_end.unwrap_or(range.end).max(range.start);
        // Anything but whitespace after the first nested block and outside every nested block
        // (text, an image, a link reference definition) is the item's own and cannot be cut into
        // one span with the rest.
        let text_after_child =
            own_end.is_some() && !self.only_blanks_outside(end..range.end, &child_ranges);
        let source = dedented(self.src, range.start..end)
            .filter(|source| !text_after_child && !tab_after_marker(source));
        if let Some(source) = source {
            block.source = source;
        }
        block
    }

    /// Whether `range` of the source holds only whitespace outside `covered`.
    fn only_blanks_outside(&self, range: Range<usize>, covered: &[Range<usize>]) -> bool {
        let mut at = range.start;
        let blank = |from: usize, to: usize| {
            from >= to
                || self
                    .src
                    .get(from..to)
                    .is_some_and(|gap| gap.trim().is_empty())
        };
        for cover in covered {
            if !blank(at, cover.start.min(range.end)) {
                return false;
            }
            at = at.max(cover.end);
        }
        blank(at, range.end)
    }
}

/// The image block of a paragraph that is only one image (with no image in its alt text).
fn image_paragraph(node: &Node) -> Option<LocalBlock> {
    let [InlineRun::Image { dest, children, .. }] = node.inlines.as_slice() else {
        return None;
    };
    if has_image(children) {
        return None;
    }
    let caption: String = rich_text(children).iter().map(|item| &*item.text).collect();
    let mut block = LocalBlock::new(BlockKind::Image);
    block.url = Some(dest.clone());
    if !caption.is_empty() {
        block.caption = vec![RichText::plain(caption)];
    }
    Some(block.keyed())
}

fn code(node: &Node, style: &CodeBlockStyle) -> LocalBlock {
    let body = node.code_text.strip_suffix('\n').unwrap_or(&node.code_text);
    let info = match style {
        CodeBlockStyle::Fenced { info } => info.as_str(),
        CodeBlockStyle::Indented => "",
    };
    let mut block = LocalBlock::new(BlockKind::Code);
    if !body.is_empty() {
        block.rich_text = vec![RichText::plain(body)];
    }
    block.language = Some(notion_language(info));
    block.keyed()
}

fn table(node: &Node) -> LocalBlock {
    debug_assert!(
        node.children.iter().all(|row| matches!(
            row.kind,
            NodeKind::TableHead { .. } | NodeKind::TableRow { .. }
        )),
        "a table holds only rows"
    );
    let rows: Vec<Vec<Vec<RichText>>> = node
        .children
        .iter()
        .filter(|row| {
            matches!(
                row.kind,
                NodeKind::TableHead { .. } | NodeKind::TableRow { .. }
            )
        })
        .map(|row| {
            row.cell_inlines
                .iter()
                .map(|cell| rich_text(cell))
                .collect()
        })
        .collect();
    let width = rows.iter().map(Vec::len).max().unwrap_or(0).max(1);
    let header_empty = rows
        .first()
        .is_some_and(|row| row.iter().all(|cell| cell.is_empty()));
    let mut table = LocalBlock::new(BlockKind::Table);
    table.table_width = Some(width);
    table.has_column_header = !header_empty;
    let skip = usize::from(header_empty);
    table.children = rows
        .into_iter()
        .skip(skip)
        .map(|mut cells| {
            cells.resize(width, Vec::new());
            let mut row = LocalBlock::new(BlockKind::TableRow);
            row.cells = cells;
            row.keyed()
        })
        .collect();
    table.keyed()
}

/// Notion's name for a code fence's info string; `plain text` when it names none.
pub(crate) fn notion_language(info: &str) -> String {
    let word = info
        .split(|c: char| c.is_whitespace() || c == ',' || c == '{')
        .next()
        .unwrap_or_default()
        .to_lowercase();
    let word = match word.as_str() {
        "js" | "jsx" | "node" => "javascript",
        "ts" | "tsx" => "typescript",
        "py" | "python3" => "python",
        "rs" => "rust",
        "sh" | "zsh" => "shell",
        "yml" => "yaml",
        "kt" | "kts" => "kotlin",
        "rb" => "ruby",
        "cpp" | "cxx" => "c++",
        "cs" | "csharp" => "c#",
        "text" | "txt" | "" => UNKNOWN_CODE_LANGUAGE,
        other => other,
    };
    if CODE_LANGUAGES.contains(&word) {
        word.to_string()
    } else {
        UNKNOWN_CODE_LANGUAGE.to_string()
    }
}

/// Collects inline runs into rich text.
#[derive(Default)]
pub(crate) struct Inline {
    pub(crate) items: Vec<RichText>,
    bold: usize,
    italic: usize,
    strike: usize,
    links: Vec<String>,
}

impl Inline {
    pub(crate) fn push_text(&mut self, text: &str) {
        self.push(text, false);
    }

    fn push(&mut self, text: &str, code: bool) {
        if text.is_empty() {
            return;
        }
        let mut item = RichText::plain(text);
        item.annotations.bold = self.bold > 0;
        item.annotations.italic = self.italic > 0;
        item.annotations.strikethrough = self.strike > 0;
        item.annotations.code = code;
        item.href = self.links.last().cloned();
        self.items.push(item);
    }

    /// Adds `runs`: text and inline HTML as text, code spans as code, a line break as a space,
    /// and the text inside emphasis, strikethrough, a link or an image (its alt text, linked to
    /// the image) with that formatting.
    pub(crate) fn runs(&mut self, runs: &[InlineRun]) {
        for run in runs {
            match run {
                InlineRun::Text { text, .. } => self.push(text, false),
                InlineRun::Html { html, .. } => self.push(html, false),
                InlineRun::Code { text, .. } => self.push(text, true),
                InlineRun::SoftBreak { .. } | InlineRun::HardBreak { .. } => self.push(" ", false),
                InlineRun::Strong { children, .. } => {
                    self.bold += 1;
                    self.runs(children);
                    self.bold -= 1;
                }
                InlineRun::Emphasis { children, .. } => {
                    self.italic += 1;
                    self.runs(children);
                    self.italic -= 1;
                }
                InlineRun::Strikethrough { children, .. } => {
                    self.strike += 1;
                    self.runs(children);
                    self.strike -= 1;
                }
                InlineRun::Link { dest, children, .. }
                | InlineRun::Image { dest, children, .. } => {
                    self.links.push(dest.clone());
                    self.runs(children);
                    self.links.pop();
                }
            }
        }
    }

    /// Collapses whitespace runs, trims both ends, drops empty items and merges neighbors with the
    /// same formatting.
    pub(crate) fn finish(self) -> Vec<RichText> {
        let mut items: Vec<RichText> = Vec::new();
        let mut previous_space = true;
        for mut item in self.items {
            if item.annotations.code {
                previous_space = false;
            } else {
                let mut collapsed = String::with_capacity(item.text.len());
                for c in item.text.chars() {
                    if c.is_whitespace() {
                        if !previous_space {
                            collapsed.push(' ');
                        }
                        previous_space = true;
                    } else {
                        collapsed.push(c);
                        previous_space = false;
                    }
                }
                item.text = collapsed;
            }
            if item.text.is_empty() {
                continue;
            }
            match items.last_mut() {
                Some(last) if last.annotations == item.annotations && last.href == item.href => {
                    last.text.push_str(&item.text);
                }
                _ => items.push(item),
            }
        }
        while let Some(last) = items.last_mut() {
            if !last.annotations.code {
                let trimmed = last.text.trim_end().len();
                last.text.truncate(trimmed);
            }
            if last.text.is_empty() {
                items.pop();
            } else {
                break;
            }
        }
        items
    }
}
