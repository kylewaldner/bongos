//! The block structure of a text: a tree of block nodes (paragraphs, headings, quotes, lists and
//! their items, code blocks, rules, tables, HTML blocks), each with its byte range into the text.
//! Built from the same walk as the [`crate::MarkdownIndex`] (see `parse.rs`).

use std::ops::Range;

use pulldown_cmark::{CodeBlockKind, Event, HeadingLevel, Tag};

use crate::parse::Sink;

/// The blocks of a text, outermost first, in text order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Structure {
    blocks: Vec<Node>,
}

impl Structure {
    /// The top-level blocks, in text order.
    pub fn blocks(&self) -> &[Node] {
        &self.blocks
    }

    /// Every node, depth first, each parent before its children.
    pub fn nodes(&self) -> impl Iterator<Item = &Node> {
        let mut stack: Vec<&Node> = self.blocks.iter().rev().collect();
        std::iter::from_fn(move || {
            let node = stack.pop()?;
            stack.extend(node.children.iter().rev());
            Some(node)
        })
    }
}

/// One block of the text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Node {
    pub kind: NodeKind,
    /// The block's bytes, without the line ending(s) after it.
    pub range: Range<usize>,
    /// The blocks inside this one, in text order.
    pub children: Vec<Node>,
    /// How many lists enclose this node, the node itself not counted: a top-level list has 0, its
    /// items 1, a list inside one of those items 1 and its items 2.
    pub list_depth: usize,
    /// The marker of a list item (`-`, `*`, `+`, `1.`, `2)`); `None` for every other kind.
    pub marker: Option<Marker>,
    /// For a list item, the column at which its content starts, counted in bytes from the start of
    /// the marker's line (a tab counts as one byte): after the marker and its 1 to 4 spaces, or
    /// one past the marker when the item starts blank or with 5 or more spaces (indented code).
    /// `None` for every other kind.
    pub content_column: Option<usize>,
    /// The inline runs of a block that holds inline content. Not filled in yet: a later step
    /// builds them, so this is always empty.
    pub inlines: Vec<InlineRun>,
}

/// An inline run of a block (text, emphasis, code, link and so on). Reserved for a later step;
/// no value of it exists yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InlineRun {}

/// A list item's marker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Marker {
    /// The marker's bytes in the text, its trailing spaces excluded.
    pub range: Range<usize>,
}

impl Marker {
    /// The marker text, for instance `-` or `1.`.
    pub fn text<'a>(&self, text: &'a str) -> &'a str {
        text.get(self.range.clone()).unwrap_or("")
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NodeKind {
    Paragraph,
    /// Level 1 to 6; `setext` for an underlined heading (`===` or `---`), else ATX (`#`).
    Heading {
        level: u8,
        setext: bool,
    },
    BlockQuote,
    List {
        kind: ListKind,
        /// A tight list's items hold no paragraph blocks; a loose one's (blank lines between or
        /// inside items) do.
        tight: bool,
    },
    ListItem {
        /// `Some(checked)` for a task item (`[ ]` or `[x]`).
        task: Option<bool>,
    },
    CodeBlock(CodeBlockStyle),
    ThematicBreak,
    Table {
        /// One per column.
        alignments: Vec<Alignment>,
    },
    /// The header row of a table.
    TableHead {
        cells: Vec<Range<usize>>,
    },
    /// A body row of a table (the delimiter row is not one).
    TableRow {
        cells: Vec<Range<usize>>,
    },
    HtmlBlock,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListKind {
    Bullet,
    /// The number of the first item.
    Ordered {
        start: u64,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CodeBlockStyle {
    /// Between fences of backticks or tildes; `info` is the info string after the opening fence
    /// (`rust` in "```rust"), empty when there is none.
    Fenced { info: String },
    /// Indented by four spaces.
    Indented,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Alignment {
    None,
    Left,
    Center,
    Right,
}

/// Builds a [`Structure`] from the walk's events. Every start tag pushes one frame, `None` for
/// an inline tag, so each end tag pops its own.
pub(crate) struct Builder<'a> {
    text: &'a str,
    blocks: Vec<Node>,
    stack: Vec<Option<Node>>,
}

impl Sink for Builder<'_> {
    fn event(&mut self, event: &Event<'_>, range: Range<usize>) {
        match event {
            Event::Start(tag) => {
                let node = self.open(tag, range);
                self.stack.push(node);
            }
            Event::End(_) => {
                if let Some(Some(node)) = self.stack.pop() {
                    self.attach(close(node));
                }
            }
            Event::Rule => {
                let node = self.node(NodeKind::ThematicBreak, range);
                self.attach(node);
            }
            Event::TaskListMarker(checked) => {
                if let Some(NodeKind::ListItem { task }) = self
                    .stack
                    .iter_mut()
                    .rev()
                    .flatten()
                    .map(|node| &mut node.kind)
                    .find(|kind| matches!(kind, NodeKind::ListItem { .. }))
                {
                    *task = Some(*checked);
                }
            }
            _ => {}
        }
    }
}

impl<'a> Builder<'a> {
    pub(crate) fn new(text: &'a str) -> Self {
        Self {
            text,
            blocks: Vec::new(),
            stack: Vec::new(),
        }
    }

    pub(crate) fn finish(mut self) -> Structure {
        // Close anything the parser left open, innermost first.
        while let Some(frame) = self.stack.pop() {
            if let Some(node) = frame {
                self.attach(close(node));
            }
        }
        Structure {
            blocks: self.blocks,
        }
    }

    fn byte(&self, offset: usize) -> Option<u8> {
        self.text.as_bytes().get(offset).copied()
    }

    fn trim_end(&self, range: Range<usize>) -> Range<usize> {
        let mut end = range.end.min(self.text.len());
        while end > range.start && matches!(self.byte(end - 1), Some(b'\n' | b'\r')) {
            end -= 1;
        }
        range.start.min(end)..end
    }

    fn list_depth(&self) -> usize {
        self.stack
            .iter()
            .flatten()
            .filter(|node| matches!(node.kind, NodeKind::List { .. }))
            .count()
    }

    fn node(&self, kind: NodeKind, range: Range<usize>) -> Node {
        Node {
            kind,
            range: self.trim_end(range),
            children: Vec::new(),
            list_depth: self.list_depth(),
            marker: None,
            content_column: None,
            inlines: Vec::new(),
        }
    }

    /// Adds `node` to the innermost open block, or to the top level.
    fn attach(&mut self, node: Node) {
        match self.stack.iter_mut().rev().flatten().next() {
            Some(parent) => parent.children.push(node),
            None => self.blocks.push(node),
        }
    }

    fn open(&mut self, tag: &Tag<'_>, range: Range<usize>) -> Option<Node> {
        let kind = match tag {
            Tag::Paragraph => NodeKind::Paragraph,
            Tag::Heading { level, .. } => {
                let range = self.trim_end(range.clone());
                let mut p = range.start;
                while p < range.end && self.byte(p) == Some(b' ') {
                    p += 1;
                }
                NodeKind::Heading {
                    level: heading_level(*level),
                    setext: self.byte(p) != Some(b'#'),
                }
            }
            Tag::BlockQuote(_) => NodeKind::BlockQuote,
            Tag::CodeBlock(CodeBlockKind::Fenced(info)) => {
                NodeKind::CodeBlock(CodeBlockStyle::Fenced {
                    info: info.to_string(),
                })
            }
            Tag::CodeBlock(CodeBlockKind::Indented) => {
                NodeKind::CodeBlock(CodeBlockStyle::Indented)
            }
            Tag::HtmlBlock => NodeKind::HtmlBlock,
            Tag::List(start) => NodeKind::List {
                kind: match start {
                    Some(start) => ListKind::Ordered { start: *start },
                    None => ListKind::Bullet,
                },
                tight: true,
            },
            Tag::Item => {
                let mut node = self.node(NodeKind::ListItem { task: None }, range);
                self.item_marker(&mut node);
                return Some(node);
            }
            Tag::Table(alignments) => NodeKind::Table {
                alignments: alignments
                    .iter()
                    .map(|alignment| match alignment {
                        pulldown_cmark::Alignment::None => Alignment::None,
                        pulldown_cmark::Alignment::Left => Alignment::Left,
                        pulldown_cmark::Alignment::Center => Alignment::Center,
                        pulldown_cmark::Alignment::Right => Alignment::Right,
                    })
                    .collect(),
            },
            Tag::TableHead => NodeKind::TableHead { cells: Vec::new() },
            Tag::TableRow => NodeKind::TableRow { cells: Vec::new() },
            Tag::TableCell => {
                let cell = self.cell(range);
                if let Some(Some(Node {
                    kind: NodeKind::TableHead { cells } | NodeKind::TableRow { cells },
                    ..
                })) = self.stack.last_mut()
                {
                    cells.push(cell);
                }
                return None;
            }
            // Inline tags, and blocks of extensions `OPTIONS` leaves off (footnotes, definition
            // lists, metadata), which the parser never emits.
            _ => return None,
        };
        Some(self.node(kind, range))
    }

    /// Sets the marker and content column of a list item whose range starts at its marker.
    fn item_marker(&self, node: &mut Node) {
        let end = node.range.end;
        let mut p = node.range.start;
        while p < end && matches!(self.byte(p), Some(b' ' | b'\t')) {
            p += 1;
        }
        let len = match self.byte(p) {
            Some(b'-' | b'*' | b'+') => 1,
            Some(b'0'..=b'9') => {
                let mut n = 0;
                while matches!(self.byte(p + n), Some(b'0'..=b'9')) {
                    n += 1;
                }
                if matches!(self.byte(p + n), Some(b'.' | b')')) {
                    n + 1
                } else {
                    return;
                }
            }
            _ => return,
        };
        let marker = p..p + len;
        let line_start = self.text[..p].rfind('\n').map_or(0, |i| i + 1);
        let mut q = marker.end;
        while matches!(self.byte(q), Some(b' ' | b'\t')) {
            q += 1;
        }
        let spaces = q - marker.end;
        let blank = matches!(self.byte(q), None | Some(b'\n' | b'\r'));
        let content = if blank || spaces > 4 {
            marker.end + 1
        } else {
            q
        };
        node.content_column = Some(content - line_start);
        node.marker = Some(Marker { range: marker });
    }

    /// A cell's content: its range without the spaces and unescaped pipes around it.
    fn cell(&self, range: Range<usize>) -> Range<usize> {
        let is_space = |b: Option<u8>| matches!(b, Some(b' ' | b'\t' | b'\r' | b'\n'));
        let mut start = range.start;
        let mut end = range.end.min(self.text.len());
        while start < end && is_space(self.byte(start)) {
            start += 1;
        }
        if start < end && self.byte(start) == Some(b'|') {
            start += 1;
        }
        while start < end && is_space(self.byte(start)) {
            start += 1;
        }
        while end > start && is_space(self.byte(end - 1)) {
            end -= 1;
        }
        if end > start
            && self.byte(end - 1) == Some(b'|')
            && self.byte(end.wrapping_sub(2)) != Some(b'\\')
        {
            end -= 1;
        }
        while end > start && is_space(self.byte(end - 1)) {
            end -= 1;
        }
        start..end
    }
}

/// Settles what only the children tell: a list is loose when an item holds a paragraph.
fn close(mut node: Node) -> Node {
    if let NodeKind::List { tight, .. } = &mut node.kind {
        *tight = !node.children.iter().any(|item| {
            item.children
                .iter()
                .any(|child| child.kind == NodeKind::Paragraph)
        });
    }
    node
}

fn heading_level(level: HeadingLevel) -> u8 {
    match level {
        HeadingLevel::H1 => 1,
        HeadingLevel::H2 => 2,
        HeadingLevel::H3 => 3,
        HeadingLevel::H4 => 4,
        HeadingLevel::H5 => 5,
        HeadingLevel::H6 => 6,
    }
}
