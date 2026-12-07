//! Markdown files (CommonMark with GitHub's extensions), as JetBrains IDEs support them: the
//! colours of the editor (code blocks in their own language), the outline (headings and their
//! GitHub anchors), the model the preview draws, the editing helpers (bold, italic, lists,
//! tables, headings, links), links resolved to files, anchors and web pages, the checks of
//! broken links and the export to HTML.

use super::syntax::{Language, Syntax, Token};
use pulldown_cmark::{Alignment, BlockQuoteKind, CodeBlockKind, Event, HeadingLevel, LinkType, Options, Parser, Tag, TagEnd};
use ropey::Rope;
use std::collections::HashMap;
use std::ops::Range;
use std::path::{Path, PathBuf};

/// Markdown files by extension.
pub fn is_markdown(path: &Path) -> bool {
    matches!(path.extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase).as_deref(), Some("md" | "markdown" | "mdown" | "mkd" | "mkdn" | "mdx"))
}

/// The syntax of GitHub: tables, task lists, strikethrough, footnotes, alerts (`> [!NOTE]`),
/// math, heading ids (`# Title {#id}`) and YAML front matter.
pub fn options() -> Options {
    Options::ENABLE_TABLES
        | Options::ENABLE_FOOTNOTES
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_HEADING_ATTRIBUTES
        | Options::ENABLE_YAML_STYLE_METADATA_BLOCKS
        | Options::ENABLE_GFM
        | Options::ENABLE_MATH
}

/// Byte offsets of the start of each line.
fn line_starts(text: &str) -> Vec<usize> {
    std::iter::once(0).chain(text.match_indices('\n').map(|(i, _)| i + 1)).collect()
}

fn line_of(starts: &[usize], byte: usize) -> usize {
    starts.partition_point(|&s| s <= byte).saturating_sub(1)
}

/// The language of a code block from its info string (```csharp, ```ts title="x"…).
pub fn fence_language(info: &str) -> Option<Language> {
    let name = info.split(|c: char| c.is_whitespace() || c == ',' || c == '{').next().unwrap_or("").trim_start_matches('.');
    super::docs::fence_language(name)
}

// ------------------------------------------------------------------------ colours

/// Highlight spans of `text` that intersect `window` (bytes), sorted and apart. Code blocks
/// in the window are coloured in their own language, the front matter as YAML.
pub fn tokens(text: &str, window: Range<usize>) -> Vec<(Range<usize>, Token)> {
    let window = window.start.min(text.len())..window.end.min(text.len());
    if window.is_empty() {
        return vec![];
    }
    // Painted in order, later spans over earlier ones: blocks, then what they contain.
    let mut spans: Vec<(Range<usize>, Token)> = Vec::new();
    let bytes = text.as_bytes();
    let events: Vec<(Event, Range<usize>)> = Parser::new_ext(text, options()).into_offset_iter().collect();
    let mut code: Option<(Option<Language>, Vec<(String, Range<usize>)>)> = None;
    let mut front: Option<Vec<(String, Range<usize>)>> = None;
    for (event, range) in &events {
        let range = range.clone();
        match event {
            Event::Start(tag) => match tag {
                Tag::Heading { .. } => {
                    spans.push((range.clone(), Token::Keyword));
                    // The `#` of an ATX heading and the underline of a setext one.
                    let hashes = text[range.clone()].bytes().take_while(|b| *b == b'#').count();
                    if hashes > 0 {
                        spans.push((range.start..range.start + hashes, Token::Punctuation));
                    } else if let Some(newline) = text[range.clone()].trim_end().rfind('\n') {
                        spans.push((range.start + newline + 1..range.end, Token::Punctuation));
                    }
                }
                Tag::BlockQuote(_) => {
                    spans.push((range.clone(), Token::Comment));
                }
                Tag::CodeBlock(kind) => {
                    let language = match kind {
                        CodeBlockKind::Fenced(info) => fence_language(info),
                        CodeBlockKind::Indented => None,
                    };
                    spans.push((range.clone(), Token::String));
                    if let CodeBlockKind::Fenced(info) = kind {
                        // The fences, and the language named after the opening one.
                        let first_end = text[range.clone()].find('\n').map(|i| range.start + i).unwrap_or(range.end);
                        spans.push((range.start..first_end, Token::Comment));
                        if !info.is_empty() {
                            if let Some(at) = text[range.start..first_end].find(info.as_ref()) {
                                spans.push((range.start + at..range.start + at + info.len(), Token::Attribute));
                            }
                        }
                        let block = text[range.clone()].trim_end_matches('\n');
                        if let Some(last) = block.rfind('\n') {
                            let closing = block[last + 1..].trim();
                            if closing.starts_with("```") || closing.starts_with("~~~") {
                                spans.push((range.start + last + 1..range.start + block.len(), Token::Comment));
                            }
                        }
                    }
                    code = Some((language, Vec::new()));
                }
                Tag::HtmlBlock => spans.push((range.clone(), Token::Tag)),
                Tag::List(_) | Tag::Paragraph | Tag::TableHead | Tag::TableRow | Tag::TableCell => {}
                Tag::Item => {
                    // The bullet or number of the item.
                    let item = &text[range.clone()];
                    let marker = item.find(|c: char| c.is_whitespace()).unwrap_or(item.len());
                    spans.push((range.start..range.start + marker, Token::Constant));
                }
                Tag::Table(_) => {
                    // The pipes and the delimiter row.
                    let mut line_start = range.start;
                    for (index, line) in text[range.clone()].split_inclusive('\n').enumerate() {
                        let trimmed = line.trim();
                        if index == 1 && trimmed.chars().all(|c| matches!(c, '|' | '-' | ':' | ' ' | '\t')) {
                            spans.push((line_start..line_start + line.trim_end().len(), Token::Punctuation));
                        } else {
                            for (at, _) in line.match_indices('|') {
                                if at == 0 || line.as_bytes()[at - 1] != b'\\' {
                                    spans.push((line_start + at..line_start + at + 1, Token::Punctuation));
                                }
                            }
                        }
                        line_start += line.len();
                    }
                }
                Tag::Emphasis | Tag::Strong | Tag::Strikethrough | Tag::Superscript | Tag::Subscript => {
                    let token = match tag {
                        Tag::Emphasis => Token::Parameter,
                        Tag::Strong => Token::Type,
                        _ => Token::Comment,
                    };
                    spans.push((range.clone(), token));
                    // The delimiters, dimmed.
                    let delimiter = bytes[range.start];
                    if matches!(delimiter, b'*' | b'_' | b'~' | b'^') {
                        let width = text[range.clone()].bytes().take_while(|b| *b == delimiter).count().min(3);
                        let closing = text[range.clone()].bytes().rev().take_while(|b| *b == delimiter).count().min(width);
                        spans.push((range.start..range.start + width, Token::Punctuation));
                        if closing > 0 && range.end - closing > range.start + width {
                            spans.push((range.end - closing..range.end, Token::Punctuation));
                        }
                    }
                }
                Tag::Link { link_type, .. } | Tag::Image { link_type, .. } => {
                    let source = &text[range.clone()];
                    if matches!(link_type, LinkType::Autolink | LinkType::Email) {
                        spans.push((range.clone(), Token::Attribute));
                    } else {
                        spans.push((range.clone(), Token::Function));
                        // `[text](destination)`: the destination as a URL.
                        if let Some(open) = source.rfind("](") {
                            spans.push((range.start + open + 1..range.end, Token::Attribute));
                        } else if let Some(open) = source.rfind("][") {
                            spans.push((range.start + open + 1..range.end, Token::Attribute));
                        }
                    }
                }
                Tag::FootnoteDefinition(_) => {
                    if let Some(close) = text[range.clone()].find("]:") {
                        spans.push((range.start..range.start + close + 2, Token::Attribute));
                    }
                }
                Tag::MetadataBlock(_) => {
                    spans.push((range.clone(), Token::Comment));
                    front = Some(Vec::new());
                }
                _ => {}
            },
            Event::End(TagEnd::CodeBlock) => {
                if let Some((Some(language), pieces)) = code.take() {
                    embed(language, &pieces, &window, &mut spans);
                }
            }
            Event::End(TagEnd::MetadataBlock(_)) => {
                if let Some(pieces) = front.take() {
                    embed(Language::Yaml, &pieces, &window, &mut spans);
                }
            }
            Event::Text(content) if code.is_some() => {
                if let Some((_, pieces)) = &mut code {
                    pieces.push((content.to_string(), range));
                }
            }
            Event::Text(content) if front.is_some() => {
                if let Some(pieces) = &mut front {
                    pieces.push((content.to_string(), range));
                }
            }
            Event::Code(_) => spans.push((range, Token::String)),
            Event::InlineMath(_) | Event::DisplayMath(_) => spans.push((range, Token::Number)),
            Event::InlineHtml(_) | Event::Html(_) => spans.push((range, Token::Tag)),
            Event::FootnoteReference(_) => spans.push((range, Token::Attribute)),
            Event::TaskListMarker(_) => spans.push((range, Token::Constant)),
            Event::Rule => spans.push((range, Token::Punctuation)),
            _ => {}
        }
    }
    paint(spans, window)
}

/// Colours a code block (or the front matter) in its language: the pieces are its lines as
/// the parser gave them (without the `>` or indentation of a quote or list around it).
fn embed(language: Language, pieces: &[(String, Range<usize>)], window: &Range<usize>, spans: &mut Vec<(Range<usize>, Token)>) {
    let Some(first) = pieces.first() else { return };
    let last = pieces.last().map(|p| p.1.end).unwrap_or(first.1.end);
    if last <= window.start || first.1.start >= window.end || language == Language::Markdown {
        return;
    }
    let Some(mut syntax) = Syntax::new(language) else { return };
    // The code, and where each of its pieces sits in the document.
    let mut code = String::new();
    let mut map: Vec<(usize, Range<usize>)> = Vec::new();
    for (content, range) in pieces {
        map.push((code.len(), range.clone()));
        code.push_str(content);
    }
    let rope = Rope::from_str(&code);
    syntax.reparse(&rope);
    for (range, token) in syntax.highlights(&rope, 0..code.len()) {
        for (start, piece) in &map {
            let piece_len = piece.end - piece.start;
            let (from, to) = (range.start.max(*start), range.end.min(start + piece_len));
            if from < to {
                spans.push((piece.start + from - start..piece.start + to - start, token));
            }
        }
    }
}

/// Later spans over earlier ones, cut to the window.
fn paint(spans: Vec<(Range<usize>, Token)>, window: Range<usize>) -> Vec<(Range<usize>, Token)> {
    let mut cells: Vec<Option<Token>> = vec![None; window.end - window.start];
    for (range, token) in spans {
        let (start, end) = (range.start.max(window.start), range.end.min(window.end));
        if start < end {
            cells[start - window.start..end - window.start].fill(Some(token));
        }
    }
    let mut result = Vec::new();
    let mut run = 0;
    for index in 1..=cells.len() {
        if index == cells.len() || cells[index] != cells[run] {
            if let Some(token) = cells[run] {
                result.push((window.start + run..window.start + index, token));
            }
            run = index;
        }
    }
    result
}

/// The prose of the document (for the spelling check): its text outside code, HTML, the
/// front matter and links' destinations.
pub fn prose_ranges(text: &str) -> Vec<Range<usize>> {
    let mut ranges: Vec<Range<usize>> = Vec::new();
    let mut skip = 0usize;
    for (event, range) in Parser::new_ext(text, options()).into_offset_iter() {
        match event {
            Event::Start(Tag::CodeBlock(_) | Tag::MetadataBlock(_) | Tag::HtmlBlock) => skip += 1,
            Event::End(TagEnd::CodeBlock | TagEnd::MetadataBlock(_) | TagEnd::HtmlBlock) => skip = skip.saturating_sub(1),
            Event::Text(_) if skip == 0 && text.get(range.clone()).is_some() => match ranges.last_mut() {
                Some(last) if last.end == range.start => last.end = range.end,
                _ => ranges.push(range),
            },
            _ => {}
        }
    }
    ranges
}

// ------------------------------------------------------------------------ outline

#[derive(Debug, Clone, PartialEq)]
pub struct Heading {
    /// 1 to 6.
    pub level: u8,
    pub text: String,
    /// 0-based line.
    pub line: usize,
    /// The anchor GitHub gives it (`## Getting started` → `getting-started`), or its `{#id}`.
    pub anchor: String,
}

/// GitHub's anchors: lower case, punctuation removed, spaces as dashes; a repeated one gets
/// `-1`, `-2`…
#[derive(Default)]
pub struct Anchors {
    seen: HashMap<String, usize>,
}

impl Anchors {
    pub fn slug(&mut self, text: &str) -> String {
        let base: String = text
            .trim()
            .to_lowercase()
            .chars()
            .filter(|c| c.is_alphanumeric() || *c == '-' || *c == '_' || *c == ' ')
            .map(|c| if c == ' ' { '-' } else { c })
            .collect();
        let count = self.seen.entry(base.clone()).or_insert(0);
        let slug = if *count == 0 { base.clone() } else { format!("{base}-{count}") };
        *count += 1;
        slug
    }
}

/// The headings of the document, in order.
pub fn headings(text: &str) -> Vec<Heading> {
    let starts = line_starts(text);
    let mut anchors = Anchors::default();
    let mut result = Vec::new();
    let mut current: Option<(u8, Option<String>, usize, String)> = None;
    for (event, range) in Parser::new_ext(text, options()).into_offset_iter() {
        match event {
            Event::Start(Tag::Heading { level, id, .. }) => current = Some((level as u8, id.map(|i| i.to_string()), line_of(&starts, range.start), String::new())),
            Event::End(TagEnd::Heading(_)) => {
                if let Some((level, id, line, title)) = current.take() {
                    let title = title.trim().to_string();
                    let anchor = match id {
                        Some(id) => id,
                        None => anchors.slug(&title),
                    };
                    result.push(Heading { level, text: title, line, anchor });
                }
            }
            Event::Text(t) | Event::Code(t) | Event::InlineMath(t) => {
                if let Some((_, _, _, title)) = &mut current {
                    title.push_str(&t);
                }
            }
            Event::SoftBreak | Event::HardBreak => {
                if let Some((_, _, _, title)) = &mut current {
                    title.push(' ');
                }
            }
            _ => {}
        }
    }
    result
}

// ------------------------------------------------------------------------ preview model

/// Inline styles of a run of text.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Style {
    pub bold: bool,
    pub italic: bool,
    pub strike: bool,
    pub code: bool,
    pub math: bool,
    pub superscript: bool,
    pub subscript: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Span {
    pub text: String,
    pub style: Style,
    pub link: Option<String>,
    /// An image: its source (and the text is its description).
    pub image: Option<String>,
}

pub type Inline = Vec<Span>;

pub fn plain(inline: &[Span]) -> String {
    inline.iter().map(|s| s.text.as_str()).collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Align {
    None,
    Left,
    Center,
    Right,
}

/// GitHub's alerts: `> [!NOTE]`…
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Alert {
    Note,
    Tip,
    Important,
    Warning,
    Caution,
}

impl Alert {
    pub fn title(self) -> &'static str {
        match self {
            Alert::Note => "Note",
            Alert::Tip => "Tip",
            Alert::Important => "Important",
            Alert::Warning => "Warning",
            Alert::Caution => "Caution",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Task {
    pub checked: bool,
    /// Byte offset of the character between the brackets of `[ ]` / `[x]`.
    pub offset: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    pub task: Option<Task>,
    pub blocks: Vec<Block>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum BlockKind {
    Heading { level: u8, content: Inline, anchor: String },
    Paragraph(Inline),
    /// Code with the language of its fence (its info string).
    Code { info: String, language: Option<Language>, text: String },
    Quote { alert: Option<Alert>, blocks: Vec<Block> },
    List { start: Option<u64>, items: Vec<Item> },
    Table { alignments: Vec<Align>, head: Vec<Inline>, rows: Vec<Vec<Inline>> },
    Rule,
    /// An HTML block, drawn as what it shows: text, links and images (`<p align="center">`
    /// centres it, `<h1>`… make it a title).
    Html { content: Inline, centered: bool, heading: Option<u8> },
    Math(String),
    /// The YAML front matter.
    FrontMatter(String),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Block {
    pub kind: BlockKind,
    /// 0-based first line in the source (the preview scrolls with the editor by it).
    pub line: usize,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Document {
    pub blocks: Vec<Block>,
    /// Footnotes, numbered in the order of their first reference (GitHub draws them at the end).
    pub footnotes: Vec<(String, Vec<Block>)>,
}

/// The document the preview draws.
pub fn parse(text: &str) -> Document {
    let events: Vec<(Event, Range<usize>)> = Parser::new_ext(text, options()).into_offset_iter().collect();
    let mut builder = Builder { events, at: 0, starts: line_starts(text), anchors: Anchors::default(), notes: HashMap::new(), footnotes: Vec::new(), src: text };
    let blocks = builder.blocks(&|_| false);
    // Footnotes in the order of their first reference, then the unreferenced ones.
    let mut footnotes = std::mem::take(&mut builder.footnotes);
    footnotes.sort_by_key(|(label, _)| builder.notes.get(label).copied().unwrap_or(usize::MAX));
    Document { blocks, footnotes }
}

struct Builder<'a> {
    events: Vec<(Event<'a>, Range<usize>)>,
    at: usize,
    starts: Vec<usize>,
    anchors: Anchors,
    /// Footnote labels by number of first reference.
    notes: HashMap<String, usize>,
    footnotes: Vec<(String, Vec<Block>)>,
    src: &'a str,
}

fn is_inline_tag(end: &TagEnd) -> bool {
    matches!(end, TagEnd::Emphasis | TagEnd::Strong | TagEnd::Strikethrough | TagEnd::Superscript | TagEnd::Subscript | TagEnd::Link | TagEnd::Image)
}

fn is_inline_event(event: &Event) -> bool {
    match event {
        Event::Start(tag) => is_inline_tag(&tag.to_end()),
        Event::End(end) => is_inline_tag(end),
        Event::Text(_) | Event::Code(_) | Event::InlineMath(_) | Event::InlineHtml(_) | Event::FootnoteReference(_) | Event::SoftBreak | Event::HardBreak | Event::TaskListMarker(_) => true,
        _ => false,
    }
}

impl<'a> Builder<'a> {
    fn line(&self, byte: usize) -> usize {
        line_of(&self.starts, byte)
    }

    /// Blocks up to the end tag `stop` accepts (consumed), or the end of the events.
    fn blocks(&mut self, stop: &dyn Fn(&TagEnd) -> bool) -> Vec<Block> {
        let mut out = Vec::new();
        while self.at < self.events.len() {
            let (event, range) = self.events[self.at].clone();
            let line = self.line(range.start);
            if is_inline_event(&event) {
                // Text of a tight list item, outside any paragraph.
                let content = self.inline(None);
                if !content.iter().all(|s| s.text.trim().is_empty() && s.image.is_none()) {
                    out.push(Block { kind: BlockKind::Paragraph(content), line });
                }
                continue;
            }
            self.at += 1;
            let kind = match event {
                Event::End(end) => {
                    if stop(&end) {
                        return out;
                    }
                    continue;
                }
                Event::Start(Tag::Paragraph) => BlockKind::Paragraph(self.inline(Some(&|e| matches!(e, TagEnd::Paragraph)))),
                Event::Start(Tag::Heading { level, id, .. }) => {
                    let content = self.inline(Some(&|e| matches!(e, TagEnd::Heading(_))));
                    let anchor = match id {
                        Some(id) => id.to_string(),
                        None => self.anchors.slug(&plain(&content)),
                    };
                    BlockKind::Heading { level: heading_level(level), content, anchor }
                }
                Event::Start(Tag::BlockQuote(kind)) => {
                    let alert = kind.map(|k| match k {
                        BlockQuoteKind::Note => Alert::Note,
                        BlockQuoteKind::Tip => Alert::Tip,
                        BlockQuoteKind::Important => Alert::Important,
                        BlockQuoteKind::Warning => Alert::Warning,
                        BlockQuoteKind::Caution => Alert::Caution,
                    });
                    BlockKind::Quote { alert, blocks: self.blocks(&|e| matches!(e, TagEnd::BlockQuote(_))) }
                }
                Event::Start(Tag::CodeBlock(kind)) => {
                    let info = match &kind {
                        CodeBlockKind::Fenced(info) => info.to_string(),
                        CodeBlockKind::Indented => String::new(),
                    };
                    let text = self.text_until(|e| matches!(e, Event::End(TagEnd::CodeBlock)));
                    BlockKind::Code { language: fence_language(&info), info, text: text.trim_end_matches('\n').to_string() }
                }
                Event::Start(Tag::HtmlBlock) => {
                    let html = self.text_until(|e| matches!(e, Event::End(TagEnd::HtmlBlock)));
                    match html_block(&html) {
                        Some(kind) => kind,
                        None => continue,
                    }
                }
                Event::Start(Tag::MetadataBlock(_)) => BlockKind::FrontMatter(self.text_until(|e| matches!(e, Event::End(TagEnd::MetadataBlock(_)))).trim_end().to_string()),
                Event::Start(Tag::List(start)) => {
                    let mut items = Vec::new();
                    while self.at < self.events.len() {
                        let (event, _) = self.events[self.at].clone();
                        self.at += 1;
                        match event {
                            Event::Start(Tag::Item) => {
                                // A task item: its marker comes first (inside the paragraph of a
                                // loose list).
                                let mut task = None;
                                for look in [self.at, self.at + 1] {
                                    if let Some((Event::TaskListMarker(checked), marker)) = self.events.get(look).cloned() {
                                        let offset = if self.src.as_bytes().get(marker.start) == Some(&b'[') { marker.start + 1 } else { marker.start };
                                        task = Some(Task { checked, offset });
                                        self.events[look].0 = Event::Text("".into());
                                        break;
                                    }
                                    if !matches!(self.events.get(look), Some((Event::Start(Tag::Paragraph), _))) {
                                        break;
                                    }
                                }
                                let blocks = self.blocks(&|e| matches!(e, TagEnd::Item));
                                items.push(Item { task, blocks });
                            }
                            Event::End(TagEnd::List(_)) => break,
                            _ => {}
                        }
                    }
                    BlockKind::List { start, items }
                }
                Event::Start(Tag::FootnoteDefinition(label)) => {
                    let blocks = self.blocks(&|e| matches!(e, TagEnd::FootnoteDefinition));
                    self.footnotes.push((label.to_string(), blocks));
                    continue;
                }
                Event::Start(Tag::Table(alignments)) => {
                    let alignments: Vec<Align> = alignments
                        .iter()
                        .map(|a| match a {
                            Alignment::None => Align::None,
                            Alignment::Left => Align::Left,
                            Alignment::Center => Align::Center,
                            Alignment::Right => Align::Right,
                        })
                        .collect();
                    let (mut head, mut rows) = (Vec::new(), Vec::new());
                    let mut row: Vec<Inline> = Vec::new();
                    while self.at < self.events.len() {
                        let (event, _) = self.events[self.at].clone();
                        self.at += 1;
                        match event {
                            Event::Start(Tag::TableCell) => row.push(self.inline(Some(&|e| matches!(e, TagEnd::TableCell)))),
                            Event::End(TagEnd::TableHead) => head = std::mem::take(&mut row),
                            Event::End(TagEnd::TableRow) => rows.push(std::mem::take(&mut row)),
                            Event::End(TagEnd::Table) => break,
                            _ => {}
                        }
                    }
                    BlockKind::Table { alignments, head, rows }
                }
                Event::Rule => BlockKind::Rule,
                Event::DisplayMath(math) => BlockKind::Math(math.to_string()),
                Event::Html(html) => match html_block(&html) {
                    Some(kind) => kind,
                    None => continue,
                },
                _ => continue,
            };
            out.push(Block { kind, line });
        }
        out
    }

    /// The text of the events up to the one `end` accepts (consumed).
    fn text_until(&mut self, end: impl Fn(&Event) -> bool) -> String {
        let mut text = String::new();
        while self.at < self.events.len() {
            let (event, _) = &self.events[self.at];
            self.at += 1;
            if end(event) {
                break;
            }
            if let Event::Text(t) | Event::Html(t) = event {
                text.push_str(t);
            }
        }
        text
    }

    /// Inline content up to the end tag `end` accepts (consumed); without one, up to the
    /// first block event (not consumed).
    fn inline(&mut self, end: Option<&dyn Fn(&TagEnd) -> bool>) -> Inline {
        let mut out: Inline = Vec::new();
        let mut style = Style::default();
        // The styles opened, to close them in order; links being drawn.
        let mut opened: Vec<TagEnd> = Vec::new();
        let mut links: Vec<String> = Vec::new();
        let push = |out: &mut Inline, text: &str, style: Style, link: Option<String>| {
            if text.is_empty() {
                return;
            }
            if let Some(last) = out.last_mut().filter(|l| l.style == style && l.link == link && l.image.is_none()) {
                last.text.push_str(text);
            } else {
                out.push(Span { text: text.to_string(), style, link, image: None });
            }
        };
        while self.at < self.events.len() {
            let (event, _) = self.events[self.at].clone();
            if end.is_none() && !is_inline_event(&event) {
                break;
            }
            self.at += 1;
            let link = links.last().cloned();
            match event {
                Event::End(e) if end.is_some_and(|end| end(&e)) => break,
                Event::Start(Tag::Emphasis) => {
                    style.italic = true;
                    opened.push(TagEnd::Emphasis);
                }
                Event::Start(Tag::Strong) => {
                    style.bold = true;
                    opened.push(TagEnd::Strong);
                }
                Event::Start(Tag::Strikethrough) => {
                    style.strike = true;
                    opened.push(TagEnd::Strikethrough);
                }
                Event::Start(Tag::Superscript) => {
                    style.superscript = true;
                    opened.push(TagEnd::Superscript);
                }
                Event::Start(Tag::Subscript) => {
                    style.subscript = true;
                    opened.push(TagEnd::Subscript);
                }
                Event::End(TagEnd::Emphasis | TagEnd::Strong | TagEnd::Strikethrough | TagEnd::Superscript | TagEnd::Subscript) => {
                    opened.pop();
                    style = Style::default();
                    for tag in &opened {
                        match tag {
                            TagEnd::Emphasis => style.italic = true,
                            TagEnd::Strong => style.bold = true,
                            TagEnd::Strikethrough => style.strike = true,
                            TagEnd::Superscript => style.superscript = true,
                            TagEnd::Subscript => style.subscript = true,
                            _ => {}
                        }
                    }
                }
                Event::Start(Tag::Link { dest_url, .. }) => links.push(dest_url.to_string()),
                Event::End(TagEnd::Link) => {
                    links.pop();
                }
                Event::Start(Tag::Image { dest_url, .. }) => {
                    // The description is the text up to the end of the image.
                    let mut alt = String::new();
                    while self.at < self.events.len() {
                        let (event, _) = &self.events[self.at];
                        self.at += 1;
                        match event {
                            Event::End(TagEnd::Image) => break,
                            Event::Text(t) | Event::Code(t) => alt.push_str(t),
                            _ => {}
                        }
                    }
                    out.push(Span { text: alt, style, link, image: Some(dest_url.to_string()) });
                }
                Event::Text(t) => push(&mut out, &t, style, link),
                Event::Code(t) => push(&mut out, &t, Style { code: true, ..style }, link),
                Event::InlineMath(t) => push(&mut out, &t, Style { math: true, ..style }, link),
                Event::DisplayMath(t) => push(&mut out, &t, Style { math: true, ..style }, link),
                Event::SoftBreak => push(&mut out, " ", style, link),
                Event::HardBreak => push(&mut out, "\n", style, link),
                Event::InlineHtml(html) => {
                    let tag = html.trim().to_ascii_lowercase();
                    if tag.starts_with("<br") {
                        push(&mut out, "\n", style, link);
                    } else if tag.starts_with("<img") {
                        let attributes = html_attributes(&html);
                        if let Some(src) = attributes.get("src") {
                            out.push(Span { text: attributes.get("alt").cloned().unwrap_or_default(), style, link, image: Some(src.clone()) });
                        }
                    } else if tag.starts_with("<kbd") || tag.starts_with("<code") {
                        style.code = true;
                    } else if tag.starts_with("</kbd") || tag.starts_with("</code") {
                        style.code = false;
                    } else if tag.starts_with("<b>") || tag.starts_with("<strong") {
                        style.bold = true;
                    } else if tag.starts_with("</b>") || tag.starts_with("</strong") {
                        style.bold = false;
                    } else if tag.starts_with("<i>") || tag.starts_with("<em") {
                        style.italic = true;
                    } else if tag.starts_with("</i>") || tag.starts_with("</em") {
                        style.italic = false;
                    }
                }
                Event::FootnoteReference(label) => {
                    let next = self.notes.len() + 1;
                    let number = *self.notes.entry(label.to_string()).or_insert(next);
                    out.push(Span { text: number.to_string(), style: Style { superscript: true, ..style }, link: Some(format!("#fn-{label}")), image: None });
                }
                Event::TaskListMarker(checked) => push(&mut out, if checked { "☑ " } else { "☐ " }, style, link),
                _ => {}
            }
        }
        out
    }
}

fn heading_level(level: HeadingLevel) -> u8 {
    level as u8
}

/// `name="value"` pairs of an HTML tag, names in lower case.
pub fn html_attributes(tag: &str) -> HashMap<String, String> {
    use std::sync::OnceLock;
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let re = RE.get_or_init(|| regex::Regex::new(r#"([A-Za-z_:][-A-Za-z0-9_:.]*)\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s"'>]+))"#).expect("regex"));
    re.captures_iter(tag)
        .map(|c| (c[1].to_ascii_lowercase(), decode_entities(c.get(2).or(c.get(3)).or(c.get(4)).map(|m| m.as_str()).unwrap_or(""))))
        .collect()
}

fn decode_entities(text: &str) -> String {
    text.replace("&nbsp;", "\u{a0}").replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&#39;", "'").replace("&copy;", "©").replace("&amp;", "&")
}

/// What an HTML block shows: its text, links and images, centred by `align="center"`, a
/// title for `<h1>`…; None for comments and empty blocks.
fn html_block(html: &str) -> Option<BlockKind> {
    use std::sync::OnceLock;
    static TAG: OnceLock<regex::Regex> = OnceLock::new();
    let tag_re = TAG.get_or_init(|| regex::Regex::new(r"(?s)<!--.*?-->|<[^>]+>").expect("regex"));
    let lower = html.to_ascii_lowercase();
    let centered = lower.contains("align=\"center\"") || lower.contains("align='center'") || lower.contains("align=center") || lower.contains("<center");
    let heading = (1..=6u8).find(|level| lower.contains(&format!("<h{level}")));
    let mut content: Inline = Vec::new();
    let mut style = Style::default();
    let mut link: Option<String> = None;
    let mut last = 0;
    let push_text = |content: &mut Inline, text: &str, style: Style, link: &Option<String>| {
        let text = decode_entities(&text.split_whitespace().collect::<Vec<_>>().join(" "));
        if text.is_empty() {
            return;
        }
        let spaced = if content.last().is_some_and(|s| !s.text.ends_with('\n') && s.image.is_none()) { format!(" {text}") } else { text };
        content.push(Span { text: spaced, style, link: link.clone(), image: None });
    };
    for found in tag_re.find_iter(html) {
        push_text(&mut content, &html[last..found.start()], style, &link);
        last = found.end();
        let tag = found.as_str();
        if tag.starts_with("<!--") {
            continue;
        }
        let name: String = tag.trim_start_matches(['<', '/']).chars().take_while(|c| c.is_ascii_alphanumeric()).collect::<String>().to_ascii_lowercase();
        let closing = tag.starts_with("</");
        match name.as_str() {
            "img" => {
                let attributes = html_attributes(tag);
                if let Some(src) = attributes.get("src") {
                    content.push(Span { text: attributes.get("alt").cloned().unwrap_or_default(), style, link: link.clone(), image: Some(src.clone()) });
                }
            }
            "a" if !closing => link = html_attributes(tag).get("href").cloned(),
            "a" => link = None,
            "br" | "p" | "div" | "li" | "tr" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" if closing || name == "br" => {
                if content.last().is_some_and(|s| !s.text.ends_with('\n')) {
                    content.push(Span { text: "\n".into(), style: Style::default(), link: None, image: None });
                }
            }
            "b" | "strong" | "summary" => style.bold = !closing,
            "i" | "em" => style.italic = !closing,
            "code" | "kbd" => style.code = !closing,
            "s" | "del" | "strike" => style.strike = !closing,
            _ => {}
        }
    }
    push_text(&mut content, &html[last..], style, &link);
    while content.last().is_some_and(|s| s.text == "\n") {
        content.pop();
    }
    if content.is_empty() {
        return None;
    }
    Some(BlockKind::Html { content, centered, heading })
}

// ------------------------------------------------------------------------ links

#[derive(Debug, Clone, PartialEq)]
pub enum LinkTarget {
    /// A web page or a mail address, opened by the system.
    Web(String),
    /// A heading of this document.
    Anchor(String),
    /// A file (relative to the document, or to the project root for `/…`), with a heading
    /// anchor or a line (`#L12`).
    File { path: PathBuf, anchor: Option<String>, line: Option<usize> },
}

fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Some(value) = std::str::from_utf8(&bytes[i + 1..i + 3]).ok().and_then(|hex| u8::from_str_radix(hex, 16).ok()) {
                out.push(value);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Where a link of the document at `doc` leads; `root` is the folder `/…` links start from.
pub fn resolve_link(doc: &Path, root: Option<&Path>, url: &str) -> LinkTarget {
    let url = url.trim();
    let lower = url.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") || lower.starts_with("mailto:") || lower.starts_with("ftp://") || lower.starts_with("www.") {
        return LinkTarget::Web(if lower.starts_with("www.") { format!("https://{url}") } else { url.to_string() });
    }
    if let Some(anchor) = url.strip_prefix('#') {
        return LinkTarget::Anchor(percent_decode(anchor));
    }
    let (file, fragment) = match url.split_once('#') {
        Some((file, fragment)) => (file, Some(percent_decode(fragment))),
        None => (url, None),
    };
    let file = percent_decode(file.split('?').next().unwrap_or(file));
    let file = file.strip_prefix("file://").unwrap_or(&file);
    let base = doc.parent().unwrap_or(Path::new("."));
    let path = if let Some(rest) = file.strip_prefix('/') { root.unwrap_or(base).join(rest) } else { base.join(file) };
    let path = normalize(&path);
    // `#L12` (GitHub's line links) or a heading.
    let line = fragment.as_deref().and_then(|f| f.strip_prefix('L')).and_then(|n| n.split('-').next()).and_then(|n| n.parse::<usize>().ok());
    let anchor = if line.is_some() { None } else { fragment };
    LinkTarget::File { path, anchor, line }
}

/// `a/./b/../c` → `a/c`, without touching the disk.
fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                if !out.pop() {
                    out.push("..");
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// The destination of the link, image or bare URL at byte `at` of the text, with the range of
/// the link in the source.
pub fn link_at(text: &str, at: usize) -> Option<(Range<usize>, String)> {
    let mut found: Option<(Range<usize>, String)> = None;
    for (event, range) in Parser::new_ext(text, options()).into_offset_iter() {
        if range.start > at {
            break;
        }
        if let Event::Start(Tag::Link { dest_url, .. } | Tag::Image { dest_url, .. }) = &event {
            if range.contains(&at) && !dest_url.is_empty() {
                // The innermost (an image inside a link): the last one containing `at`.
                found = Some((range.clone(), dest_url.to_string()));
            }
        }
    }
    if found.is_some() {
        return found;
    }
    // A bare URL (GitHub links them).
    use std::sync::OnceLock;
    static URL: OnceLock<regex::Regex> = OnceLock::new();
    let re = URL.get_or_init(|| regex::Regex::new(r#"https?://[^\s<>()\[\]"'`]+[^\s<>()\[\]"'`.,;:!?]"#).expect("regex"));
    let line_start = text[..at.min(text.len())].rfind('\n').map(|i| i + 1).unwrap_or(0);
    let line_end = text[at.min(text.len())..].find('\n').map(|i| i + at).unwrap_or(text.len());
    re.find_iter(&text[line_start..line_end]).find(|m| (line_start + m.start()..line_start + m.end()).contains(&at)).map(|m| (line_start + m.start()..line_start + m.end(), m.as_str().to_string()))
}

/// What is wrong with a link.
#[derive(Debug, Clone, PartialEq)]
pub enum BrokenLink {
    /// No heading of this document has the anchor.
    Anchor(String),
    /// The file does not exist.
    File(PathBuf),
    /// The other Markdown file has no heading with the anchor: (anchor, file name).
    AnchorIn(String, String),
}

/// Links whose file or heading does not exist: (byte range of the destination, problem).
/// Other Markdown files are read to check their headings.
pub fn broken_links(text: &str, doc: &Path, root: Option<&Path>) -> Vec<(Range<usize>, BrokenLink)> {
    let own: Vec<String> = headings(text).into_iter().map(|h| h.anchor).collect();
    let mut problems = Vec::new();
    let mut others: HashMap<PathBuf, Option<Vec<String>>> = HashMap::new();
    for (event, range) in Parser::new_ext(text, options()).into_offset_iter() {
        let Event::Start(Tag::Link { dest_url, link_type, .. } | Tag::Image { dest_url, link_type, .. }) = &event else { continue };
        if matches!(link_type, LinkType::Autolink | LinkType::Email) || dest_url.is_empty() {
            continue;
        }
        let source = &text[range.clone()];
        let destination = source.rfind(dest_url.as_ref()).map(|i| range.start + i..range.start + i + dest_url.len()).unwrap_or(range.clone());
        match resolve_link(doc, root, dest_url) {
            LinkTarget::Web(_) => {}
            LinkTarget::Anchor(anchor) => {
                if !own.iter().any(|a| a.eq_ignore_ascii_case(&anchor)) {
                    problems.push((destination, BrokenLink::Anchor(anchor)));
                }
            }
            LinkTarget::File { path, anchor, .. } => {
                if !path.exists() {
                    problems.push((destination, BrokenLink::File(path)));
                } else if let Some(anchor) = anchor.filter(|_| is_markdown(&path)) {
                    let anchors = others.entry(path.clone()).or_insert_with(|| std::fs::read_to_string(&path).ok().map(|t| headings(&t).into_iter().map(|h| h.anchor).collect()));
                    if anchors.as_ref().is_some_and(|a| !a.iter().any(|x| x.eq_ignore_ascii_case(&anchor))) {
                        let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
                        problems.push((destination, BrokenLink::AnchorIn(anchor, name)));
                    }
                }
            }
        }
    }
    problems
}

// ------------------------------------------------------------------------ editing

/// An edit of a piece of text: replace `range` (chars of the piece) by `text`, then select
/// `selection` (chars of the piece after the edit).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Edit {
    pub range: Range<usize>,
    pub text: String,
    pub selection: Range<usize>,
}

/// Bold (`**`), italic (`_`), strikethrough (`~~`), code (`` ` ``) switched on the selection of
/// `piece` (chars), as JetBrains IDEs do: markers around the selection (inside or just
/// outside) are removed, else added; without a selection, the word at the caret, or an empty
/// pair with the caret inside.
pub fn toggle_wrap(piece: &str, selection: Range<usize>, marker: &str) -> Edit {
    let chars: Vec<char> = piece.chars().collect();
    let m: Vec<char> = marker.chars().collect();
    let n = m.len();
    let (mut start, mut end) = (selection.start.min(chars.len()), selection.end.min(chars.len()));
    let starts_with = |at: usize| at + n <= chars.len() && chars[at..at + n] == m[..];
    let caret_only = start == end;
    if caret_only {
        // The word at the caret.
        let word = |c: char| c.is_alphanumeric() || c == '_' || c == '\'' || c == '-';
        while start > 0 && word(chars[start - 1]) {
            start -= 1;
        }
        while end < chars.len() && word(chars[end]) {
            end += 1;
        }
        if start == end {
            // An empty pair at the caret is removed, else one is added.
            if start >= n && starts_with(start - n) && starts_with(start) {
                return Edit { range: start - n..start + n, text: String::new(), selection: start - n..start - n };
            }
            return Edit { range: start..start, text: format!("{marker}{marker}"), selection: start + n..start + n };
        }
    }
    let caret_in_word = selection.start.saturating_sub(start);
    // `*` and `_` alone are italic, doubled bold: a run of them counts as italic when odd.
    let emphasis = n == 1 && matches!(m[0], '*' | '_');
    let run = |from: usize, step: isize| -> usize {
        let mut count = 0;
        let mut at = from as isize;
        while at >= 0 && (at as usize) < chars.len() && chars[at as usize] == m[0] {
            count += 1;
            at += step;
        }
        count
    };
    let inside = if emphasis {
        end - start >= 2 && run(start, 1) % 2 == 1 && run(end - 1, -1) % 2 == 1 && run(start, 1) < end - start
    } else {
        end - start >= 2 * n && starts_with(start) && starts_with(end - n)
    };
    let outside = if emphasis {
        start >= 1 && end < chars.len() && run(start - 1, -1) % 2 == 1 && run(end, 1) % 2 == 1
    } else {
        start >= n && starts_with(start - n) && starts_with(end)
    };
    // Markers inside the selection.
    if inside {
        let inner: String = chars[start + n..end - n].iter().collect();
        let len = inner.chars().count();
        let selection = if caret_only { start + caret_in_word.saturating_sub(n).min(len)..start + caret_in_word.saturating_sub(n).min(len) } else { start..start + len };
        return Edit { range: start..end, text: inner, selection };
    }
    // Markers just outside it.
    if outside {
        let inner: String = chars[start..end].iter().collect();
        let len = inner.chars().count();
        let selection = if caret_only { start - n + caret_in_word..start - n + caret_in_word } else { start - n..start - n + len };
        return Edit { range: start - n..end + n, text: inner, selection };
    }
    let inner: String = chars[start..end].iter().collect();
    let len = inner.chars().count();
    let selection = if caret_only { start + n + caret_in_word..start + n + caret_in_word } else { start + n..start + n + len };
    Edit { range: start..end, text: format!("{marker}{inner}{marker}"), selection }
}

/// A list item or quote line: its leading part (indentation, `>`, the bullet or number and a
/// task box) and what follows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListLine {
    pub indent: String,
    /// `> ` (or several) before the item.
    pub quote: String,
    /// `-`, `*`, `+`, or a number with `.` / `)`; empty for a quote line without an item.
    pub marker: String,
    pub number: Option<u64>,
    /// `[ ] ` / `[x] `.
    pub task: Option<bool>,
    /// Chars of the line before the content.
    pub prefix_len: usize,
    pub content: String,
}

pub fn list_line(line: &str) -> Option<ListLine> {
    let chars: Vec<char> = line.chars().collect();
    let mut at = 0;
    while at < chars.len() && (chars[at] == ' ' || chars[at] == '\t') {
        at += 1;
    }
    let indent: String = chars[..at].iter().collect();
    let quote_start = at;
    while at < chars.len() && chars[at] == '>' {
        at += 1;
        if at < chars.len() && chars[at] == ' ' {
            at += 1;
        }
    }
    let quote: String = chars[quote_start..at].iter().collect();
    let marker_start = at;
    let mut number = None;
    if at < chars.len() && matches!(chars[at], '-' | '*' | '+') && chars.get(at + 1).is_none_or(|c| *c == ' ' || *c == '\t') {
        at += 1;
    } else {
        let digits_start = at;
        while at < chars.len() && chars[at].is_ascii_digit() && at - digits_start < 9 {
            at += 1;
        }
        if at > digits_start && at < chars.len() && matches!(chars[at], '.' | ')') && chars.get(at + 1).is_none_or(|c| *c == ' ' || *c == '\t') {
            number = chars[digits_start..at].iter().collect::<String>().parse().ok();
            at += 1;
        } else {
            at = marker_start;
        }
    }
    let marker: String = chars[marker_start..at].iter().collect();
    if marker.is_empty() && quote.is_empty() {
        return None;
    }
    // A thematic break (`- - -`, `***`) is not an item.
    let rest: String = chars[marker_start..].iter().collect();
    if !marker.is_empty() && number.is_none() && rest.chars().filter(|c| !c.is_whitespace()).count() >= 3 && rest.chars().all(|c| c.is_whitespace() || c == marker.chars().next().unwrap_or('-')) {
        return None;
    }
    if !marker.is_empty() {
        while at < chars.len() && chars[at] == ' ' && at - marker_start <= marker.chars().count() + 1 {
            at += 1;
        }
    }
    let mut task = None;
    if !marker.is_empty() && at + 2 < chars.len() + 1 && chars.get(at) == Some(&'[') && chars.get(at + 2) == Some(&']') && matches!(chars.get(at + 1), Some(' ' | 'x' | 'X')) && chars.get(at + 3).is_none_or(|c| *c == ' ') {
        task = Some(chars[at + 1] != ' ');
        at = (at + 4).min(chars.len());
    }
    Some(ListLine { indent, quote, marker, number, task, prefix_len: at, content: chars[at..].iter().collect() })
}

/// What Enter does at `column` (chars) of a list item or quote line: the text to insert at
/// the caret (a new item: the next number, an unchecked box), or, on an empty item, the
/// prefix to remove (the list ends). None outside lists and quotes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EnterAction {
    Insert(String),
    /// Replace the whole line by this (the item's marker removed).
    EndList(String),
}

pub fn enter_in_list(line: &str, column: usize) -> Option<EnterAction> {
    let item = list_line(line)?;
    if column < item.prefix_len.min(item.indent.chars().count() + item.quote.chars().count() + item.marker.chars().count()) {
        return None;
    }
    if item.content.trim().is_empty() {
        // An empty item ends the list (an empty quote line ends the quote).
        let kept = if item.marker.is_empty() { item.indent.clone() } else { format!("{}{}", item.indent, item.quote) };
        return Some(EnterAction::EndList(kept));
    }
    let marker = match item.number {
        Some(n) => {
            let delimiter = item.marker.chars().last().unwrap_or('.');
            format!("{}{delimiter}", n + 1)
        }
        None => item.marker.clone(),
    };
    let mut prefix = format!("\n{}{}", item.indent, item.quote);
    if !marker.is_empty() {
        prefix.push_str(&marker);
        prefix.push(' ');
        if item.task.is_some() {
            prefix.push_str("[ ] ");
        }
    }
    Some(EnterAction::Insert(prefix))
}

/// What the list buttons put before lines.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinePrefix {
    Bullet,
    Numbered,
    Task,
    Quote,
}

/// The lines with the prefix added (a list item replaced by the new kind), or removed when
/// every line already has it, as JetBrains' list buttons do. Empty lines stay empty.
pub fn toggle_prefix(lines: &[String], kind: LinePrefix) -> Vec<String> {
    let has = |line: &str| match list_line(line) {
        Some(item) => match kind {
            LinePrefix::Bullet => !item.marker.is_empty() && item.number.is_none() && item.task.is_none(),
            LinePrefix::Numbered => item.number.is_some(),
            LinePrefix::Task => item.task.is_some(),
            LinePrefix::Quote => !item.quote.is_empty(),
        },
        None => false,
    };
    let remove = lines.iter().filter(|l| !l.trim().is_empty()).all(|l| has(l)) && lines.iter().any(|l| !l.trim().is_empty());
    let mut number = 0;
    lines
        .iter()
        .map(|line| {
            if line.trim().is_empty() {
                return line.clone();
            }
            let item = list_line(line);
            if remove {
                return match (kind, item) {
                    (LinePrefix::Quote, Some(item)) => {
                        let rest: String = line.chars().skip(item.indent.chars().count()).collect();
                        let rest = rest.strip_prefix("> ").or_else(|| rest.strip_prefix('>')).unwrap_or(&rest).to_string();
                        format!("{}{rest}", item.indent)
                    }
                    (_, Some(item)) => format!("{}{}{}", item.indent, item.quote, item.content),
                    (_, None) => line.clone(),
                };
            }
            if kind == LinePrefix::Quote {
                return format!("> {line}");
            }
            let (lead, content) = match item {
                Some(item) if !item.marker.is_empty() => (format!("{}{}", item.indent, item.quote), item.content),
                Some(item) => (format!("{}{}", item.indent, item.quote), item.content),
                None => {
                    let indent: String = line.chars().take_while(|c| c.is_whitespace()).collect();
                    (indent.clone(), line[indent.len()..].to_string())
                }
            };
            number += 1;
            match kind {
                LinePrefix::Bullet => format!("{lead}- {content}"),
                LinePrefix::Numbered => format!("{lead}{number}. {content}"),
                _ => format!("{lead}- [ ] {content}"),
            }
        })
        .collect()
}

/// The line with a heading of `level` (0: none, a paragraph), keeping its text.
pub fn set_heading(line: &str, level: u8) -> String {
    let trimmed = line.trim_start();
    let text = if trimmed.starts_with('#') {
        let hashes = trimmed.chars().take_while(|c| *c == '#').count();
        if hashes <= 6 && trimmed[hashes..].starts_with([' ', '\t']) || trimmed.len() == hashes {
            trimmed[hashes..].trim_start()
        } else {
            trimmed
        }
    } else {
        trimmed
    };
    if level == 0 { text.to_string() } else { format!("{} {text}", "#".repeat(level.min(6) as usize)) }
}

/// The heading level of a line (0 when it is not an ATX heading).
pub fn heading_of(line: &str) -> u8 {
    let trimmed = line.trim_start();
    let hashes = trimmed.chars().take_while(|c| *c == '#').count();
    if (1..=6).contains(&hashes) && (trimmed.len() == hashes || trimmed[hashes..].starts_with([' ', '\t'])) { hashes as u8 } else { 0 }
}

/// A link around the selected text: `[text](url)` with the destination selected (or the text,
/// when what is selected is a URL). Returns the inserted text and the selection in it (chars).
pub fn link_for(selected: &str) -> (String, Range<usize>) {
    let trimmed = selected.trim();
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        (format!("[]({trimmed})"), 1..1)
    } else {
        let text_len = selected.chars().count();
        (format!("[{selected}](url)"), text_len + 3..text_len + 6)
    }
}

/// An image: `![description](path)` with the path selected.
pub fn image_for(selected: &str) -> (String, Range<usize>) {
    let len = selected.chars().count();
    (format!("![{selected}](image.png)"), len + 4..len + 13)
}

/// A table of `columns` × `rows` (without the header), with the caret in the first cell.
pub fn table_template(columns: usize, rows: usize) -> String {
    let columns = columns.max(1);
    let header: Vec<String> = (1..=columns).map(|i| format!("Column {i}")).collect();
    let mut text = format!("| {} |\n|{}|\n", header.join(" | "), header.iter().map(|h| "-".repeat(h.chars().count() + 2)).collect::<Vec<_>>().join("|"));
    for _ in 0..rows {
        text.push_str(&format!("|{}|\n", header.iter().map(|h| " ".repeat(h.chars().count() + 2)).collect::<Vec<_>>().join("|")));
    }
    text
}

/// The cells of a table row (`| a | b |`), trimmed; None for a line that is not one.
pub fn table_cells(line: &str) -> Option<Vec<String>> {
    let trimmed = line.trim();
    if !trimmed.contains('|') {
        return None;
    }
    let inner = trimmed.strip_prefix('|').unwrap_or(trimmed);
    let inner = inner.strip_suffix('|').filter(|s| !s.ends_with('\\')).unwrap_or(inner);
    let mut cells = Vec::new();
    let mut cell = String::new();
    let mut escaped = false;
    let mut in_code = false;
    for c in inner.chars() {
        match c {
            '|' if !escaped && !in_code => cells.push(std::mem::take(&mut cell).trim().to_string()),
            _ => {
                if c == '`' && !escaped {
                    in_code = !in_code;
                }
                escaped = c == '\\' && !escaped;
                cell.push(c);
            }
        }
    }
    cells.push(cell.trim().to_string());
    Some(cells)
}

fn is_delimiter_row(cells: &[String]) -> bool {
    !cells.is_empty() && cells.iter().all(|c| !c.is_empty() && c.chars().all(|ch| matches!(ch, '-' | ':')) && c.contains('-'))
}

/// The lines of the table around `line` (0-based), if it is in one: a header row, a delimiter
/// row and rows.
pub fn table_around(lines: &[String], line: usize) -> Option<Range<usize>> {
    let is_row = |l: usize| lines.get(l).is_some_and(|t| table_cells(t).is_some() && !t.trim().is_empty());
    if !is_row(line) {
        return None;
    }
    let (mut first, mut last) = (line, line);
    while first > 0 && is_row(first - 1) {
        first -= 1;
    }
    while is_row(last + 1) {
        last += 1;
    }
    let delimiter = (first..=last).find(|&l| table_cells(&lines[l]).is_some_and(|c| is_delimiter_row(&c)))?;
    if delimiter == first {
        return None;
    }
    Some(delimiter - 1..last + 1)
}

/// The table rows with their columns aligned (widths in chars), keeping each column's
/// alignment colons; the indentation of the first row is kept.
pub fn format_table(lines: &[String]) -> Vec<String> {
    let indent: String = lines.first().map(|l| l.chars().take_while(|c| c.is_whitespace()).collect()).unwrap_or_default();
    let rows: Vec<Vec<String>> = lines.iter().map(|l| table_cells(l).unwrap_or_default()).collect();
    let columns = rows.iter().map(Vec::len).max().unwrap_or(0);
    let delimiter = rows.iter().position(|r| is_delimiter_row(r));
    let aligns: Vec<Align> = (0..columns)
        .map(|c| {
            let cell = delimiter.and_then(|d| rows[d].get(c)).map(String::as_str).unwrap_or("");
            match (cell.starts_with(':'), cell.ends_with(':') && cell.len() > 1) {
                (true, true) => Align::Center,
                (true, false) => Align::Left,
                (false, true) => Align::Right,
                _ => Align::None,
            }
        })
        .collect();
    let widths: Vec<usize> = (0..columns)
        .map(|c| rows.iter().enumerate().filter(|(i, _)| Some(*i) != delimiter).map(|(_, r)| r.get(c).map(|s| s.chars().count()).unwrap_or(0)).max().unwrap_or(0).max(3))
        .collect();
    rows.iter()
        .enumerate()
        .map(|(index, row)| {
            let cells: Vec<String> = (0..columns)
                .map(|c| {
                    let width = widths[c];
                    if Some(index) == delimiter {
                        return match aligns[c] {
                            Align::Center => format!(":{}:", "-".repeat(width)),
                            Align::Left => format!(":{}-", "-".repeat(width)),
                            Align::Right => format!("-{}:", "-".repeat(width)),
                            Align::None => "-".repeat(width + 2),
                        };
                    }
                    let text = row.get(c).map(String::as_str).unwrap_or("");
                    let pad = width - text.chars().count();
                    match aligns[c] {
                        Align::Right => format!(" {}{text} ", " ".repeat(pad)),
                        Align::Center => format!(" {}{text}{} ", " ".repeat(pad / 2), " ".repeat(pad - pad / 2)),
                        _ => format!(" {text}{} ", " ".repeat(pad)),
                    }
                })
                .collect();
            format!("{indent}|{}|", cells.join("|"))
        })
        .collect()
}

/// The char column where cell `cell` of a formatted row starts (after `| `).
pub fn cell_start(row: &str, cell: usize) -> Option<usize> {
    let mut pipes = 0;
    let mut escaped = false;
    for (i, c) in row.chars().enumerate() {
        if c == '|' && !escaped {
            if pipes == cell {
                let after: Vec<char> = row.chars().skip(i + 1).collect();
                let spaces = after.iter().take_while(|c| **c == ' ').count().min(1);
                return Some(i + 1 + spaces);
            }
            pipes += 1;
        }
        escaped = c == '\\' && !escaped;
    }
    None
}

/// The cell (0-based) the char `column` of a row is in.
pub fn cell_index(row: &str, column: usize) -> usize {
    let mut pipes = 0usize;
    let mut escaped = false;
    let leading = row.trim_start().starts_with('|');
    for (i, c) in row.chars().enumerate() {
        if i >= column {
            break;
        }
        if c == '|' && !escaped {
            pipes += 1;
        }
        escaped = c == '\\' && !escaped;
    }
    if leading { pipes.saturating_sub(1) } else { pipes }
}

// ------------------------------------------------------------------------ export

/// A complete HTML page for the document, styled like GitHub (light and dark).
pub fn to_html(text: &str, title: &str) -> String {
    let mut body = String::new();
    pulldown_cmark::html::push_html(&mut body, Parser::new_ext(text, options()));
    let title = title.replace('&', "&amp;").replace('<', "&lt;");
    format!(
        "<!DOCTYPE html>\n<html>\n<head>\n<meta charset=\"utf-8\">\n<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n<title>{title}</title>\n<style>\n{CSS}</style>\n</head>\n<body>\n<article class=\"markdown-body\">\n{body}</article>\n</body>\n</html>\n"
    )
}

const CSS: &str = r#":root { color-scheme: light dark; --fg: #1f2328; --muted: #59636e; --bg: #ffffff; --line: #d1d9e0; --code: #f6f8fa; --link: #0969da; }
@media (prefers-color-scheme: dark) { :root { --fg: #f0f6fc; --muted: #9198a1; --bg: #0d1117; --line: #3d444d; --code: #151b23; --link: #4493f8; } }
body { margin: 0; background: var(--bg); color: var(--fg); font: 16px/1.5 -apple-system, "Segoe UI", "Noto Sans", Helvetica, Arial, sans-serif; }
.markdown-body { max-width: 980px; margin: 0 auto; padding: 32px 24px; }
h1, h2 { border-bottom: 1px solid var(--line); padding-bottom: .3em; }
h1, h2, h3, h4, h5, h6 { margin: 24px 0 16px; font-weight: 600; line-height: 1.25; }
a { color: var(--link); text-decoration: none; } a:hover { text-decoration: underline; }
code, pre { font-family: ui-monospace, "Cascadia Code", "JetBrains Mono", Consolas, monospace; font-size: 85%; }
code { background: var(--code); padding: .2em .4em; border-radius: 6px; }
pre { background: var(--code); padding: 16px; border-radius: 6px; overflow: auto; line-height: 1.45; }
pre code { background: none; padding: 0; font-size: 100%; }
blockquote { margin: 0 0 16px; padding: 0 1em; color: var(--muted); border-left: .25em solid var(--line); }
table { border-collapse: collapse; margin: 0 0 16px; display: block; overflow: auto; }
th, td { border: 1px solid var(--line); padding: 6px 13px; } th { font-weight: 600; }
tr:nth-child(2n) { background: var(--code); }
img { max-width: 100%; }
hr { border: 0; height: .25em; background: var(--line); margin: 24px 0; }
li.task-list-item, ul > li > input[type=checkbox] { list-style: none; }
.footnote-definition { font-size: 85%; color: var(--muted); }
"#;

#[cfg(test)]
mod tests {
    use super::*;

    fn token_of(text: &str, needle: &str) -> Option<Token> {
        let at = text.find(needle).expect("needle");
        tokens(text, 0..text.len()).into_iter().find(|(r, _)| r.contains(&at)).map(|(_, t)| t)
    }

    #[test]
    fn colours_follow_the_structure() {
        let text = "# Title\n\nSome **bold** and _it_ with `code` and [a link](https://x.y).\n\n> quoted\n\n- item\n\n```rust\nfn main() {}\n```\n";
        assert_eq!(token_of(text, "Title"), Some(Token::Keyword));
        assert_eq!(token_of(text, "bold"), Some(Token::Type));
        assert_eq!(token_of(text, "it_"), Some(Token::Parameter));
        assert_eq!(token_of(text, "code`"), Some(Token::String));
        assert_eq!(token_of(text, "a link"), Some(Token::Function));
        assert_eq!(token_of(text, "https"), Some(Token::Attribute));
        assert_eq!(token_of(text, "quoted"), Some(Token::Comment));
        assert_eq!(token_of(text, "- item"), Some(Token::Constant));
        assert_eq!(token_of(text, "rust"), Some(Token::Attribute));
        // Code in its language: `fn` is a Rust keyword.
        assert_eq!(token_of(text, "fn main"), Some(Token::Keyword));
        // The spans are sorted, apart, and only those of the window.
        let spans = tokens(text, 10..30);
        assert!(spans.windows(2).all(|w| w[0].0.end <= w[1].0.start));
        assert!(spans.iter().all(|(r, _)| r.start >= 10 && r.end <= 30));
    }

    #[test]
    fn headings_have_github_anchors() {
        let text = "# Getting Started!\n\nText\n\nSub title\n---------\n\n## Getting started\n\n### Custom {#my-id}\n";
        let found = headings(text);
        assert_eq!(found.iter().map(|h| (h.level, h.text.as_str(), h.line, h.anchor.as_str())).collect::<Vec<_>>(), vec![
            (1, "Getting Started!", 0, "getting-started"),
            (2, "Sub title", 4, "sub-title"),
            (2, "Getting started", 7, "getting-started-1"),
            (3, "Custom", 9, "my-id"),
        ]);
    }

    #[test]
    fn the_preview_model_has_blocks_lines_and_tasks() {
        let text = "# Title\n\nPara with **bold** and ![logo](img/logo.png).\n\n- [ ] todo\n- [x] done\n  1. nested\n\n| A | B |\n|:--|--:|\n| 1 | 2 |\n\n> [!NOTE]\n> Careful\n\n```cs\nvar x = 1;\n```\n\nText[^n].\n\n[^n]: The note.\n";
        let doc = parse(text);
        let kinds: Vec<(&str, usize)> = doc
            .blocks
            .iter()
            .map(|b| {
                let name = match &b.kind {
                    BlockKind::Heading { .. } => "heading",
                    BlockKind::Paragraph(_) => "paragraph",
                    BlockKind::List { .. } => "list",
                    BlockKind::Table { .. } => "table",
                    BlockKind::Quote { .. } => "quote",
                    BlockKind::Code { .. } => "code",
                    _ => "other",
                };
                (name, b.line)
            })
            .collect();
        assert_eq!(kinds, vec![("heading", 0), ("paragraph", 2), ("list", 4), ("table", 8), ("quote", 12), ("code", 15), ("paragraph", 19)]);
        let BlockKind::Paragraph(content) = &doc.blocks[1].kind else { panic!() };
        assert!(content.iter().any(|s| s.text == "bold" && s.style.bold));
        assert!(content.iter().any(|s| s.image.as_deref() == Some("img/logo.png") && s.text == "logo"));
        let BlockKind::List { items, .. } = &doc.blocks[2].kind else { panic!() };
        let tasks: Vec<_> = items.iter().map(|i| i.task.clone().map(|t| (t.checked, &text[t.offset..t.offset + 1]))).collect();
        assert_eq!(tasks, vec![Some((false, " ")), Some((true, "x"))]);
        assert!(matches!(&items[1].blocks[1].kind, BlockKind::List { start: Some(1), .. }));
        let BlockKind::Table { alignments, head, rows } = &doc.blocks[3].kind else { panic!() };
        assert_eq!(alignments, &vec![Align::Left, Align::Right]);
        assert_eq!((plain(&head[0]), plain(&rows[0][1])), ("A".to_string(), "2".to_string()));
        assert!(matches!(&doc.blocks[4].kind, BlockKind::Quote { alert: Some(Alert::Note), .. }));
        assert!(matches!(&doc.blocks[5].kind, BlockKind::Code { language: Some(Language::CSharp), .. }));
        assert_eq!(doc.footnotes.len(), 1);
        let BlockKind::Paragraph(content) = &doc.blocks[6].kind else { panic!() };
        assert!(content.iter().any(|s| s.text == "1" && s.style.superscript && s.link.as_deref() == Some("#fn-n")));
    }

    #[test]
    fn html_blocks_show_their_images_and_text() {
        let doc = parse("<p align=\"center\">\n  <a href=\"https://x.y\"><img src=\"logo.svg\" alt=\"Logo\" width=\"120\"></a>\n  <br>\n  <b>Fast</b> IDE\n</p>\n\n<!-- hidden -->\n");
        assert_eq!(doc.blocks.len(), 1);
        let BlockKind::Html { content, centered, .. } = &doc.blocks[0].kind else { panic!() };
        assert!(centered);
        assert_eq!(content[0].image.as_deref(), Some("logo.svg"));
        assert_eq!(content[0].link.as_deref(), Some("https://x.y"));
        assert!(content.iter().any(|s| s.text.trim() == "Fast" && s.style.bold));
        assert!(content.iter().any(|s| s.text.contains("IDE")));
    }

    #[test]
    fn links_resolve_to_pages_anchors_files_and_lines() {
        let doc = Path::new("/repo/docs/guide.md");
        assert_eq!(resolve_link(doc, None, "https://x.y/a"), LinkTarget::Web("https://x.y/a".into()));
        assert_eq!(resolve_link(doc, None, "#setup"), LinkTarget::Anchor("setup".into()));
        assert_eq!(resolve_link(doc, None, "../src/main.rs#L12"), LinkTarget::File { path: "/repo/src/main.rs".into(), anchor: None, line: Some(12) });
        assert_eq!(resolve_link(doc, Some(Path::new("/repo")), "/README.md#install"), LinkTarget::File { path: "/repo/README.md".into(), anchor: Some("install".into()), line: None });
        assert_eq!(resolve_link(doc, None, "my%20notes.md"), LinkTarget::File { path: "/repo/docs/my notes.md".into(), anchor: None, line: None });
        let text = "See [the guide](docs/guide.md) or https://example.com/page.";
        assert_eq!(link_at(text, 8).map(|l| l.1), Some("docs/guide.md".to_string()));
        assert_eq!(link_at(text, 40).map(|l| l.1), Some("https://example.com/page".to_string()));
        assert_eq!(link_at(text, 2), None);
    }

    #[test]
    fn broken_links_are_found() {
        let dir = std::env::temp_dir().join(format!("nextide-md-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("other.md"), "# Install\n").unwrap();
        let doc = dir.join("README.md");
        let text = "# Usage\n\n[ok](#usage) [bad](#nope) [file](other.md#install) [anchor](other.md#missing) [gone](missing.md) [web](https://x.y)\n";
        let problems: Vec<(&str, BrokenLink)> = broken_links(text, &doc, None).into_iter().map(|(r, p)| (&text[r], p)).collect();
        assert_eq!(problems, vec![
            ("#nope", BrokenLink::Anchor("nope".into())),
            ("other.md#missing", BrokenLink::AnchorIn("missing".into(), "other.md".into())),
            ("missing.md", BrokenLink::File(dir.join("missing.md"))),
        ]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn formatting_toggles_like_jetbrains() {
        // A selection is wrapped, then unwrapped.
        assert_eq!(toggle_wrap("a word here", 2..6, "**"), Edit { range: 2..6, text: "**word**".into(), selection: 4..8 });
        assert_eq!(toggle_wrap("a **word** here", 4..8, "**"), Edit { range: 2..10, text: "word".into(), selection: 2..6 });
        assert_eq!(toggle_wrap("a **word** here", 2..10, "**"), Edit { range: 2..10, text: "word".into(), selection: 2..6 });
        // The word at the caret.
        assert_eq!(toggle_wrap("a word here", 4..4, "_"), Edit { range: 2..6, text: "_word_".into(), selection: 5..5 });
        assert_eq!(toggle_wrap("a _word_ here", 5..5, "_"), Edit { range: 2..8, text: "word".into(), selection: 4..4 });
        // No word: an empty pair, removed again.
        assert_eq!(toggle_wrap("a  b", 2..2, "~~"), Edit { range: 2..2, text: "~~~~".into(), selection: 4..4 });
        assert_eq!(toggle_wrap("a ~~~~ b", 4..4, "~~"), Edit { range: 2..6, text: String::new(), selection: 2..2 });
        // Italic does not undo bold.
        assert_eq!(toggle_wrap("**word**", 0..8, "*").text, "***word***");
    }

    #[test]
    fn enter_continues_lists_and_quotes() {
        assert_eq!(enter_in_list("- item", 6), Some(EnterAction::Insert("\n- ".into())));
        assert_eq!(enter_in_list("  * [x] done", 12), Some(EnterAction::Insert("\n  * [ ] ".into())));
        assert_eq!(enter_in_list("9. ninth", 8), Some(EnterAction::Insert("\n10. ".into())));
        assert_eq!(enter_in_list("1) first", 8), Some(EnterAction::Insert("\n2) ".into())));
        assert_eq!(enter_in_list("> quoted", 8), Some(EnterAction::Insert("\n> ".into())));
        assert_eq!(enter_in_list("> - in quote", 12), Some(EnterAction::Insert("\n> - ".into())));
        // An empty item ends the list.
        assert_eq!(enter_in_list("- ", 2), Some(EnterAction::EndList(String::new())));
        assert_eq!(enter_in_list("  - [ ] ", 8), Some(EnterAction::EndList("  ".into())));
        assert_eq!(enter_in_list("> ", 2), Some(EnterAction::EndList(String::new())));
        // Not lists.
        assert_eq!(enter_in_list("plain", 5), None);
        assert_eq!(enter_in_list("---", 3), None);
        assert_eq!(enter_in_list("-not", 4), None);
        assert_eq!(enter_in_list("2020. was a year", 3), None, "the caret before the marker's end");
    }

    #[test]
    fn list_buttons_add_switch_and_remove_prefixes() {
        let lines = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(toggle_prefix(&lines(&["a", "", "b"]), LinePrefix::Bullet), lines(&["- a", "", "- b"]));
        assert_eq!(toggle_prefix(&lines(&["- a", "- b"]), LinePrefix::Bullet), lines(&["a", "b"]));
        assert_eq!(toggle_prefix(&lines(&["- a", "  - b"]), LinePrefix::Numbered), lines(&["1. a", "  2. b"]));
        assert_eq!(toggle_prefix(&lines(&["1. a", "2. b"]), LinePrefix::Task), lines(&["- [ ] a", "- [ ] b"]));
        assert_eq!(toggle_prefix(&lines(&["- [x] a"]), LinePrefix::Task), lines(&["a"]));
        assert_eq!(toggle_prefix(&lines(&["a", "- b"]), LinePrefix::Quote), lines(&["> a", "> - b"]));
        assert_eq!(toggle_prefix(&lines(&["> a", "> - b"]), LinePrefix::Quote), lines(&["a", "- b"]));
    }

    #[test]
    fn headings_links_and_tables_are_edited() {
        assert_eq!(set_heading("Title", 2), "## Title");
        assert_eq!(set_heading("### Title", 1), "# Title");
        assert_eq!(set_heading("## Title", 0), "Title");
        assert_eq!(set_heading("#hashtag", 1), "# #hashtag");
        assert_eq!((heading_of("## A"), heading_of("#tag"), heading_of("plain")), (2, 0, 0));
        assert_eq!(link_for("docs"), ("[docs](url)".to_string(), 7..10));
        assert_eq!(link_for("https://x.y"), ("[](https://x.y)".to_string(), 1..1));
        let lines: Vec<String> = ["intro", "| Name | Value |", "|:-|-:|", "| a | 12345 |", "|b|c|", "", "after"].iter().map(|s| s.to_string()).collect();
        assert_eq!(table_around(&lines, 3), Some(1..5));
        assert_eq!(table_around(&lines, 0), None);
        let formatted = format_table(&lines[1..5]);
        assert_eq!(formatted, vec!["| Name | Value |", "|:-----|------:|", "| a    | 12345 |", "| b    |     c |"]);
        assert_eq!(cell_index(&formatted[2], 3), 0);
        assert_eq!(cell_index(&formatted[2], 9), 1);
        assert_eq!(cell_start(&formatted[2], 1), Some(9));
        assert_eq!(table_cells("| a \\| b | `x|y` |"), Some(vec!["a \\| b".to_string(), "`x|y`".to_string()]));
        assert!(table_template(2, 1).starts_with("| Column 1 | Column 2 |\n"));
    }

    #[test]
    fn export_makes_a_page() {
        let html = to_html("# Hi & bye\n\n- [x] done\n", "Notes & more");
        assert!(html.contains("<title>Notes &amp; more</title>"));
        assert!(html.contains("<h1>Hi &amp; bye</h1>"));
        assert!(html.contains("checkbox"), "{html}");
    }
}
