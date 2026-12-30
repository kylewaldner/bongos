//! The parser `parse::document` had before it read the Markdown model's block view: its own walk
//! over pulldown-cmark's events. Kept only for the differential tests, which check the block view
//! gives the same documents.

use std::ops::Range;

use pulldown_cmark::{CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd};

use crate::parse::{
    LocalBlock, ParsedDoc, dedented, indented_code_start, notion_language, tab_after_marker,
};
use crate::placeholder::{PLACEHOLDER_SCHEME, parse_placeholder};
use crate::types::{BlockKind, RichText};

/// Parses a markdown file into its title and blocks, the old way.
pub(crate) fn document(markdown: &str) -> ParsedDoc {
    let mut parser = Walker {
        src: markdown,
        events: events(markdown),
        pos: 0,
    };
    let blocks = parser.blocks();
    finish(markdown, &parser.events, blocks)
}

struct Walker<'a> {
    src: &'a str,
    events: Vec<(Event<'a>, Range<usize>)>,
    pos: usize,
}

impl<'a> Walker<'a> {
    fn event_at(&self, index: usize) -> Option<&Event<'a>> {
        self.events.get(index).map(|(event, _)| event)
    }

    /// Blocks until the end of the enclosing container (not consumed) or of the input.
    fn blocks(&mut self) -> Vec<LocalBlock> {
        let mut out = Vec::new();
        while let Some((event, range)) = self.events.get(self.pos) {
            match event {
                Event::End(_) => break,
                Event::Start(_) => self.block(&mut out),
                Event::Rule => {
                    let mut divider = LocalBlock::new(BlockKind::Divider).keyed();
                    if let Some(source) = dedented(self.src, range.clone()) {
                        divider.source = source;
                    }
                    self.pos += 1;
                    out.push(divider);
                }
                _ => self.pos += 1,
            }
        }
        out
    }

    /// Consumes the block starting at `pos` and pushes what it becomes.
    fn block(&mut self, out: &mut Vec<LocalBlock>) {
        let Some((Event::Start(tag), range)) = self.events.get(self.pos).cloned() else {
            self.pos += 1;
            return;
        };
        let first = out.len();
        // A list pushes one block per item; `item` sets each one's source.
        let one_block = !matches!(tag, Tag::List(_));
        let source_start = match &tag {
            Tag::CodeBlock(CodeBlockKind::Indented) => indented_code_start(self.src, range.start),
            _ => Some(range.start),
        };
        match tag {
            Tag::Paragraph => self.paragraph(out),
            Tag::Heading { level, .. } => {
                self.pos += 1;
                let items = self.inline_until_end();
                let kind = match level {
                    HeadingLevel::H1 => BlockKind::Heading1,
                    HeadingLevel::H2 => BlockKind::Heading2,
                    _ => BlockKind::Heading3,
                };
                out.push(LocalBlock::with_text(kind, items).keyed());
            }
            Tag::BlockQuote(_) => {
                self.pos += 1;
                let inner = self.blocks();
                self.pos += 1;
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
                    out.push(self.source_paragraph(&range));
                }
            }
            Tag::CodeBlock(kind) => {
                self.pos += 1;
                let mut body = String::new();
                while let Some(event) = self.event_at(self.pos).cloned() {
                    self.pos += 1;
                    match event {
                        Event::Text(text) => body.push_str(&text),
                        Event::End(_) => break,
                        _ => {}
                    }
                }
                if body.ends_with('\n') {
                    body.pop();
                }
                let info = match kind {
                    CodeBlockKind::Fenced(info) => info.to_string(),
                    CodeBlockKind::Indented => String::new(),
                };
                let mut block = LocalBlock::new(BlockKind::Code);
                if !body.is_empty() {
                    block.rich_text = vec![RichText::plain(body)];
                }
                block.language = Some(notion_language(&info));
                out.push(block.keyed());
            }
            Tag::List(start) => {
                self.pos += 1;
                while let Some(event) = self.event_at(self.pos) {
                    match event {
                        Event::Start(Tag::Item) => {
                            let item = self.item(start.is_some());
                            out.push(item);
                        }
                        Event::End(_) => {
                            self.pos += 1;
                            break;
                        }
                        _ => self.pos += 1,
                    }
                }
            }
            Tag::Table(_) => out.push(self.table()),
            _ => {
                self.skip_container();
                out.push(self.source_paragraph(&range));
            }
        }
        let source = source_start.and_then(|start| dedented(self.src, start..range.end));
        if let (true, Some(source)) = (one_block, source) {
            for block in &mut out[first..] {
                block.source = source.clone();
            }
        }
    }

    /// A paragraph of the source text in `range`.
    fn source_paragraph(&self, range: &Range<usize>) -> LocalBlock {
        let source = self.src.get(range.clone()).unwrap_or_default();
        let mut inline = Inline::default();
        inline.push_text(source);
        LocalBlock::with_text(BlockKind::Paragraph, inline.finish()).keyed()
    }

    /// Moves past the container whose start event is at `pos`.
    fn skip_container(&mut self) {
        let mut depth = 0usize;
        while let Some(event) = self.event_at(self.pos).cloned() {
            self.pos += 1;
            match event {
                Event::Start(_) => depth += 1,
                Event::End(_) => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        break;
                    }
                }
                _ => {}
            }
        }
    }

    fn paragraph(&mut self, out: &mut Vec<LocalBlock>) {
        let range = self.events[self.pos].1.clone();
        if let Some(image) = self.image_paragraph() {
            out.push(image);
            return;
        }
        self.pos += 1;
        let items = self.inline_until_end();
        let source = self.src.get(range).unwrap_or_default().trim();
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

    /// A paragraph that is only one image, consumed; otherwise `pos` is unchanged.
    fn image_paragraph(&mut self) -> Option<LocalBlock> {
        let Some(Event::Start(Tag::Image { dest_url, .. })) = self.event_at(self.pos + 1) else {
            return None;
        };
        let url = dest_url.to_string();
        let end = (self.pos + 2..self.events.len())
            .find(|&index| matches!(self.event_at(index), Some(Event::End(TagEnd::Image))))?;
        if !matches!(self.event_at(end + 1), Some(Event::End(TagEnd::Paragraph))) {
            return None;
        }
        let mut inline = Inline::default();
        for index in self.pos + 2..end {
            if let Some(event) = self.event_at(index) {
                inline.feed(event);
            }
        }
        let caption: String = inline.finish().iter().map(|item| &*item.text).collect();
        self.pos = end + 2;
        let mut block = LocalBlock::new(BlockKind::Image);
        block.url = Some(url);
        if !caption.is_empty() {
            block.caption = vec![RichText::plain(caption)];
        }
        Some(block.keyed())
    }

    /// Inline content up to and including the end of the enclosing container.
    fn inline_until_end(&mut self) -> Vec<RichText> {
        let mut inline = Inline::default();
        self.feed_until_end(&mut inline);
        inline.finish()
    }

    fn feed_until_end(&mut self, inline: &mut Inline) {
        while let Some(event) = self.event_at(self.pos).cloned() {
            self.pos += 1;
            if matches!(event, Event::End(_)) && inline.open == 0 {
                break;
            }
            inline.feed(&event);
        }
    }

    /// A list item at `pos`, with nested lists as children.
    fn item(&mut self, ordered: bool) -> LocalBlock {
        let range = self.events[self.pos].1.clone();
        self.pos += 1;
        let mut inline = Inline::default();
        let mut checked = None;
        let mut children = Vec::new();
        let mut paragraphs = 0;
        // Where the item's own text ends: the start of its first nested block.
        let mut own_end = None;
        // The source of each nested block, to find text left after the first one.
        let mut child_ranges: Vec<Range<usize>> = Vec::new();
        while let Some((event, event_range)) = self.events.get(self.pos).cloned() {
            if inline.open == 0 && is_item_child(&event) {
                own_end.get_or_insert(event_range.start);
                child_ranges.push(event_range.clone());
            }
            match event {
                Event::End(_) if inline.open == 0 => {
                    self.pos += 1;
                    break;
                }
                Event::TaskListMarker(state) => {
                    checked = Some(state);
                    self.pos += 1;
                }
                Event::Start(Tag::Paragraph) if inline.open == 0 => {
                    self.pos += 1;
                    if paragraphs > 0 {
                        inline.push_text(" ");
                    }
                    paragraphs += 1;
                    self.feed_until_end(&mut inline);
                }
                Event::Start(
                    Tag::List(_)
                    | Tag::CodeBlock(_)
                    | Tag::BlockQuote(_)
                    | Tag::Table(_)
                    | Tag::HtmlBlock
                    | Tag::Heading { .. },
                ) if inline.open == 0 => self.block(&mut children),
                Event::Rule => {
                    self.pos += 1;
                    let mut divider = LocalBlock::new(BlockKind::Divider).keyed();
                    if let Some(source) = dedented(self.src, event_range) {
                        divider.source = source;
                    }
                    children.push(divider);
                }
                other => {
                    self.pos += 1;
                    inline.feed(&other);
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

    fn table(&mut self) -> LocalBlock {
        self.pos += 1;
        let mut rows: Vec<Vec<Vec<RichText>>> = Vec::new();
        while let Some(event) = self.event_at(self.pos) {
            match event {
                Event::Start(Tag::TableHead | Tag::TableRow) => {
                    self.pos += 1;
                    let mut cells = Vec::new();
                    while let Some(event) = self.event_at(self.pos) {
                        match event {
                            Event::Start(Tag::TableCell) => {
                                self.pos += 1;
                                cells.push(self.inline_until_end());
                            }
                            Event::End(_) => {
                                self.pos += 1;
                                break;
                            }
                            _ => self.pos += 1,
                        }
                    }
                    rows.push(cells);
                }
                Event::End(_) => {
                    self.pos += 1;
                    break;
                }
                _ => self.pos += 1,
            }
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

/// Whether `event`, inside a list item, starts a block that becomes one of the item's children.
fn is_item_child(event: &Event) -> bool {
    matches!(
        event,
        Event::Rule
            | Event::Start(
                Tag::List(_)
                    | Tag::CodeBlock(_)
                    | Tag::BlockQuote(_)
                    | Tag::Table(_)
                    | Tag::HtmlBlock
                    | Tag::Heading { .. }
            )
    )
}

const OPTIONS: Options = Options::ENABLE_TABLES
    .union(Options::ENABLE_STRIKETHROUGH)
    .union(Options::ENABLE_TASKLISTS);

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
