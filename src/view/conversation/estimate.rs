//! Lightweight content-aware row height estimator for the virtualized GPUI transcript.
//!
//! Replaces the single static `ROW_HINT = 250 px` constant with an O(N) single-pass estimate
//! tailored to the actual turns and pages in the current session (folded turns, raw source pages,
//! code blocks, tables, and wrapped prose), keeping scrollbar proportions steady without measuring
//! offscreen rows up front.

use gpui_kit::{Pixels, px};

/// Fallback row height when the transcript has no rows yet.
pub(in crate::view::conversation) const DEFAULT_ROW_HINT: Pixels = px(220.);

const MIN_ROW_HINT: f32 = 96.;
const MAX_ROW_HINT: f32 = 460.;

const MIN_ROW_PX: f32 = 64.;
const MAX_ROW_PX: f32 = 960.;

/// Approximate visual character columns per wrapped line inside the 880 px chat column.
const PROSE_WRAP_COLS: usize = 72;
const PROSE_LINE_PX: f32 = 22.;
const SOURCE_LINE_PX: f32 = 20.;
const CODE_CHROME_PX: f32 = 46.;
const TABLE_ROW_PX: f32 = 32.;
const HEADING_EXTRA_PX: f32 = 14.;
const BLANK_GAP_PX: f32 = 10.;
const QUESTION_CHROME_PX: f32 = 76.;
const AGENT_HEADER_PX: f32 = 34.;
const FOOTER_PX: f32 = 32.;

/// Estimates the rendered pixel height of one user question bubble (respecting the 8-line /
/// 480-char default preview cap unless `expanded` is true).
pub(in crate::view::conversation) fn question_height(question: &str, expanded: bool) -> f32 {
    if question.is_empty() {
        return 0.;
    }
    let (body, attachments) = crate::media_cache::parse_question_attachments(question);
    let text_height = if body.is_empty() {
        0.
    } else {
        let visual_lines = wrapped_lines(body, 56, if expanded { 120 } else { 8 });
        (visual_lines as f32) * PROSE_LINE_PX
    };
    let media_height = if attachments.is_empty() {
        0.
    } else if attachments.iter().any(|a| a.is_image()) {
        118.
    } else {
        38.
    };
    QUESTION_CHROME_PX + text_height + media_height
}

/// Estimates the rendered pixel height of one Markdown or raw-source answer slice.
pub(in crate::view::conversation) fn slice_height(
    slice: &str,
    raw: bool,
    folded: bool,
    is_first: bool,
    is_last: bool,
    question: Option<(&str, bool)>,
) -> f32 {
    let mut height = 16.;
    if is_first {
        if let Some((q, expanded)) = question {
            height += question_height(q, expanded);
        }
        height += AGENT_HEADER_PX;
    }
    if folded {
        height += 26.;
    } else if raw {
        let lines = slice.lines().count().max(1);
        height += 24. + (lines as f32) * SOURCE_LINE_PX;
    } else if !slice.is_empty() {
        height += markdown_body_height(slice);
    }
    if is_last {
        height += FOOTER_PX;
    }
    height.clamp(MIN_ROW_PX, MAX_ROW_PX)
}

/// Converts a sum of estimated row heights and total row count into a clamped GPUI uniform hint.
pub(in crate::view::conversation) fn uniform_hint(total_height: f32, rows: usize) -> Pixels {
    if rows == 0 || !total_height.is_finite() || total_height <= 0. {
        return DEFAULT_ROW_HINT;
    }
    px((total_height / rows as f32).clamp(MIN_ROW_HINT, MAX_ROW_HINT))
}

fn wrapped_lines(text: &str, cols: usize, max_lines: usize) -> usize {
    let mut total = 0usize;
    for line in text.lines() {
        let width = visual_columns(line);
        total += width.div_ceil(cols).max(1);
        if total >= max_lines {
            return max_lines;
        }
    }
    total.max(1)
}

fn markdown_body_height(slice: &str) -> f32 {
    let mut height = 8.;
    let mut in_fence = false;
    let mut fence_marker = 0u8;
    let mut fence_len = 0usize;
    for raw in slice.lines() {
        let trimmed = raw.trim();
        if in_fence {
            if is_fence_close(trimmed, fence_marker, fence_len) {
                in_fence = false;
            } else {
                height += SOURCE_LINE_PX;
            }
            continue;
        }
        if let Some((marker, len)) = fence_open(trimmed) {
            in_fence = true;
            fence_marker = marker;
            fence_len = len;
            height += CODE_CHROME_PX;
            continue;
        }
        if trimmed.is_empty() {
            height += BLANK_GAP_PX;
            continue;
        }
        if trimmed.starts_with('|') {
            height += TABLE_ROW_PX;
            continue;
        }
        let cols = visual_columns(trimmed);
        let wrapped = cols.div_ceil(PROSE_WRAP_COLS).max(1);
        height += (wrapped as f32) * PROSE_LINE_PX;
        if trimmed.starts_with('#') {
            height += HEADING_EXTRA_PX;
        }
    }
    height
}

#[inline]
fn visual_columns(line: &str) -> usize {
    line.chars()
        .map(|ch| if ch.is_ascii() { 1 } else { 2 })
        .sum()
}

fn fence_open(trimmed: &str) -> Option<(u8, usize)> {
    let bytes = trimmed.as_bytes();
    let &mark = bytes.first()?;
    if !matches!(mark, b'`' | b'~') {
        return None;
    }
    let run = bytes.iter().take_while(|&&b| b == mark).count();
    if run < 3 {
        return None;
    }
    if mark == b'`' && bytes[run..].contains(&b'`') {
        return None;
    }
    Some((mark, run))
}

fn is_fence_close(trimmed: &str, marker: u8, open_len: usize) -> bool {
    let bytes = trimmed.as_bytes();
    bytes.len() >= open_len && bytes.iter().all(|&b| b == marker)
}

#[cfg(test)]
mod tests {
    use super::{DEFAULT_ROW_HINT, slice_height, uniform_hint};
    use gpui_kit::px;

    #[test]
    fn distinguishes_short_folded_and_tall_code_rows() {
        let short = slice_height("好的。", false, false, true, true, Some(("你好", false)));
        let folded = slice_height(
            &"很长的内容\n".repeat(80),
            false,
            true,
            true,
            true,
            Some(("提问", false)),
        );
        let code = slice_height(
            &format!("```rust\n{}```", "let x = 1;\n".repeat(16)),
            false,
            false,
            false,
            false,
            None,
        );
        assert!(short < 220.);
        assert!(folded < 220.);
        assert!(code > 340.);
    }

    #[test]
    fn clamps_uniform_hint_and_falls_back_when_empty() {
        assert_eq!(uniform_hint(0., 0), DEFAULT_ROW_HINT);
        assert_eq!(uniform_hint(40., 2), px(96.));
        assert_eq!(uniform_hint(5000., 2), px(460.));
        assert_eq!(uniform_hint(360., 2), px(180.));
    }
}
