//! Display long top-level fences in bounded pieces of the existing transcript.
//! All offsets refer to the original Markdown. A repeated opening fence is
//! only supplied to TextView; it never enters the conversation or clipboard.
use super::{AnswerParts, MAX_PROBE_BYTES, parse};
use std::borrow::Cow;

const LINES: usize = 12;

pub(super) struct Fence {
    start: usize,
    body: usize,
    language: Option<String>,
    end: Option<usize>,
}

fn strip_newline(s: &str) -> &str {
    s.strip_suffix("\r\n")
        .or_else(|| s.strip_suffix('\n'))
        .unwrap_or(s)
}

impl Fence {
    // Ask the same Markdown parser as the main view. Only split column-zero
    // fences whose code is a literal slice (no list or quote indentation).
    fn open(source: &str, start: usize, next: usize) -> Option<Self> {
        let prefix = &source[start..next];
        if prefix.len() > MAX_PROBE_BYTES || !(prefix.contains("```") || prefix.contains("~~~")) {
            return None;
        }
        let root = parse(prefix)?;
        let markdown::mdast::Node::Code(code) = root.children()?.last()? else {
            return None;
        };
        let pos = &code.position.as_ref()?.start;
        if pos.column != 1 {
            return None;
        }
        let start = start + pos.offset;
        let block = source.get(start..next)?;
        if !block.starts_with("```") && !block.starts_with("~~~") {
            return None;
        }
        let body = start + block.find('\n')? + 1;
        let text = strip_newline(&source[body..next]);
        if text != code.value || text.lines().count() < LINES {
            return None;
        }
        Some(Self {
            start,
            body,
            language: code.lang.clone(),
            end: None,
        })
    }

    fn closes(&self, source: &str, line: &str) -> bool {
        let opener = &source[self.start..self.body];
        let marker = opener.as_bytes()[0] as char;
        let n = opener.len() - opener.trim_start_matches(marker).len();
        let line = line.trim_end_matches([' ', '\t', '\r', '\n']);
        let trimmed = line.trim_start_matches(' ');
        line.len() - trimmed.len() <= 3
            && trimmed.len() >= n
            && trimmed.trim_matches(marker).is_empty()
    }

    fn code<'a>(&self, source: &'a str) -> &'a str {
        // A closing fence at EOF need not have a final newline.
        let end = self.end.unwrap_or_else(|| {
            let text = strip_newline(source);
            let line = text.rfind('\n').map_or(0, |i| i + 1);
            if self.closes(source, &text[line..]) {
                line
            } else {
                source.len()
            }
        });
        strip_newline(&source[self.body..end])
    }
}

impl AnswerParts {
    // Only examine lines once the next byte exists. This makes the cut
    // positions independent of whether the CLI sends one byte or one turn.
    pub(super) fn code_line(&mut self, source: &str, next: usize) -> bool {
        self.lines += 1;
        if let Some(fence) = self.fences.last_mut().filter(|f| f.end.is_none()) {
            let line = source[..next - 1].rfind('\n').map_or(0, |i| i + 1);
            if fence.closes(source, &source[line..next]) {
                fence.end = Some(line);
                self.cuts.push(next);
                self.gaps = 0;
                self.lines = 0;
            } else if self.lines >= LINES {
                // Keep a real line in the new tail even if the next delta
                // contains only the closing fence.
                let start = *self.cuts.last().unwrap();
                if can_restart(
                    fence.language.as_deref(),
                    &source[start..line],
                    &source[line..next],
                ) {
                    self.cuts.push(line);
                }
                self.lines = 0;
            }
            return true;
        }
        if self.lines < LINES {
            return false;
        }
        self.lines = 0;
        let start = self.tail();
        let Some(fence) = Fence::open(source, start, next) else {
            return false;
        };
        let line = source[..next - 1].rfind('\n').unwrap() + 1;
        if !can_restart(
            fence.language.as_deref(),
            &source[fence.body..line],
            &source[line..next],
        ) {
            return false;
        }
        if fence.start > start {
            self.cuts.push(fence.start);
        }
        self.cuts.push(line);
        self.fences.push(fence);
        self.gaps = 0;
        true
    }

    fn fence(&self, start: usize) -> Option<&Fence> {
        let i = self.fences.partition_point(|f| f.start <= start);
        self.fences
            .get(i.checked_sub(1)?)
            .filter(|f| f.end.is_none_or(|end| start < end))
    }

    pub(in crate::view::conversation) fn code_page(
        &self,
        start: usize,
        end: Option<usize>,
    ) -> (bool, bool) {
        let Some(fence) = self.fence(start) else {
            return (false, false);
        };
        let more = end.is_some_and(|to| fence.end.is_none_or(|stop| to <= stop));
        (start != fence.start, more)
    }

    // The closing marker belongs to the last code page. An open fence
    // (including a close right at EOF) extends through the current tail.
    pub(in crate::view::conversation) fn code_range(
        &self,
        offset: usize,
        len: usize,
    ) -> Option<std::ops::Range<usize>> {
        let fence = self.fence(offset)?;
        Some(fence.start..fence.end.unwrap_or(len))
    }

    pub(in crate::view::conversation) fn full_code<'a>(
        &self,
        source: &'a str,
        start: usize,
    ) -> Option<&'a str> {
        self.fence(start).map(|f| f.code(source))
    }

    pub(in crate::view::conversation) fn display<'a>(
        &self,
        source: &'a str,
        start: usize,
        end: Option<usize>,
    ) -> Cow<'a, str> {
        let slice = &source[start..end.unwrap_or(source.len())];
        if let Some(fence) = self.fence(start).filter(|f| f.start != start) {
            Cow::Owned(format!("{}{slice}", &source[fence.start..fence.body]))
        } else {
            Cow::Borrowed(slice)
        }
    }
}
// TextView starts its grammar at the beginning of each piece. Only cut
// where Syntect has returned to its initial top-level context. In particular,
// a multiline comment or raw string must not restart as executable code.
fn can_restart(language: Option<&str>, piece: &str, next: &str) -> bool {
    use std::sync::LazyLock;
    use syntect::parsing::{ParseState, SyntaxSet};
    static SYNTAXES: LazyLock<SyntaxSet> = LazyLock::new(two_face::syntax::extra_newlines);
    let Some(language) = language else {
        return true;
    };
    if matches!(language, "text" | "txt" | "plaintext") {
        return true;
    }
    if piece.len() + next.len() > MAX_PROBE_BYTES {
        return false;
    }
    let Some(syntax) = SYNTAXES.find_syntax_by_token(language) else {
        return false;
    };
    let mut parser = ParseState::new(syntax);
    // Compare the actual first line of the next piece. A parser may still
    // hold a statement context until that line starts. Restart only when
    // each span has the same scopes and both parsers end in the same state.
    use syntect::parsing::ScopeStack;
    let mut scopes = ScopeStack::default();
    for line in piece.split_inclusive('\n') {
        let Ok(ops) = parser.parse_line(line, &SYNTAXES) else {
            return false;
        };
        for (_, op) in ops {
            if scopes.apply(&op).is_err() {
                return false;
            }
        }
    }
    let spans = |parser: &mut ParseState, mut stack: ScopeStack| {
        let mut styles = Vec::new();
        let mut start = 0;
        for (pos, op) in parser.parse_line(next, &SYNTAXES).ok()? {
            if pos > start {
                styles.push((pos, stack.clone()));
            }
            stack.apply(&op).ok()?;
            start = pos;
        }
        styles.push((next.len(), stack));
        Some(styles)
    };
    let mut fresh = ParseState::new(syntax);
    let Some(expected) = spans(&mut parser, scopes) else {
        return false;
    };
    spans(&mut fresh, ScopeStack::default()) == Some(expected) && parser == fresh
}

#[cfg(test)]
mod tests {
    use super::AnswerParts;

    fn can_restart(lang: Option<&str>, source: &str) -> bool {
        super::can_restart(lang, source, "next_line()\n")
    }

    #[test]
    fn code_highlighting_resumes_only_outside_multiline_constructs() {
        assert!(can_restart(
            Some("rust"),
            "let v_000 = compute(0); // 流式🙂\n"
        ));
        assert!(!can_restart(Some("rust"), "/* multi\n"));
        assert!(!can_restart(Some("rust"), "let s = r#\"pending\n"));
        assert!(can_restart(Some("rust"), "/* multi\nline */\n"));
        assert!(!can_restart(Some("python"), "s = \"\"\"pending\n"));
    }

    #[test]
    fn jumping_from_each_end_stays_inside_the_selected_fence() {
        let code = "行🙂\n".repeat(60);
        let source = format!("~~~text\n{code}~~~\n\n说明\n\n~~~txt\n{code}~~~");
        let parts = AnswerParts::from_source(&source);
        let next = source.find("~~~txt").unwrap();
        for start in [0, next] {
            let range = parts.code_range(start, source.len()).unwrap();
            let end = range.end - 1;
            assert_eq!(range.start, start);
            assert_eq!(parts.code_range(end, source.len()), Some(range.clone()));
            assert!(parts.cuts.iter().any(|&cut| start < cut && cut < end));
            assert_eq!(parts.full_code(&source, end), Some(code.trim_end()));
            if start == 0 {
                assert!(end < next)
            } else {
                assert_eq!(range.end, source.len())
            }
        }
        assert!(
            parts
                .code_range(source.find("说明").unwrap(), source.len())
                .is_none()
        );
    }

    #[test]
    fn virtual_fence_keeps_one_copy_range_and_exact_original_rows() {
        for newline in ["\n", "\r\n"] {
            let code = "let v = 42; // 流式🙂\n".repeat(160).replace('\n', newline);
            let text =
                format!("说明{newline}{newline}```rust{newline}{code}```{newline}{newline}后续");
            let saved = AnswerParts::from_source(&text);
            assert!(saved.cuts.len() > 3, "{:?}", saved.cuts);
            let mut live = AnswerParts::default();
            for (i, ch) in text.char_indices() {
                live.extend(&text[..i + ch.len_utf8()], i);
            }
            assert_eq!(saved.cuts, live.cuts);
            let mut rendered = String::new();
            let mut heads = 0;
            for (i, &start) in live.cuts.iter().enumerate() {
                let end = live.cuts.get(i + 1).copied();
                if let Some(full) = live.full_code(&text, start) {
                    let (continuation, _) = live.code_page(start, end);
                    heads += usize::from(!continuation);
                    assert_eq!(full, code.strip_suffix(newline).unwrap());
                    let display = live.display(&text, start, end);
                    let body = display.strip_prefix(&format!("```rust{newline}")).unwrap();
                    rendered.push_str(body.strip_suffix(&format!("```{newline}")).unwrap_or(body));
                }
            }
            assert_eq!(rendered, code);
            assert_eq!(heads, 1);
            assert_eq!(&text[live.tail()..], format!("{newline}后续"));
        }
    }

    #[test]
    fn copy_distinguishes_open_fence_shorter_marker_and_eof_close() {
        let code = "hello\n".repeat(90) + "~~~\nend";
        let open = format!("~~~~text\n{code}");
        for text in [
            open.clone(),
            format!("{open}\n  ~~~~ "),
            format!("{open}\n~~~~~\n"),
        ] {
            let parts = AnswerParts::from_source(&text);
            assert_eq!(parts.full_code(&text, 0), Some(code.as_str()));
        }
    }

    #[test]
    fn comment_crossing_the_target_line_stays_in_one_piece() {
        let text = format!(
            "```rust\n{}/*\n{}*/\n{}```",
            "let x = 1;\n".repeat(60),
            "注释\n".repeat(50),
            "let y = 2;\n".repeat(75)
        );
        let parts = AnswerParts::from_source(&text);
        let comment = text.find("/*").unwrap()..text.find("*/").unwrap() + 2;
        assert!(!parts.cuts.is_empty());
        assert!(!parts.cuts.iter().any(|at| comment.contains(at)));
    }

    #[test]
    fn quoted_and_nested_fences_stay_in_their_parent() {
        let quote = format!("> ```text\n{}> ```", "> x\n".repeat(90));
        let list = format!("- item\n  ```text\n{}  ```", "  x\n".repeat(90));
        for source in [quote, list] {
            assert!(AnswerParts::from_source(&source).fences.is_empty());
        }
    }
}
