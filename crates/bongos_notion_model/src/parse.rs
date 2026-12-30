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

use bongos_markdown_model::{CodeBlockStyle, ListKind, Node, NodeKind};
use pulldown_cmark::{Event, HeadingLevel, Options, Parser, Tag, TagEnd};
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

/// The pulldown-cmark options of the parse. They are the Markdown model's (`OPTIONS` in its
/// `parse.rs`: tables, strikethrough and task lists), so the events read here for inline content
/// line up one to one with the nodes of `bongos_markdown_model::structure`.
const OPTIONS: Options = Options::ENABLE_TABLES
    .union(Options::ENABLE_STRIKETHROUGH)
    .union(Options::ENABLE_TASKLISTS);

/// Parses a markdown file into its title and blocks.
///
/// The blocks come from the Markdown model's block view (`bongos_markdown_model::structure`):
/// its nodes give each block's kind, nesting and byte range. Inline content (rich text, a code
/// block's body, a task item's check box, an image paragraph) still comes from the parser's events
/// inside each node.
pub fn document(markdown: &str) -> ParsedDoc {
    let events = events(markdown);
    let structure = bongos_markdown_model::structure(markdown);
    let spans =
        Tree::new(markdown, &events).and_then(|tree| Some((tree.spans(structure.blocks())?, tree)));
    debug_assert!(
        spans.is_some(),
        "the block view and the events of {markdown:?} disagree"
    );
    let blocks = match spans {
        Some((spans, tree)) => tree.blocks(&spans),
        // Never expected, as both come from one parser with the same options: keep the whole
        // text as one paragraph rather than lose any of it.
        None => Some(source_paragraph(markdown, 0..markdown.len()))
            .filter(|block| !block.rich_text.is_empty())
            .into_iter()
            .collect(),
    };
    finish(markdown, &events, blocks)
}

/// The parser's events over `markdown`, each with its byte range.
pub(crate) fn events(markdown: &str) -> Vec<(Event<'_>, Range<usize>)> {
    Parser::new_ext(markdown, OPTIONS)
        .into_offset_iter()
        .collect()
}

/// The document of `blocks`: the first block is the title when it is a level-1 ATX heading on the
/// first non-blank line.
pub(crate) fn finish(
    markdown: &str,
    events: &[(Event, Range<usize>)],
    mut blocks: Vec<LocalBlock>,
) -> ParsedDoc {
    let first_is_title = match events.first() {
        Some((
            Event::Start(Tag::Heading {
                level: HeadingLevel::H1,
                ..
            }),
            range,
        )) => {
            markdown[..range.start].trim().is_empty()
                && markdown[range.start..].trim_start().starts_with('#')
        }
        _ => false,
    };
    let loose_source = loose_source(markdown, events);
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

/// The non-blank source between and around the top-level constructs of `events`.
fn loose_source(markdown: &str, events: &[(Event, Range<usize>)]) -> Vec<String> {
    let mut covered: Vec<Range<usize>> = Vec::new();
    let mut depth = 0usize;
    for (event, range) in events {
        match event {
            Event::Start(_) => {
                if depth == 0 {
                    covered.push(range.clone());
                }
                depth += 1;
            }
            Event::End(_) => depth = depth.saturating_sub(1),
            _ if depth == 0 => covered.push(range.clone()),
            _ => {}
        }
    }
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
    for range in covered {
        if range.start > at {
            push_gap(at, range.start);
        }
        at = at.max(range.end);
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
/// pulldown-cmark starts the block's range after its four-space indent, which is part of the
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

/// A node of the block view with the indexes of its events.
struct Span<'n> {
    node: &'n Node,
    /// The index of the node's start event (its rule event for a thematic break).
    start: usize,
    /// The index of the node's end event (`start` for a thematic break).
    end: usize,
    children: Vec<Span<'n>>,
}

/// The source and its events, which the block view's nodes index into.
struct Tree<'a, 'e> {
    src: &'a str,
    events: &'e [(Event<'a>, Range<usize>)],
    /// For each start event, the index of its end event; for a rule, its own index.
    end_of: Vec<usize>,
    /// The indexes of the events that open a node of the block view, in order.
    node_events: Vec<usize>,
}

impl<'a, 'e> Tree<'a, 'e> {
    /// `None` when the events are not balanced.
    fn new(src: &'a str, events: &'e [(Event<'a>, Range<usize>)]) -> Option<Self> {
        let mut end_of = vec![0; events.len()];
        let mut open = Vec::new();
        let mut node_events = Vec::new();
        for (index, (event, _)) in events.iter().enumerate() {
            match event {
                Event::Start(tag) => {
                    if opens_node(tag) {
                        node_events.push(index);
                    }
                    open.push(index);
                }
                Event::End(_) => {
                    let start = open.pop()?;
                    end_of[start] = index;
                }
                Event::Rule => {
                    node_events.push(index);
                    end_of[index] = index;
                }
                _ => {}
            }
        }
        open.is_empty().then_some(Tree {
            src,
            events,
            end_of,
            node_events,
        })
    }

    /// The nodes with their events; `None` when the two do not line up one to one.
    fn spans<'n>(&self, nodes: &'n [Node]) -> Option<Vec<Span<'n>>> {
        let mut next = self.node_events.iter().copied();
        let spans = self.spans_of(nodes, &mut next)?;
        next.next().is_none().then_some(spans)
    }

    fn spans_of<'n>(
        &self,
        nodes: &'n [Node],
        next: &mut impl Iterator<Item = usize>,
    ) -> Option<Vec<Span<'n>>> {
        let mut out = Vec::with_capacity(nodes.len());
        for node in nodes {
            let start = next.next()?;
            let (event, range) = self.events.get(start)?;
            if range.start != node.range.start || !node_matches(&node.kind, event) {
                return None;
            }
            let children = self.spans_of(&node.children, next)?;
            out.push(Span {
                node,
                start,
                end: self.end_of[start],
                children,
            });
        }
        Some(out)
    }

    fn event(&self, index: usize) -> Option<&Event<'a>> {
        self.events.get(index).map(|(event, _)| event)
    }

    /// Feeds the events `from..to` to `inline`.
    fn feed(&self, inline: &mut Inline, from: usize, to: usize) {
        for (event, _) in self.events.get(from..to).unwrap_or_default() {
            inline.feed(event);
        }
    }

    /// The rich text of the events `from..to`.
    fn inline(&self, from: usize, to: usize) -> Vec<RichText> {
        let mut inline = Inline::default();
        self.feed(&mut inline, from, to);
        inline.finish()
    }

    /// The blocks of `spans`, siblings in the block view.
    fn blocks(&self, spans: &[Span]) -> Vec<LocalBlock> {
        let mut out = Vec::new();
        for span in spans {
            match span.node.kind {
                NodeKind::ThematicBreak => out.push(self.divider(span.node)),
                _ => self.block(span, &mut out),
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

    /// Pushes what the block of `span` becomes.
    fn block(&self, span: &Span, out: &mut Vec<LocalBlock>) {
        let node = span.node;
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
            NodeKind::Paragraph => self.paragraph(span, out),
            NodeKind::Heading { level, .. } => {
                let items = self.inline(span.start + 1, span.end);
                let kind = match level {
                    1 => BlockKind::Heading1,
                    2 => BlockKind::Heading2,
                    _ => BlockKind::Heading3,
                };
                out.push(LocalBlock::with_text(kind, items).keyed());
            }
            NodeKind::BlockQuote => {
                let inner = self.blocks(&span.children);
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
            NodeKind::CodeBlock(style) => out.push(self.code(span, style)),
            NodeKind::List { kind, .. } => {
                let ordered = matches!(kind, ListKind::Ordered { .. });
                for item in &span.children {
                    if matches!(item.node.kind, NodeKind::ListItem { .. }) {
                        out.push(self.item(item, ordered));
                    }
                }
            }
            NodeKind::Table { .. } => out.push(self.table(span)),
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

    fn paragraph(&self, span: &Span, out: &mut Vec<LocalBlock>) {
        if let Some(image) = self.image_paragraph(span) {
            out.push(image);
            return;
        }
        let items = self.inline(span.start + 1, span.end);
        let source = self
            .src
            .get(span.node.range.clone())
            .unwrap_or_default()
            .trim();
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

    /// The image block of a paragraph that is only one image.
    fn image_paragraph(&self, span: &Span) -> Option<LocalBlock> {
        let pos = span.start;
        let Some(Event::Start(Tag::Image { dest_url, .. })) = self.event(pos + 1) else {
            return None;
        };
        let url = dest_url.to_string();
        let end = (pos + 2..self.events.len())
            .find(|&index| matches!(self.event(index), Some(Event::End(TagEnd::Image))))?;
        if !matches!(self.event(end + 1), Some(Event::End(TagEnd::Paragraph))) {
            return None;
        }
        let caption: String = self
            .inline(pos + 2, end)
            .iter()
            .map(|item| &*item.text)
            .collect();
        let mut block = LocalBlock::new(BlockKind::Image);
        block.url = Some(url);
        if !caption.is_empty() {
            block.caption = vec![RichText::plain(caption)];
        }
        Some(block.keyed())
    }

    fn code(&self, span: &Span, style: &CodeBlockStyle) -> LocalBlock {
        let mut body = String::new();
        for (event, _) in self
            .events
            .get(span.start + 1..span.end)
            .unwrap_or_default()
        {
            if let Event::Text(text) = event {
                body.push_str(text);
            }
        }
        if body.ends_with('\n') {
            body.pop();
        }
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

    /// A list item, with its nested blocks (other than paragraphs, which are its text) as
    /// children.
    fn item(&self, span: &Span, ordered: bool) -> LocalBlock {
        let range = span.node.range.clone();
        let mut inline = Inline::default();
        // Only a check box among the item's own events counts, as in the walker this replaced (not
        // the node's `task`): one inside a paragraph would be fed to the paragraph's inline
        // content, which ignores it.
        let mut checked = None;
        let mut children = Vec::new();
        let mut paragraphs = 0;
        // Where the item's own text ends: the start of its first nested block.
        let mut own_end = None;
        // The source of each nested block, to find text left after the first one.
        let mut child_ranges: Vec<Range<usize>> = Vec::new();
        let mut nested = span.children.iter().peekable();
        let mut index = span.start + 1;
        while index < span.end {
            if let Some(child) = nested.next_if(|child| child.start == index) {
                index = child.end + 1;
                if child.node.kind == NodeKind::Paragraph {
                    if paragraphs > 0 {
                        inline.push_text(" ");
                    }
                    paragraphs += 1;
                    self.feed(&mut inline, child.start + 1, child.end);
                    continue;
                }
                own_end.get_or_insert(child.node.range.start);
                child_ranges.push(child.node.range.clone());
                match child.node.kind {
                    NodeKind::ThematicBreak => children.push(self.divider(child.node)),
                    _ => self.block(child, &mut children),
                }
                continue;
            }
            match self.event(index) {
                Some(Event::TaskListMarker(state)) => checked = Some(*state),
                Some(event) => inline.feed(event),
                None => {}
            }
            index += 1;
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

    fn table(&self, span: &Span) -> LocalBlock {
        let mut rows: Vec<Vec<Vec<RichText>>> = Vec::new();
        for row in &span.children {
            if !matches!(
                row.node.kind,
                NodeKind::TableHead { .. } | NodeKind::TableRow { .. }
            ) {
                continue;
            }
            let mut cells = Vec::new();
            let mut index = row.start + 1;
            while index < row.end {
                if let Some(Event::Start(Tag::TableCell)) = self.event(index) {
                    let end = self.end_of[index].max(index);
                    cells.push(self.inline(index + 1, end));
                    index = end + 1;
                } else {
                    index += 1;
                }
            }
            rows.push(cells);
        }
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
}

/// Whether a start tag opens a node of the block view (the rest are inline, or table cells).
fn opens_node(tag: &Tag) -> bool {
    matches!(
        tag,
        Tag::Paragraph
            | Tag::Heading { .. }
            | Tag::BlockQuote(_)
            | Tag::CodeBlock(_)
            | Tag::HtmlBlock
            | Tag::List(_)
            | Tag::Item
            | Tag::Table(_)
            | Tag::TableHead
            | Tag::TableRow
    )
}

/// Whether `event` is the one that opens a node of `kind`.
fn node_matches(kind: &NodeKind, event: &Event) -> bool {
    let Event::Start(tag) = event else {
        return matches!((kind, event), (NodeKind::ThematicBreak, Event::Rule));
    };
    match (kind, tag) {
        (
            NodeKind::Heading { level, .. },
            Tag::Heading {
                level: tag_level, ..
            },
        ) => {
            let tag_level = match tag_level {
                HeadingLevel::H1 => 1,
                HeadingLevel::H2 => 2,
                HeadingLevel::H3 => 3,
                HeadingLevel::H4 => 4,
                HeadingLevel::H5 => 5,
                HeadingLevel::H6 => 6,
            };
            *level == tag_level
        }
        (NodeKind::Paragraph, Tag::Paragraph)
        | (NodeKind::BlockQuote, Tag::BlockQuote(_))
        | (NodeKind::CodeBlock(_), Tag::CodeBlock(_))
        | (NodeKind::HtmlBlock, Tag::HtmlBlock)
        | (NodeKind::List { .. }, Tag::List(_))
        | (NodeKind::ListItem { .. }, Tag::Item)
        | (NodeKind::Table { .. }, Tag::Table(_))
        | (NodeKind::TableHead { .. }, Tag::TableHead)
        | (NodeKind::TableRow { .. }, Tag::TableRow) => true,
        _ => false,
    }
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

/// Collects inline events into rich text.
#[derive(Default)]
pub(crate) struct Inline {
    pub(crate) items: Vec<RichText>,
    pub(crate) open: usize,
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

    pub(crate) fn feed(&mut self, event: &Event) {
        match event {
            Event::Start(tag) => {
                self.open += 1;
                match tag {
                    Tag::Strong => self.bold += 1,
                    Tag::Emphasis => self.italic += 1,
                    Tag::Strikethrough => self.strike += 1,
                    Tag::Link { dest_url, .. } | Tag::Image { dest_url, .. } => {
                        self.links.push(dest_url.to_string());
                    }
                    _ => {}
                }
            }
            Event::End(tag) => {
                self.open = self.open.saturating_sub(1);
                match tag {
                    TagEnd::Strong => self.bold = self.bold.saturating_sub(1),
                    TagEnd::Emphasis => self.italic = self.italic.saturating_sub(1),
                    TagEnd::Strikethrough => self.strike = self.strike.saturating_sub(1),
                    TagEnd::Link | TagEnd::Image => {
                        self.links.pop();
                    }
                    _ => {}
                }
            }
            Event::Text(text) | Event::Html(text) | Event::InlineHtml(text) => {
                self.push(text, false)
            }
            Event::Code(text) => self.push(text, true),
            Event::SoftBreak | Event::HardBreak => self.push(" ", false),
            Event::FootnoteReference(label) => self.push(&format!("[^{label}]"), false),
            _ => {}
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
