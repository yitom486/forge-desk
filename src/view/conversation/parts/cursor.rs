//! Single-pass incremental CommonMark/GFM line-scanner cursor for `AnswerParts`.
//!
//! Tracks block containers (fenced code, display math, lists, blockquotes, indented code,
//! HTML blocks) in O(delta) time with zero AST allocations so streaming and reopening produce
//! byte-identical split boundaries regardless of reply length.

/// Target byte accumulation before cutting at the next safe top-level blank-line boundary.
const PAGE_MIN_BYTES: usize = 1024;
/// Target line accumulation before cutting at the next safe top-level blank-line boundary.
const PAGE_MIN_LINES: usize = 14;
/// Target top-level blank-line count before cutting (keeps short multi-paragraph turns snappy).
const PAGE_MIN_GAPS: usize = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ListKind {
    Unordered(u8),
    Ordered,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HtmlEnd {
    BlankLine,
    Tag(&'static str),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum BlockMode {
    #[default]
    Normal,
    /// Inside an open fenced code block. Top-level column-0 fences are tracked separately
    /// by `fence.rs` for syntax-aware long-code pagination; nested fences stay uncut.
    InFence {
        marker: u8,
        len: usize,
        top_level: bool,
    },
    InMath,
    InIndentedCode,
    InList {
        kind: ListKind,
    },
    InQuote,
    InHtml(HtmlEnd),
}

/// Incremental CommonMark block scanner keeping only byte offsets and tiny scalar state.
#[derive(Clone, Debug, Default)]
pub(super) struct Cursor {
    pos: usize,
    searched: usize,
    mode: BlockMode,
    saw_blank: bool,
    last_cut: usize,
    lines_since_cut: usize,
    gaps_since_cut: usize,
}

/// Outcome of scanning one complete `\n`-terminated line.
pub(super) enum LineAction {
    /// No cut and not inside a top-level code fence managed by `fence.rs`.
    Continue,
    /// This line begins a column-0 top-level fenced code block at `start` (body starts at `body`).
    OpenTopFence {
        start: usize,
        body: usize,
        lang: Option<(usize, usize)>,
        can_cut_before: bool,
    },
    /// A line inside an active top-level fenced code block (including its closing line).
    TopFenceLine {
        line_start: usize,
        line_end: usize,
        closes: bool,
    },
    /// Safe top-level blank-line cut right before this new block (`cut = line_start`).
    CutBefore(usize),
}

impl Cursor {
    pub(super) fn reset(&mut self) {
        *self = Self::default();
    }

    pub(super) fn note_cut(&mut self, cut: usize) {
        self.last_cut = cut;
        self.lines_since_cut = 0;
        self.gaps_since_cut = 0;
    }

    /// Advances by one complete `\n`-terminated line in `source` whose trailing `\n` is followed
    /// by at least one byte (`line_end < source.len()`), returning the next structural action.
    ///
    /// Requiring one lookahead byte ensures streaming 1 byte at a time and reopening a saved
    /// transcript execute the exact same sequence of line transitions.
    pub(super) fn next_action(&mut self, source: &str) -> Option<LineAction> {
        let Some(rel) = source[self.searched..].find('\n') else {
            self.searched = source.len();
            return None;
        };
        let line_start = self.pos;
        self.searched += rel;
        let line_end = self.searched + 1;
        if line_end >= source.len() {
            return None;
        }
        self.pos = line_end;
        self.searched = line_end;
        let raw = &source[line_start..line_end];
        let line = raw.trim_end_matches(['\r', '\n']);
        Some(self.step_line(line_start, line_end, line))
    }

    fn step_line(&mut self, line_start: usize, line_end: usize, line: &str) -> LineAction {
        let indent = leading_indent(line);
        let trimmed = line.trim();

        // 1. Inside an open fenced code block: ignore all Markdown syntax until closed.
        if let BlockMode::InFence {
            marker,
            len,
            top_level,
        } = self.mode
        {
            let closes = is_fence_close(line, marker, len);
            if closes {
                self.mode = BlockMode::Normal;
                self.saw_blank = false;
            }
            self.lines_since_cut += 1;
            if top_level {
                return LineAction::TopFenceLine {
                    line_start,
                    line_end,
                    closes,
                };
            }
            return LineAction::Continue;
        }

        // 2. Inside a display math block (`$$ ... $$`).
        if self.mode == BlockMode::InMath {
            self.lines_since_cut += 1;
            if indent <= 3 && trimmed.starts_with("$$") {
                self.mode = BlockMode::Normal;
                self.saw_blank = false;
            }
            return LineAction::Continue;
        }

        // 3. Inside an HTML block.
        if let BlockMode::InHtml(end) = self.mode {
            self.lines_since_cut += 1;
            match end {
                HtmlEnd::BlankLine if trimmed.is_empty() => {
                    self.mode = BlockMode::Normal;
                    self.saw_blank = true;
                }
                HtmlEnd::Tag(close) if contains_ascii_ci(line, close) => {
                    self.mode = BlockMode::Normal;
                    self.saw_blank = false;
                }
                _ => {}
            }
            return LineAction::Continue;
        }

        // 4. Blank lines mark a potential separator without immediately exiting containers.
        if trimmed.is_empty() {
            if !self.saw_blank {
                self.gaps_since_cut += 1;
            }
            self.saw_blank = true;
            self.lines_since_cut += 1;
            return LineAction::Continue;
        }

        // 5. Handle container continuation after a blank line.
        let mut exited_container = false;
        if self.saw_blank {
            match self.mode {
                BlockMode::InIndentedCode => {
                    if indent >= 4 {
                        self.saw_blank = false;
                        self.lines_since_cut += 1;
                        return LineAction::Continue;
                    }
                    self.mode = BlockMode::Normal;
                    exited_container = true;
                }
                BlockMode::InList { kind } => {
                    let continues =
                        indent >= 2 || list_marker(trimmed).is_some_and(|next| next == kind);
                    if continues {
                        self.saw_blank = false;
                        self.lines_since_cut += 1;
                        // Still track nested fences inside loose list items so `#`/`---` inside
                        // them cannot falsely terminate the list later.
                        if let Some(open) = parse_fence_open(line, line_start) {
                            self.mode = BlockMode::InFence {
                                marker: open.marker,
                                len: open.len,
                                top_level: false,
                            };
                        }
                        return LineAction::Continue;
                    }
                    self.mode = BlockMode::Normal;
                    exited_container = true;
                }
                BlockMode::InQuote => {
                    if indent <= 3 && trimmed.starts_with('>') {
                        self.saw_blank = false;
                        self.lines_since_cut += 1;
                        return LineAction::Continue;
                    }
                    self.mode = BlockMode::Normal;
                    exited_container = true;
                }
                BlockMode::Normal => {}
                BlockMode::InFence { .. } | BlockMode::InMath | BlockMode::InHtml(_) => {
                    unreachable!()
                }
            }
        } else {
            // Non-blank continuation within an active list or quote.
            match self.mode {
                BlockMode::InList { .. } | BlockMode::InQuote => {
                    self.lines_since_cut += 1;
                    if let Some(open) = parse_fence_open(line, line_start) {
                        self.mode = BlockMode::InFence {
                            marker: open.marker,
                            len: open.len,
                            top_level: false,
                        };
                    }
                    return LineAction::Continue;
                }
                BlockMode::InIndentedCode => {
                    if indent >= 4 {
                        self.lines_since_cut += 1;
                        return LineAction::Continue;
                    }
                    self.mode = BlockMode::Normal;
                }
                BlockMode::Normal => {}
                BlockMode::InFence { .. } | BlockMode::InMath | BlockMode::InHtml(_) => {
                    unreachable!()
                }
            }
        }

        // 6. We are at a Normal top-level line. Check if a preceding blank line offers a safe cut.
        let boundary_after_blank = self.saw_blank;
        self.saw_blank = false;

        let wants_cut = boundary_after_blank
            && line_start > self.last_cut
            && indent == 0
            && !is_setext_underline(trimmed)
            && !is_table_delimiter(trimmed)
            && (exited_container
                || line_start - self.last_cut >= PAGE_MIN_BYTES
                || self.lines_since_cut >= PAGE_MIN_LINES
                || self.gaps_since_cut >= PAGE_MIN_GAPS);

        // Classify the new top-level block started by `line`.
        if let Some(open) = parse_fence_open(line, line_start) {
            let top_level = indent == 0;
            self.mode = BlockMode::InFence {
                marker: open.marker,
                len: open.len,
                top_level,
            };
            self.lines_since_cut += 1;
            if top_level {
                return LineAction::OpenTopFence {
                    start: line_start,
                    body: line_end,
                    lang: open.lang,
                    can_cut_before: wants_cut,
                };
            }
            return LineAction::Continue;
        }

        if indent >= 4 && (boundary_after_blank || line_start == 0) {
            self.mode = BlockMode::InIndentedCode;
            self.lines_since_cut += 1;
            return if wants_cut {
                self.note_cut(line_start);
                LineAction::CutBefore(line_start)
            } else {
                LineAction::Continue
            };
        }

        if indent <= 3 && trimmed.starts_with("$$") {
            // Single-line `$$ expr $$` opens and closes on the same line.
            let rest = trimmed[2..].trim();
            if !rest.ends_with("$$") || rest.len() < 2 {
                self.mode = BlockMode::InMath;
            }
            self.lines_since_cut += 1;
            return if wants_cut {
                self.note_cut(line_start);
                LineAction::CutBefore(line_start)
            } else {
                LineAction::Continue
            };
        }

        if indent <= 3
            && let Some(html_end) = html_block_start(trimmed)
        {
            // Single-line closed comment/tag stays in Normal.
            let closes_same_line = match html_end {
                HtmlEnd::Tag(close) => contains_ascii_ci(trimmed, close),
                HtmlEnd::BlankLine => false,
            };
            if !closes_same_line {
                self.mode = BlockMode::InHtml(html_end);
            }
            self.lines_since_cut += 1;
            return if wants_cut {
                self.note_cut(line_start);
                LineAction::CutBefore(line_start)
            } else {
                LineAction::Continue
            };
        }

        if indent <= 3 && trimmed.starts_with('>') {
            self.mode = BlockMode::InQuote;
            self.lines_since_cut += 1;
            return if wants_cut {
                self.note_cut(line_start);
                LineAction::CutBefore(line_start)
            } else {
                LineAction::Continue
            };
        }

        if indent <= 3
            && let Some(kind) = list_marker(trimmed)
        {
            self.mode = BlockMode::InList { kind };
            self.lines_since_cut += 1;
            return if wants_cut {
                self.note_cut(line_start);
                LineAction::CutBefore(line_start)
            } else {
                LineAction::Continue
            };
        }

        self.lines_since_cut += 1;
        if wants_cut {
            self.note_cut(line_start);
            LineAction::CutBefore(line_start)
        } else {
            LineAction::Continue
        }
    }
}

fn leading_indent(line: &str) -> usize {
    let mut cols = 0;
    for b in line.bytes() {
        match b {
            b' ' => cols += 1,
            b'\t' => cols += 4 - (cols % 4),
            _ => break,
        }
    }
    cols
}

fn list_marker(trimmed: &str) -> Option<ListKind> {
    let bytes = trimmed.as_bytes();
    let &first = bytes.first()?;
    if matches!(first, b'-' | b'*' | b'+') {
        if bytes.get(1).is_none_or(|b| matches!(b, b' ' | b'\t')) && !is_thematic_break(trimmed) {
            return Some(ListKind::Unordered(first));
        }
        return None;
    }
    if first.is_ascii_digit() {
        let digits = bytes.iter().take_while(|b| b.is_ascii_digit()).count();
        if (1..=9).contains(&digits)
            && matches!(bytes.get(digits), Some(b'.' | b')'))
            && bytes
                .get(digits + 1)
                .is_none_or(|b| matches!(b, b' ' | b'\t'))
        {
            return Some(ListKind::Ordered);
        }
    }
    None
}

fn is_thematic_break(trimmed: &str) -> bool {
    let bytes = trimmed.as_bytes();
    let Some(&ch) = bytes.first() else {
        return false;
    };
    if !matches!(ch, b'-' | b'*' | b'_') {
        return false;
    }
    let mut count = 0;
    for &b in bytes {
        if b == ch {
            count += 1;
        } else if !matches!(b, b' ' | b'\t') {
            return false;
        }
    }
    count >= 3
}

fn is_setext_underline(trimmed: &str) -> bool {
    let bytes = trimmed.as_bytes();
    let Some(&ch) = bytes.first() else {
        return false;
    };
    matches!(ch, b'=' | b'-') && bytes.iter().all(|&b| b == ch)
}

fn is_table_delimiter(trimmed: &str) -> bool {
    let has_dash = trimmed.bytes().any(|b| b == b'-');
    let has_pipe = trimmed.bytes().any(|b| b == b'|');
    has_dash
        && has_pipe
        && trimmed
            .bytes()
            .all(|b| matches!(b, b'|' | b'-' | b':' | b' ' | b'\t'))
}

struct FenceOpen {
    marker: u8,
    len: usize,
    lang: Option<(usize, usize)>,
}

fn parse_fence_open(line: &str, line_start: usize) -> Option<FenceOpen> {
    let stripped = line.trim_start_matches(' ');
    let lead = line.len() - stripped.len();
    if lead > 3 {
        return None;
    }
    let bytes = stripped.as_bytes();
    let &mark = bytes.first()?;
    if !matches!(mark, b'`' | b'~') {
        return None;
    }
    let run = bytes.iter().take_while(|&&b| b == mark).count();
    if run < 3 {
        return None;
    }
    let info = &stripped[run..];
    if mark == b'`' && info.as_bytes().contains(&b'`') {
        return None;
    }
    let info_trimmed = info.trim_start_matches([' ', '\t']);
    let lang = if info_trimmed.is_empty() {
        None
    } else {
        let token_len = info_trimmed
            .bytes()
            .take_while(|b| !matches!(b, b' ' | b'\t'))
            .count();
        let lang_start = line_start + lead + run + (info.len() - info_trimmed.len());
        (token_len > 0).then_some((lang_start, lang_start + token_len))
    };
    Some(FenceOpen {
        marker: mark,
        len: run,
        lang,
    })
}

fn is_fence_close(line: &str, marker: u8, open_len: usize) -> bool {
    let stripped = line.trim_start_matches(' ');
    let lead = line.len() - stripped.len();
    if lead > 3 {
        return false;
    }
    let trimmed = stripped.trim_end_matches([' ', '\t']);
    let bytes = trimmed.as_bytes();
    bytes.len() >= open_len && bytes.iter().all(|&b| b == marker)
}

fn html_block_start(trimmed: &str) -> Option<HtmlEnd> {
    if !trimmed.starts_with('<') {
        return None;
    }
    if trimmed.starts_with("<!--") {
        return Some(HtmlEnd::Tag("-->"));
    }
    if trimmed.starts_with("<?") {
        return Some(HtmlEnd::Tag("?>"));
    }
    if trimmed.starts_with("<![CDATA[") {
        return Some(HtmlEnd::Tag("]]>"));
    }
    let lower_tag = trimmed
        .strip_prefix("</")
        .or_else(|| trimmed.strip_prefix('<'))?
        .bytes()
        .take_while(|b| b.is_ascii_alphanumeric())
        .collect::<Vec<_>>();
    let tag = std::str::from_utf8(&lower_tag).ok()?;
    if tag.eq_ignore_ascii_case("pre") {
        return Some(HtmlEnd::Tag("</pre>"));
    }
    if tag.eq_ignore_ascii_case("script") {
        return Some(HtmlEnd::Tag("</script>"));
    }
    if tag.eq_ignore_ascii_case("style") {
        return Some(HtmlEnd::Tag("</style>"));
    }
    if !trimmed.starts_with("</") && tag.eq_ignore_ascii_case("details") {
        return Some(HtmlEnd::Tag("</details>"));
    }
    const BLOCK_TAGS: &[&str] = &[
        "address",
        "article",
        "aside",
        "blockquote",
        "details",
        "dialog",
        "div",
        "dl",
        "fieldset",
        "figcaption",
        "figure",
        "footer",
        "form",
        "h1",
        "h2",
        "h3",
        "h4",
        "h5",
        "h6",
        "header",
        "hr",
        "main",
        "nav",
        "ol",
        "p",
        "section",
        "summary",
        "table",
        "tbody",
        "thead",
        "tr",
        "ul",
    ];
    BLOCK_TAGS
        .iter()
        .any(|t| tag.eq_ignore_ascii_case(t))
        .then_some(HtmlEnd::BlankLine)
}

fn contains_ascii_ci(haystack: &str, needle: &str) -> bool {
    let h = haystack.as_bytes();
    let n = needle.as_bytes();
    if n.is_empty() || h.len() < n.len() {
        return false;
    }
    h.windows(n.len()).any(|w| w.eq_ignore_ascii_case(n))
}
