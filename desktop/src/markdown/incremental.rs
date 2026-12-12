use std::borrow::Cow;
use std::ops::Range;
use std::sync::Arc;

use gpui::SharedString;
use pulldown_cmark::{Alignment, CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd};
use sha2::{Digest as _, Sha256};

#[derive(Debug, Clone, PartialEq)]
pub enum InlineSpan {
    Text(String),
    Code(String),
    Strong(String),
    Emphasis(String),
    Strikethrough(String),
    Link { label: String, url: String },
    Image { alt: String, url: String },
    LineBreak,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CellAlign {
    Left,
    Center,
    Right,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodeTokenKind {
    Comment,
    String,
    Keyword,
    Number,
}

#[derive(Debug, Clone, PartialEq)]
pub enum MdBlock {
    Heading {
        level: u8,
        spans: Vec<InlineSpan>,
    },
    Paragraph {
        spans: Vec<InlineSpan>,
    },
    CodeBlock {
        language: String,
        code: SharedString,
        line_count: usize,
        tokens: Arc<[(Range<usize>, CodeTokenKind)]>,
        source_hash: Option<SharedString>,
    },
    BlockQuote {
        blocks: Vec<MdBlock>,
    },
    List {
        start: Option<u64>,
        items: Vec<Vec<MdBlock>>,
    },
    Table {
        headers: Arc<[Vec<InlineSpan>]>,
        alignments: Arc<[CellAlign]>,
        rows: Arc<[Vec<Vec<InlineSpan>>]>,
        col_weights: Arc<[f32]>,
    },
    ThematicBreak,
}

pub fn tokenize_code_block(code: &str, language: &str) -> Arc<[(Range<usize>, CodeTokenKind)]> {
    let lang_lower = language.trim().to_ascii_lowercase();
    if matches!(lang_lower.as_str(), "diff" | "patch") {
        return Arc::from([]);
    }
    let mut chars = code.char_indices().peekable();
    let mut tokens = Vec::new();
    let hash_comment = matches!(
        lang_lower.as_str(),
        "sh" | "bash"
            | "zsh"
            | "shell"
            | "python"
            | "py"
            | "yaml"
            | "yml"
            | "toml"
            | "powershell"
            | "ps1"
    );
    while let Some((start, ch)) = chars.next() {
        let kind = if (ch == '#' && hash_comment)
            || (ch == '/' && !hash_comment && chars.peek().is_some_and(|(_, next)| *next == '/'))
        {
            while chars.peek().is_some_and(|(_, next)| *next != '\n') {
                chars.next();
            }
            CodeTokenKind::Comment
        } else if matches!(ch, '"' | '\'' | '`') {
            let mut escape = false;
            while let Some((_, next)) = chars.next() {
                if !escape && next == ch {
                    break;
                }
                escape = !escape && next == '\\';
            }
            CodeTokenKind::String
        } else if ch.is_alphabetic() || ch == '_' {
            while chars
                .peek()
                .is_some_and(|(_, ch)| ch.is_alphanumeric() || *ch == '_')
            {
                chars.next();
            }
            let end = chars.peek().map_or(code.len(), |(i, _)| *i);
            if !matches!(
                &code[start..end],
                "as" | "async"
                    | "await"
                    | "break"
                    | "case"
                    | "class"
                    | "const"
                    | "continue"
                    | "def"
                    | "else"
                    | "enum"
                    | "export"
                    | "false"
                    | "fn"
                    | "for"
                    | "from"
                    | "func"
                    | "if"
                    | "impl"
                    | "import"
                    | "in"
                    | "interface"
                    | "let"
                    | "match"
                    | "mod"
                    | "mut"
                    | "new"
                    | "nil"
                    | "None"
                    | "null"
                    | "package"
                    | "pub"
                    | "return"
                    | "struct"
                    | "switch"
                    | "throw"
                    | "trait"
                    | "true"
                    | "type"
                    | "use"
                    | "var"
                    | "while"
            ) {
                continue;
            }
            CodeTokenKind::Keyword
        } else if ch.is_ascii_digit() {
            while chars
                .peek()
                .is_some_and(|(_, ch)| ch.is_ascii_digit() || *ch == '_' || *ch == '.')
            {
                chars.next();
            }
            CodeTokenKind::Number
        } else {
            continue;
        };
        let end = chars.peek().map_or(code.len(), |(i, _)| *i);
        tokens.push((start..end, kind));
    }
    Arc::from(tokens)
}

/// Estimates relative column display weights so long columns receive more horizontal
/// breathing room instead of forcing rigid equal-width splits.
pub fn estimate_table_column_weights(
    headers: &[Vec<InlineSpan>],
    rows: &[Vec<Vec<InlineSpan>>],
) -> Arc<[f32]> {
    let col_count = headers
        .len()
        .max(rows.iter().map(|r| r.len()).max().unwrap_or(0))
        .max(1);
    let mut weights = vec![1.0_f32; col_count];
    let display_len = |spans: &[InlineSpan]| -> usize {
        spans
            .iter()
            .map(|span| match span {
                InlineSpan::Text(text)
                | InlineSpan::Strong(text)
                | InlineSpan::Emphasis(text)
                | InlineSpan::Strikethrough(text)
                | InlineSpan::Code(text)
                | InlineSpan::Link { label: text, .. }
                | InlineSpan::Image { alt: text, .. } => text
                    .chars()
                    .map(|ch| if ch.is_ascii() { 1 } else { 2 })
                    .sum(),
                InlineSpan::LineBreak => 1,
            })
            .sum()
    };
    for col in 0..col_count {
        let mut score = headers.get(col).map(|h| display_len(h)).unwrap_or(4);
        for row in rows.iter().take(12) {
            if let Some(cell) = row.get(col) {
                score = score.max(display_len(cell).min(48));
            }
        }
        // Softly compress the ratio into [0.85, 2.8] so short labels stay readable
        // while wide columns get ~2.5x–3x space and wrap cleanly.
        let normalized = ((score as f32).sqrt() / 2.6).clamp(0.85, 2.8);
        weights[col] = normalized;
    }
    Arc::from(weights)
}

/// Incremental block-level Markdown document.
///
/// While streaming tokens arrive, already-closed top-level blocks are frozen
/// inside `committed` and never re-parsed; only the trailing open buffer is
/// parsed for live display.
#[derive(Debug, Clone, Default)]
pub struct IncrementalMarkdownDoc {
    raw_full: String,
    committed_offset: usize,
    committed: Vec<MdBlock>,
    tail: Vec<MdBlock>,
    parse_calls_on_committed: usize,
}

impl IncrementalMarkdownDoc {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn from_complete(markdown: &str) -> Self {
        let mut doc = Self::new();
        doc.replace_all(markdown);
        doc
    }

    /// Replaces the document cleanly (used when a canonical non-partial event arrives).
    pub fn replace_all(&mut self, markdown: &str) {
        if self.raw_full == markdown {
            self.finalize();
            return;
        }
        self.raw_full = markdown.to_string();
        self.committed_offset = self.raw_full.len();
        self.committed = parse_blocks(markdown);
        self.tail.clear();
    }

    /// Appends a streaming delta and only parses newly closed blocks + active tail.
    pub fn push_delta(&mut self, delta: &str) {
        if delta.is_empty() {
            return;
        }
        self.raw_full.push_str(delta);
        if delta.contains('\n') {
            self.advance_committed_boundary();
        }
        let active_slice = &self.raw_full[self.committed_offset..];
        self.tail = if active_slice.trim().is_empty() {
            Vec::new()
        } else {
            parse_blocks(active_slice)
        };
    }

    /// Freezes any remaining tail into `committed` once streaming completes.
    pub fn finalize(&mut self) {
        if self.committed_offset < self.raw_full.len() {
            let slice = &self.raw_full[self.committed_offset..];
            if !slice.trim().is_empty() {
                self.committed.extend(parse_blocks(slice));
                self.parse_calls_on_committed += 1;
            }
            self.committed_offset = self.raw_full.len();
            self.tail.clear();
        }
    }

    pub fn committed_blocks(&self) -> &[MdBlock] {
        &self.committed
    }

    pub fn tail_blocks(&self) -> &[MdBlock] {
        &self.tail
    }

    /// Whether the uncommitted streaming tail still has an open code fence.
    pub fn has_open_fence(&self) -> bool {
        let mut fence = None;
        for line in self.raw_full[self.committed_offset..].lines() {
            let trimmed = line.trim_start();
            match fence {
                Some((ch, len)) if is_closing_fence(trimmed, ch, len) => fence = None,
                None => fence = parse_opening_fence(trimmed),
                _ => {}
            }
        }
        fence.is_some()
    }

    pub fn all_blocks(&self) -> impl Iterator<Item = &MdBlock> {
        self.committed.iter().chain(self.tail.iter())
    }

    pub fn raw_text(&self) -> &str {
        &self.raw_full
    }

    /// Finds safe top-level block boundaries (`\n\n` outside fenced code blocks)
    /// so completed blocks can be committed once and never re-parsed.
    fn advance_committed_boundary(&mut self) {
        let remainder = &self.raw_full[self.committed_offset..];
        let Some(split_rel) = find_safe_commit_offset(remainder) else {
            return;
        };
        if split_rel == 0 {
            return;
        }
        let closed_chunk = &remainder[..split_rel];
        if !closed_chunk.trim().is_empty() {
            self.committed.extend(parse_blocks(closed_chunk));
            self.parse_calls_on_committed += 1;
        }
        self.committed_offset += split_rel;
    }
}

/// Scans `text` line-by-line tracking fenced code blocks (``` / ~~~) and returns
/// the byte offset right after the last blank-line block separator outside any
/// open fence.
fn find_safe_commit_offset(text: &str) -> Option<usize> {
    let mut in_fence: Option<(char, usize)> = None;
    let mut last_safe: Option<usize> = None;
    let mut offset = 0usize;
    let mut prev_non_empty = false;

    for raw_line in text.split_inclusive('\n') {
        let line_len = raw_line.len();
        let trimmed = raw_line.trim();

        if let Some((fence_char, fence_len)) = in_fence {
            if is_closing_fence(trimmed, fence_char, fence_len) {
                in_fence = None;
                prev_non_empty = true;
            }
        } else if let Some(opened) = parse_opening_fence(trimmed) {
            in_fence = Some(opened);
            prev_non_empty = true;
        } else if trimmed.is_empty() && raw_line.ends_with('\n') {
            if prev_non_empty {
                last_safe = Some(offset + line_len);
                prev_non_empty = false;
            }
        } else {
            prev_non_empty = true;
        }

        offset += line_len;
    }
    let mut last_safe = last_safe?;
    // Blank lines can belong to loose lists and indented code. Keep the
    // containing block open until a later separator proves it has ended.
    for (event, range) in parser(text).into_offset_iter() {
        if range.start >= last_safe {
            continue;
        }
        if matches!(
            event,
            Event::Start(
                Tag::List(_) | Tag::BlockQuote(_) | Tag::CodeBlock(CodeBlockKind::Indented)
            )
        ) && (range.end >= last_safe || text[range.end..last_safe].trim().is_empty())
        {
            last_safe = range.start;
        }
    }
    (last_safe > 0).then_some(last_safe)
}

fn parse_opening_fence(trimmed: &str) -> Option<(char, usize)> {
    let first = trimmed.chars().next()?;
    if first != '`' && first != '~' {
        return None;
    }
    let count = trimmed.chars().take_while(|&c| c == first).count();
    if count >= 3 {
        Some((first, count))
    } else {
        None
    }
}

fn is_closing_fence(trimmed: &str, fence_char: char, min_len: usize) -> bool {
    let count = trimmed.chars().take_while(|&c| c == fence_char).count();
    count >= min_len && trimmed[count..].trim().is_empty()
}

fn parser(markdown: &str) -> Parser<'_> {
    Parser::new_ext(
        markdown,
        Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS,
    )
}

fn flush_paragraph(spans: &mut Vec<InlineSpan>, blocks: &mut Vec<MdBlock>) {
    if !spans.is_empty() {
        blocks.push(MdBlock::Paragraph {
            spans: std::mem::take(spans),
        });
    }
}

fn normalize_markdown_image_destinations(markdown: &str) -> Cow<'_, str> {
    if !markdown.contains("![") {
        return Cow::Borrowed(markdown);
    }

    let mut out = String::with_capacity(markdown.len() + 16);
    let mut changed = false;
    let mut in_fence: Option<(char, usize)> = None;

    for raw_line in markdown.split_inclusive('\n') {
        let trimmed = raw_line.trim();
        if let Some((fence_char, fence_len)) = in_fence {
            if is_closing_fence(trimmed, fence_char, fence_len) {
                in_fence = None;
            }
            out.push_str(raw_line);
            continue;
        }
        if let Some(opened) = parse_opening_fence(trimmed) {
            in_fence = Some(opened);
            out.push_str(raw_line);
            continue;
        }

        if !raw_line.contains("![") {
            out.push_str(raw_line);
            continue;
        }

        let normalized = normalize_line_image_destinations(raw_line, &mut changed);
        out.push_str(&normalized);
    }

    if changed {
        Cow::Owned(out)
    } else {
        Cow::Borrowed(markdown)
    }
}

fn normalize_line_image_destinations<'a>(line: &'a str, changed: &mut bool) -> Cow<'a, str> {
    let bytes = line.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut last_copied = 0usize;
    let mut out = String::new();

    while i < len {
        // Skip inline code spans (`...`).
        if bytes[i] == b'`' {
            let ticks = bytes[i..].iter().take_while(|&&b| b == b'`').count();
            let mut j = i + ticks;
            let mut closed = None;
            while j < len {
                if bytes[j] == b'`' {
                    let run = bytes[j..].iter().take_while(|&&b| b == b'`').count();
                    if run == ticks {
                        closed = Some(j + run);
                        break;
                    }
                    j += run;
                } else {
                    j += 1;
                }
            }
            i = closed.unwrap_or(i + ticks);
            continue;
        }

        if bytes[i] == b'\\' && i + 1 < len {
            i += 2;
            continue;
        }

        if bytes[i] == b'!' && i + 1 < len && bytes[i + 1] == b'[' {
            // Find closing `]` for alt text.
            let mut j = i + 2;
            let mut bracket_depth = 1usize;
            while j < len && bracket_depth > 0 {
                match bytes[j] {
                    b'\\' if j + 1 < len => j += 2,
                    b'[' => {
                        bracket_depth += 1;
                        j += 1;
                    }
                    b']' => {
                        bracket_depth -= 1;
                        j += 1;
                    }
                    b'\n' | b'\r' => break,
                    _ => j += 1,
                }
            }
            if bracket_depth == 0 && j < len && bytes[j] == b'(' {
                let open_paren = j;
                let mut k = open_paren + 1;
                let mut paren_depth = 1usize;
                while k < len && paren_depth > 0 {
                    match bytes[k] {
                        b'\\' if k + 1 < len => k += 2,
                        b'(' => {
                            paren_depth += 1;
                            k += 1;
                        }
                        b')' => {
                            paren_depth -= 1;
                            if paren_depth == 0 {
                                break;
                            }
                            k += 1;
                        }
                        b'\n' | b'\r' => break,
                        _ => k += 1,
                    }
                }
                if paren_depth == 0 {
                    let raw_inner = &line[open_paren + 1..k];
                    if let Some(wrapped) = wrap_spaced_image_destination(raw_inner) {
                        out.push_str(&line[last_copied..=open_paren]);
                        out.push_str(&wrapped);
                        last_copied = k;
                        *changed = true;
                    }
                    i = k + 1;
                    continue;
                }
            }
        }

        i += 1;
    }

    if last_copied == 0 {
        Cow::Borrowed(line)
    } else {
        out.push_str(&line[last_copied..]);
        Cow::Owned(out)
    }
}

fn wrap_spaced_image_destination(raw_inner: &str) -> Option<String> {
    let trimmed = raw_inner.trim();
    if trimmed.is_empty() || trimmed.starts_with('<') || !trimmed.contains(' ') {
        return None;
    }

    let (dest, title_suffix) = split_optional_title(trimmed);
    let dest = dest.trim();
    if !dest.contains(' ')
        || dest.contains('<')
        || dest.contains('>')
        || !looks_like_spaced_image_destination(dest)
    {
        return None;
    }

    Some(format!("<{dest}>{title_suffix}"))
}

fn split_optional_title(trimmed: &str) -> (&str, &str) {
    for quote in ['"', '\''] {
        if let Some(without_end) = trimmed.strip_suffix(quote) {
            if let Some(open_idx) = without_end.rfind(quote) {
                let before = &trimmed[..open_idx];
                if before.ends_with(char::is_whitespace) && !before.trim().is_empty() {
                    let dest = before.trim_end();
                    let suffix = &trimmed[dest.len()..];
                    return (dest, suffix);
                }
            }
        }
    }
    (trimmed, "")
}

fn looks_like_spaced_image_destination(dest: &str) -> bool {
    let lower = dest.to_ascii_lowercase();
    let is_windows_drive = dest.len() >= 3
        && dest.as_bytes()[0].is_ascii_alphabetic()
        && dest.as_bytes()[1] == b':'
        && matches!(dest.as_bytes()[2], b'\\' | b'/');
    if dest.starts_with('/')
        || dest.starts_with("./")
        || dest.starts_with("../")
        || dest.starts_with("~/")
        || is_windows_drive
        || lower.starts_with("file://")
        || lower.starts_with("tuka-media://")
        || lower.starts_with("http://")
        || lower.starts_with("https://")
    {
        return true;
    }
    [
        ".png", ".jpg", ".jpeg", ".webp", ".gif", ".svg", ".bmp", ".avif",
    ]
    .iter()
    .any(|ext| lower.ends_with(ext))
}

pub fn parse_blocks(markdown: &str) -> Vec<MdBlock> {
    let normalized = normalize_markdown_image_destinations(markdown);
    let markdown = normalized.as_ref();
    // Each item and quote owns its blocks. A child container can therefore
    // finish without replacing its parent's text or changing its order.
    let mut parents = Vec::new();
    let mut lists = Vec::<(Option<u64>, Vec<Vec<MdBlock>>)>::new();
    let mut blocks = Vec::new();
    let mut spans = Vec::new();
    let mut heading = 0;
    let mut code_block: Option<(String, String)> = None;
    let mut table = (Vec::new(), Vec::new(), Vec::new());
    let mut row = Vec::new();
    let mut strong = 0usize;
    let mut emphasis = 0usize;
    let mut strike = 0usize;
    let mut link: Option<(String, String)> = None;
    let mut image: Option<(String, String)> = None;

    for event in parser(markdown) {
        match event {
            Event::Start(tag) => match tag {
                Tag::Heading { level, .. } => heading = heading_level_u8(level),
                Tag::List(start) => {
                    flush_paragraph(&mut spans, &mut blocks);
                    lists.push((start, Vec::new()));
                }
                Tag::Item | Tag::BlockQuote(_) => {
                    flush_paragraph(&mut spans, &mut blocks);
                    parents.push(std::mem::take(&mut blocks));
                }
                Tag::CodeBlock(kind) => {
                    flush_paragraph(&mut spans, &mut blocks);
                    let language = match kind {
                        CodeBlockKind::Fenced(info) => {
                            info.split_whitespace().next().unwrap_or("").to_owned()
                        }
                        CodeBlockKind::Indented => String::new(),
                    };
                    code_block = Some((language, String::new()));
                }
                Tag::Table(alignments) => {
                    flush_paragraph(&mut spans, &mut blocks);
                    table.1 = alignments
                        .into_iter()
                        .map(|alignment| match alignment {
                            Alignment::Center => CellAlign::Center,
                            Alignment::Right => CellAlign::Right,
                            _ => CellAlign::Left,
                        })
                        .collect();
                }
                Tag::Strong => strong += 1,
                Tag::Emphasis => emphasis += 1,
                Tag::Strikethrough => strike += 1,
                Tag::Link { dest_url, .. } => link = Some((String::new(), dest_url.into_string())),
                Tag::Image { dest_url, .. } => {
                    image = Some((String::new(), dest_url.into_string()))
                }
                _ => {}
            },
            Event::End(tag) => match tag {
                TagEnd::Heading(_) => blocks.push(MdBlock::Heading {
                    level: heading,
                    spans: std::mem::take(&mut spans),
                }),
                TagEnd::Paragraph => flush_paragraph(&mut spans, &mut blocks),
                TagEnd::Item => {
                    flush_paragraph(&mut spans, &mut blocks);
                    if let (Some(parent), Some((_, items))) = (parents.pop(), lists.last_mut()) {
                        items.push(std::mem::replace(&mut blocks, parent));
                    }
                }
                TagEnd::List(_) => {
                    if let Some((start, items)) = lists.pop() {
                        blocks.push(MdBlock::List { start, items });
                    }
                }
                TagEnd::BlockQuote(_) => {
                    flush_paragraph(&mut spans, &mut blocks);
                    if let Some(parent) = parents.pop() {
                        let children = std::mem::replace(&mut blocks, parent);
                        blocks.push(MdBlock::BlockQuote { blocks: children });
                    }
                }
                TagEnd::CodeBlock => {
                    if let Some((language, code)) = code_block.take() {
                        let line_count = code.lines().count();
                        let tokens = tokenize_code_block(&code, &language);
                        let source_hash = language
                            .trim()
                            .eq_ignore_ascii_case("mermaid")
                            .then(|| SharedString::from(format!("{:x}", Sha256::digest(&code))));
                        blocks.push(MdBlock::CodeBlock {
                            language,
                            code: SharedString::from(code),
                            line_count,
                            tokens,
                            source_hash,
                        });
                    }
                }
                TagEnd::TableCell => row.push(std::mem::take(&mut spans)),
                TagEnd::TableHead => table.0 = std::mem::take(&mut row),
                TagEnd::TableRow => table.2.push(std::mem::take(&mut row)),
                TagEnd::Table => {
                    let (headers, alignments, rows) = std::mem::take(&mut table);
                    let col_weights = estimate_table_column_weights(&headers, &rows);
                    blocks.push(MdBlock::Table {
                        headers: Arc::from(headers),
                        alignments: Arc::from(alignments),
                        rows: Arc::from(rows),
                        col_weights,
                    });
                }
                TagEnd::Strong => strong = strong.saturating_sub(1),
                TagEnd::Emphasis => emphasis = emphasis.saturating_sub(1),
                TagEnd::Strikethrough => strike = strike.saturating_sub(1),
                TagEnd::Link => {
                    if let Some((label, url)) = link.take() {
                        let label = if label.is_empty() { url.clone() } else { label };
                        spans.push(InlineSpan::Link { label, url });
                    }
                }
                TagEnd::Image => {
                    if let Some((alt, url)) = image.take() {
                        spans.push(InlineSpan::Image { alt, url });
                    }
                }
                _ => {}
            },
            Event::Text(ref text) | Event::Code(ref text) => {
                if let Some((_, code)) = &mut code_block {
                    code.push_str(text);
                } else if let Some((alt, _)) = &mut image {
                    alt.push_str(text);
                } else if let Some((label, _)) = &mut link {
                    label.push_str(text);
                } else {
                    let span = if matches!(event, Event::Code(_)) {
                        InlineSpan::Code
                    } else if strike > 0 {
                        InlineSpan::Strikethrough
                    } else if strong > 0 {
                        InlineSpan::Strong
                    } else if emphasis > 0 {
                        InlineSpan::Emphasis
                    } else {
                        InlineSpan::Text
                    };
                    spans.push(span(text.to_string()));
                }
            }
            Event::SoftBreak | Event::HardBreak => {
                if let Some((label, _)) = image.as_mut().or(link.as_mut()) {
                    label.push(' ');
                } else {
                    spans.push(InlineSpan::LineBreak);
                }
            }
            Event::Rule => {
                flush_paragraph(&mut spans, &mut blocks);
                blocks.push(MdBlock::ThematicBreak);
            }
            Event::TaskListMarker(checked) => spans.push(InlineSpan::Text(
                if checked { "[x] " } else { "[ ] " }.into(),
            )),
            _ => {}
        }
    }
    flush_paragraph(&mut spans, &mut blocks);
    blocks
}

fn heading_level_u8(level: HeadingLevel) -> u8 {
    match level {
        HeadingLevel::H1 => 1,
        HeadingLevel::H2 => 2,
        HeadingLevel::H3 => 3,
        HeadingLevel::H4 => 4,
        HeadingLevel::H5 => 5,
        HeadingLevel::H6 => 6,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tracks_open_fence_until_matching_close_or_finalize() {
        let mut doc = IncrementalMarkdownDoc::new();
        doc.push_delta("Intro\n\n");
        assert!(!doc.has_open_fence());
        doc.push_delta("  ````MeRmAiD\nflowchart TB\nA --> B\n\n");
        assert!(doc.has_open_fence());
        doc.push_delta("~~~\n```\n```` trailing text\n");
        assert!(doc.has_open_fence());
        doc.push_delta("````");
        assert!(!doc.has_open_fence());

        let mut doc = IncrementalMarkdownDoc::new();
        doc.push_delta("~~~mermaid\nflowchart TB\nA --> B");
        assert!(doc.has_open_fence());
        doc.finalize();
        assert!(!doc.has_open_fence());
        assert!(matches!(doc.committed_blocks(), [MdBlock::CodeBlock { .. }]));
    }

    #[test]
    fn nested_lists_keep_numbering_and_item_content_across_streaming() {
        let text = "Intro\n\n3. Parent\n\n   7. Child\n\n   After child\n4. Sibling\n\nEnd.";
        let expected = parse_blocks(text);
        let MdBlock::List {
            start: Some(3),
            items,
        } = &expected[1]
        else {
            panic!("outer list: {expected:?}")
        };
        assert_eq!(items.len(), 2);
        assert!(
            matches!(
                items[0].as_slice(),
                [
                    MdBlock::Paragraph { .. },
                    MdBlock::List { start: Some(7), .. },
                    MdBlock::Paragraph { .. }
                ]
            ),
            "{:?}",
            items[0]
        );
        let mut doc = IncrementalMarkdownDoc::new();
        for ch in text.chars() {
            doc.push_delta(ch.encode_utf8(&mut [0; 4]));
        }
        doc.finalize();
        assert_eq!(doc.all_blocks().cloned().collect::<Vec<_>>(), expected);
    }

    #[test]
    fn table_cells_keep_rich_runs_and_do_not_leak_links() {
        let blocks = parse_blocks(
            "| **Title** |\n| --- |\n| [link](https://example.org) *italic* `code` |\n\nNext.",
        );
        let MdBlock::Table { headers, rows, .. } = &blocks[0] else {
            panic!("expected table")
        };
        assert_eq!(headers[0], [InlineSpan::Strong("Title".into())]);
        assert!(
            matches!(&rows[0][0][0], InlineSpan::Link { url, .. } if url == "https://example.org")
        );
        assert!(rows[0][0].contains(&InlineSpan::Emphasis("italic".into())));
        assert!(rows[0][0].contains(&InlineSpan::Code("code".into())));
        assert_eq!(
            blocks[1],
            MdBlock::Paragraph {
                spans: vec![InlineSpan::Text("Next.".into())]
            }
        );
    }

    #[test]
    fn incremental_streaming_matches_oneshot_parse_including_gfm_table_and_code() {
        let full = "# 标题\n\n第一段包含 **加粗** 和 `code`。\n\n```rust\nfn main() {\n    println!(\"hi\");\n}\n```\n\n| 指标 | 数值 |\n| --- | ---: |\n| 延迟 | 12ms |\n| QPS | 1200 |\n\n最后一段总结。";

        let mut doc = IncrementalMarkdownDoc::new();
        for ch in full.chars() {
            let mut s = String::new();
            s.push(ch);
            doc.push_delta(&s);
        }
        // Before finalize, earlier blocks must already be committed incrementally.
        assert!(
            doc.committed_blocks().len() >= 4,
            "expected heading/paragraph/code/table committed before finalize, got {}",
            doc.committed_blocks().len()
        );

        doc.finalize();
        let streamed: Vec<MdBlock> = doc.all_blocks().cloned().collect();
        let oneshot = parse_blocks(full);
        assert_eq!(streamed, oneshot);

        // Ensure GFM table parsed into native Table block.
        assert!(streamed.iter().any(|b| matches!(
            b,
            MdBlock::Table { headers, rows, .. } if headers.as_ref() == [vec![InlineSpan::Text("指标".into())], vec![InlineSpan::Text("数值".into())]] && rows.len() == 2
        )));
    }

    #[test]
    fn parses_local_image_paths_with_spaces_and_leaves_code_untouched() {
        let path = "/Users/bytedance/Library/Application Support/tuka/computer-runs/ef0f/db3b/screenshots/shot-3.png";
        let md = format!(
            "滚动前：\n\n![滚动前的会话列表]({path})\n\n![带标题]({path} \"预览\")\n\n`![行内代码]({path})`\n\n```md\n![代码块]({path})\n```"
        );
        let blocks = parse_blocks(&md);
        assert_eq!(
            blocks[1],
            MdBlock::Paragraph {
                spans: vec![InlineSpan::Image {
                    alt: "滚动前的会话列表".into(),
                    url: path.into(),
                }]
            }
        );
        assert_eq!(
            blocks[2],
            MdBlock::Paragraph {
                spans: vec![InlineSpan::Image {
                    alt: "带标题".into(),
                    url: path.into(),
                }]
            }
        );
        assert_eq!(
            blocks[3],
            MdBlock::Paragraph {
                spans: vec![InlineSpan::Code(format!("![行内代码]({path})"))]
            }
        );
        assert!(matches!(
            &blocks[4],
            MdBlock::CodeBlock {
                language,
                code,
                line_count: 1,
                ..
            } if language == "md" && code.as_ref() == format!("![代码块]({path})\n")
        ));

        // Streaming must match oneshot parsing identically.
        let mut doc = IncrementalMarkdownDoc::new();
        for ch in md.chars() {
            doc.push_delta(ch.encode_utf8(&mut [0; 4]));
        }
        doc.finalize();
        assert_eq!(doc.all_blocks().cloned().collect::<Vec<_>>(), blocks);
    }

    #[test]
    fn code_block_precomputes_tokens_and_skips_diff_lexing() {
        let blocks = parse_blocks("```rust\n// note\nlet x = 42;\nlet s = \"hi\";\n```\n\n```diff\n+let y = 1;\n```\n");
        let MdBlock::CodeBlock {
            line_count,
            tokens,
            source_hash,
            ..
        } = &blocks[0]
        else {
            panic!("expected rust code block");
        };
        assert_eq!(*line_count, 3);
        assert!(source_hash.is_none());
        assert!(tokens.iter().any(|(_, k)| *k == CodeTokenKind::Comment));
        assert!(tokens.iter().any(|(_, k)| *k == CodeTokenKind::Keyword));
        assert!(tokens.iter().any(|(_, k)| *k == CodeTokenKind::Number));
        assert!(tokens.iter().any(|(_, k)| *k == CodeTokenKind::String));

        let MdBlock::CodeBlock {
            tokens: diff_tokens,
            source_hash: diff_hash,
            ..
        } = &blocks[1]
        else {
            panic!("expected diff code block");
        };
        assert!(diff_tokens.is_empty());
        assert!(diff_hash.is_none());
    }

    #[test]
    fn code_block_precomputes_sha256_hash_only_for_mermaid() {
        let blocks = parse_blocks("```MeRmAiD\nflowchart LR\nA --> B\n```\n");
        let MdBlock::CodeBlock {
            code, source_hash, ..
        } = &blocks[0]
        else {
            panic!("expected mermaid code block");
        };
        let expected = format!("{:x}", Sha256::digest(code.as_ref()));
        assert_eq!(source_hash.as_deref(), Some(expected.as_str()));
        assert_eq!(expected.len(), 64);
    }
}
