//! The block structure of a text: a tree of block nodes (paragraphs, headings, quotes, lists and
//! their items, code blocks, rules, tables, HTML blocks), each with its byte range into the text.
//! Built from the same walk as the [`crate::MarkdownIndex`] (see `parse.rs`).

use std::ops::Range;

use pulldown_cmark::{CodeBlockKind, Event, HeadingLevel, Tag, TagEnd};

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
    /// The inline runs of a paragraph, a heading or a list item that holds its text directly (a
    /// tight list's item); empty for every other kind.
    pub inlines: Vec<InlineRun>,
    /// For a table head or row, the inline runs of each cell, one entry per cell, parallel to the
    /// `cells` ranges of the kind; empty for every other kind.
    pub cell_inlines: Vec<Vec<InlineRun>>,
    /// For a code block, its text as the parser reads it: the lines inside the fences, or the
    /// indented lines, without their indentation or the markers of enclosing quotes and lists,
    /// each line ended by `\n` (a `\r\n` in the text included). Empty for every other kind.
    pub code_text: String,
    /// The bytes of a task item's check box (`[ ]` or `[x]`), on the block that holds it as inline
    /// content: the list item itself when it holds its text directly (a tight list's item, or an
    /// item whose first line is only the check box), else the item's first paragraph. `None` for
    /// every other node.
    pub task_marker: Option<Range<usize>>,
}

/// An inline run of a block (text, emphasis, code, link and so on). Every run carries `range`,
/// the source bytes of the whole run, markers included.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InlineRun {
    /// Plain text with escapes and entities resolved. Adjacent text is one run.
    Text {
        range: Range<usize>,
        text: String,
    },
    /// A code span; `text` is its content.
    Code {
        range: Range<usize>,
        text: String,
    },
    Strong {
        range: Range<usize>,
        children: Vec<InlineRun>,
    },
    Emphasis {
        range: Range<usize>,
        children: Vec<InlineRun>,
    },
    Strikethrough {
        range: Range<usize>,
        children: Vec<InlineRun>,
    },
    /// A link; `title` is empty when there is none.
    Link {
        range: Range<usize>,
        dest: String,
        title: String,
        children: Vec<InlineRun>,
    },
    /// An image; `children` are the runs of its alt text.
    Image {
        range: Range<usize>,
        dest: String,
        title: String,
        children: Vec<InlineRun>,
    },
    SoftBreak {
        range: Range<usize>,
    },
    HardBreak {
        range: Range<usize>,
    },
    /// Inline HTML, as written.
    Html {
        range: Range<usize>,
        html: String,
    },
}

impl InlineRun {
    /// The source bytes of the whole run.
    pub fn range(&self) -> Range<usize> {
        match self {
            Self::Text { range, .. }
            | Self::Code { range, .. }
            | Self::Strong { range, .. }
            | Self::Emphasis { range, .. }
            | Self::Strikethrough { range, .. }
            | Self::Link { range, .. }
            | Self::Image { range, .. }
            | Self::SoftBreak { range }
            | Self::HardBreak { range }
            | Self::Html { range, .. } => range.clone(),
        }
    }

    /// The runs inside this one; empty for a run that has none.
    pub fn children(&self) -> &[InlineRun] {
        match self {
            Self::Strong { children, .. }
            | Self::Emphasis { children, .. }
            | Self::Strikethrough { children, .. }
            | Self::Link { children, .. }
            | Self::Image { children, .. } => children,
            _ => &[],
        }
    }
}

/// Appends `run` to `runs`, joining it to a text run before it when both are text.
fn push_run(runs: &mut Vec<InlineRun>, run: InlineRun) {
    if let (
        InlineRun::Text {
            range: next_range,
            text: next,
        },
        Some(InlineRun::Text { range, text }),
    ) = (&run, runs.last_mut())
    {
        range.end = next_range.end;
        text.push_str(next);
        return;
    }
    runs.push(run);
}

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

/// An open inline tag and the runs inside it so far.
struct InlineFrame {
    range: Range<usize>,
    tag: InlineTag,
    children: Vec<InlineRun>,
}

enum InlineTag {
    Strong,
    Emphasis,
    Strikethrough,
    Link { dest: String, title: String },
    Image { dest: String, title: String },
}

/// Builds a [`Structure`] from the walk's events. Every start tag pushes one frame, `None` for
/// an inline tag, so each end tag pops its own.
pub(crate) struct Builder<'a> {
    text: &'a str,
    blocks: Vec<Node>,
    stack: Vec<Option<Node>>,
    /// The open inline tags, innermost last.
    inline_stack: Vec<InlineFrame>,
    /// The runs of the table cell being read, `None` outside a cell.
    cell: Option<Vec<InlineRun>>,
}

impl Sink for Builder<'_> {
    fn event(&mut self, event: &Event<'_>, range: Range<usize>) {
        match event {
            Event::Start(tag) => {
                let node = self.open(tag, range);
                self.stack.push(node);
            }
            Event::End(end) => {
                match end {
                    TagEnd::Strong
                    | TagEnd::Emphasis
                    | TagEnd::Strikethrough
                    | TagEnd::Link
                    | TagEnd::Image => self.close_inline(),
                    _ => {}
                }
                if let Some(Some(node)) = self.stack.pop() {
                    self.attach(close(node));
                }
                if matches!(end, TagEnd::TableCell) {
                    self.close_cell();
                }
            }
            Event::Text(text) if self.in_raw_block() => {
                if let Some(Node {
                    kind: NodeKind::CodeBlock(_),
                    code_text,
                    ..
                }) = self.stack.iter_mut().rev().flatten().next()
                {
                    code_text.push_str(text);
                }
            }
            Event::Text(text) => {
                self.run(InlineRun::Text {
                    range,
                    text: text.to_string(),
                });
            }
            Event::Code(text) => {
                self.run(InlineRun::Code {
                    range,
                    text: text.to_string(),
                });
            }
            Event::InlineHtml(html) => {
                self.run(InlineRun::Html {
                    range,
                    html: html.to_string(),
                });
            }
            Event::Html(html) if !self.in_raw_block() => {
                self.run(InlineRun::Html {
                    range,
                    html: html.to_string(),
                });
            }
            Event::SoftBreak => self.run(InlineRun::SoftBreak { range }),
            Event::HardBreak => self.run(InlineRun::HardBreak { range }),
            Event::Rule => {
                let node = self.node(NodeKind::ThematicBreak, range);
                self.attach(node);
            }
            Event::TaskListMarker(checked) => {
                let mut open = self.stack.iter_mut().rev().flatten();
                if let Some(holder) = open.next() {
                    holder.task_marker = Some(range);
                    let item = if matches!(holder.kind, NodeKind::ListItem { .. }) {
                        Some(holder)
                    } else {
                        open.find(|node| matches!(node.kind, NodeKind::ListItem { .. }))
                    };
                    if let Some(Node {
                        kind: NodeKind::ListItem { task },
                        ..
                    }) = item
                    {
                        *task = Some(*checked);
                    }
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
            inline_stack: Vec::new(),
            cell: None,
        }
    }

    /// Whether the innermost open block holds raw text (code or HTML), not inline runs.
    fn in_raw_block(&self) -> bool {
        matches!(
            self.stack
                .iter()
                .rev()
                .flatten()
                .next()
                .map(|node| &node.kind),
            Some(NodeKind::CodeBlock(_) | NodeKind::HtmlBlock)
        )
    }

    /// Hands a finished run to the innermost open inline tag, else the open table cell, else the
    /// innermost open block when that holds inline content.
    fn run(&mut self, run: InlineRun) {
        if let Some(frame) = self.inline_stack.last_mut() {
            push_run(&mut frame.children, run);
        } else if let Some(cell) = &mut self.cell {
            push_run(cell, run);
        } else if let Some(node) = self.stack.iter_mut().rev().flatten().next()
            && matches!(
                node.kind,
                NodeKind::Paragraph | NodeKind::Heading { .. } | NodeKind::ListItem { .. }
            )
        {
            push_run(&mut node.inlines, run);
        }
    }

    fn close_inline(&mut self) {
        let Some(InlineFrame {
            range,
            tag,
            children,
        }) = self.inline_stack.pop()
        else {
            return;
        };
        let run = match tag {
            InlineTag::Strong => InlineRun::Strong { range, children },
            InlineTag::Emphasis => InlineRun::Emphasis { range, children },
            InlineTag::Strikethrough => InlineRun::Strikethrough { range, children },
            InlineTag::Link { dest, title } => InlineRun::Link {
                range,
                dest,
                title,
                children,
            },
            InlineTag::Image { dest, title } => InlineRun::Image {
                range,
                dest,
                title,
                children,
            },
        };
        self.run(run);
    }

    /// Stores the finished cell's runs on the open table head or row.
    fn close_cell(&mut self) {
        let runs = self.cell.take().unwrap_or_default();
        if let Some(Some(Node {
            kind: NodeKind::TableHead { .. } | NodeKind::TableRow { .. },
            cell_inlines,
            ..
        })) = self.stack.last_mut()
        {
            cell_inlines.push(runs);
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
            cell_inlines: Vec::new(),
            code_text: String::new(),
            task_marker: None,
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
                self.cell = Some(Vec::new());
                return None;
            }
            Tag::Strong => return self.open_inline(range, InlineTag::Strong),
            Tag::Emphasis => return self.open_inline(range, InlineTag::Emphasis),
            Tag::Strikethrough => return self.open_inline(range, InlineTag::Strikethrough),
            Tag::Link {
                dest_url, title, ..
            } => {
                let tag = InlineTag::Link {
                    dest: dest_url.to_string(),
                    title: title.to_string(),
                };
                return self.open_inline(range, tag);
            }
            Tag::Image {
                dest_url, title, ..
            } => {
                let tag = InlineTag::Image {
                    dest: dest_url.to_string(),
                    title: title.to_string(),
                };
                return self.open_inline(range, tag);
            }
            // Inline tags, and blocks of extensions `OPTIONS` leaves off (footnotes, definition
            // lists, metadata), which the parser never emits.
            _ => return None,
        };
        Some(self.node(kind, range))
    }

    fn open_inline(&mut self, range: Range<usize>, tag: InlineTag) -> Option<Node> {
        self.inline_stack.push(InlineFrame {
            range,
            tag,
            children: Vec::new(),
        });
        None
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
