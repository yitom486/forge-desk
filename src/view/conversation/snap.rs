//! Markdown-safe word-boundary snapping and next-reveal lookahead for live streaming replies.
//!
//! Keeps revealed prefixes on valid UTF-8 and clean word boundaries while withholding
//! half-formed block prefixes (`### `, `- `, `1. `, ```` ``` ````), unfinished Markdown table
//! rows, and trailing unclosed inline delimiters so streaming output never flashes raw syntax.

/// Byte length above which an unfinished Markdown table row releases instead of waiting for `\n`.
const TABLE_LONG_ROW_BYTES: usize = 280;

/// Maximum lookback distance when holding an unclosed trailing inline construct (`**`, `` ` ``,
/// `~~`, `[label](url`). Bounded so stray literal punctuation never stalls long paragraphs.
const INLINE_HOLD_MAX_BYTES: usize = 48;

/// Maximum lookback distance when holding an unclosed Markdown link destination `[label](url`.
const LINK_HOLD_MAX_BYTES: usize = 64;

/// Maximum ASCII byte scan when snapping back to the start of a split word or identifier.
const WORD_SNAP_LIMIT: usize = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct OpenFence {
    marker: u8,
    len: usize,
    mermaid: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct FenceScan {
    open: Option<OpenFence>,
    /// Latest complete `\n`-terminated line (or complete closing fence) inside a Mermaid fence.
    mermaid_floor: usize,
    /// Start offset of the final (possibly unterminated) line in `prefix`.
    last_line_start: usize,
}

/// Seeds the first displayable word of a freshly mounted live stream so the live bubble
/// does not linger as an empty frame before glyphs appear.
pub(crate) fn initial_stream_seed(text: &str) -> usize {
    if text.is_empty() {
        return 0;
    }
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    while i < bytes.len()
        && matches!(
            bytes[i],
            b'#' | b'-' | b'*' | b'+' | b'>' | b'0'..=b'9' | b'.' | b')'
        )
    {
        i += 1;
    }
    while i < bytes.len() && matches!(bytes[i], b' ' | b'\t') {
        i += 1;
    }
    if i < bytes.len() {
        if bytes[i].is_ascii() {
            let cap = (i + 18).min(bytes.len());
            while i < cap && !bytes[i].is_ascii_whitespace() && bytes[i].is_ascii() {
                i += 1;
            }
        } else {
            // Seed a few non-ASCII (e.g. CJK) characters for immediate visual feedback.
            let mut chars = 0;
            for (off, ch) in text[i..].char_indices() {
                if ch.is_whitespace() || chars >= 4 {
                    i += off;
                    chars = usize::MAX;
                    break;
                }
                chars += 1;
            }
            if chars != usize::MAX {
                i = bytes.len();
            }
        }
    }
    while i < bytes.len() && !text.is_char_boundary(i) {
        i += 1;
    }
    snap_stream_slice(text, i, false)
}

#[inline]
fn is_ascii_word_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

#[inline]
fn is_word_sep(b: u8) -> bool {
    matches!(
        b,
        b' ' | b'\n' | b'\r' | b'\t' | b'.' | b',' | b'!' | b'?' | b';' | b':' | b')' | b']'
    )
}

fn strip_fence_container(line: &str) -> &str {
    let mut rest = line;
    loop {
        let trimmed = rest.trim_start_matches([' ', '\t']);
        if let Some(after) = trimmed.strip_prefix('>') {
            rest = after;
            continue;
        }
        return trimmed;
    }
}

fn is_mermaid_info(info: &str) -> bool {
    info.split_whitespace()
        .next()
        .is_some_and(|lang| lang.eq_ignore_ascii_case("mermaid"))
}

fn parse_fence_open(line: &str) -> Option<OpenFence> {
    let trimmed = strip_fence_container(line);
    let bytes = trimmed.as_bytes();
    let mark = *bytes.first()?;
    if !matches!(mark, b'`' | b'~') {
        return None;
    }
    let run = bytes.iter().take_while(|&&b| b == mark).count();
    if run < 3 {
        return None;
    }
    let info = &trimmed[run..];
    if mark == b'`' && info.as_bytes().contains(&b'`') {
        return None;
    }
    Some(OpenFence {
        marker: mark,
        len: run,
        mermaid: is_mermaid_info(info),
    })
}

fn is_fence_close(open: OpenFence, line: &str) -> bool {
    let trimmed = strip_fence_container(line).trim_end_matches([' ', '\t', '\r']);
    let bytes = trimmed.as_bytes();
    if bytes.first() != Some(&open.marker) {
        return false;
    }
    let run = bytes.iter().take_while(|&&b| b == open.marker).count();
    run >= open.len && bytes[run..].is_empty()
}

fn is_partial_fence_close(open: OpenFence, tail: &str) -> bool {
    let trimmed = strip_fence_container(tail).trim_end_matches([' ', '\t', '\r']);
    if trimmed.is_empty() {
        return false;
    }
    trimmed.bytes().all(|b| b == open.marker)
}

impl FenceScan {
    // Only complete lines are stable across appends. EOF and lookahead are speculative.
    fn scan(&mut self, text: &str, limit: usize) -> Self {
        if limit < self.last_line_start {
            *self = Self::default();
        }
        let prefix = &text[..limit];
        let base = self.last_line_start;
        let mut start = base;
        let mut open = self.open;
        let mut mermaid_floor = self.mermaid_floor;
        for (relative, _) in prefix[base..].match_indices('\n') {
            let off = relative + base;
            let end = off + 1;
            let line = prefix[start..off].trim_end_matches('\r');
            match open {
                Some(fence) => {
                    if is_fence_close(fence, line) {
                        if fence.mermaid {
                            mermaid_floor = end;
                        }
                        open = None;
                    } else if fence.mermaid {
                        mermaid_floor = end;
                    }
                }
                None => {
                    open = parse_fence_open(line);
                    if open.is_some_and(|fence| fence.mermaid) {
                        mermaid_floor = end;
                    }
                }
            }
            start = end;
        }
        *self = Self {
            open,
            mermaid_floor,
            last_line_start: start,
        };
        // A closing Mermaid fence at EOF without trailing `\n` still commits once complete.
        if let Some(fence) = open
            && fence.mermaid
            && is_fence_close(fence, &prefix[start..])
            && !text[limit..].contains('\n')
            && text[limit..]
                .bytes()
                .all(|b| matches!(b, b' ' | b'\t' | b'\r'))
        {
            mermaid_floor = start + prefix[start..].trim_end().len();
        }
        FenceScan {
            open,
            mermaid_floor,
            last_line_start: start,
        }
    }
}

fn is_bare_block_prefix(line: &str) -> bool {
    let line = line.trim();
    if line.is_empty() {
        return false;
    }
    // Bare ATX headings (`#` .. `######`).
    if line.len() <= 6 && line.bytes().all(|b| b == b'#') {
        return true;
    }
    // Bare unordered list markers and empty/partial task list checkboxes.
    if matches!(
        line,
        "-" | "*"
            | "+"
            | "- ["
            | "* ["
            | "+ ["
            | "- [ ]"
            | "* [ ]"
            | "+ [ ]"
            | "- [x]"
            | "* [x]"
            | "+ [x]"
            | "- [X]"
            | "* [X]"
            | "+ [X]"
    ) {
        return true;
    }
    // Bare blockquote markers (`>`, `>>`, `> >`).
    if line.bytes().all(|b| matches!(b, b'>' | b' ' | b'\t')) && line.contains('>') {
        return true;
    }
    // Bare ordered list markers (`1.`, `12)`).
    if let Some(digits) = line.strip_suffix('.').or_else(|| line.strip_suffix(')'))
        && !digits.is_empty()
        && digits.len() <= 9
        && digits.bytes().all(|b| b.is_ascii_digit())
    {
        return true;
    }
    // Partial or complete opening code fence line that has not yet received its trailing `\n`.
    if let Some(&first) = line.as_bytes().first()
        && matches!(first, b'`' | b'~')
    {
        let run = line.bytes().take_while(|&b| b == first).count();
        if run >= 3 && (first == b'~' || !line.as_bytes()[run..].contains(&b'`')) {
            return true;
        }
        if run == line.len() && run < 3 {
            return true;
        }
    }
    // Partial thematic break prefix (`--`, `***`, `___`) without text.
    line.len() <= 3 && (line.bytes().all(|b| b == b'-') || line.bytes().all(|b| b == b'_'))
}

/// Snaps back past trailing unclosed inline Markdown constructs on the active final line
/// when their opening marker lies within a short bounded lookback window.
fn trim_unclosed_inline(line: &str) -> usize {
    let mut end = line.len();
    // Iterate at most a few times to peel nested dangling tails (e.g. `**[link](http`).
    for _ in 0..4 {
        let prev = end;
        let slice = &line[..end];
        let floor = end.saturating_sub(INLINE_HOLD_MAX_BYTES);

        // 1. Unclosed link/image destination `[label](url` or `![alt](url`.
        let link_floor = slice.ceil_char_boundary(end.saturating_sub(LINK_HOLD_MAX_BYTES));
        if let Some(rel) = slice[link_floor..].rfind("](") {
            let sep = link_floor + rel;
            if !slice[sep + 2..].contains(')')
                && let Some(open_rel) = slice[link_floor..sep].rfind('[')
            {
                let mut cut = link_floor + open_rel;
                if cut > 0 && slice.as_bytes()[cut - 1] == b'!' {
                    cut -= 1;
                }
                if cut < end {
                    end = cut;
                    continue;
                }
            }
        }

        // 2. Unclosed inline code span (odd count of single backticks on the line).
        let backticks: Vec<usize> = slice
            .bytes()
            .enumerate()
            .filter_map(|(i, b)| (b == b'`').then_some(i))
            .collect();
        if backticks.len() % 2 == 1
            && let Some(&last_bt) = backticks.last()
            && last_bt >= floor
        {
            end = last_bt;
            continue;
        }

        // 3. Unclosed paired emphasis / strikethrough delimiters (`**`, `__`, `~~`).
        for delim in ["**", "__", "~~"] {
            let mut count = 0usize;
            let mut last_pos = None;
            let mut pos = 0usize;
            let d = delim.as_bytes();
            let b = slice.as_bytes();
            while pos + 1 < b.len() {
                if b[pos] == d[0] && b[pos + 1] == d[1] {
                    count += 1;
                    last_pos = Some(pos);
                    pos += 2;
                } else {
                    pos += 1;
                }
            }
            if count % 2 == 1
                && let Some(cut) = last_pos
                && cut >= floor
            {
                end = cut;
                break;
            }
        }
        if end != prev {
            continue;
        }

        // 4. Bare dangling opening delimiters right at the end of the slice (`![`, `[`, `*`, `_`, `~`).
        let trimmed = slice.trim_end_matches([' ', '\t']);
        if trimmed.ends_with("![") {
            end = trimmed.len() - 2;
            continue;
        }
        if let Some(&last) = trimmed.as_bytes().last()
            && matches!(last, b'[' | b'*' | b'_' | b'~')
        {
            let prev_byte = trimmed
                .len()
                .checked_sub(2)
                .map(|idx| trimmed.as_bytes()[idx]);
            if prev_byte.is_none_or(|b| b.is_ascii_whitespace() || matches!(b, b'(' | b'[')) {
                end = trimmed.len() - 1;
                continue;
            }
        }

        if end == prev {
            break;
        }
    }
    end
}

fn snap_ascii_word(text: &str, mut n: usize) -> usize {
    let bytes = text.as_bytes();
    if n < text.len() && n > 0 && is_ascii_word_char(bytes[n]) && is_ascii_word_char(bytes[n - 1]) {
        let mut w = n;
        for _ in 0..WORD_SNAP_LIMIT {
            if w == 0 || is_word_sep(bytes[w - 1]) || !is_ascii_word_char(bytes[w - 1]) {
                break;
            }
            w -= 1;
        }
        if w > 0 && text.is_char_boundary(w) && (n - w) < WORD_SNAP_LIMIT {
            n = w;
        }
    }
    n
}

/// Snaps `n` to a valid UTF-8, clean word, and Markdown-safe boundary in `0..=text.len()`.
///
/// When `allow_partial` is `false`, unfinished Markdown table rows, bare block markers,
/// and short unclosed inline constructs are withheld until completed or timed out.
/// When `allow_partial` is `true`, table rows and unclosed inline markers release while
/// preserving UTF-8 and clean word boundaries.
pub(crate) fn snap_stream_slice(text: &str, n: usize, allow_partial: bool) -> usize {
    FenceScan::default().snap(text, n, allow_partial)
}

impl FenceScan {
    pub(super) fn snap(&mut self, text: &str, n: usize, allow_partial: bool) -> usize {
        let mut n = n.min(text.len());
        while n > 0 && !text.is_char_boundary(n) {
            n -= 1;
        }
        if n == 0 {
            return 0;
        }

        let scan = self.scan(text, n);
        if let Some(fence) = scan.open {
            if fence.mermaid {
                return scan.mermaid_floor.min(n);
            }
            // Inside an open non-Mermaid code fence: never strip `#`, `-`, `>`, or `|` code lines.
            // Only hold back a partial closing fence line at the tail until it completes.
            if !allow_partial && is_partial_fence_close(fence, &text[scan.last_line_start..n]) {
                return scan.last_line_start.saturating_sub(1);
            }
            return snap_ascii_word(text, n);
        }

        n = snap_ascii_word(text, n);

        // Hold back an incomplete trailing Markdown table row (`| ...` without `\n`).
        if !allow_partial {
            let cur_ls = text[..n].rfind('\n').map_or(0, |i| i + 1);
            let tail = text[cur_ls..n].trim_start();
            if tail.starts_with('|') && (n - cur_ls) < TABLE_LONG_ROW_BYTES {
                n = cur_ls.saturating_sub(1);
            }
        }

        // Strip dangling bare block markers at the end of the slice.
        loop {
            let trimmed = text[..n].trim_end_matches([' ', '\t']);
            if trimmed.is_empty() {
                return scan.mermaid_floor.min(n);
            }
            let ls = trimmed.rfind('\n').map_or(0, |i| i + 1);
            let last = trimmed[ls..].trim();
            let drop_table_header = !allow_partial
                && last.starts_with('|')
                && last.len() < TABLE_LONG_ROW_BYTES
                && (ls == 0 || {
                    let before = trimmed[..ls - 1].trim_end_matches([' ', '\t']);
                    let prev_ls = before.rfind('\n').map_or(0, |i| i + 1);
                    !before[prev_ls..].trim().starts_with('|')
                });
            if is_bare_block_prefix(last) || drop_table_header {
                n = ls.saturating_sub(1);
                if n == 0 {
                    return scan.mermaid_floor.min(text.len());
                }
                continue;
            }
            // Protect short unclosed inline Markdown delimiters on the active final line.
            if !allow_partial {
                let line = &text[ls..n];
                let safe_len = trim_unclosed_inline(line);
                if safe_len < line.len() {
                    n = ls + safe_len;
                    continue;
                }
            }
            break;
        }

        n.max(scan.mermaid_floor.min(text.len()))
    }

    /// Smallest byte offset in `(target + 1)..=text.len()` where `snap_stream_slice` advances
    /// past `shown`, allowing sub-word frames to sleep directly to the next revealable boundary.
    pub(super) fn next_reveal_offset(
        mut self,
        text: &str,
        target: usize,
        shown: usize,
        allow_partial: bool,
    ) -> usize {
        let len = text.len();
        if target >= len {
            return len;
        }
        let bytes = text.as_bytes();
        let mut k = target + 1;
        for _ in 0..8 {
            while k < len && !text.is_char_boundary(k) {
                k += 1;
            }
            if k >= len {
                return len;
            }
            // Advance past the current ASCII word if `k` landed mid-word.
            let mut m = k;
            if is_ascii_word_char(bytes[m - 1]) {
                let cap = (m + WORD_SNAP_LIMIT).min(len);
                while m < cap && is_ascii_word_char(bytes[m]) {
                    m += 1;
                }
                while m < len && !text.is_char_boundary(m) {
                    m += 1;
                }
            }
            if m >= len || self.snap(text, m, allow_partial) > shown {
                return m.min(len);
            }
            // If held by an incomplete line (bare prefix, table row, or unclosed delimiter),
            // jump to the end of the current line or next token boundary.
            let nl = text[m..].find('\n').map_or(len, |off| m + off + 1);
            if nl < len && self.snap(text, nl, allow_partial) > shown {
                return nl;
            }
            if nl >= len {
                return len;
            }
            k = nl;
        }
        let mut end = k.min(len);
        while end < len && !text.is_char_boundary(end) {
            end += 1;
        }
        end
    }
}

#[cfg(test)]
mod tests {
    use super::{FenceScan, initial_stream_seed, snap_stream_slice};

    fn next_reveal_offset(text: &str, target: usize, shown: usize, partial: bool) -> usize {
        FenceScan::default().next_reveal_offset(text, target, shown, partial)
    }

    #[test]
    fn cached_scan_matches_fresh_scan_across_utf8_and_fences() {
        let text = "中".repeat(22)
            + "🙂[标题](中文)\r\n\n```rust\n### 中文\n```\n~~~mermaid\ngraph TD\nA-->B\n~~~";
        let mut scan = FenceScan::default();
        for pos in 0..=text.len() {
            let prefix = &text[..text.floor_char_boundary(pos)];
            for partial in [true, false] {
                let shown = scan.snap(prefix, pos, partial);
                assert!(prefix.is_char_boundary(shown));
                assert_eq!(shown, snap_stream_slice(prefix, pos, partial));
                assert_eq!(
                    scan.next_reveal_offset(&text, pos, shown, partial),
                    next_reveal_offset(&text, pos, shown, partial)
                );
            }
        }
    }

    #[test]
    fn seeds_first_word_for_ascii_and_cjk() {
        assert_eq!(initial_stream_seed(""), 0);
        assert_eq!(initial_stream_seed("abcdef"), 6);
        assert_eq!(initial_stream_seed("hello world"), 5);
        assert_eq!(initial_stream_seed("## 标题内容很长"), "## 标题内容".len());
        assert_eq!(initial_stream_seed("### "), 0);
    }

    #[test]
    fn snaps_ascii_words_without_stalling_cjk_characters() {
        let ascii = "hello world";
        assert_eq!(snap_stream_slice(ascii, 8, false), 6);
        assert_eq!(snap_stream_slice(ascii, 11, false), 11);

        let mixed = "你好世界hello";
        let pos_after_two_cjk = "你好".len();
        assert_eq!(
            snap_stream_slice(mixed, pos_after_two_cjk, false),
            pos_after_two_cjk
        );
        let pos_mid_ascii = "你好世界hel".len();
        assert_eq!(
            snap_stream_slice(mixed, pos_mid_ascii, false),
            "你好世界".len()
        );
    }

    #[test]
    fn withholds_bare_block_prefixes_and_unfinished_table_rows() {
        assert_eq!(
            snap_stream_slice("第一段\n\n### ", "第一段\n\n### ".len(), false),
            "第一段\n".len()
        );
        assert_eq!(
            snap_stream_slice("第一段\n- ", "第一段\n- ".len(), false),
            "第一段".len()
        );
        assert_eq!(
            snap_stream_slice("第一段\n1. ", "第一段\n1. ".len(), false),
            "第一段".len()
        );
        assert_eq!(
            snap_stream_slice("第一段\n```ru", "第一段\n```ru".len(), false),
            "第一段".len()
        );

        let partial_table = "引言\n| 列1 | 列2";
        assert_eq!(
            snap_stream_slice(partial_table, partial_table.len(), false),
            "引言".len()
        );
        assert_eq!(
            snap_stream_slice(partial_table, partial_table.len(), true),
            partial_table.len()
        );

        let complete_table = "引言\n| 列1 | 列2 |\n| --- | --- |\n";
        assert_eq!(
            snap_stream_slice(complete_table, complete_table.len(), false),
            complete_table.len()
        );
    }

    #[test]
    fn keeps_code_fence_contents_intact_and_holds_partial_closing_fence() {
        let code = "```rust\n# comment\n- item\n| pipe";
        assert_eq!(snap_stream_slice(code, code.len(), false), code.len());

        let closing = "```rust\nfn main() {}\n``";
        assert_eq!(
            snap_stream_slice(closing, closing.len(), false),
            "```rust\nfn main() {}".len()
        );

        let closed = "```rust\nfn main() {}\n```\n";
        assert_eq!(snap_stream_slice(closed, closed.len(), false), closed.len());
    }

    #[test]
    fn withholds_short_unclosed_inline_delimiters_until_closed_or_allowed() {
        let bold = "这是 **重要";
        assert_eq!(snap_stream_slice(bold, bold.len(), false), "这是 ".len());
        assert_eq!(snap_stream_slice(bold, bold.len(), true), bold.len());

        let closed_bold = "这是 **重要**";
        assert_eq!(
            snap_stream_slice(closed_bold, closed_bold.len(), false),
            closed_bold.len()
        );

        let link = "查看 [文档](https://exam";
        assert_eq!(snap_stream_slice(link, link.len(), false), "查看 ".len());
        assert_eq!(snap_stream_slice(link, link.len(), true), link.len());

        let code_span = "运行 `cargo";
        assert_eq!(
            snap_stream_slice(code_span, code_span.len(), false),
            "运行 ".len()
        );
    }

    #[test]
    fn commits_mermaid_blocks_by_complete_lines() {
        let opening = "前文\n\n~~~Mermaid\n";
        let text = format!("{opening}fl");
        assert_eq!(snap_stream_slice(&text, text.len(), false), opening.len());
        let partial = "```mermaid\ngraph TD\nA -->";
        assert_eq!(
            snap_stream_slice(partial, partial.len(), false),
            "```mermaid\ngraph TD\n".len()
        );
        let full = "```mermaid\ngraph TD\nA --> B\n```";
        assert_eq!(snap_stream_slice(full, full.len(), false), full.len());
    }

    #[test]
    fn next_reveal_offset_advances_past_snapped_boundary() {
        let text = "hello world\n### 标题";
        let shown = snap_stream_slice(text, 7, false);
        assert_eq!(shown, 6);
        let next = next_reveal_offset(text, 7, shown, false);
        assert!(snap_stream_slice(text, next, false) > shown);
    }
}
