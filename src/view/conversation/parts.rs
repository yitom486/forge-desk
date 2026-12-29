//! Keep a single GPUI scroll surface. Only the final part of a live answer
//! changes; completed parts are ordinary virtual list rows.
mod cursor;
mod fence;
use super::*;

#[derive(Default)]
pub(crate) struct AnswerParts {
    first_row: usize,
    cuts: Vec<usize>,
    source_cuts: Vec<usize>,
    raw: bool,
    pub(in crate::view) has_media: bool,
    pub(in crate::view) has_rich: bool,
    // Saved turns are immutable. A mode change invalidates just this turn's height.
    height: std::cell::Cell<Option<(bool, bool, f32)>>,
    cursor: cursor::Cursor,
    pending_fence: Option<fence::PendingFence>,
    fences: Vec<fence::Fence>,
    disabled: bool,
}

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

    pub(in crate::view) fn page_count(&self) -> usize {
        1 + self.boundaries().len()
    }

    pub(in crate::view) fn page_bounds(&self, index: usize) -> (usize, Option<usize>) {
        let cuts = self.boundaries();
        let start = if index == 0 { 0 } else { cuts[index - 1] };
        (start, cuts.get(index).copied())
    }

    pub(super) fn first_cut(&self) -> Option<usize> {
        self.boundaries().first().copied()
    }

    fn tail(&self) -> usize {
        self.cuts.last().copied().unwrap_or(0)
    }

    fn extend(&mut self, source: &str, old_len: usize) {
        // Reference and footnote definitions can affect *earlier* blocks.
        // Include the previous byte in case the marker straddled two deltas.
        let bytes = source.as_bytes();
        // Overlap only enough bytes to catch a media or rich-block marker split across updates.
        if !self.has_media {
            self.has_media = bytes[old_len.saturating_sub(1)..]
                .windows(2)
                .any(|s| s == b"![")
                || bytes[old_len.saturating_sub(6)..]
                    .windows(7)
                    .any(|s| s.eq_ignore_ascii_case(b"mermaid"));
        }
        if !self.has_rich {
            self.has_rich = bytes[old_len..].iter().any(|&b| matches!(b, b'$' | b'`'))
                || bytes[old_len.saturating_sub(1)..]
                    .windows(2)
                    .any(|s| s == b"[!" || s == b"](")
                || bytes[old_len.saturating_sub(3)..]
                    .windows(4)
                    .any(|s| s.eq_ignore_ascii_case(b"diff"))
                || bytes[old_len.saturating_sub(4)..]
                    .windows(5)
                    .any(|s| s.eq_ignore_ascii_case(b"patch"))
                || bytes[old_len.saturating_sub(7)..]
                    .windows(8)
                    .any(|s| s.eq_ignore_ascii_case(b"<details"));
        }
        if bytes[old_len.saturating_sub(1)..]
            .windows(2)
            .any(|w| w == b"]:")
        {
            self.cuts.clear();
            self.fences.clear();
            self.pending_fence = None;
            self.cursor.reset();
            self.disabled = true;
            return;
        }
        if self.disabled {
            return;
        }
        while let Some(action) = self.cursor.next_action(source) {
            match action {
                cursor::LineAction::Continue => {}
                cursor::LineAction::OpenTopFence {
                    start,
                    body,
                    lang,
                    can_cut_before,
                } => {
                    self.open_top_fence(source, start, body, lang, can_cut_before);
                }
                cursor::LineAction::TopFenceLine {
                    line_start,
                    line_end,
                    closes,
                } => {
                    self.step_top_fence_line(source, line_start, line_end, closes);
                }
                cursor::LineAction::CutBefore(cut) => {
                    if cut > self.tail() {
                        self.cuts.push(cut);
                    }
                }
            }
        }
    }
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

    pub(in crate::view) fn answer_row(&self, turn: usize, offset: usize) -> usize {
        let parts = self.parts(turn);
        parts.first_row + parts.boundaries().partition_point(|&cut| cut <= offset)
    }

    pub(super) fn turn_at(&self, row: usize) -> usize {
        if row >= self.live.first_row {
            self.saved.len()
        } else {
            self.saved.partition_point(|part| part.first_row <= row) - 1
        }
    }
    pub(in crate::view) fn locate(&self, row: usize) -> (usize, usize, Option<usize>) {
        let turn = self.turn_at(row);
        let parts = self.parts(turn);
        let index = row - parts.first_row;
        let cuts = parts.boundaries();
        let start = if index == 0 { 0 } else { cuts[index - 1] };
        (turn, start, cuts.get(index).copied())
    }

    pub(super) fn index(&mut self, mut mode: impl FnMut(usize) -> (bool, bool)) {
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

    pub(super) fn row_count(&self, has_live_question: bool) -> usize {
        self.live.first_row
            + if has_live_question {
                1 + self.live.cuts.len()
            } else {
                0
            }
    }

    pub(crate) fn apply_saved(
        &mut self,
        keep: usize,
        saved: Vec<AnswerParts>,
        completed: bool,
    ) -> bool {
        let replaced = keep < self.saved.len();
        self.saved.truncate(keep);
        self.saved.extend(saved);
        if completed {
            self.live = AnswerParts::default();
        }
        replaced
    }

    pub(super) fn prepend_saved(&mut self, older: Vec<AnswerParts>) {
        self.saved.splice(0..0, older);
    }

    pub(super) fn estimated_row_height(
        &self,
        turns: &[turnforge::Turn],
        live_question: &str,
        live_answer: &str,
        folded: &HashSet<String>,
        full_questions: &HashSet<String>,
    ) -> Pixels {
        let mut total = 0f32;
        let mut rows = 0usize;
        for (ix, parts) in self.saved.iter().enumerate() {
            let Some(turn) = turns.get(ix) else { break };
            let is_folded = folded.contains(&turn.request);
            let q_expanded = full_questions.contains(&turn.request);
            if is_folded {
                total += estimate::slice_height(
                    &turn.output,
                    false,
                    true,
                    true,
                    true,
                    Some((&turn.input, q_expanded)),
                );
                rows += 1;
                continue;
            }
            let cuts = parts.boundaries();
            let pages = 1 + cuts.len();
            if let Some((raw, expanded, height)) = parts.height.get()
                && raw == parts.raw
                && expanded == q_expanded
            {
                total += height;
                rows += pages;
                continue;
            }
            let mut height = 0.;
            for page in 0..pages {
                let start = if page == 0 { 0 } else { cuts[page - 1] };
                let end = cuts.get(page).copied().unwrap_or(turn.output.len());
                let slice = turn.output.get(start..end).unwrap_or("");
                height += estimate::slice_height(
                    slice,
                    parts.raw,
                    false,
                    page == 0,
                    page + 1 == pages,
                    (page == 0).then_some((turn.input.as_str(), q_expanded)),
                );
                rows += 1;
            }
            parts.height.set(Some((parts.raw, q_expanded, height)));
            total += height;
        }
        if !live_question.is_empty() {
            let cuts = self.live.boundaries();
            let pages = 1 + cuts.len();
            for page in 0..pages {
                let start = if page == 0 { 0 } else { cuts[page - 1] };
                let end = cuts
                    .get(page)
                    .copied()
                    .unwrap_or(live_answer.len())
                    .min(live_answer.len());
                let slice = live_answer.get(start..end).unwrap_or("");
                total += estimate::slice_height(
                    slice,
                    false,
                    false,
                    page == 0,
                    page + 1 == pages,
                    (page == 0).then_some((live_question, false)),
                );
                rows += 1;
            }
        }
        estimate::uniform_hint(total, rows)
    }
}

impl Reading {
    pub(crate) fn reset_live_answer(&mut self) {
        self.reset_drip_after_reload();
        self.rows.live = AnswerParts {
            first_row: self.rows.live.first_row,
            ..Default::default()
        };
    }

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
    pub(crate) fn displayed_partial(&self) -> &str {
        let len = self.reading.committed.min(self.partial.len());
        &self.partial[..len]
    }

    fn current_row_hint(&self) -> Pixels {
        if self.reading.row_hint > px(0.) {
            self.reading.row_hint
        } else {
            estimate::DEFAULT_ROW_HINT
        }
    }

    /// A retry revises only the live answer, without starting a new question,
    /// reattaching the reader to the tail or dropping the tool history.
    pub(crate) fn reset_retry_answer(&mut self, cx: &mut Context<Self>) {
        let start = self.reading.rows.live.first_row;
        self.partial.clear();
        self.reading.reset_live_answer();
        self.set_reply(cx.new(|cx| TextViewState::markdown("", cx)), cx);
        self.reading.navigation.splice(
            &self.transcript_list,
            start..self.transcript_list.item_count(),
            1,
            self.current_row_hint(),
        );
        self.transcript_list.remeasure_items(start..start + 1);
        self.turn_bar.last_delta = None;
        self.last_checkpoint = None;
        self.last_checkpoint_len = 0;
    }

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
        self.reading.drip.reset();
        self.reading.drip_epoch = Some(std::time::Instant::now());
        self.reading.drip_wake = None;
        self.reading.drip_wake_at = None;
        self.reading.drip_next_wake = None;
        self.reading.reply_frame = Default::default();
        self.reading.committed = 0;
        self.reading.finish_after_drain = None;
        let row_hint = self.current_row_hint();
        self.reading
            .navigation
            .start_reply(&self.transcript_list, start, queued, row_hint);
    }

    fn drip_now(&mut self) -> f64 {
        self.reading
            .drip_epoch
            .get_or_insert_with(std::time::Instant::now)
            .elapsed()
            .as_secs_f64()
    }

    fn should_pace_stream(&self, cx: &App) -> bool {
        !cx.reduce_motion()
            && !self.finalizing()
            && !self.cancelling
            && self.reading.window_active
            && self.follows_reply()
            && self.transcript_visible()
            && ((self.job.is_some() || self.data.background.is_some())
                || self.reading.finish_after_drain.is_some())
    }

    pub(crate) fn watch_reply(&mut self, cx: &mut Context<Self>) {
        let target = self.reply.clone();
        self.reading.reply_rendered_len = target.read(cx).rendered_text().source().len();
        self.reading.reply_observer = Some(cx.observe(&target, |desk, reply, cx| {
            if desk.reply != reply {
                return;
            }
            let rendered_len = reply.read(cx).rendered_text().source().len();
            if rendered_len == desk.reading.reply_rendered_len {
                return;
            }
            desk.reading.reply_rendered_len = rendered_len;
            if !desk.question.is_empty() {
                let last = desk.reading.rows.live.first_row + desk.reading.rows.live.cuts.len();
                if last < desk.transcript_list.item_count() {
                    desk.transcript_list.remeasure_items(last..last + 1);
                }
                desk.notify_timeline(cx);
            }
        }));
    }

    pub(crate) fn set_reply(&mut self, reply: Entity<TextViewState>, cx: &mut Context<Self>) {
        self.reply = reply;
        self.watch_reply(cx);
    }

    /// Commits the next revealed prefix into the live reply.
    /// Returns `true` when the timeline must re-render immediately (first mount,
    /// segment split, or newly detected media); steady-state in-place appends wait
    /// for [`Desk::watch_reply`] so `remeasure_items` and timeline repainting run
    /// once after `TextViewState`'s background parse actually lands.
    fn commit_revealed(&mut self, target_shown: usize, cx: &mut Context<Self>) -> bool {
        let target_shown = target_shown.min(self.partial.len());
        let old_len = self.reading.committed;
        if target_shown <= old_len {
            return false;
        }
        let shown_text = &self.partial[..target_shown];
        let delta = &shown_text[old_len..];
        let row_hint = self.current_row_hint();
        let (needs_timeline, handoff) = {
            let parts = &mut self.reading.rows.live;
            let old_count = parts.cuts.len();
            let old_tail = parts.tail();
            let old_fence_prefix = parts.fence_prefix(old_tail);
            let had_media = parts.has_media;
            let had_rich = parts.has_rich;
            parts.extend(shown_text, old_len);
            let media_flipped = (!had_media && parts.has_media) || (!had_rich && parts.has_rich);
            if old_count == parts.cuts.len() {
                let details_closed = shown_text.as_bytes()[old_len.saturating_sub(9)..]
                    .windows(10)
                    .any(|w| w.eq_ignore_ascii_case(b"</details>"));
                let wrapped_tail = details_closed
                    .then(|| parts.display(shown_text, parts.tail(), None))
                    .filter(|displayed| displayed.as_ref() != &shown_text[parts.tail()..]);
                if let Some(wrapped) = wrapped_tail {
                    let last = parts.first_row + parts.cuts.len();
                    self.transcript_list.remeasure_items(last..last + 1);
                    (true, Some((wrapped.into_owned(), None)))
                } else {
                    self.reply.update(cx, |state, cx| state.push_str(delta, cx));
                    let needs_timeline = old_len == 0 || media_flipped;
                    if needs_timeline {
                        let last = parts.first_row + parts.cuts.len();
                        self.transcript_list.remeasure_items(last..last + 1);
                    }
                    (needs_timeline, None)
                }
            } else {
                let start = parts.first_row + 1;
                let common = old_count.min(parts.cuts.len());
                self.reading.navigation.splice(
                    &self.transcript_list,
                    start + common..start + old_count,
                    parts.cuts.len() - common,
                    row_hint,
                );
                let reuse_frozen = (parts.cuts.len() > old_count && old_len > old_tail)
                    .then(|| {
                        let cut = parts.cuts[old_count];
                        (cut >= old_len && parts.fence_prefix(old_tail) == old_fence_prefix).then(
                            || {
                                let frozen =
                                    parts.display(shown_text, old_tail, Some(cut)).into_owned();
                                (old_tail, cut, frozen)
                            },
                        )
                    })
                    .flatten();
                let tail = parts.display(shown_text, parts.tail(), None).into_owned();
                let changed = parts.first_row + common;
                self.transcript_list.remeasure_items(changed..changed + 1);
                let last = parts.first_row + parts.cuts.len();
                self.transcript_list.remeasure_items(last..last + 1);
                (true, Some((tail, reuse_frozen)))
            }
        };
        if let Some((tail, reuse_frozen)) = handoff {
            let next_reply = cx.new(|cx| TextViewState::markdown(&tail, cx));
            let previous = std::mem::replace(&mut self.reply, next_reply);
            if let Some((old_tail, cut, frozen)) = reuse_frozen {
                previous.update(cx, |state, cx| {
                    state.set_motion(TextViewMotion::default());
                    if cut > old_len {
                        state.push_str(&shown_text[old_len..cut], cx);
                    }
                });
                self.reading
                    .segments
                    .insert(&self.report_id, old_tail, &frozen, previous);
            }
            self.watch_reply(cx);
        }
        self.reading.committed = target_shown;
        self.turn_bar.last_delta = Some(std::time::Instant::now());
        needs_timeline
    }

    fn schedule_drip_timer(
        &mut self,
        delay: Duration,
        fallback_drain: bool,
        cx: &mut Context<Self>,
    ) {
        let deadline = std::time::Instant::now() + delay;
        if !fallback_drain
            && self.reading.drip_wake.is_some()
            && self
                .reading
                .drip_wake_at
                .is_some_and(|existing| existing <= deadline)
        {
            return;
        }
        self.reading.drip_wake_at = Some(deadline);
        self.reading.drip_wake = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(delay).await;
            let _ = this.update(cx, |desk, cx| {
                desk.reading.drip_wake = None;
                desk.reading.drip_wake_at = None;
                if fallback_drain {
                    desk.flush_revealed(cx);
                    desk.complete_drained_turn(cx);
                    cx.notify();
                } else {
                    desk.step_drip_without_window(cx);
                }
            });
        }));
    }

    fn step_drip_without_window(&mut self, cx: &mut Context<Self>) {
        if self.partial.is_empty() || self.reading.committed >= self.partial.len() {
            self.reading.drip_next_wake = None;
            if self.reading.finish_after_drain.is_some() {
                self.complete_drained_turn(cx);
                cx.notify();
            }
            return;
        }
        let live = self.job.is_some() || self.data.background.is_some();
        let instant = !self.should_pace_stream(cx);
        let now = self.drip_now();
        let step = self.reading.drip.step(&self.partial, live, instant, now);
        let needs_timeline = if step.changed {
            self.commit_revealed(step.shown, cx)
        } else {
            true
        };
        self.reading.drip_next_wake = step.next_wake;
        if !live && self.reading.committed >= self.partial.len() {
            self.complete_drained_turn(cx);
            cx.notify();
            return;
        }
        if let Some(wait) = step.next_wake
            && wait > DRIP_FRAME_THRESHOLD
        {
            self.schedule_drip_timer(wait, false, cx);
        }
        if needs_timeline {
            self.notify_timeline(cx);
        }
    }

    pub(super) fn schedule_reply_frame(
        &self,
        window: &mut Window,
        target: WeakEntity<Desk>,
        next: ReplyFrame,
    ) {
        let slot = &self.reading.reply_frame;
        if !ReplyFrame::request(slot, next) {
            return;
        }
        let slot = slot.clone();
        window.on_next_frame(move |window, cx| {
            let request = slot.take();
            let _ = target.update(cx, |desk, cx| {
                if !std::rc::Rc::ptr_eq(&slot, &desk.reading.reply_frame) {
                    return;
                }
                let moved = desk.tick_tail(window, cx);
                let notified_timeline = if request == ReplyFrame::Reveal {
                    desk.tick_drip(window, cx)
                } else {
                    false
                };
                // A structural reveal already invalidated the timeline. Otherwise
                // move the measured viewport or sample the last word's fade.
                if notified_timeline {
                    return;
                }
                if moved {
                    desk.notify_timeline(cx);
                } else if window.is_visible()
                    && window.is_window_active()
                    && desk.should_pace_stream(cx)
                    && desk
                        .turn_bar
                        .last_delta
                        .is_some_and(|t| t.elapsed() < REPLY_FADE * 2)
                {
                    App::notify(cx, desk.reply.entity_id());
                }
            });
        });
    }

    fn tick_drip(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        self.reading.window_active = window.is_visible() && window.is_window_active();
        if self.partial.is_empty() || self.reading.committed >= self.partial.len() {
            self.reading.drip_next_wake = None;
            if self.reading.finish_after_drain.is_some() {
                self.complete_drained_turn(cx);
                cx.notify();
                return true;
            }
            return false;
        }
        let live = self.job.is_some() || self.data.background.is_some();
        let instant = !self.should_pace_stream(cx);
        let now = self.drip_now();
        let step = self.reading.drip.step(&self.partial, live, instant, now);
        let needs_timeline = if step.changed {
            self.commit_revealed(step.shown, cx)
        } else {
            false
        };
        self.reading.drip_next_wake = step.next_wake;
        if !live && self.reading.committed >= self.partial.len() {
            self.complete_drained_turn(cx);
            cx.notify();
            return true;
        }
        if let Some(wait) = step.next_wake {
            if wait <= DRIP_FRAME_THRESHOLD {
                if live {
                    self.reading.drip_wake = None;
                    self.reading.drip_wake_at = None;
                }
                self.schedule_reply_frame(window, cx.weak_entity(), ReplyFrame::Reveal);
            } else {
                self.schedule_drip_timer(wait, false, cx);
            }
        }
        if needs_timeline {
            self.notify_timeline(cx);
            return true;
        }
        false
    }

    /// Synchronizes window visibility and schedules the next Adaptive Drip frame or timer
    /// without mutating child entities inside `Render::render`.
    pub(in crate::view) fn sync_drip(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.reading.window_active = window.is_visible() && window.is_window_active();
        let has_buffered = self.reading.committed < self.partial.len();
        if !has_buffered && self.reading.finish_after_drain.is_none() {
            return;
        }
        if !self.should_pace_stream(cx) {
            self.schedule_reply_frame(window, cx.weak_entity(), ReplyFrame::Reveal);
            return;
        }
        match self.reading.drip_next_wake {
            Some(wait) if wait > DRIP_FRAME_THRESHOLD => {
                self.schedule_drip_timer(wait, false, cx);
            }
            Some(_) => {
                self.schedule_reply_frame(window, cx.weak_entity(), ReplyFrame::Reveal);
            }
            None if has_buffered || self.reading.finish_after_drain.is_some() => {
                self.schedule_reply_frame(window, cx.weak_entity(), ReplyFrame::Reveal);
            }
            None => {}
        }
    }

    pub(crate) fn flush_revealed(&mut self, cx: &mut Context<Self>) {
        self.reading.drip_wake = None;
        self.reading.drip_wake_at = None;
        self.reading.drip_next_wake = None;
        let now = self.drip_now();
        let step = self.reading.drip.flush_to(
            self.partial.len(),
            now,
            self.job.is_some() || self.data.background.is_some(),
        );
        if step.shown > self.reading.committed {
            self.commit_revealed(step.shown, cx);
        }
    }

    pub(crate) fn complete_drained_turn(&mut self, cx: &mut Context<Self>) {
        let Some(completed) = self.reading.finish_after_drain.take() else {
            return;
        };
        self.reading.drip_wake = None;
        self.reading.drip_wake_at = None;
        self.reading.drip_next_wake = None;
        if self.reading.committed < self.partial.len() {
            self.flush_revealed(cx);
        }
        if self.queue.editing {
            self.queue.reload_after = Some(completed);
        } else {
            self.reload(completed, cx);
        }
    }

    pub(crate) fn finish_or_drain_reply(&mut self, completed: bool, cx: &mut Context<Self>) {
        let can_drain = completed
            && !self.queue.editing
            && !self.partial.is_empty()
            && self.reading.committed < self.partial.len()
            && self.reading.window_active
            && !cx.reduce_motion()
            && self.follows_reply()
            && self.transcript_visible();
        if !can_drain {
            self.flush_revealed(cx);
            if self.queue.editing {
                self.queue.reload_after = Some(completed);
            } else {
                self.reload(completed, cx);
            }
            return;
        }
        self.reading.finish_after_drain = Some(completed);
        let now = self.drip_now();
        let step = self.reading.drip.step(&self.partial, false, false, now);
        if step.changed {
            self.commit_revealed(step.shown, cx);
        }
        self.reading.drip_next_wake = step.next_wake;
        if self.reading.committed >= self.partial.len() {
            self.complete_drained_turn(cx);
            return;
        }
        // Hard fallback guarantees reload completes even if the window hides or suspends frames.
        self.schedule_drip_timer(DRAIN_FALLBACK_TIMEOUT, true, cx);
    }

    pub(crate) fn append_reply(&mut self, delta: &str, cx: &mut Context<Self>) -> bool {
        let detached = !self.follows_reply();
        if detached {
            self.reading.navigation.new_content = true;
        }
        self.partial.push_str(delta);
        let instant = !self.should_pace_stream(cx);
        let now = self.drip_now();
        let step = self.reading.drip.step(
            &self.partial,
            self.job.is_some() || self.data.background.is_some(),
            instant,
            now,
        );
        let needs_timeline = if step.changed {
            self.commit_revealed(step.shown, cx)
        } else {
            self.reading.committed < self.partial.len()
                && self.reading.reply_frame.get() == ReplyFrame::Idle
        };
        self.reading.drip_next_wake = step.next_wake;
        if let Some(wait) = step.next_wake {
            if wait > DRIP_FRAME_THRESHOLD {
                self.schedule_drip_timer(wait, false, cx);
            } else {
                self.reading.drip_wake = None;
                self.reading.drip_wake_at = None;
            }
        } else {
            self.reading.drip_wake = None;
            self.reading.drip_wake_at = None;
        }
        needs_timeline || detached
    }

    fn index_answers(&mut self) {
        self.reading
            .reindex(&self.data.turns, &self.question, &self.partial);
    }

    pub(crate) fn restore_warm_list(&mut self, anchor: ListOffset, follow_tail: bool) {
        self.index_answers();
        let row_hint = self.current_row_hint();
        let count = self.reading.row_count(&self.question);
        scroll::restore_anchor(&self.transcript_list, count, row_hint, anchor, follow_tail);
        self.reading
            .navigation
            .sync_from_list(&self.transcript_list);
    }

    /// Prepends an older page of completed turns above the current hot window while
    /// shifting the virtual list's top anchor by the exact inserted row count so
    /// the user's reading position stays completely motionless.
    pub(crate) fn prepend_older_turns(
        &mut self,
        page: turnforge::HistoryPage,
        older_refs: Vec<Vec<Reference>>,
        older_parts: Vec<AnswerParts>,
    ) {
        self.data.oldest_cursor = page.next_before;
        self.data.total_turns = page.total.max(self.data.turns.len() + page.turns.len());
        if page.turns.is_empty() {
            return;
        }
        let was_tail = self.follows_reply();
        let old_anchor = self.transcript_list.logical_scroll_top();
        let old_rows = self.reading.row_count(&self.question);

        let mut combined = page.turns;
        let existing = std::mem::take(&mut self.data.turns);
        match std::sync::Arc::try_unwrap(existing) {
            Ok(mut tail) => combined.append(&mut tail),
            Err(shared) => {
                for turn in shared.iter() {
                    combined.push(turnforge::Turn {
                        images: turn.images.clone(),
                        audio: turn.audio.clone(),
                        request: turn.request.clone(),
                        input: turn.input.clone(),
                        output: turn.output.clone(),
                    });
                }
            }
        }
        self.data.turns = std::sync::Arc::new(combined);
        self.reading.references.splice(0..0, older_refs);
        self.reading.rows.prepend_saved(older_parts);
        self.index_answers();

        let new_rows = self.reading.row_count(&self.question);
        let added_rows = new_rows.saturating_sub(old_rows);
        let row_hint = self.current_row_hint();
        let shifted = ListOffset {
            item_ix: old_anchor.item_ix + added_rows,
            offset_in_item: old_anchor.offset_in_item,
        };
        scroll::restore_anchor(&self.transcript_list, new_rows, row_hint, shifted, was_tail);
        self.reading
            .navigation
            .sync_from_list(&self.transcript_list);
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
        let row_hint = self.current_row_hint();
        let live = &self.reading.rows.live;
        let count = live.first_row
            + if self.question.is_empty() {
                0
            } else {
                1 + live.cuts.len()
            };
        if replaced || self.transcript_list.item_count() != count {
            scroll::restore(&self.transcript_list, count, row_hint);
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
        let row_hint = self.current_row_hint();
        let end = self.reading.rows.first(turn + 1);
        if end != old_end {
            self.reading.navigation.splice(
                &self.transcript_list,
                start + 1..old_end,
                end - start - 1,
                row_hint,
            );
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
    fn media_markers_split_across_deltas_match_reopened_answers() {
        assert!(!AnswerParts::from_source("plain [text](https://example.org)").has_media);
        for source in [
            "示例 ![图](plot.png)",
            "~~~Mermaid\ngraph LR\nA --> B\n~~~",
            "[a]: b\n\n![x][a]",
        ] {
            let mut live = AnswerParts::default();
            for (pos, ch) in source.char_indices() {
                live.extend(&source[..pos + ch.len_utf8()], pos);
            }
            assert!(live.has_media);
            assert!(AnswerParts::from_source(source).has_media);
        }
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

    #[test]
    fn very_long_reply_beyond_16kib_keeps_splitting_incrementally() {
        let chunk = "这是一段超过十六千字节后仍需持续增量分段的正文内容，确保流式尾块始终保持有界大小。\n\n";
        let source = chunk.repeat(400) + "结尾段落";
        assert!(source.len() > 40 * 1024);
        let saved = AnswerParts::from_source(&source);
        assert!(saved.cuts.len() >= 25);
        assert!(saved.tail() > 35 * 1024);

        let mut live = AnswerParts::default();
        let mut pos = 0;
        while pos < source.len() {
            let mut next = (pos + 97).min(source.len());
            while next < source.len() && !source.is_char_boundary(next) {
                next += 1;
            }
            live.extend(&source[..next], pos);
            pos = next;
        }
        assert_eq!(live.cuts, saved.cuts);
    }

    #[test]
    fn display_math_and_html_blocks_stay_intact() {
        let math_body = "x_i = y_i + 1\n\n".repeat(20);
        let math_doc = format!("$$\n{math_body}$$\n\n后续");
        let math_parts = AnswerParts::from_source(&math_doc);
        let math_end = math_doc.find("$$\n\n后续").unwrap();
        assert!(!math_parts.cuts.iter().any(|&c| c > 0 && c < math_end));

        let html_body = "inside comment\n\n".repeat(20);
        let html_doc = format!("<!--\n{html_body}-->\n\n后续");
        let html_parts = AnswerParts::from_source(&html_doc);
        let html_end = html_doc.find("-->").unwrap();
        assert!(!html_parts.cuts.iter().any(|&c| c > 0 && c < html_end));
    }

    #[test]
    fn transcript_row_height_adapts_to_short_folded_and_long_sessions() {
        use std::collections::HashSet;
        let short_turn = turnforge::Turn {
            request: "s".into(),
            input: "hi".into(),
            output: "hello".into(),
            audio: vec![],
            images: vec![],
        };
        let short_rows = Transcript {
            saved: vec![AnswerParts::from_source(&short_turn.output)],
            ..Default::default()
        };
        let empty = HashSet::new();
        let short_hint = short_rows.estimated_row_height(&[short_turn], "", "", &empty, &empty);

        let code = format!("```rust\n{}```", "let v = 1;\n".repeat(16));
        let long_turn = turnforge::Turn {
            request: "l".into(),
            input: "请写一段代码".into(),
            output: code.clone(),
            audio: vec![],
            images: vec![],
        };
        let long_rows = Transcript {
            saved: vec![AnswerParts::from_source(&code)],
            ..Default::default()
        };
        let long_hint = long_rows.estimated_row_height(
            std::slice::from_ref(&long_turn),
            "",
            "",
            &empty,
            &empty,
        );
        let folded: HashSet<String> = ["l".to_owned()].into_iter().collect();
        let folded_hint = long_rows.estimated_row_height(&[long_turn], "", "", &folded, &empty);

        assert!(long_hint > short_hint);
        assert!(long_hint > folded_hint);
    }
}
