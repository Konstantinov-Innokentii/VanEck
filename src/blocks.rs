//! Splits an agent's reply or file edit into Blocks: paragraphs, fenced code
//! snippets, and artifact element captions.

use std::ops::Range;
use std::path::Path;

use memchr::memmem::Finder;
use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};
use scraper::{ElementRef, Html, Node};

use crate::text::normalize;

/// How the text of a file edit is structured.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Markdown,
    Html,
    Code,
}

impl Kind {
    pub fn of(path: &Path) -> Self {
        let extension = path.extension().and_then(|e| e.to_str()).unwrap_or("");
        match extension.to_ascii_lowercase().as_str() {
            "md" | "mdx" | "markdown" | "txt" | "rst" => Self::Markdown,
            "html" | "htm" | "xhtml" | "svg" => Self::Html,
            _ => Self::Code,
        }
    }
}

/// One Block of an agent's output.
#[derive(Clone, Debug)]
pub struct Block {
    pub heading: Option<String>,
    /// Sentences, or lines of code.
    units: Vec<String>,
    /// Normalised units joined together, as they read on screen.
    shown: String,
    /// Where each unit starts in `shown`.
    starts: Vec<usize>,
    /// Normalised source, when it differs from what is shown.
    source: Option<String>,
}

impl Block {
    fn new(heading: Option<String>, body: Vec<String>, source: Option<&str>) -> Option<Self> {
        let (mut units, mut shown, mut starts) = (Vec::new(), String::new(), Vec::new());
        // A heading that is part of the first sentence is already in the body.
        let lead = heading
            .iter()
            .filter(|h| !body.first().is_some_and(|b| b.starts_with(h.as_str())))
            .cloned()
            .collect::<Vec<_>>();
        for unit in lead.into_iter().chain(body) {
            let text = normalize(&unit);
            if text.is_empty() {
                continue;
            }
            if shown.ends_with(char::is_alphanumeric) && text.starts_with(char::is_alphanumeric) {
                shown.push(' ');
            }
            starts.push(shown.len());
            shown.push_str(&text);
            units.push(unit);
        }
        let source = source.map(normalize).filter(|s| *s != shown);
        shown.contains(char::is_alphanumeric).then_some(Self {
            heading,
            units,
            shown,
            starts,
            source,
        })
    }

    /// The normalised text, which identifies the Block within its file.
    pub fn key(&self) -> &str {
        &self.shown
    }

    /// The first unit of the Block's own text.
    pub fn opening(&self) -> &str {
        &self.units[0]
    }

    pub fn unit(&self, index: usize) -> &str {
        &self.units[index]
    }

    /// Finds a normalised line in the Block and returns the unit it falls in.
    pub fn find(&self, line: &Line) -> Option<usize> {
        let middle = line.text.len() / 2;
        let at = match line.position(&self.shown) {
            Some(at) => at + middle,
            None => {
                let source = self.source.as_deref()?;
                // The source only adds markup, so relative positions agree.
                (line.position(source)? + middle) * self.shown.len() / source.len()
            }
        };
        let unit = self.starts.partition_point(|&start| start <= at).max(1) - 1;
        let is_heading = self.heading.as_ref() == Some(&self.units[unit]);
        Some(if is_heading && unit + 1 < self.units.len() {
            unit + 1
        } else {
            unit
        })
    }
}

/// A recognised line prepared for searching many Blocks.
pub struct Line<'a> {
    text: &'a str,
    finder: Finder<'a>,
    /// Too short to be trusted inside a longer word: "art" is not "start".
    whole_words: bool,
}

impl<'a> Line<'a> {
    const DISTINCTIVE: usize = 8;

    /// `text` must be normalised. Returns none when it holds no letters or digits.
    pub fn new(text: &'a str) -> Option<Self> {
        let letters = text.chars().filter(|c| c.is_alphanumeric()).count();
        (letters > 0).then(|| Self {
            text,
            finder: Finder::new(text),
            whole_words: letters < Self::DISTINCTIVE,
        })
    }

    fn position(&self, haystack: &str) -> Option<usize> {
        self.finder.find_iter(haystack.as_bytes()).find(|&at| {
            let (before, after) = (&haystack[..at], &haystack[at + self.text.len()..]);
            let splits_word = |left: &str, right: &str| {
                left.ends_with(char::is_alphanumeric) && right.starts_with(char::is_alphanumeric)
            };
            !self.whole_words || !(splits_word(before, self.text) || splits_word(self.text, after))
        })
    }
}

/// Splits `text` into Blocks. With `changed`, keeps only Blocks touching one of
/// those byte ranges, so that a diff's context lines do not count as edits.
pub fn split(kind: Kind, text: &str, changed: Option<&[Range<usize>]>) -> Vec<Block> {
    let touched = |range: &Range<usize>| {
        changed.is_none_or(|changed| {
            changed
                .iter()
                .any(|c| c.start < range.end && range.start < c.end)
        })
    };
    match kind {
        Kind::Markdown => markdown(text, &touched),
        Kind::Code => code(text, &touched),
        Kind::Html => match changed {
            None => html(text),
            Some(changed) => {
                let added: Vec<&str> = changed.iter().map(|r| &text[r.clone()]).collect();
                html(&added.join("\n"))
            }
        },
    }
}

/// Blank-line separated paragraphs of a source file.
fn code(text: &str, touched: &dyn Fn(&Range<usize>) -> bool) -> Vec<Block> {
    let mut blocks = Vec::new();
    let mut lines: Vec<String> = Vec::new();
    let (mut start, mut at) = (0, 0);
    for line in text.split_inclusive('\n').chain(["\n"]) {
        if line.trim().is_empty() {
            let lines = std::mem::take(&mut lines);
            if !lines.is_empty() && touched(&(start..at)) {
                blocks.extend(Block::new(None, lines, None));
            }
        } else {
            if lines.is_empty() {
                start = at;
            }
            lines.push(line.trim().to_owned());
        }
        at += line.len();
    }
    blocks
}

fn markdown(text: &str, touched: &dyn Fn(&Range<usize>) -> bool) -> Vec<Block> {
    #[derive(Clone, Copy, PartialEq)]
    enum Leaf {
        Prose,
        Code,
        Heading,
        Row,
    }

    struct Open {
        leaf: Leaf,
        text: String,
        /// Grows with the text: an item's own range would cover nested lists.
        range: Range<usize>,
        /// Length of bold text the Block opens with.
        bold: Option<usize>,
    }

    impl Open {
        fn new(leaf: Leaf, start: usize) -> Self {
            Self {
                leaf,
                text: String::new(),
                range: start..start,
                bold: None,
            }
        }
    }

    let mut blocks = Vec::new();
    let mut open: Option<Open> = None;
    let mut heading: Option<(String, Range<usize>)> = None;

    let mut close = |open: Option<Open>, heading: &mut Option<(String, Range<usize>)>| {
        let Some(open) = open.filter(|o| !o.text.trim().is_empty()) else {
            return;
        };
        let alone = |(title, range): (String, Range<usize>)| {
            touched(&range).then(|| Block::new(Some(title), Vec::new(), Some(&text[range])))?
        };
        if open.leaf == Leaf::Heading {
            // A heading followed by another heading has no paragraph to join.
            blocks.extend(heading.take().and_then(alone));
            *heading = Some((open.text.trim().to_owned(), open.range));
            return;
        }
        let above = heading.take();
        let range = above.as_ref().map_or(open.range.start, |(_, r)| r.start)..open.range.end;
        if !touched(&range) {
            return;
        }
        let bold = open.bold.map(|end| open.text[..end].trim());
        let title = above.map(|(title, _)| title).or_else(|| {
            let bold = bold?.trim_end_matches(['.', ':']);
            (bold.len() < open.text.trim().len() && bold.chars().count() <= 60 && !bold.is_empty())
                .then(|| bold.to_owned())
        });
        let units = match open.leaf {
            Leaf::Code => open.text.lines().map(|l| l.trim().to_owned()).collect(),
            Leaf::Row => vec![open.text.trim().to_owned()],
            _ => sentences(&open.text),
        };
        blocks.extend(Block::new(title, units, Some(&text[range])));
    };

    let options =
        Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS;
    for (event, range) in Parser::new_ext(text, options).into_offset_iter() {
        let leaf = match &event {
            Event::Start(Tag::Paragraph | Tag::Item) => Some(Leaf::Prose),
            Event::Start(Tag::CodeBlock(_)) => Some(Leaf::Code),
            Event::Start(Tag::Heading { .. }) => Some(Leaf::Heading),
            Event::Start(Tag::TableHead | Tag::TableRow) => Some(Leaf::Row),
            _ => None,
        };
        if let Some(leaf) = leaf {
            close(open.take(), &mut heading);
            open = Some(Open::new(leaf, range.start));
            continue;
        }
        // Text of a list item can continue after a nested list.
        if open.is_none() && matches!(event, Event::Text(_) | Event::Code(_)) {
            open = Some(Open::new(Leaf::Prose, range.start));
        }
        match event {
            Event::Start(Tag::List(_)) => close(open.take(), &mut heading),
            Event::End(
                TagEnd::Paragraph
                | TagEnd::Item
                | TagEnd::CodeBlock
                | TagEnd::Heading(_)
                | TagEnd::TableHead
                | TagEnd::TableRow,
            ) => close(open.take(), &mut heading),
            event => {
                let Some(open) = &mut open else { continue };
                open.range.end = open.range.end.max(range.end);
                match event {
                    Event::Text(t) | Event::Code(t) => open.text.push_str(&t),
                    Event::SoftBreak | Event::HardBreak | Event::End(TagEnd::TableCell) => {
                        open.text.push(' ');
                    }
                    Event::Start(Tag::Strong) if open.text.trim().is_empty() => {
                        open.bold = Some(0);
                    }
                    Event::End(TagEnd::Strong) if open.bold == Some(0) => {
                        open.bold = Some(open.text.len());
                    }
                    _ => {}
                }
            }
        }
    }
    close(open.take(), &mut heading);
    if let Some((title, range)) = heading.take()
        && touched(&range)
    {
        blocks.extend(Block::new(Some(title), Vec::new(), Some(&text[range])));
    }
    blocks
}

/// Captions of page elements, plus the code of inline scripts, whose string
/// literals often become captions when the page runs.
fn html(text: &str) -> Vec<Block> {
    #[derive(Default)]
    struct Page {
        blocks: Vec<Block>,
        heading: Option<String>,
        caption: String,
    }

    impl Page {
        fn close(&mut self) {
            let caption = std::mem::take(&mut self.caption);
            if !caption.trim().is_empty() {
                let units = sentences(&caption);
                self.blocks
                    .extend(Block::new(self.heading.take(), units, None));
            }
        }

        fn walk(&mut self, element: ElementRef, depth: usize) {
            // Deeper nesting than any real page; protects the stack.
            if depth > 200 {
                return;
            }
            let name = element.value().name();
            match name {
                "style" | "template" | "noscript" => return,
                "script" | "pre" => {
                    self.close();
                    let text: String = element.text().collect();
                    if name == "script" {
                        self.blocks.extend(code(&text, &|_| true));
                    } else {
                        let lines = text.lines().map(|l| l.trim().to_owned()).collect();
                        self.blocks
                            .extend(Block::new(self.heading.take(), lines, None));
                    }
                    return;
                }
                _ => {}
            }
            let inline = matches!(
                name,
                "a" | "abbr"
                    | "b"
                    | "br"
                    | "cite"
                    | "code"
                    | "em"
                    | "i"
                    | "kbd"
                    | "mark"
                    | "q"
                    | "s"
                    | "samp"
                    | "small"
                    | "span"
                    | "strong"
                    | "sub"
                    | "sup"
                    | "time"
                    | "tspan"
                    | "u"
                    | "var"
            );
            if !inline {
                self.close();
            }
            for child in element.children() {
                match child.value() {
                    Node::Text(text) => self.caption.push_str(text),
                    Node::Element(_) => {
                        self.walk(ElementRef::wrap(child).expect("an element"), depth + 1);
                    }
                    _ => {}
                }
            }
            if name == "br" {
                self.caption.push(' ');
            }
            if matches!(name, "h1" | "h2" | "h3" | "h4" | "h5" | "h6") {
                let title = collapse(&std::mem::take(&mut self.caption));
                if let Some(earlier) = self.heading.replace(title) {
                    self.blocks
                        .extend(Block::new(Some(earlier), Vec::new(), None));
                }
            } else if !inline {
                self.close();
            }
        }
    }

    let mut page = Page::default();
    page.walk(Html::parse_document(text).root_element(), 0);
    page.close();
    if let Some(title) = page.heading.take() {
        page.blocks
            .extend(Block::new(Some(title), Vec::new(), None));
    }
    page.blocks
}

fn collapse(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn sentences(text: &str) -> Vec<String> {
    let text = collapse(text);
    let mut out = Vec::new();
    let mut start = 0;
    for (at, c) in text.char_indices() {
        if !matches!(c, '.' | '!' | '?' | '…') {
            continue;
        }
        let rest = &text[at + c.len_utf8()..];
        let next = rest.strip_prefix(' ').and_then(|r| r.chars().next());
        if next.is_some_and(|n| !n.is_lowercase()) {
            out.push(text[start..at + c.len_utf8()].to_owned());
            start = at + c.len_utf8() + 1;
        }
    }
    if start < text.len() {
        out.push(text[start..].to_owned());
    }
    out
}
