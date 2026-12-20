//! Keep a single GPUI scroll surface. Only the final part of a live answer
//! changes; completed parts are ordinary virtual list rows.
mod fence;
use super::*;

#[derive(Default)]
pub(crate) struct AnswerParts {
    first_row: usize,
    cuts: Vec<usize>,
    source_cuts: Vec<usize>,
    raw: bool,
    gaps: usize,
    lines: usize,
    fences: Vec<fence::Fence>,
    skip_probes: bool,
}

// Probe groups of blocks, never individual tokens. Bound the parser input on
// the UI thread even for pathological output (e.g. a giant open code fence).
const GAPS_PER_PROBE: usize = 12;
const MAX_PROBE_BYTES: usize = 16 * 1024;

impl AnswerParts {
    pub(crate) fn from_source(source: &str) -> Self {
        let mut parts = Self::default();
        parts.extend(source, 0);
        // Source mode has no Markdown boundaries. Keep complete lines and
        // slice the original bytes so search offsets work for CRLF and UTF-8.
        let mut start = 0;
        let mut lines = 0;
        for (index, _) in source.match_indices('\n') {
            lines += 1;
            let next = index + 1;
            if next < source.len() && (lines == 20 || next - start >= 4096) {
                parts.source_cuts.push(next);
                start = next;
                lines = 0;
            }
        }
        parts
    }

    fn boundaries(&self) -> &[usize] {
        if self.raw {
            &self.source_cuts
        } else {
            &self.cuts
        }
    }

    fn tail(&self) -> usize {
        self.cuts.last().copied().unwrap_or(0)
    }

    fn extend(&mut self, source: &str, old_len: usize) {
        // Reference and footnote definitions can affect *earlier* blocks.
        // Include the previous byte in case the marker straddled two deltas.
        let bytes = source.as_bytes();
        if bytes[old_len.saturating_sub(1)..]
            .windows(2)
            .any(|w| w == b"]:")
        {
            self.cuts.clear();
            self.fences.clear();
            self.skip_probes = true;
            return;
        }
        if self.skip_probes {
            return;
        }
        for i in old_len..bytes.len() {
            if i > 0 && bytes[i - 1] == b'\n' && self.code_line(source, i) {
                continue;
            }
            if !after_blank_line(&bytes[..i]) || matches!(bytes[i], b'\n' | b'\r') {
                continue;
            }
            self.gaps += 1;
            if self.gaps < GAPS_PER_PROBE {
                continue;
            }
            self.gaps = 0;
            let start = self.tail();
            if i - start > MAX_PROBE_BYTES {
                // Leave the rest to TextView's incremental parser.
                self.skip_probes = true;
                break;
            }
            if let Some(offset) = block_boundary(&source[start..i]) {
                self.cuts.push(start + offset);
            }
        }
    }
}

fn after_blank_line(bytes: &[u8]) -> bool {
    bytes.ends_with(b"\n\n") || bytes.ends_with(b"\n\r\n")
}

// Use the same GFM parser as GPUI Kit. Keep the final top-level block in
// the mutable tail: it can still be an open fence, list, table or quote.
fn parse(source: &str) -> Option<markdown::mdast::Node> {
    use markdown::ParseOptions;
    // As in GPUI Kit, malformed input must not unwind through the UI.
    std::panic::catch_unwind(|| {
        let mut options = ParseOptions::gfm();
        options.constructs.math_flow = true;
        options.constructs.math_text = true;
        markdown::to_mdast(source, &options)
    })
    .ok()?
    .ok()
}

fn block_boundary(source: &str) -> Option<usize> {
    use markdown::mdast::Node;
    let root = parse(source)?;
    let children = root.children()?;
    let [.., previous, last] = children.as_slice() else {
        return None;
    };
    if !matches!(
        previous,
        Node::Paragraph(_) | Node::Heading(_) | Node::Code(_) | Node::Table(_)
    ) {
        return None;
    }
    let offset = last.position()?.start.offset;
    let before = source.get(..offset)?;
    let line = before.rfind('\n')? + 1;
    (after_blank_line(&source.as_bytes()[..line]) && line >= previous.position()?.end.offset)
        .then_some(line)
}

#[derive(Default)]
pub(crate) struct Transcript {
    saved: Vec<AnswerParts>,
    live: AnswerParts,
}

impl Transcript {
    pub(super) fn parts(&self, turn: usize) -> &AnswerParts {
        self.saved.get(turn).unwrap_or(&self.live)
    }

    pub(crate) fn first(&self, turn: usize) -> usize {
        self.parts(turn).first_row
    }

    pub(super) fn answer_row(&self, turn: usize, offset: usize) -> usize {
        let parts = self.parts(turn);
        parts.first_row + parts.boundaries().partition_point(|&cut| cut <= offset)
    }

    pub(super) fn locate(&self, row: usize) -> (usize, usize, Option<usize>) {
        let turn = if row >= self.live.first_row {
            self.saved.len()
        } else {
            self.saved.partition_point(|part| part.first_row <= row) - 1
        };
        let parts = self.parts(turn);
        let index = row - parts.first_row;
        let cuts = parts.boundaries();
        let start = if index == 0 { 0 } else { cuts[index - 1] };
        (turn, start, cuts.get(index).copied())
    }

    fn index(&mut self, mut mode: impl FnMut(usize) -> (bool, bool)) {
        let mut row = 0;
        for (turn, parts) in self.saved.iter_mut().enumerate() {
            parts.first_row = row;
            row += 1;
            let (folded, raw) = mode(turn);
            parts.raw = raw;
            if !folded {
                row += parts.boundaries().len();
            }
        }
        self.live.first_row = row;
    }
}

impl Reading {
    // A receipt may have been reconciled, or the stored text may have
    // changed under the same request ID. Only reuse byte-identical rows.
    pub(crate) fn unchanged_prefix(old: &[turnforge::Turn], new: &[turnforge::Turn]) -> usize {
        old.iter()
            .zip(new)
            .take_while(|(a, b)| {
                a.request == b.request && a.input == b.input && a.output == b.output
            })
            .count()
    }
}

impl Desk {
    pub(crate) fn start_reply(&mut self, queued: bool) {
        let rows = &mut self.reading.rows;
        let start = rows.live.first_row;
        // The tool summary and usage link move to the new turn. Only the
        // first and last rows of the previous answer can change height.
        if let Some(previous) = rows.saved.last() {
            self.transcript_list
                .remeasure_items(previous.first_row..previous.first_row + 1);
            if start > previous.first_row + 1 {
                self.transcript_list.remeasure_items(start - 1..start);
            }
        }
        rows.live = AnswerParts {
            first_row: start,
            ..Default::default()
        };
        self.reading
            .navigation
            .start_reply(&self.transcript_list, start, queued);
    }

    pub(crate) fn append_reply(&mut self, delta: &str, cx: &mut Context<Self>) {
        if !self.transcript_list.is_following_tail() {
            self.reading.navigation.new_content = true;
        }
        let old_len = self.partial.len();
        self.partial.push_str(delta);
        let parts = &mut self.reading.rows.live;
        let old_count = parts.cuts.len();
        parts.extend(&self.partial, old_len);
        if old_count == parts.cuts.len() {
            self.reply.update(cx, |state, cx| state.push_str(delta, cx));
        } else {
            let start = parts.first_row + 1;
            let common = old_count.min(parts.cuts.len());
            scroll::splice(
                &self.transcript_list,
                start + common..start + old_count,
                parts.cuts.len() - common,
            );
            let tail = parts.display(&self.partial, parts.tail(), None);
            self.reply = cx.new(|cx| TextViewState::markdown(&tail, cx));
            let changed = parts.first_row + common;
            self.transcript_list.remeasure_items(changed..changed + 1);
        }
        let last = parts.first_row + parts.cuts.len();
        self.transcript_list.remeasure_items(last..last + 1);
    }

    fn index_answers(&mut self) {
        let reading = &mut self.reading;
        reading.rows.index(|turn| {
            let id = &self.data.turns[turn].request;
            (
                reading.folded.contains(id),
                reading.raw_answers.contains(id),
            )
        });
    }

    pub(crate) fn restore_rows(&mut self, keep: usize, saved: Vec<AnswerParts>, completed: bool) {
        let replaced = keep < self.reading.rows.saved.len();
        self.reading.rows.saved.truncate(keep);
        self.reading.rows.saved.extend(saved);
        if replaced && !completed {
            self.reading.streamed = None;
        }
        if completed {
            self.reading.rows.live = AnswerParts::default();
        }
        self.index_answers();
        let live = &self.reading.rows.live;
        let count = live.first_row
            + if self.question.is_empty() {
                0
            } else {
                1 + live.cuts.len()
            };
        if replaced || self.transcript_list.item_count() != count {
            scroll::restore(&self.transcript_list, count);
        } else if count > 0 {
            let last = self
                .reading
                .rows
                .saved
                .len()
                .saturating_sub(usize::from(self.question.is_empty()));
            self.transcript_list
                .remeasure_items(self.reading.rows.first(last)..count);
        }
    }

    pub(super) fn resize_answer(&mut self, turn: usize) {
        let start = self.reading.rows.first(turn);
        let old_end = self.reading.rows.first(turn + 1);
        self.index_answers();
        let end = self.reading.rows.first(turn + 1);
        if end != old_end {
            scroll::splice(&self.transcript_list, start + 1..old_end, end - start - 1);
        }
        // Source and preview can have the same row count but different heights.
        self.transcript_list.remeasure_items(start..end);
    }

    pub(crate) fn remeasure_header(&self, turn: usize) {
        let row = self.reading.rows.first(turn);
        self.transcript_list.remeasure_items(row..row + 1);
    }
}
#[cfg(test)]
mod tests {
    use super::{AnswerParts, Transcript};

    #[test]
    fn source_pages_keep_crlf_and_map_search_offsets_across_mode_changes() {
        let source = "🙂中文\r\n".repeat(1000) + "尾";
        let mut rows = Transcript {
            saved: vec![AnswerParts::from_source(&source), AnswerParts::default()],
            ..Default::default()
        };
        for raw in [false, true, false, true] {
            rows.index(|i| (false, raw && i == 0));
            assert_eq!(rows.first(1), if raw { 51 } else { 1 });
            let mut restored = String::new();
            for row in 0..rows.first(1) {
                let (turn, start, end) = rows.locate(row);
                assert_eq!(turn, 0);
                assert_eq!(rows.answer_row(0, start), row);
                let text = &source[start..end.unwrap_or(source.len())];
                if raw {
                    assert!(text.lines().count() <= 20);
                }
                restored.push_str(text);
            }
            assert_eq!(restored, source);
            assert_eq!(
                rows.answer_row(0, source.find('尾').unwrap()),
                rows.first(1) - 1
            );
        }
        rows.index(|i| (i == 0, true));
        assert_eq!(rows.locate(1).0, 1);
    }

    #[test]
    fn reload_reuses_only_matching_requests_questions_and_answers() {
        let make = |i: usize| turnforge::Turn {
            request: i.to_string(),
            input: "提问".into(),
            output: "段落🙂\n\n".repeat(20),
            audio: vec![],
            images: vec![],
        };
        let old: Vec<_> = (0..1000).map(make).collect();
        let mut new: Vec<_> = (0..1001).map(make).collect();
        let keep = super::Reading::unchanged_prefix;
        assert_eq!(keep(&old, &new), 1000);
        assert_eq!(keep(&new, &old[..500]), 500);
        new[999].output.push('!');
        assert_eq!(keep(&old, &new), 999);
        new[501].input.push('?');
        assert_eq!(keep(&old, &new), 501);
        new[0].request.push('x');
        assert_eq!(keep(&old, &new), 0);
    }

    #[test]
    fn streaming_and_reopening_have_identical_utf8_boundaries() {
        for newline in ["\n", "\r\n"] {
            let source = ("段落🙂\n\n```rust\nfn main() {}\n```\n\n".repeat(35) + "结束")
                .replace('\n', newline);
            let saved = AnswerParts::from_source(&source);
            assert!(saved.cuts.len() > 2);
            let mut live = AnswerParts::default();
            for (pos, ch) in source.char_indices() {
                live.extend(&source[..pos + ch.len_utf8()], pos);
            }
            assert_eq!(live.cuts, saved.cuts);
            let transcript = Transcript {
                live,
                ..Default::default()
            };
            let mut full = String::new();
            for row in 0..=saved.cuts.len() {
                let (turn, start, end) = transcript.locate(row);
                assert_eq!(turn, 0);
                let part = &source[start..end.unwrap_or(source.len())];
                assert_eq!(part.matches("```").count() % 2, 0);
                full.push_str(part);
            }
            assert_eq!(full, source);
        }
    }

    #[test]
    fn paragraph_boundaries_never_cut_inside_nested_blocks() {
        let body = "value\n\n".repeat(40);
        for source in [
            format!("```text\n{body}"),
            format!("~~~~\n{body}~~~~\n"),
            "- first\n\n  more\n\n".repeat(30),
            "    indented\n\n".repeat(30),
        ] {
            let parts = AnswerParts::from_source(&source);
            for cut in &parts.cuts {
                assert!(parts.code_page(*cut, None).0);
            }
        }
    }

    #[test]
    fn late_reference_definition_restores_a_single_document() {
        let mut text = "[see][ref]\n\n".repeat(40);
        let mut live = AnswerParts::from_source(&text);
        assert!(!live.cuts.is_empty());
        for delta in ["[ref]", ": https://example.org\n\n", &"more\n\n".repeat(35)] {
            let old = text.len();
            text.push_str(delta);
            live.extend(&text, old);
        }
        assert!(live.cuts.is_empty());
        assert!(AnswerParts::from_source(&text).cuts.is_empty());
    }

    #[test]
    fn folding_and_source_mode_shift_later_rows_without_changing_turn_ids() {
        let source = "paragraph\n\n".repeat(48);
        let mut layout = Transcript {
            saved: vec![
                AnswerParts::from_source(&source),
                AnswerParts::from_source(&source),
            ],
            live: AnswerParts::from_source(&source),
        };
        let n = layout.live.cuts.len() + 1;
        assert!(n > 1);
        for hidden in [false, true, false] {
            layout.index(|turn| (turn == 0 && hidden, false));
            let first = if hidden { 1 } else { n };
            assert_eq!(layout.first(1), first);
            assert_eq!(layout.first(2), first + n);
            assert_eq!(layout.locate(first - 1).0, 0);
            assert_eq!(layout.locate(first).0, 1);
            assert_eq!(layout.locate(first + n).0, 2);
            assert_eq!(layout.locate(first + n * 2 - 1).2, None);
            let cut = layout.saved[1].cuts[0];
            assert_eq!(layout.answer_row(1, cut - 1), first);
            assert_eq!(layout.answer_row(1, cut), first + 1);
        }
    }
}
