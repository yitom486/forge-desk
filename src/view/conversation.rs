mod disclosure;
mod drip;
mod estimate;
mod flight;
mod parts;
mod rail;
pub(super) mod rich;
mod scroll;
pub(super) mod segment_cache;
mod snap;
mod trace;
use super::*;
use gpui_kit::component::{
    bubble::{Bubble, BubbleContent, BubbleVariant},
    clipboard::Clipboard,
    input::{Input, InputEvent, InputState},
    message::{Message, MessageAlignment, MessageContent, MessageFooter, MessageHeader},
    shimmer::ShimmerText,
    text::{TextViewMotion, TextViewStyle},
};
use gpui_kit::{base::ScrollBounce, component::scroll::ScrollableElement as _};
pub(crate) use parts::AnswerParts;

use std::collections::HashSet;

#[derive(Clone, Copy, PartialEq, Eq)]
enum JumpAction {
    Latest,
    Unread,
    Resume,
}

const REPLY_FADE: Duration = Duration::from_millis(150);
const REPLY_STAGGER: Duration = Duration::from_millis(4);
// Keep short inter-word pauses locked to VSync frames rather than Windows' coarse
// 15.6 ms default timer, while still sleeping off-frame during long Markdown holds.
const DRIP_FRAME_THRESHOLD: Duration = Duration::from_millis(36);
const DRAIN_FALLBACK_TIMEOUT: Duration = Duration::from_millis(140);
const SHIMMER_PAUSE_THRESHOLD: Duration = Duration::from_millis(800);

// The list can lay out its tail more than once per frame. A pending reveal
// also repaints the fade and scroll, so it takes priority over a paint request.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
enum ReplyFrame {
    #[default]
    Idle,
    Paint,
    Reveal,
}

impl ReplyFrame {
    fn request(slot: &std::cell::Cell<Self>, next: Self) -> bool {
        let current = slot.get();
        if current == Self::Idle || next == Self::Reveal {
            slot.set(next);
        }
        current == Self::Idle
    }
}

#[derive(Default)]
pub(crate) struct Reading {
    pub(crate) segments: segment_cache::Segments,
    flight: Option<flight::Flight>,
    pub(super) composer_bounds: std::rc::Rc<std::cell::Cell<Option<Bounds<Pixels>>>>,
    pub(crate) live_summary: String,
    pub(crate) live_commentary: String,
    trace_open: HashSet<(String, &'static str)>,
    pub(super) navigation: scroll::Navigation,
    pub(crate) rows: parts::Transcript,
    pub(super) copy_token: std::sync::Arc<()>,
    pub(crate) load_token: std::sync::Arc<()>,
    pub(crate) references: Vec<Vec<Reference>>,
    pub(super) drip: drip::Drip,
    pub(super) drip_epoch: Option<std::time::Instant>,
    pub(super) drip_wake: Option<Task<()>>,
    pub(super) drip_wake_at: Option<std::time::Instant>,
    pub(super) drip_next_wake: Option<Duration>,
    reply_frame: std::rc::Rc<std::cell::Cell<ReplyFrame>>,
    pub(super) reply_observer: Option<Subscription>,
    pub(super) reply_rendered_len: usize,
    pub(crate) disclosures: disclosure::Disclosures,
    pub(super) disclosure_frame_scheduled: std::rc::Rc<std::cell::Cell<bool>>,
    pub(super) committed: usize,
    pub(super) window_active: bool,
    pub(super) row_hint: Pixels,
    pub(crate) deferred_reload: bool,
    pub(crate) finish_after_drain: Option<bool>,
    // Reuse one parsed reply across the stream-to-history handoff.
    streamed: Option<(String, Entity<TextViewState>)>,
    full_questions: HashSet<String>,
    raw_answers: HashSet<String>,
    folded: HashSet<String>,
    requested: Option<(usize, String)>,
    located: Option<(usize, String)>,
}

impl Reading {
    pub(crate) fn prepare_for_park(&mut self) {
        self.segments.trim(6);
        self.flight = None;
        self.load_token = Default::default();
        self.copy_token = Default::default();
        self.drip_wake = None;
        self.drip_wake_at = None;
        self.drip_next_wake = None;
        self.reply_frame = Default::default();
        self.reply_observer = None;
        self.reply_rendered_len = 0;
        self.disclosures.clear();
        self.disclosure_frame_scheduled = Default::default();
        self.navigation.clear_transient();
        self.deferred_reload = false;
    }

    /// Drops heavy derived caches (`AnswerParts`, `references`, `streamed`) when a
    /// parked session is compressed into a [`super::cold_pack::ColdPack`], while keeping
    /// user reading state (`folded`, `raw_answers`, `full_questions`, `located`, `row_hint`).
    pub(crate) fn release_derived_for_cold_pack(&mut self) {
        self.segments.trim(0);
        self.rows = Default::default();
        self.references.clear();
        self.references.shrink_to_fit();
        self.streamed = None;
    }

    pub(crate) fn reindex(&mut self, turns: &[turnforge::Turn], question: &str, partial: &str) {
        self.rows.index(|turn| {
            let id = &turns[turn].request;
            (self.folded.contains(id), self.raw_answers.contains(id))
        });
        let live_shown = &partial[..self.committed.min(partial.len())];
        self.row_hint = self.rows.estimated_row_height(
            turns,
            question,
            live_shown,
            &self.folded,
            &self.full_questions,
        );
    }

    pub(crate) fn row_count(&self, question: &str) -> usize {
        self.rows.row_count(!question.is_empty())
    }

    pub(crate) fn has_uncommitted(&self, partial_len: usize) -> bool {
        self.committed < partial_len
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn apply_reloaded_rows(
        &mut self,
        keep: usize,
        references: Vec<Vec<Reference>>,
        parts: Vec<AnswerParts>,
        completed: bool,
        turns: &[turnforge::Turn],
        question: &str,
        partial: &str,
    ) {
        self.references.truncate(keep);
        self.references.extend(references);
        let replaced = self.rows.apply_saved(keep, parts, completed);
        if replaced && !completed {
            self.streamed = None;
        }
        self.reindex(turns, question, partial);
    }

    pub(crate) fn reset_drip_after_reload(&mut self) {
        self.drip.reset();
        self.drip_epoch = None;
        self.drip_wake = None;
        self.drip_wake_at = None;
        self.drip_next_wake = None;
        self.reply_frame = Default::default();
        self.committed = 0;
        self.finish_after_drain = None;
    }

    pub(crate) fn finish_stream(
        &mut self,
        turns: &[turnforge::Turn],
        request: &str,
        partial: &str,
        reply: &Entity<TextViewState>,
    ) {
        self.streamed = (self.committed == partial.len()
            && matching_reply(turns, request, partial))
        .then(|| (request.to_owned(), reply.clone()));
    }
}

// Replay can be silent and finalization can replace or extend a partial reply.
fn matching_reply(turns: &[turnforge::Turn], request: &str, partial: &str) -> bool {
    !partial.is_empty()
        && turns
            .last()
            .is_some_and(|t| t.request == request && t.output == partial)
}

fn task_index(turns: &[turnforge::Turn], unsaved: Option<&str>, request: &str) -> Option<usize> {
    turns
        .iter()
        .position(|t| t.request == request)
        .or_else(|| (unsaved == Some(request)).then_some(turns.len()))
}

struct QuestionRow<'a> {
    ix: usize,
    request: &'a str,
    question: &'a str,
    active: bool,
    motion: bool,
}

pub(super) fn long_answer(answer: &str) -> bool {
    answer.chars().nth(1200).is_some() || answer.lines().nth(16).is_some()
}

fn question_preview(text: &str) -> Option<&str> {
    let mut lines = 1;
    for (count, (offset, ch)) in text.char_indices().enumerate() {
        if count == 480 || lines > 8 {
            return Some(text[..offset].trim_end());
        }
        if ch == '\n' {
            lines += 1;
        }
    }
    None
}

pub(crate) struct Find {
    input: Entity<InputState>,
    matches: Vec<Hit>,
    truncated: bool,
    cursor: usize,
    // Whether to move to the result when this search completes.
    pending: Option<std::sync::Arc<bool>>,
}

const MAX_HITS: usize = 10_000;
pub(super) const MAX_QUERY_BYTES: usize = 512;

struct Hit {
    turn: usize,
    answer: bool,
    range: std::ops::Range<usize>,
}

fn page_highlight(
    hit: &std::ops::Range<usize>,
    start: usize,
    len: usize,
) -> Option<std::ops::Range<usize>> {
    let from = hit.start.max(start);
    let to = hit.end.min(start + len);
    (from < to).then(|| from - start..to - start)
}

impl Hit {
    fn excerpt(&self, turn: &turnforge::Turn) -> (String, std::ops::Range<usize>) {
        let text = if self.answer {
            &turn.output
        } else {
            &turn.input
        };
        let start = text.ceil_char_boundary(self.range.start.saturating_sub(40));
        let end = text.floor_char_boundary((self.range.end + 100).min(text.len()));
        let prefix = if start > 0 { "…" } else { "" };
        let suffix = if end < text.len() { "…" } else { "" };
        let excerpt = text[start..end].replace(['\n', '\r', '\t'], " ");
        let pos = prefix.len() + self.range.start - start;
        (
            format!("{prefix}{excerpt}{suffix}"),
            pos..pos + self.range.len(),
        )
    }
}

pub(super) fn pattern(query: &str) -> Result<regex::Regex, regex::Error> {
    regex::RegexBuilder::new(&regex::escape(query))
        .case_insensitive(true)
        .build()
}

fn matches(turns: &[turnforge::Turn], query: &str) -> Vec<Hit> {
    let query = query.trim();
    if query.is_empty() || query.len() > MAX_QUERY_BYTES {
        return vec![];
    }
    let Ok(pattern) = pattern(query) else {
        return vec![];
    };
    let mut hits = Vec::new();
    for (i, turn) in turns.iter().enumerate() {
        for (answer, text) in [(false, &turn.input), (true, &turn.output)] {
            for m in pattern.find_iter(text) {
                hits.push(Hit {
                    turn: i,
                    answer,
                    range: m.range(),
                });
                if hits.len() > MAX_HITS {
                    return hits;
                }
            }
        }
    }
    hits
}

impl Find {
    fn current(&self) -> Option<usize> {
        self.matches.get(self.cursor).map(|hit| hit.turn)
    }
}

impl Desk {
    pub(super) fn locate_task(&mut self, number: usize, request: String, cx: &mut Context<Self>) {
        self.reading.requested = Some((number, request));
        if !self.loading {
            self.reveal_task(cx);
        }
    }
    pub(crate) fn reveal_task(&mut self, cx: &mut Context<Self>) {
        let Some((number, request)) = self.reading.requested.take() else {
            return;
        };
        // A cancelled or interrupted task may still have a row in its original window.
        let unsaved = (!self.question.is_empty()).then_some(self.report_id.as_str());
        if let Some((_, old)) = self.reading.located.take()
            && let Some(ix) = task_index(&self.data.turns, unsaved, &old)
        {
            self.remeasure_header(ix);
        }
        let target = task_index(&self.data.turns, unsaved, &request);
        if let Some(ix) = target {
            self.reading.located = Some((number, request));
            self.remeasure_header(ix);
            self.show_row(self.reading.rows.first(ix));
        } else if self.data.oldest_cursor.is_some() {
            self.reading.requested = Some((number, request));
            self.load_older_turns(crate::store::OLDER_PAGE_TURNS, cx);
            return;
        } else if self.notice.is_none() {
            self.notice = Some(format!(
                "任务 #{number} 没有已保存的对话轮次，可在任务中心查看回执。"
            ));
        }
        cx.notify();
    }

    pub(super) fn can_find(&self) -> bool {
        !self.data.turns.is_empty() && self.transcript_visible()
    }

    pub(crate) fn transcript_visible(&self) -> bool {
        self.active_surface().is_transcript()
    }

    fn should_animate_disclosure(&self, cx: &App) -> bool {
        !cx.reduce_motion() && self.reading.window_active && self.transcript_visible()
    }

    pub(super) fn toggle_inline_tools(&mut self, ix: usize, cx: &mut Context<Self>) {
        self.tool_view.expanded = !self.tool_view.expanded;
        let opening = self.tool_view.expanded;
        if self.should_animate_disclosure(cx) {
            let request = self
                .data
                .turns
                .get(ix)
                .map_or_else(|| self.report_id.clone(), |t| t.request.clone());
            let shown_steps = self.report.steps.len().min(3);
            let max_h = (shown_steps as f32) * 26.0 + 44.0;
            self.reading.disclosures.toggle(
                disclosure::DisclosureKey::InlineTools(request),
                opening,
                0.0,
                max_h,
                ix,
                std::time::Instant::now(),
            );
        } else {
            self.reading.disclosures.clear();
        }
        self.remeasure_header(ix);
        self.anchor_disclosure_row(self.reading.rows.first(ix));
        self.notify_timeline(cx);
    }

    pub(super) fn toggle_question_disclosure(
        &mut self,
        ix: usize,
        id: String,
        cx: &mut Context<Self>,
    ) {
        let opening = if self.reading.full_questions.remove(&id) {
            false
        } else {
            self.reading.full_questions.insert(id.clone());
            true
        };
        if self.should_animate_disclosure(cx) {
            let question = self
                .data
                .turns
                .get(ix)
                .map_or(self.question.as_str(), |t| t.input.as_str());
            let min_h = estimate::question_height(question, false).min(200.0);
            let max_h = estimate::question_height(question, true);
            self.reading.disclosures.toggle(
                disclosure::DisclosureKey::Question(id),
                opening,
                min_h,
                max_h,
                ix,
                std::time::Instant::now(),
            );
        }
        self.remeasure_header(ix);
        self.anchor_disclosure_row(self.reading.rows.first(ix));
        self.notify_timeline(cx);
    }

    fn toggle_answer_disclosure(&mut self, ix: usize, id: String, cx: &mut Context<Self>) {
        let opening = if self.reading.folded.remove(&id) {
            true
        } else {
            self.reading.folded.insert(id.clone());
            false
        };
        if self.should_animate_disclosure(cx)
            && let Some(turn) = self.data.turns.get(ix)
        {
            let parts = self.reading.rows.parts(ix);
            let raw = self.reading.raw_answers.contains(&id);
            let first_end = parts.first_cut().unwrap_or(turn.output.len());
            let slice = turn.output.get(..first_end).unwrap_or(&turn.output);
            let max_h = estimate::slice_height(slice, raw, false, false, false, None);
            self.reading.disclosures.toggle(
                disclosure::DisclosureKey::Answer(id),
                opening,
                28.0,
                max_h,
                ix,
                std::time::Instant::now(),
            );
        }
        self.resize_answer(ix);
        self.anchor_disclosure_row(self.reading.rows.first(ix));
        self.notify_timeline(cx);
    }

    fn schedule_disclosure_frame(&self, window: &mut Window, cx: &Context<Self>) {
        if self.reading.disclosure_frame_scheduled.replace(true) {
            return;
        }
        let flag = self.reading.disclosure_frame_scheduled.clone();
        let target = cx.weak_entity();
        window.on_next_frame(move |window, cx| {
            flag.set(false);
            let _ = target.update(cx, |desk, cx| {
                if std::rc::Rc::ptr_eq(&flag, &desk.reading.disclosure_frame_scheduled) {
                    desk.tick_disclosures(window, cx);
                }
            });
        });
    }

    fn tick_disclosures(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.reading.window_active = window.is_visible() && window.is_window_active();
        if self.reading.disclosures.is_empty() {
            return;
        }
        if !self.should_animate_disclosure(cx) {
            let dirty = self.reading.disclosures.settle_all();
            for ix in dirty {
                if ix <= self.data.turns.len() {
                    self.remeasure_header(ix);
                }
            }
            self.notify_timeline(cx);
            return;
        }
        let result = self.reading.disclosures.tick(std::time::Instant::now());
        for ix in result.dirty_turns {
            if ix <= self.data.turns.len() {
                self.remeasure_header(ix);
            }
        }
        if result.still_active {
            self.schedule_disclosure_frame(window, cx);
        }
        self.notify_timeline(cx);
    }

    /// Schedules the next disclosure spring frame without mutating state inside `Render::render`.
    pub(in crate::view) fn sync_disclosures(&mut self, window: &mut Window, cx: &Context<Self>) {
        if !self.reading.disclosures.is_empty() {
            self.schedule_disclosure_frame(window, cx);
        }
    }

    pub(crate) fn refresh_find(&mut self, jump: bool, cx: &mut Context<Self>) {
        let Some(find) = &mut self.find else { return };
        let query = find.input.read(cx).value().trim().to_owned();
        let jump = jump || find.pending.as_deref() == Some(&true);
        find.pending = None;
        find.matches.clear();
        find.truncated = false;
        if jump {
            find.cursor = 0;
        }
        cx.notify();
        if query.is_empty() || query.len() > MAX_QUERY_BYTES || self.data.turns.is_empty() {
            return;
        }
        // A new search, closing Find or changing session drops the token.
        // Never paint stale offsets against another snapshot.
        let token = std::sync::Arc::downgrade(find.pending.insert(std::sync::Arc::new(jump)));
        let delay = cx.background_executor().timer(Duration::from_millis(65));
        // Opening Find or cancelling a query should not materialize the full history.
        if self.data.oldest_cursor.is_some() {
            cx.spawn(async move |this, cx| {
                delay.await;
                let _ = this.update(cx, |desk, cx| {
                    if token.strong_count() > 0 {
                        desk.load_older_turns(usize::MAX, cx);
                    }
                });
            })
            .detach();
            return;
        }
        let turns = self.data.turns.clone();
        let search = cx.background_spawn(async move {
            delay.await;
            if token.strong_count() == 0 {
                return None;
            }
            let hits = matches(&turns, &query);
            Some((token, hits))
        });
        cx.spawn(async move |this, cx| {
            let Some((token, hits)) = search.await else {
                return;
            };
            let _ = this.update(cx, |s, cx| {
                let Some(find) = &mut s.find else { return };
                if token.strong_count() == 0 {
                    return;
                }
                find.pending = None;
                find.matches = hits;
                find.truncated = find.matches.len() > MAX_HITS;
                find.matches.truncate(MAX_HITS);
                find.cursor = find.cursor.min(find.matches.len().saturating_sub(1));
                if jump {
                    s.jump_to_match(0, cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn open_find(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.find.is_none() {
            let input = cx.new(|cx| InputState::new(w, cx).placeholder("查找已完成的提问和回复"));
            cx.subscribe(&input, |s, _, event: &InputEvent, cx| match event {
                InputEvent::Change => s.refresh_find(true, cx),
                InputEvent::PressEnter { shift, .. } => {
                    s.jump_to_match(if *shift { -1 } else { 1 }, cx)
                }
                _ => {}
            })
            .detach();
            self.find = Some(Find {
                input,
                matches: vec![],
                truncated: false,
                cursor: 0,
                pending: None,
            });
        }
        if let Some(find) = &self.find {
            find.input.update(cx, |input, cx| {
                input.focus(w, cx);
                input.select_all(w, cx);
            });
        }
        cx.notify();
    }

    pub(super) fn close_find(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.find = None;
        self.input.update(cx, |i, cx| i.focus(w, cx));
        cx.notify();
    }

    pub(super) fn locate_history(&mut self, query: String, w: &mut Window, cx: &mut Context<Self>) {
        self.open_find(w, cx);
        if let Some(find) = &mut self.find {
            find.input.update(cx, |i, cx| i.set_value(query, w, cx));
        }
        self.history.locate = self.loading;
        if !self.loading {
            self.refresh_find(true, cx);
        }
    }

    pub(crate) fn jump_to_match(&mut self, step: isize, cx: &mut Context<Self>) {
        if let Some(find) = &mut self.find
            && !find.matches.is_empty()
        {
            find.cursor =
                (find.cursor as isize + step).rem_euclid(find.matches.len() as isize) as usize;
            let hit = &find.matches[find.cursor];
            let ix = hit.turn;
            let turn = &self.data.turns[ix];
            let offset = hit.answer.then_some(hit.range.start);
            let changed = if hit.answer {
                self.reading.folded.remove(&turn.request)
            } else {
                question_preview(&turn.input).is_some_and(|short| hit.range.end > short.len())
                    && self.reading.full_questions.insert(turn.request.clone())
            };
            if changed {
                self.reading.disclosures.clear();
                self.resize_answer(ix);
            }
            self.show_row(self.reading.rows.answer_row(ix, offset.unwrap_or(0)));
        }
        cx.notify();
    }

    pub(super) fn find_bar(&self, find: &Find, cx: &mut Context<Self>) -> impl IntoElement {
        let label = match find.current() {
            Some(ix) => format!(
                "{} / {}{}  ·  第 {} 轮",
                find.cursor + 1,
                find.matches.len(),
                if find.truncated { "+" } else { "" },
                ix + 1
            ),
            None if find.pending.is_some() => "查找中…".into(),
            None if find.input.read(cx).value().trim().is_empty() => {
                format!("共 {} 轮", self.data.turns.len())
            }
            None if find.input.read(cx).value().trim().len() > MAX_QUERY_BYTES => {
                "查找内容过长".into()
            }
            None => "没有找到匹配内容".into(),
        };
        v_flex()
            .w_full()
            .flex_shrink_0()
            .child(
                h_flex()
                    .w_full()
                    .py_2()
                    .gap_2()
                    .flex_shrink_0()
                    .child(
                        div().flex_1().min_w_0().child(
                            Input::new(&find.input)
                                .cleanable(true)
                                .aria_label("查找对话"),
                        ),
                    )
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(rgb(palette().muted))
                            .child(label),
                    )
                    .children([(-1, "上一处"), (1, "下一处")].map(|(delta, label)| {
                        Button::new(label)
                            .small()
                            .ghost()
                            .label(label)
                            .disabled(find.matches.len() < 2)
                            .on_click(cx.listener(move |s, _, _, cx| s.jump_to_match(delta, cx)))
                    }))
                    .child(
                        Button::new("close-find")
                            .small()
                            .ghost()
                            .icon(I::Close)
                            .tooltip("关闭查找 (Esc)")
                            .on_click(cx.listener(|s, _, w, cx| s.close_find(w, cx))),
                    ),
            )
            .when_some(find.matches.get(find.cursor), |el, hit| {
                let (excerpt, range) = hit.excerpt(&self.data.turns[hit.turn]);
                el.child(
                    h_flex()
                        .w_full()
                        .gap_2()
                        .px_2()
                        .py_1()
                        .rounded_md()
                        .bg(rgb(palette().sidebar))
                        .text_size(px(13.))
                        .child(div().text_color(rgb(palette().muted)).child(if hit.answer {
                            "回复"
                        } else {
                            "提问"
                        }))
                        .child(div().flex_1().min_w_0().truncate().child(
                            StyledText::new(excerpt).with_highlights([(
                                range,
                                HighlightStyle {
                                    color: Some(rgb(palette().accent).into()),
                                    background_color: Some(rgb(palette().border).into()),
                                    ..Default::default()
                                },
                            )]),
                        )),
                )
            })
    }

    pub(super) fn transcript(&self, cx: &Context<Self>) -> impl IntoElement {
        let desk = cx.entity();
        let following = self.follows_reply();
        let jump = self.jump_action();
        let rows = list(self.transcript_list.clone(), move |row, window, cx| {
            desk.update(cx, |state, cx| {
                let (ix, start, end) = state.reading.rows.locate(row);
                // TextView samples its fade at paint time. Only request extra samples
                // for the visible tail. Word staggering spans at most one more fade.
                if ix == state.data.turns.len()
                    && end.is_none()
                    && following
                    && (state.job.is_some() || state.reading.finish_after_drain.is_some())
                    && !state.cancelling
                    && !cx.reduce_motion()
                    && window.is_visible()
                    && window.is_window_active()
                    && state
                        .turn_bar
                        .last_delta
                        .is_some_and(|t| t.elapsed() < REPLY_FADE * 2)
                {
                    state.schedule_reply_frame(window, desk.downgrade(), ReplyFrame::Paint);
                }
                let folded = state
                    .data
                    .turns
                    .get(ix)
                    .is_some_and(|t| state.reading.folded.contains(&t.request));
                let tail = folded || end.is_none();
                let body = if start == 0 {
                    state
                        .turn_row(
                            ix,
                            end,
                            desk.clone(),
                            following
                                && window.is_visible()
                                && window.is_window_active()
                                && !cx.reduce_motion(),
                            window,
                            cx,
                        )
                        .into_any_element()
                } else if let Some(turn) = state.data.turns.get(ix)
                    && state.reading.raw_answers.contains(&turn.request)
                {
                    div()
                        .w_full()
                        .min_w_0()
                        .px_2()
                        .child(state.source_page(ix, start, end, cx))
                        .into_any_element()
                } else {
                    div()
                        .w_full()
                        .min_w_0()
                        .px_2()
                        .when(
                            !tail && !state.reading.rows.parts(ix).code_page(start, end).1,
                            |el| el.pb_3(),
                        )
                        .child(state.answer_bubble(ix, start, end, &desk, cx))
                        .into_any_element()
                };
                if !tail {
                    return body;
                }
                // Folded messages have only a header row, even when the underlying
                // document has more cuts. Emit exactly one footer in all modes.
                let animate = following
                    && window.is_visible()
                    && window.is_window_active()
                    && !cx.reduce_motion();
                v_flex()
                    .w_full()
                    .min_w_0()
                    .pb_3()
                    .gap_1()
                    .child(body)
                    .child(state.answer_footer(ix, desk.clone(), following, animate))
                    .into_any_element()
            })
        })
        .size_full()
        .min_h_0();
        let target = cx.weak_entity();
        let viewport = div()
            .id("transcript-viewport")
            .role(Role::Log)
            .size_full()
            .min_h_0()
            .min_w_0()
            .child(
                ScrollBounce::new("transcript-bounce", &self.transcript_list, rows)
                    .enabled(ScrollBounce::enabled_by_default() && !cx.reduce_motion())
                    .on_scroll(move |w, cx| Self::manual_scroll(&target, w, cx)),
            )
            .vertical_scrollbar(&self.transcript_list);
        div()
            .size_full()
            .min_h_0()
            .relative()
            .overflow_hidden()
            .child(
                h_flex()
                    .size_full()
                    .min_h_0()
                    .child(div().flex_1().min_w_0().h_full().child(viewport))
                    .when(
                        self.data.turns.len() + usize::from(!self.question.is_empty()) > 1,
                        |row| {
                            row.child(self.turn_rail(
                                self.data.turns.len() + usize::from(!self.question.is_empty()),
                                cx,
                            ))
                        },
                    ),
            )
            .when(!following, |el| {
                // Measuring variable-height rows can bring the tail back into view.
                // Reconcile only a changed action, without polling the next frame.
                let owner = cx.weak_entity();
                el.child(
                    canvas(
                        move |_, _, cx| {
                            let Some(desk) = owner.upgrade() else { return };
                            if desk.read(cx).jump_action() != jump {
                                cx.defer(move |cx| desk.update(cx, |s, cx| s.notify_timeline(cx)));
                            }
                        },
                        |_, _, _, _| {},
                    )
                    .absolute(),
                )
            })
            .when_some(jump, |el, action| {
                use gpui_kit::component::ActiveTheme;
                let label = match action {
                    JumpAction::Latest => "跳到最新",
                    JumpAction::Unread => "有新内容",
                    JumpAction::Resume => "继续跟随",
                };
                el.child(
                    h_flex()
                        .absolute()
                        .bottom(px(16.))
                        .left_0()
                        .right_0()
                        .justify_center()
                        .child(
                            Button::new("latest")
                                .primary()
                                .small()
                                .rounded(cx.theme().radius_full())
                                .h(px(32.))
                                .px_3()
                                .shadow_sm()
                                .icon(I::ArrowDown)
                                .label(label)
                                .accessibility_label(label)
                                .tooltip("跳到最新消息并恢复跟随")
                                .on_click(cx.listener(|s, _, w, cx| s.latest(w, cx))),
                        ),
                )
            })
    }

    fn question_message(
        &self,
        row: QuestionRow<'_>,
        desk: Entity<Self>,
        window: &mut Window,
        cx: &mut App,
    ) -> Message {
        let QuestionRow {
            ix,
            request,
            question,
            active,
            motion,
        } = row;
        let (body, attachments) = crate::media_cache::parse_question_attachments(question);
        let preview = question_preview(body);
        let expanded = self.reading.full_questions.contains(request);
        let q_key = disclosure::DisclosureKey::Question(request.to_owned());
        let q_frame = self.reading.disclosures.frame(&q_key);
        let show_full = expanded || self.reading.disclosures.is_shutting(&q_key);
        let shown = match preview {
            Some(short) if !show_full => format!("{short}…"),
            _ => body.to_owned(),
        };
        let media_strip = (!attachments.is_empty()).then(|| {
            h_flex()
                .flex_wrap()
                .gap_2()
                .pt_2()
                .children(attachments.iter().enumerate().map(|(m_ix, item)| {
                    let chip_id = SharedString::from(format!("q-media-{request}-{m_ix}"));
                    if item.is_image() {
                        match rich::cached_thumb(&self.db, &item.sha256, &item.mime, window, cx) {
                            Some(Ok(thumb)) => {
                                let title = SharedString::from(item.display_title());
                                let db = self.db.clone();
                                let sha = item.sha256.clone();
                                let mime = item.mime.clone();
                                let fallback = thumb.clone();
                                div()
                                    .id(chip_id)
                                    .test_support()
                                    .cursor_pointer()
                                    .relative()
                                    .w(px(104.))
                                    .h(px(104.))
                                    .overflow_hidden()
                                    .rounded_lg()
                                    .bg(rgb(palette().background))
                                    .border_1()
                                    .border_color(rgb(palette().border))
                                    .child(img(thumb).size_full().object_fit(ObjectFit::Cover))
                                    .child(
                                        div()
                                            .absolute()
                                            .bottom_1()
                                            .right_1()
                                            .px_1()
                                            .rounded_sm()
                                            .bg(rgb(palette().background))
                                            .text_size(px(10.))
                                            .text_color(rgb(palette().muted))
                                            .child(format!(
                                                "{} · {}",
                                                item.short_kind(),
                                                item.size_label()
                                            )),
                                    )
                                    .on_click(move |_, w, cx| {
                                        cx.stop_propagation();
                                        rich::enlarge_cached(
                                            title.clone(),
                                            db.clone(),
                                            sha.clone(),
                                            mime.clone(),
                                            fallback.clone(),
                                            w,
                                            cx,
                                        );
                                    })
                                    .into_any_element()
                            }
                            None => h_flex()
                                .id(chip_id)
                                .test_support()
                                .w(px(104.))
                                .h(px(104.))
                                .justify_center()
                                .items_center()
                                .rounded_lg()
                                .bg(rgb(palette().background))
                                .border_1()
                                .border_color(rgb(palette().border))
                                .text_size(px(11.))
                                .text_color(rgb(palette().muted))
                                .child("加载图片…")
                                .into_any_element(),
                            Some(Err(_)) => h_flex()
                                .id(chip_id)
                                .test_support()
                                .gap_1()
                                .px_2()
                                .py_1()
                                .rounded_md()
                                .bg(rgb(palette().background))
                                .border_1()
                                .border_color(rgb(palette().border))
                                .text_size(px(12.))
                                .text_color(rgb(palette().muted))
                                .child(icon(I::File, palette().muted, 13.))
                                .child(item.display_title())
                                .into_any_element(),
                        }
                    } else {
                        h_flex()
                            .id(chip_id)
                            .test_support()
                            .gap_1()
                            .px_2()
                            .py_1()
                            .rounded_md()
                            .bg(rgb(palette().background))
                            .border_1()
                            .border_color(rgb(palette().border))
                            .text_size(px(12.))
                            .text_color(rgb(palette().muted))
                            .child(icon(I::Play, palette().accent, 13.))
                            .child(item.display_title())
                            .into_any_element()
                    }
                }))
        });
        let source = desk.clone();
        let bubble = Bubble::new()
            .with_variant(BubbleVariant::Secondary)
            .alignment(MessageAlignment::End)
            .content(
                BubbleContent::new()
                    .bg(rgb(palette().surface))
                    .text_color(rgb(palette().text))
                    .px_4()
                    .py_3()
                    .text_size(px(14.))
                    .rounded_xl()
                    .rounded_tr_sm()
                    .when(
                        self.find.as_ref().and_then(Find::current) == Some(ix),
                        |el| el.border_color(rgb(palette().accent)),
                    )
                    .when_some(
                        self.reading
                            .located
                            .as_ref()
                            .filter(|(_, id)| id == request),
                        |el, (number, _)| {
                            el.child(
                                div()
                                    .text_color(rgb(palette().accent))
                                    .text_size(px(12.))
                                    .child(format!("任务 #{number} · 第 {} 轮", ix + 1)),
                            )
                        },
                    )
                    .when(!shown.is_empty(), |el| {
                        el.child(disclosure::animated_clip(
                            div().child(shown),
                            q_frame,
                            palette().surface,
                        ))
                    })
                    .when_some(media_strip, |el, strip| el.child(strip)),
            );
        let bubble = match &self.reading.flight {
            Some(flight) if motion => flight.bubble(request, bubble),
            _ => bubble.into_any_element(),
        };
        Message::new()
            .id(SharedString::from(format!("question-{request}")))
            .role(Role::ListItem)
            .alignment(MessageAlignment::End)
            .gap_1()
            .content(MessageContent::new().child(bubble))
            .footer(
                MessageFooter::new()
                    .content_inset(false)
                    .when(preview.is_some(), |bar| {
                        let handle = desk.clone();
                        let id = request.to_owned();
                        bar.child(
                            Button::new(("expand-question", ix))
                                .small()
                                .ghost()
                                .icon(if expanded {
                                    I::ChevronDown
                                } else {
                                    I::ChevronRight
                                })
                                .label(if expanded {
                                    "收起提问"
                                } else {
                                    "展开提问"
                                })
                                .on_click(move |_, _, cx| {
                                    handle.update(cx, |s, cx| {
                                        s.toggle_question_disclosure(ix, id.clone(), cx);
                                    })
                                }),
                        )
                    })
                    .when(active && self.job.is_some() && !self.finalizing(), |bar| {
                        let handle = desk.clone();
                        bar.child(
                            Button::new("stop-and-edit")
                                .small()
                                .ghost()
                                .label("停止并编辑")
                                .tooltip("停止当前轮次并将原提问与附件回填到输入框")
                                .disabled(self.cancelling)
                                .on_click(move |_, _, cx| {
                                    handle.update(cx, |s, cx| {
                                        s.stop_and_edit_active(cx);
                                    });
                                }),
                        )
                    })
                    .child(
                        Clipboard::new(("copy-task", ix))
                            .tooltip("复制完整提问")
                            .accessibility_label("复制提问")
                            .value_fn(move |_, cx| {
                                let source = source.read(cx);
                                let raw = source
                                    .data
                                    .turns
                                    .get(ix)
                                    .map(|t| t.input.as_str())
                                    .unwrap_or(&source.question);
                                let (body, _) = crate::media_cache::parse_question_attachments(raw);
                                body.to_owned().into()
                            }),
                    ),
            )
    }

    fn answer_footer(
        &self,
        ix: usize,
        desk: Entity<Self>,
        following: bool,
        animate: bool,
    ) -> impl IntoElement {
        let saved = self.data.turns.get(ix);
        let live = saved.is_none() && (self.job.is_some() || self.data.background.is_some());
        let has_answer = !saved.map_or(&self.partial, |turn| &turn.output).is_empty();
        let current = saved.is_none_or(|turn| turn.request == self.report_id);
        let copy = desk.clone();
        let expanded = saved.filter(|t| has_answer && !self.reading.folded.contains(&t.request));
        h_flex()
            .w_full()
            .px_2()
            .gap_2()
            .flex_wrap()
            .text_size(px(12.))
            .text_color(rgb(palette().muted))
            .when(has_answer, |el| {
                el.child(
                    Clipboard::new(("copy", ix))
                        .small()
                        .tooltip(if live {
                            "复制已收到的 Markdown"
                        } else {
                            "复制完整回复"
                        })
                        .accessibility_label("复制回复")
                        .value_fn(move |_, cx| {
                            let source = copy.read(cx);
                            source
                                .data
                                .turns
                                .get(ix)
                                .map_or(&source.partial, |t| &t.output)
                                .clone()
                                .into()
                        }),
                )
            })
            .when_some(expanded, |el, turn| {
                let raw = self.reading.raw_answers.contains(&turn.request);
                let id = turn.request.clone();
                let source = desk.clone();
                el.child(
                    Button::new(("toggle-source", ix))
                        .small()
                        .ghost()
                        .icon(if raw { I::Eye } else { I::FileText })
                        .text_color(rgb(palette().muted))
                        .tooltip(if raw {
                            "预览 Markdown"
                        } else {
                            "查看 Markdown 原文"
                        })
                        .on_click(move |_, _, cx| {
                            source.update(cx, |s, cx| {
                                let at_tail = s.follows_reply()
                                    && ix + 1 == s.data.turns.len()
                                    && s.question.is_empty();
                                if !s.reading.raw_answers.remove(&id) {
                                    s.reading.raw_answers.insert(id.clone());
                                }
                                s.resize_answer(ix);
                                if at_tail {
                                    s.transcript_list.set_follow_mode(FollowMode::Tail);
                                } else {
                                    s.anchor_disclosure_row(s.reading.rows.first(ix));
                                }
                                s.notify_timeline(cx);
                            })
                        }),
                )
                .when(long_answer(&turn.output), |el| {
                    el.child(Self::fold_button(ix, desk.clone(), &turn.request, false))
                })
            })
            .when(
                live && following && self.agents.approval.is_none() && self.form.is_none(),
                |el| {
                    let label = self.progress_label();
                    // Pulse while waiting for the first token or paused mid-turn (e.g. tool calls),
                    // but avoid competing footer animation frames during continuous text streaming.
                    let pulse = animate
                        && !self.cancelling
                        && (self.displayed_partial().is_empty()
                            || self
                                .turn_bar
                                .last_delta
                                .is_none_or(|t| t.elapsed() >= SHIMMER_PAUSE_THRESHOLD));
                    el.child(div().flex_1().min_w_0().truncate().map(|slot| {
                        if pulse {
                            slot.child(
                                ShimmerText::new(label)
                                    .id(("reply-pulse", ix))
                                    .duration(Duration::from_millis(1450))
                                    .highlight_color(rgb(palette().accent))
                                    .text_color(rgb(palette().muted)),
                            )
                        } else {
                            slot.child(label)
                        }
                    }))
                },
            )
            .when(current, |el| {
                el.when(!live || !following, |el| el.child(div().flex_1()))
                    .when_some(self.usage_link(desk, live), |el, link| el.child(link))
            })
    }

    fn fold_button(ix: usize, desk: Entity<Self>, request: &str, folded: bool) -> Button {
        let id = request.to_owned();
        Button::new(("fold-answer", ix))
            .small()
            .ghost()
            .text_color(rgb(palette().muted))
            .icon(if folded { I::ChevronDown } else { I::ChevronUp })
            .when(folded, |b| b.label("展开回复"))
            .tooltip(if folded {
                "展开回复"
            } else {
                "收起回复"
            })
            .on_click(move |_, _, cx| {
                desk.update(cx, |s, cx| {
                    s.toggle_answer_disclosure(ix, id.clone(), cx);
                })
            })
    }

    fn answer_bubble(
        &self,
        ix: usize,
        start: usize,
        end: Option<usize>,
        desk: &Entity<Self>,
        cx: &mut App,
    ) -> Bubble {
        let saved = self.data.turns.get(ix);
        let answer = saved.map_or(self.displayed_partial(), |t| t.output.as_str());
        let parts = self.reading.rows.parts(ix);
        let (continuation, more) = parts.code_page(start, end);
        let tail = end.is_none();
        let state = if tail {
            match saved {
                None => Some(&self.reply),
                Some(turn) => self
                    .reading
                    .streamed
                    .as_ref()
                    .filter(|(id, _)| id == &turn.request)
                    .map(|(_, view)| view),
            }
        } else {
            None
        };
        let (text, slice_media, slice_rich) = match state {
            Some(view) => (TextView::new(view), parts.has_media, parts.has_rich),
            None => {
                let request = saved.map_or(&self.report_id, |turn| &turn.request);
                let source = parts.display(answer, start, end);
                let slice_media = parts.has_media && rich::slice_has_media(&source);
                let slice_rich = parts.has_rich && rich::slice_has_rich(&source, true);
                let view =
                    if let Some(state) = self.reading.segments.get(request, start, &source, cx) {
                        TextView::new(&state)
                    } else {
                        TextView::markdown(
                            SharedString::from(format!("answer-{ix}-{start}")),
                            source.into_owned(),
                        )
                    };
                (view, slice_media, slice_rich)
            }
        };
        let live = saved.is_none()
            && (self.job.is_some()
                || self.data.background.is_some()
                || self.reading.finish_after_drain.is_some());
        let code = || CodeCopy {
            desk: desk.downgrade(),
            turn: ix,
            start,
            request: saved.map_or(&self.report_id, |t| &t.request).clone(),
        };
        Bubble::new().with_variant(BubbleVariant::Ghost).content(
            BubbleContent::new()
                .w_full()
                .text_color(rgb(palette().text))
                .text_size(px(14.))
                .child(reply_markdown(
                    rich::attach(
                        text,
                        rich::RichContext {
                            root: self
                                .workspace
                                .as_ref()
                                .filter(|_| slice_media)
                                .map(|ws| ws.root.clone()),
                            media: slice_media,
                            streaming: live && tail,
                            rich: slice_rich,
                            desk: Some(desk.downgrade()),
                            row: self.reading.rows.answer_row(ix, start),
                        },
                    ),
                    live && tail,
                    continuation,
                    more,
                    (more && !continuation).then(code),
                ))
                .when(continuation && !more && (!tail || !live), |content| {
                    let source = code();
                    content.child(
                        h_flex()
                            .w_full()
                            .justify_end()
                            .gap_2()
                            .child(source.jump_button(false))
                            .child(
                                Clipboard::new(("copy-code-end", start))
                                    .accessibility_label("复制整个代码块")
                                    .tooltip("复制整个代码块")
                                    .value_fn(move |_, cx| source.read(cx)),
                            ),
                    )
                }),
        )
    }

    fn source_page(&self, ix: usize, start: usize, end: Option<usize>, cx: &App) -> Div {
        let text = &self.data.turns[ix].output;
        let stop = end.unwrap_or(text.len());
        let slice = &text[start..stop];
        // Consecutive rows supply the line break between pages.
        let visible = if end.is_some() {
            slice
                .strip_suffix("\r\n")
                .or_else(|| slice.strip_suffix('\n'))
                .unwrap_or(slice)
        } else {
            slice
        };
        let selected = self
            .find
            .as_ref()
            .and_then(|find| find.matches.get(find.cursor))
            .filter(|hit| hit.turn == ix && hit.answer)
            .and_then(|hit| page_highlight(&hit.range, start, visible.len()));
        let styled = StyledText::new(visible.to_owned()).with_highlights(selected.map(|range| {
            (
                range,
                HighlightStyle {
                    color: Some(rgb(palette().accent).into()),
                    background_color: Some(rgb(palette().border).into()),
                    ..Default::default()
                },
            )
        }));
        div()
            .w_full()
            .min_w_0()
            .px_3()
            .when(start == 0, |el| el.pt_3().rounded_t_lg())
            .when(end.is_none(), |el| el.pb_3().rounded_b_lg())
            .bg(rgb(palette().sidebar))
            .font_family(Theme::global(cx).mono_font_family.clone())
            .text_size(px(13.))
            .line_height(px(20.))
            .child(styled)
    }

    fn turn_row(
        &self,
        ix: usize,
        end: Option<usize>,
        desk: Entity<Self>,
        motion: bool,
        window: &mut Window,
        cx: &mut App,
    ) -> impl IntoElement {
        let active = ix == self.data.turns.len();
        let show_report = active
            || self
                .data
                .turns
                .get(ix)
                .is_some_and(|turn| turn.request == self.report_id);
        let answer_desk = desk.clone();
        let ref_desk = desk.clone();
        let (request, question, answer) = match self.data.turns.get(ix) {
            Some(turn) => (&turn.request, turn.input.as_str(), turn.output.as_str()),
            None => (
                &self.report_id,
                self.question.as_str(),
                self.displayed_partial(),
            ),
        };
        let trace = self.data.timeline.get(request);
        let user = self.question_message(
            QuestionRow {
                ix,
                request,
                question,
                active,
                motion,
            },
            desk.clone(),
            window,
            cx,
        );
        let long = !active && long_answer(answer);
        let folded = long && self.reading.folded.contains(request);
        let raw = !active && self.reading.raw_answers.contains(request);
        let header = MessageHeader::new()
            .w_full()
            .flex_wrap()
            .gap_2()
            .content_inset(false)
            .child(icon(I::SquareTerminal, palette().accent, 18.))
            .child(
                div()
                    .text_size(px(14.))
                    .text_color(rgb(palette().text))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(self.agent_name()),
            )
            .when(
                show_report && trace.is_none() && !self.report.steps.is_empty(),
                |el| el.child(self.activity(ix, desk.clone())),
            )
            .when(folded, |el| {
                el.child(Self::fold_button(ix, desk.clone(), request, true))
            });
        let tools_key = disclosure::DisclosureKey::InlineTools(request.to_owned());
        let tools_frame = self.reading.disclosures.frame(&tools_key);
        let show_tools = trace.is_none()
            && show_report
            && !self.report.steps.is_empty()
            && (self.tool_view.expanded || self.reading.disclosures.is_shutting(&tools_key));
        let ans_key = disclosure::DisclosureKey::Answer(request.to_owned());
        let ans_frame = self.reading.disclosures.frame(&ans_key);
        let shutting_answer = folded && self.reading.disclosures.is_shutting(&ans_key);
        let body_end = if shutting_answer {
            self.reading.rows.parts(ix).first_cut()
        } else {
            end
        };
        let content = MessageContent::new()
            .items_stretch()
            .gap_2()
            .when(
                trace.is_some_and(|p| {
                    !p.items.is_empty()
                        || p.files.is_some()
                        || !p.commentary.is_empty()
                        || p.truncated
                }) || (active
                    && (!self.reading.live_summary.is_empty()
                        || !self.reading.live_commentary.is_empty())),
                |el| el.child(self.turn_trace(ix, request, trace, desk.clone())),
            )
            .when(show_tools, |el| {
                el.child(disclosure::animated_clip(
                    self.inline_tools(desk.clone()),
                    tools_frame,
                    palette().background,
                ))
            })
            .when(
                !active
                    && self
                        .reading
                        .references
                        .get(ix)
                        .is_some_and(|r| !r.is_empty()),
                |el| el.child(self.reference_rows(ix, ref_desk)),
            )
            .when(show_report && self.report.verification_failed, |el| {
                el.child(
                    div()
                        .text_size(px(12.))
                        .text_color(rgb(palette().accent))
                        .child("未能核实服务端实际使用的模型或推理强度。"),
                )
            })
            .when(folded && !shutting_answer, |el| {
                let excerpt = answer.trim_start().chars().take(100).collect::<String>();
                let excerpt = excerpt.split_whitespace().collect::<Vec<_>>().join(" ");
                el.child(
                    div()
                        .truncate()
                        .text_color(rgb(palette().muted))
                        .child(format!("{excerpt}…")),
                )
            })
            .when(raw && (!folded || shutting_answer), |el| {
                el.child(disclosure::animated_clip(
                    self.source_page(ix, 0, body_end, cx),
                    ans_frame,
                    palette().background,
                ))
            })
            .when(
                !raw && (!folded || shutting_answer) && !answer.is_empty(),
                |el| {
                    if ans_frame.is_some() {
                        el.child(disclosure::animated_clip(
                            self.answer_bubble(ix, 0, body_end, &answer_desk, cx),
                            ans_frame,
                            palette().background,
                        ))
                    } else {
                        el.bubble(self.answer_bubble(ix, 0, end, &answer_desk, cx))
                    }
                },
            );
        let hidden_older = (ix == 0 && self.data.oldest_cursor.is_some())
            .then(|| self.data.total_turns.saturating_sub(self.data.turns.len()))
            .filter(|&n| n > 0);
        let older_desk = desk.clone();
        v_flex()
            .pt_3()
            .when(
                !folded
                    && end.is_some()
                    && !raw
                    && !self.reading.rows.parts(ix).code_page(0, end).1,
                |el| el.pb_3(),
            )
            .px_2()
            .w_full()
            .min_w_0()
            .gap_3()
            .when_some(hidden_older, |el, hidden| {
                let step = hidden.min(crate::store::OLDER_PAGE_TURNS);
                let loading = self.loading_older;
                let load_step = older_desk.clone();
                let load_all = older_desk.clone();
                el.child(
                    h_flex()
                        .id("older-history-banner")
                        .test_support()
                        .w_full()
                        .justify_center()
                        .gap_2()
                        .py_1()
                        .px_3()
                        .rounded_lg()
                        .bg(rgb(palette().sidebar))
                        .border_1()
                        .border_color(rgb(palette().border))
                        .text_size(px(12.))
                        .text_color(rgb(palette().muted))
                        .child(if loading {
                            "正在加载更早对话…".to_owned()
                        } else {
                            format!("还有 {hidden} 轮更早对话")
                        })
                        .child(
                            Button::new("load-older-page")
                                .small()
                                .ghost()
                                .disabled(loading)
                                .label(format!("加载更早 {step} 轮"))
                                .on_click(move |_, _, cx| {
                                    load_step.update(cx, |s, cx| {
                                        s.load_older_turns(crate::store::OLDER_PAGE_TURNS, cx);
                                    });
                                }),
                        )
                        .when(hidden > step, |bar| {
                            bar.child(
                                Button::new("load-older-all")
                                    .small()
                                    .ghost()
                                    .disabled(loading)
                                    .label("加载全部")
                                    .on_click(move |_, _, cx| {
                                        load_all.update(cx, |s, cx| {
                                            s.load_older_turns(usize::MAX, cx);
                                        });
                                    }),
                            )
                        }),
                )
            })
            .child(user)
            .child(
                Message::new()
                    .id(SharedString::from(format!("agent-{request}")))
                    .role(Role::ListItem)
                    .header(header)
                    .content(content),
            )
    }
}

// A frozen first page can remain visible while the rest of the code grows.
// Read the latest original bytes on click, never from the displayed fragment.
#[derive(Clone)]
struct CodeCopy {
    desk: WeakEntity<Desk>,
    turn: usize,
    start: usize,
    request: String,
}

impl CodeCopy {
    fn source<'a>(&self, state: &'a Desk) -> Option<&'a str> {
        match state.data.turns.get(self.turn) {
            Some(t) if t.request == self.request => Some(&t.output),
            None if self.turn == state.data.turns.len() && self.request == state.report_id => {
                Some(state.displayed_partial())
            }
            _ => None,
        }
    }

    fn read(&self, cx: &App) -> SharedString {
        let Some(desk) = self.desk.upgrade() else {
            return SharedString::default();
        };
        let state = desk.read(cx);
        self.source(state)
            .and_then(|text| {
                state
                    .reading
                    .rows
                    .parts(self.turn)
                    .full_code(text, self.start)
            })
            .unwrap_or_default()
            .to_owned()
            .into()
    }

    fn jump_button(&self, to_end: bool) -> Button {
        let target = self.clone();
        let label = if to_end {
            "代码末尾"
        } else {
            "代码开头"
        };
        Button::new((label, self.start))
            .small()
            .ghost()
            .icon(if to_end { I::ArrowDown } else { I::ArrowUp })
            .label(label)
            .on_click(move |_, _, cx| {
                let _ = target.desk.update(cx, |state, cx| {
                    let Some(source) = target.source(state) else {
                        return;
                    };
                    let rows = &state.reading.rows;
                    let Some(range) = rows
                        .parts(target.turn)
                        .code_range(target.start, source.len())
                    else {
                        return;
                    };
                    let offset = if to_end {
                        range.end.saturating_sub(1)
                    } else {
                        range.start
                    };
                    state.show_row(rows.answer_row(target.turn, offset));
                    state.notify_timeline(cx);
                });
            })
    }
}

pub(in crate::view) fn markdown_style(code_style: StyleRefinement) -> TextViewStyle {
    let p = theme::markdown_palette();
    let mut table = StyleRefinement::default();
    table.overflow.x = Some(Overflow::Scroll);
    TextViewStyle::default()
        .heading_font_size(|level, base| {
            base + px(match level {
                1 => 7.,
                2 => 5.,
                3 => 3.,
                4 => 1.,
                _ => 0.,
            })
        })
        .inline_code(HighlightStyle {
            color: Some(rgb(p.accent).into()),
            background_color: Some(rgb(p.surface).into()),
            ..Default::default()
        })
        .table(table)
        .table_head(
            StyleRefinement::default()
                .bg(rgb(p.surface))
                .text_color(rgb(p.text)),
        )
        .code_block(code_style.bg(rgb(p.sidebar)).border_color(rgb(p.border)))
}

fn reply_markdown(
    text: TextView,
    live: bool,
    continuation: bool,
    more: bool,
    full_code: Option<CodeCopy>,
) -> TextView {
    let motion = if live {
        TextViewMotion::default()
            .with_stream_fade(REPLY_FADE)
            .with_stream_fade_stagger(REPLY_STAGGER)
            .with_stream_fade_easing(gpui_kit::base::motion::Easing::EaseOut)
    } else {
        TextViewMotion::default()
    };
    let mut code_style = StyleRefinement::default().pt(px(36.));
    if continuation {
        code_style = code_style.pt_0().rounded_t_none().border_t_0();
    }
    if more {
        code_style = code_style.pb_0().rounded_b_none().border_b_0();
    }
    text.motion(motion)
        .scrollable(false)
        .selectable(true)
        .style(markdown_style(code_style))
        .table_actions(|table, _, _| {
            h_flex()
                .w_full()
                .justify_end()
                .gap_2()
                .text_size(px(12.))
                .text_color(rgb(palette().muted))
                .child(format!(
                    "{} 行 · {} 列",
                    table.rows.len(),
                    table.headers.len()
                ))
                .child(
                    Clipboard::new("copy-table")
                        .value(table.markdown.clone())
                        .accessibility_label("复制 Markdown 表格")
                        .tooltip("复制 Markdown 表格（含表头）"),
                )
        })
        // The actions overlay replaces the built-in language label.
        .code_block_actions(move |block, _, _| {
            if continuation {
                return div().into_any_element();
            }
            let copy = Clipboard::new("copy-code")
                .accessibility_label("复制代码")
                .tooltip(if live {
                    "复制当前代码块已显示的内容"
                } else {
                    "复制代码块"
                });
            let copy = match full_code.clone() {
                Some(source) => copy.value_fn(move |_, cx| source.read(cx)),
                None => copy.value(block.code()),
            };
            h_flex()
                .gap_2()
                .when_some(block.lang(), |el, lang| {
                    el.child(
                        div()
                            .max_w(px(120.))
                            .truncate()
                            .text_size(px(12.))
                            .text_color(rgb(palette().muted))
                            .child(lang),
                    )
                })
                .when_some(full_code.as_ref(), |el, source| {
                    el.child(source.jump_button(true))
                })
                .child(copy)
                .into_any_element()
        })
}

#[cfg(test)]
mod tests {
    #[test]
    fn one_reply_callback_per_frame_with_reveal_priority() {
        use super::ReplyFrame;
        let slot = std::cell::Cell::default();
        assert!(ReplyFrame::request(&slot, ReplyFrame::Paint));
        assert!(!ReplyFrame::request(&slot, ReplyFrame::Paint));
        assert!(!ReplyFrame::request(&slot, ReplyFrame::Reveal));
        assert!(!ReplyFrame::request(&slot, ReplyFrame::Paint));
        assert_eq!(slot.take(), ReplyFrame::Reveal);
        assert!(ReplyFrame::request(&slot, ReplyFrame::Reveal));
        assert!(!ReplyFrame::request(&slot, ReplyFrame::Paint));
        assert_eq!(slot.take(), ReplyFrame::Reveal);
        assert!(ReplyFrame::request(&slot, ReplyFrame::Paint));
    }

    use super::{MAX_HITS, matches, question_preview, task_index};

    #[test]
    fn source_highlights_clip_to_visible_bytes_and_preserve_utf8() {
        let text = "ab🙂\r\n行尾";
        let hit = 2..11;
        assert_eq!(super::page_highlight(&hit, 0, 6), Some(2..6));
        let range = super::page_highlight(&hit, 8, text.len() - 8).unwrap();
        assert_eq!(&text[8..][range], "行");
        assert_eq!(super::page_highlight(&hit, 11, 3), None);
        assert_eq!(super::page_highlight(&hit, 0, 2), None);
    }

    #[test]
    fn handoff_requires_the_exact_final_response_for_this_request() {
        let saved = [turnforge::Turn {
            audio: vec![],
            images: vec![],
            request: "new".into(),
            input: "question".into(),
            output: "测试🙂 **done**".into(),
        }];
        let stream = ["测试", "🙂 ", "**do", "ne**"].concat();
        assert!(super::matching_reply(&saved, "new", &stream));
        assert!(!super::matching_reply(&saved, "old", &stream));
        assert!(!super::matching_reply(&saved, "new", "测试🙂"));
        assert!(!super::matching_reply(&saved, "new", ""));
        assert!(!super::matching_reply(&[], "new", &stream));
    }

    #[test]
    fn locate_an_interrupted_turn_only_while_its_row_exists() {
        let saved = [turnforge::Turn {
            audio: vec![],
            images: vec![],
            request: "saved".into(),
            input: "question".into(),
            output: "answer".into(),
        }];
        assert_eq!(task_index(&saved, Some("interrupted"), "saved"), Some(0));
        assert_eq!(
            task_index(&saved, Some("interrupted"), "interrupted"),
            Some(1)
        );
        assert_eq!(task_index(&saved, None, "interrupted"), None);
        assert_eq!(task_index(&saved, Some("different"), "interrupted"), None);
    }

    #[test]
    fn question_preview_respects_lines_and_unicode_boundaries() {
        let short = "提问🙂".repeat(160);
        assert!(question_preview(&short).is_none());
        let longer = format!("{short}继续");
        assert_eq!(question_preview(&longer), Some(short.as_str()));
        let eight = "1\n2\n3\n4\n5\n6\n7\n8";
        assert_eq!(question_preview(eight), None);
        assert_eq!(question_preview(&format!("{eight}\r\n9")), Some(eight));
    }

    #[test]
    fn search_keeps_individual_matches_in_reading_order() {
        let turns = [
            ("Rust 测试", "RUST"),
            ("第二轮", "Rust 测试"),
            ("结束", "ok"),
        ]
        .map(|(input, output)| turnforge::Turn {
            audio: vec![],
            images: vec![],
            request: String::new(),
            input: input.into(),
            output: output.into(),
        });
        let hits = matches(&turns, " rust ");
        assert_eq!(
            hits.iter().map(|h| (h.turn, h.answer)).collect::<Vec<_>>(),
            [(0, false), (0, true), (1, true)]
        );
        assert_eq!(matches(&turns, "测试").len(), 2);
        assert_eq!(matches(&turns, "二轮")[0].turn, 1);
        assert!(matches(&turns, " ").is_empty());
    }

    #[test]
    fn search_excerpts_highlight_unicode_literals_and_bound_frequent_hits() {
        let turn = turnforge::Turn {
            audio: vec![],
            images: vec![],
            request: "t".into(),
            input: "a".repeat(MAX_HITS + 100),
            output: format!("{}Ä[.]\n🙂Ä[.]{}", "文".repeat(150), "🙂".repeat(200)),
        };
        let turns = std::slice::from_ref(&turn);
        let hits = matches(turns, "ä[.]");
        assert_eq!(hits.len(), 2);
        for hit in hits {
            let (preview, range) = hit.excerpt(&turn);
            assert_eq!(&preview[range], "Ä[.]");
            assert!(!preview.contains('\n') && preview.len() < 160);
        }
        assert_eq!(matches(turns, "a").len(), MAX_HITS + 1);
    }
}
