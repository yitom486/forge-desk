//! Navigation policy for the GPUI transcript.
//!
//! Uses an explicit [`Follow`] state machine (`Following` / `Detached` / `Anchored`) alongside
//! scroll-activity tracking so disclosures preserve reading anchors without drift and background
//! persistence defers off active scroll frames.
use super::*;
use crate::view::state::SCROLL_QUIET_WINDOW;
use gpui_kit::base::motion::{Easing, Timing};
use std::time::Instant;

const RETURN_TIME: Duration = Duration::from_millis(180);

/// Explicit timeline follow state (aligned with OpenCode's `Follow` machine).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Follow {
    #[default]
    Following,
    Detached {
        far: bool,
    },
    /// User toggled a disclosure/fold while detached; keep `row` anchored across remeasure.
    Anchored {
        row: usize,
        far: bool,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FollowEvent {
    AtEnd(bool),
    Far(bool),
    StartReply { queued: bool, empty: bool },
    Disclosure { row: usize },
    ReturnToLatest,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FollowEffect {
    EngageTail,
    KeepRow(usize),
    MarkNewContent,
}

impl Follow {
    #[inline]
    pub(crate) fn is_following(self) -> bool {
        matches!(self, Self::Following)
    }

    #[inline]
    pub(crate) fn far(self) -> bool {
        matches!(
            self,
            Self::Detached { far: true } | Self::Anchored { far: true, .. }
        )
    }

    /// Pure state transition returning the next [`Follow`] state and optional layout effect.
    pub(crate) fn step(self, event: FollowEvent) -> (Self, Option<FollowEffect>) {
        match (self, event) {
            (_, FollowEvent::AtEnd(true)) | (_, FollowEvent::ReturnToLatest) => {
                (Self::Following, Some(FollowEffect::EngageTail))
            }
            (Self::Following, FollowEvent::AtEnd(false)) => (Self::Detached { far: false }, None),
            (state, FollowEvent::AtEnd(false)) => (state, None),
            (Self::Following, FollowEvent::Far(false)) => (Self::Following, None),
            (Self::Following, FollowEvent::Far(true)) => (Self::Detached { far: true }, None),
            (Self::Detached { .. }, FollowEvent::Far(far)) => (Self::Detached { far }, None),
            (Self::Anchored { row, .. }, FollowEvent::Far(far)) => {
                (Self::Anchored { row, far }, None)
            }
            (Self::Following, FollowEvent::Disclosure { .. }) => (Self::Following, None),
            (state, FollowEvent::Disclosure { row }) => (
                Self::Anchored {
                    row,
                    far: state.far(),
                },
                Some(FollowEffect::KeepRow(row)),
            ),
            (state, FollowEvent::StartReply { queued, empty }) => {
                if !queued || empty || state.is_following() {
                    (Self::Following, Some(FollowEffect::EngageTail))
                } else {
                    (state, Some(FollowEffect::MarkNewContent))
                }
            }
        }
    }
}

#[derive(Default)]
pub(in crate::view) struct Navigation {
    pub(crate) follow: Follow,
    returning: Option<Return>,
    tail: TailMotion,
    return_frame_scheduled: std::rc::Rc<std::cell::Cell<bool>>,
    pub(super) new_content: bool,
    last_scroll_at: Option<Instant>,
    quiet_task: Option<Task<()>>,
    sync_pending: std::rc::Rc<std::cell::Cell<bool>>,
}

// Keep the same logical follow state while the list briefly holds its
// measured anchor. An explicit scroll or pause always hands it back to GPUI.
#[derive(Default)]
enum TailMotion {
    #[default]
    Native,
    Tracking {
        last: Instant,
        flow: TailFlow,
    },
}

#[derive(Default)]
struct TailFlow {
    speed: f32,
    gap: f32,
    quiet: f32,
    cadence: f32,
}

impl TailFlow {
    // Measure growth in laid-out pixels, independent of token batching. Repeated
    // wraps share one velocity; isolated rows and the final stop settle faster.
    fn advance(&mut self, distance: f32, dt: f32) -> f32 {
        self.quiet += dt;
        if distance > self.gap + 1. {
            if self.gap > 0. {
                self.cadence = if self.cadence == 0. {
                    self.quiet
                } else {
                    self.cadence * 0.75 + self.quiet * 0.25
                };
            }
            self.quiet = 0.;
        }
        let omega = if self.cadence > 0. {
            let smooth = self.cadence.recip().clamp(12., 18.);
            let settling = ((self.quiet - self.cadence * 1.4) / 0.08).clamp(0., 1.);
            smooth + (30. - smooth) * settling
        } else {
            30.
        };
        // Bound delay on a burst (table, large paste) without slowing plain text.
        let omega = omega.max((distance / 5.).min(42.));
        let decay = (-omega * dt).exp();
        let slope = omega * distance - self.speed;
        let left = (distance + slope * dt) * decay;
        if left <= 1. {
            *self = Self::default();
            return distance;
        }
        self.gap = left.min(distance);
        self.speed = ((self.speed + omega * slope * dt) * decay).max(0.);
        distance - self.gap
    }
}

struct Return {
    start: Instant,
    progress: f32,
}

fn remaining(list: &ListState) -> Pixels {
    (list.max_offset_for_scrollbar().y + list.scroll_px_offset_for_scrollbar().y).max(px(0.))
}

fn animate(distance: Pixels, viewport: Pixels, reduce_motion: bool) -> bool {
    !reduce_motion && distance > px(2.) && distance <= viewport * 2.
}

// Use a fraction of the distance still to go, since the reply can keep
// growing during the transition. The last frame hands off to native Tail.
fn step(previous: f32, elapsed: Duration) -> (f32, f32) {
    let sample = Timing::new(RETURN_TIME)
        .ease(Easing::EaseOut)
        .sample(elapsed);
    let progress = sample.directed_progress;
    let fraction = if sample.finished || previous >= 1. {
        1.
    } else {
        ((progress - previous) / (1. - previous)).clamp(0., 1.)
    };
    (progress, fraction)
}

pub(super) fn restore(list: &ListState, count: usize, row_hint: Pixels) {
    let old = list.item_count();
    let preserve = old > 0 && count > 0 && !list.is_following_tail();
    let mut anchor = list.logical_scroll_top();
    list.reset_with_uniform_height(count, row_hint);
    if preserve {
        anchor.item_ix = anchor.item_ix.min(count - 1);
        list.scroll_to(anchor);
    } else {
        list.set_follow_mode(FollowMode::Tail);
    }
}

pub(in crate::view) fn restore_anchor(
    list: &ListState,
    count: usize,
    row_hint: Pixels,
    anchor: ListOffset,
    follow_tail: bool,
) {
    list.reset_with_uniform_height(count, row_hint);
    if count == 0 || follow_tail {
        list.set_follow_mode(FollowMode::Tail);
    } else {
        list.scroll_to(ListOffset {
            item_ix: anchor.item_ix.min(count - 1),
            offset_in_item: anchor.offset_in_item,
        });
    }
}

impl Navigation {
    pub(super) fn splice(
        &self,
        list: &ListState,
        old: std::ops::Range<usize>,
        added: usize,
        row_hint: Pixels,
    ) {
        // As in GPUI Kit's MessageScroller, offscreen appends otherwise have
        // zero height. Avoid re-indexing on ordinary, visible tail updates.
        let hint = added > old.len()
            && (!self.following(list)
                || row_hint * added as f32 > list.viewport_bounds().size.height);
        list.splice(old, added);
        if hint {
            list.clone().with_uniform_item_height(row_hint);
        }
    }

    fn following(&self, list: &ListState) -> bool {
        list.is_following_tail()
            || (matches!(self.tail, TailMotion::Tracking { .. }) && !list.is_scrollbar_dragging())
    }

    pub(crate) fn clear_transient(&mut self) {
        self.tail = TailMotion::Native;
        self.returning = None;
        self.return_frame_scheduled = Default::default();
        self.last_scroll_at = None;
        self.quiet_task = None;
        self.sync_pending = Default::default();
    }

    pub(crate) fn is_scroll_active(&self, list: &ListState) -> bool {
        self.returning.is_some()
            || list.is_scrollbar_dragging()
            || self
                .last_scroll_at
                .is_some_and(|at| at.elapsed() < SCROLL_QUIET_WINDOW)
    }

    pub(crate) fn note_scroll(&mut self) {
        self.tail = TailMotion::Native;
        self.last_scroll_at = Some(Instant::now());
        self.returning = None;
    }

    pub(in crate::view) fn sync_from_list(&mut self, list: &ListState) {
        let at_end = self.following(list);
        let (next, _) = self.follow.step(FollowEvent::AtEnd(at_end));
        self.follow = next;
        if at_end {
            self.new_content = false;
            return;
        }
        let viewport = list.viewport_bounds().size.height;
        if viewport > px(0.) {
            let far = remaining(list) > viewport;
            let (next, _) = self.follow.step(FollowEvent::Far(far));
            self.follow = next;
        }
    }

    pub(super) fn disclosure_anchor(&mut self, list: &ListState, row: usize) -> Option<usize> {
        self.sync_from_list(list);
        let (next, effect) = self.follow.step(FollowEvent::Disclosure { row });
        self.follow = next;
        match effect {
            Some(FollowEffect::KeepRow(target)) => Some(target),
            _ => None,
        }
    }

    pub(super) fn start_reply(
        &mut self,
        list: &ListState,
        start: usize,
        queued: bool,
        row_hint: Pixels,
    ) {
        self.sync_from_list(list);
        let empty = list.item_count() == 0;
        let (next, effect) = self.follow.step(FollowEvent::StartReply { queued, empty });
        self.follow = next;
        self.splice(list, start..list.item_count(), 1, row_hint);
        match effect {
            Some(FollowEffect::EngageTail) => {
                self.returning = None;
                self.new_content = false;
                // Keep the previous viewport as the starting point for the new bubble.
                if empty || !self.following(list) {
                    list.set_follow_mode(FollowMode::Tail);
                }
            }
            Some(FollowEffect::MarkNewContent) => {
                self.new_content = true;
            }
            Some(FollowEffect::KeepRow(_)) | None => {}
        }
    }
}

impl Desk {
    pub(crate) fn follows_reply(&self) -> bool {
        self.reading.navigation.following(&self.transcript_list)
    }

    // Bookmarks represent the user's destination, even between the last
    // wheel event / "latest" click and the layout which engages tail mode.
    pub(crate) fn remember_tail(&self) -> bool {
        let list = &self.transcript_list;
        self.follows_reply()
            || self.reading.navigation.returning.is_some()
            || (list.viewport_bounds().size.height > px(0.)
                && list.scroll_px_offset_for_scrollbar().y < px(0.)
                && remaining(list) <= px(1.))
    }

    pub(in crate::view) fn pause_reply_follow(&mut self) {
        self.reading.navigation.tail = TailMotion::Native;
        self.transcript_list.set_follow_mode(FollowMode::Normal);
    }

    // Hold the viewport before GPUI measures new rows. Reading the actual
    // distance in the existing reply callback avoids predicting line heights.
    pub(in crate::view) fn sync_tail(&mut self, window: &mut Window, cx: &Context<Self>) {
        let list = &self.transcript_list;
        let active = window.is_visible()
            && window.is_window_active()
            && !cx.reduce_motion()
            && !self.cancelling
            && self.find.is_none();
        let nav = &mut self.reading.navigation;
        if list.is_scrollbar_dragging() {
            nav.tail = TailMotion::Native;
            return;
        }
        if !active {
            if matches!(nav.tail, TailMotion::Tracking { .. }) {
                list.set_follow_mode(FollowMode::Tail);
                nav.tail = TailMotion::Native;
            }
            return;
        }
        if list.is_following_tail() {
            nav.tail = TailMotion::Native;
            if !(self.job.is_some() || self.reading.finish_after_drain.is_some())
                || list.viewport_bounds().size.height <= px(0.)
                || list.logical_scroll_top().item_ix >= list.item_count()
            {
                return;
            }
            list.pause_following_tail();
            nav.tail = TailMotion::Tracking {
                last: Instant::now(),
                flow: TailFlow::default(),
            };
        }
        if matches!(nav.tail, TailMotion::Tracking { .. }) {
            self.schedule_reply_frame(window, cx.weak_entity(), ReplyFrame::Paint);
        }
    }

    pub(super) fn tick_tail(&mut self, window: &Window, cx: &App) -> bool {
        let list = &self.transcript_list;
        let TailMotion::Tracking { last, mut flow } =
            std::mem::take(&mut self.reading.navigation.tail)
        else {
            return false;
        };
        if list.is_following_tail() || list.is_scrollbar_dragging() {
            return false;
        }
        let now = Instant::now();
        let distance = remaining(list);
        if !window.is_visible()
            || !window.is_window_active()
            || cx.reduce_motion()
            || !self.transcript_visible()
            || self.find.is_some()
            || self.cancelling
            || distance <= px(1.)
            || distance > list.viewport_bounds().size.height
        {
            list.set_follow_mode(FollowMode::Tail);
            return true;
        }
        // Bound the trailing gap inside the list's 300 px overdraw. Use the
        // full change in height to accelerate through successive code blocks.
        let max_gap = px(240.).min(list.viewport_bounds().size.height * 0.5);
        let delta = px(flow.advance(distance.as_f32(), now.duration_since(last).as_secs_f32()))
            .max(distance - max_gap);
        list.scroll_by(delta);
        flow.gap = (distance - delta).as_f32();
        self.reading.navigation.tail = TailMotion::Tracking { last: now, flow };
        true
    }

    pub(crate) fn transcript_state(cx: &Context<Self>) -> ListState {
        let list = ListState::new(0, ListAlignment::Top, px(300.));
        let desk = cx.weak_entity();
        list.set_scroll_handler(move |_, window, cx| Self::manual_scroll(&desk, window, cx));
        list
    }

    pub(crate) fn is_scroll_active(&self) -> bool {
        self.reading
            .navigation
            .is_scroll_active(&self.transcript_list)
    }

    pub(super) fn manual_scroll(desk: &WeakEntity<Self>, window: &mut Window, cx: &mut App) {
        // ListState is borrowed by its wheel callback, so inspect it only
        // after layout has had a chance to re-engage tail following.
        let refresh = desk.update(cx, |s, cx| {
            s.reading.flight = None;
            s.reading.navigation.note_scroll();
            let nav = &mut s.reading.navigation;
            if nav.quiet_task.is_none() {
                nav.quiet_task = Some(cx.spawn(async move |this, cx| {
                    let mut wait = SCROLL_QUIET_WINDOW;
                    loop {
                        cx.background_executor().timer(wait).await;
                        let Ok(Some(next)) = this.update(cx, |s, cx| {
                            let nav = &mut s.reading.navigation;
                            if let Some(remaining) = nav
                                .last_scroll_at
                                .and_then(|at| SCROLL_QUIET_WINDOW.checked_sub(at.elapsed()))
                                && !remaining.is_zero()
                            {
                                return Some(remaining);
                            }
                            nav.quiet_task = None;
                            s.save_position(false, cx);
                            s.flush_deferred_after_scroll(cx);
                            None
                        }) else {
                            break;
                        };
                        wait = next;
                    }
                }));
            }
            let pending = nav.sync_pending.clone();
            (!pending.replace(true)).then_some(pending)
        });
        let Ok(Some(pending)) = refresh else { return };
        let desk = desk.clone();
        window.on_next_frame(move |_, cx| {
            pending.set(false);
            let _ = desk.update(cx, |s, cx| {
                if !std::rc::Rc::ptr_eq(&pending, &s.reading.navigation.sync_pending) {
                    return;
                }
                let prev = (
                    s.reading.navigation.follow,
                    s.reading.navigation.new_content,
                );
                s.reading.navigation.sync_from_list(&s.transcript_list);
                if !s.follows_reply()
                    && s.transcript_list.logical_scroll_top().item_ix == 0
                    && s.data.oldest_cursor.is_some()
                    && !s.loading_older
                {
                    s.load_older_turns(crate::store::OLDER_PAGE_TURNS, cx);
                }
                if prev
                    != (
                        s.reading.navigation.follow,
                        s.reading.navigation.new_content,
                    )
                {
                    s.notify_timeline(cx);
                }
            });
        });
    }

    pub(super) fn jump_action(&self) -> Option<JumpAction> {
        let nav = &self.reading.navigation;
        let list = &self.transcript_list;
        if nav.returning.is_some() || self.follows_reply() || list.item_count() == 0 {
            return None;
        }
        if remaining(list) > px(1.) {
            return Some(if nav.new_content {
                JumpAction::Unread
            } else {
                JumpAction::Latest
            });
        }
        // Explicit pause uses Normal mode even if the entire reply still fits.
        (self.job.is_some() || self.data.background.is_some()).then_some(JumpAction::Resume)
    }

    pub(in crate::view) fn show_row(&mut self, row: usize) {
        self.reading.navigation.returning = None;
        self.reading.navigation.tail = TailMotion::Native;
        self.transcript_list.scroll_to(ListOffset {
            item_ix: row,
            offset_in_item: px(0.),
        });
        self.reading
            .navigation
            .sync_from_list(&self.transcript_list);
    }

    pub(in crate::view) fn anchor_disclosure_row(&mut self, row: usize) {
        if let Some(keep) = self
            .reading
            .navigation
            .disclosure_anchor(&self.transcript_list, row)
        {
            self.show_row(keep);
        } else {
            self.transcript_list.set_follow_mode(FollowMode::Tail);
        }
    }

    pub(in crate::view) fn latest(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.find.is_some() {
            self.close_find(window, cx);
        }
        let list = &self.transcript_list;
        self.reading.navigation.tail = TailMotion::Native;
        if !list.is_following_tail()
            && animate(
                remaining(list),
                list.viewport_bounds().size.height,
                cx.reduce_motion(),
            )
        {
            self.reading.navigation.returning = Some(Return {
                start: Instant::now(),
                progress: 0.,
            });
            self.schedule_return_frame(window, cx);
        } else {
            list.set_follow_mode(FollowMode::Tail);
            let (next, _) = self
                .reading
                .navigation
                .follow
                .step(FollowEvent::ReturnToLatest);
            self.reading.navigation.follow = next;
            self.reading.navigation.returning = None;
            self.reading.navigation.new_content = false;
        }
        self.notify_timeline(cx);
    }

    fn schedule_return_frame(&self, window: &mut Window, cx: &Context<Self>) {
        if self.reading.navigation.return_frame_scheduled.replace(true) {
            return;
        }
        let flag = self.reading.navigation.return_frame_scheduled.clone();
        let target = cx.weak_entity();
        window.on_next_frame(move |window, cx| {
            flag.set(false);
            let _ = target.update(cx, |desk, cx| desk.tick_return(window, cx));
        });
    }

    fn tick_return(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let visible = self.transcript_visible() && self.find.is_none();
        let list = &self.transcript_list;
        let nav = &mut self.reading.navigation;
        nav.sync_from_list(list);
        if list.is_following_tail() || !visible || list.is_scrollbar_dragging() {
            nav.returning = None;
            if list.is_following_tail() {
                nav.new_content = false;
            }
            self.notify_timeline(cx);
            return;
        }
        let Some(motion) = nav.returning.as_mut() else {
            return;
        };
        let distance = remaining(list);
        let (progress, fraction) = step(motion.progress, motion.start.elapsed());
        let still_returning = if fraction >= 1.
            || distance <= px(1.)
            || cx.reduce_motion()
            || !window.is_visible()
            || !window.is_window_active()
        {
            list.set_follow_mode(FollowMode::Tail);
            let (next, _) = nav.follow.step(FollowEvent::ReturnToLatest);
            nav.follow = next;
            nav.returning = None;
            nav.new_content = false;
            false
        } else {
            list.scroll_by(distance * fraction);
            motion.progress = progress;
            true
        };
        if still_returning {
            self.schedule_return_frame(window, cx);
        }
        self.notify_timeline(cx);
    }

    pub(in crate::view) fn update_navigation(&mut self, window: &mut Window, cx: &Context<Self>) {
        let visible = self.transcript_visible() && self.find.is_none();
        let list = &self.transcript_list;
        let nav = &mut self.reading.navigation;
        nav.sync_from_list(list);
        if nav.following(list) {
            nav.returning = None;
            nav.new_content = false;
            return;
        }
        if !visible || list.is_scrollbar_dragging() {
            nav.returning = None;
            return;
        }
        if nav.returning.is_some() {
            self.schedule_return_frame(window, cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        FollowMode, ListAlignment, ListOffset, ListState, Navigation, RETURN_TIME, animate, px,
        restore, step,
    };
    use std::time::Duration;

    #[test]
    fn queued_turn_and_history_reload_keep_the_paused_row() {
        let hint = px(220.);
        let list = ListState::new(0, ListAlignment::Top, px(300.));
        let mut nav = Navigation::default();
        restore(&list, 60, hint);
        let position = ListOffset {
            item_ix: 9,
            offset_in_item: px(73.),
        };
        list.scroll_to(position);
        nav.start_reply(&list, 60, true, hint);
        nav.splice(&list, 61..61, 24, hint);
        assert_eq!(list.logical_scroll_top(), position);
        assert!(!list.is_following_tail());
        assert!(nav.new_content);
        restore(&list, 88, hint);
        assert_eq!(list.logical_scroll_top(), position);
        assert!(!list.is_following_tail());
        nav.start_reply(&list, 88, false, hint);
        assert!(list.is_following_tail());
        assert!(!nav.new_content);
    }

    #[test]
    fn explicit_pause_and_auto_follow_survive_queue_handoff() {
        let hint = px(220.);
        let list = ListState::new(0, ListAlignment::Top, px(300.));
        let mut nav = Navigation::default();
        nav.start_reply(&list, 0, true, hint);
        nav.start_reply(&list, 1, true, hint);
        assert!(list.is_following_tail());
        list.set_follow_mode(FollowMode::Normal);
        nav.start_reply(&list, 2, true, hint);
        assert!(!list.is_following_tail());
        assert_eq!(list.item_count(), 3);
    }

    #[test]
    fn one_wrapped_line_glides_to_rest_across_refresh_rates() {
        for hz in [60, 90, 120, 144] {
            let mut left = 24.;
            let mut flow = super::TailFlow::default();
            for i in 0..hz / 5 {
                let delta = flow.advance(left, 1. / hz as f32);
                assert!((0.0..=left).contains(&delta));
                if i == 0 {
                    assert!(delta > 0. && delta < 6.);
                }
                left -= delta;
            }
            assert_eq!((left, flow.speed), (0., 0.));
        }
    }

    #[test]
    fn overlapping_wraps_preserve_velocity_without_overshooting_a_shrinking_row() {
        let mut flow = super::TailFlow::default();
        let first = flow.advance(24., 0.016);
        let next = flow.advance(48. - first, 0.016);
        assert!(next > first && next < 48. - first);
        assert_eq!(flow.advance(2., 0.016), 2.);
        assert_eq!(flow.advance(60., 1.), 60.);
    }

    #[test]
    fn continuous_wraps_keep_velocity_even_and_stop_at_the_tail() {
        for hz in [60, 90, 120, 144] {
            let dt = 1. / hz as f32;
            let mut flow = super::TailFlow::default();
            let mut gap = 0.;
            let mut speeds = Vec::new();
            for frame in 0..hz * 3 {
                // 15 visual lines/s, including frames with no new line.
                if frame == 0 || frame * 15 / hz != (frame - 1) * 15 / hz {
                    gap += 24.;
                }
                let delta = flow.advance(gap, dt);
                gap -= delta;
                assert!((0. ..=80.).contains(&gap));
                if frame >= hz {
                    speeds.push(delta / dt);
                }
            }
            let rms = (speeds.iter().map(|v| (v - 360.).powi(2)).sum::<f32>()
                / speeds.len() as f32)
                .sqrt();
            eprintln!("{hz} Hz: RMS deviation {:.1} px/s", rms);
            assert!(rms < 36., "{hz} Hz: {rms}");
            for _ in 0..hz / 3 {
                gap -= flow.advance(gap, dt);
            }
            assert_eq!(gap, 0.);
        }
    }

    #[test]
    fn explicit_scroll_cancels_follow_before_the_queued_frame_runs() {
        let list = ListState::new(4, ListAlignment::Top, px(300.));
        list.set_follow_mode(FollowMode::Tail);
        list.pause_following_tail();
        let mut nav = Navigation {
            tail: super::TailMotion::Tracking {
                last: std::time::Instant::now(),
                flow: super::TailFlow {
                    speed: 42.,
                    ..Default::default()
                },
            },
            ..Default::default()
        };
        assert!(nav.following(&list));
        nav.note_scroll();
        assert!(!nav.following(&list));
        nav.sync_from_list(&list);
        assert!(!nav.follow.is_following());
    }

    #[test]
    fn short_returns_only_animate_with_motion_enabled() {
        assert!(animate(px(430.), px(510.), false));
        assert!(!animate(px(430.), px(510.), true));
        assert!(!animate(px(1300.), px(510.), false));
        assert!(!animate(px(0.), px(510.), false));
        assert!(!animate(px(120.), px(0.), false));
    }

    #[test]
    fn growing_reply_reaches_tail_without_overshooting_at_different_frame_rates() {
        for hz in [60, 120, 144] {
            let mut progress = 0.;
            let mut distance = 360.;
            let mut elapsed = Duration::ZERO;
            let interval = Duration::from_secs_f64(1. / hz as f64);
            while elapsed < RETURN_TIME {
                elapsed += interval;
                let (next, fraction) = step(progress, elapsed);
                assert!(next >= progress && (0.0..=1.0).contains(&fraction));
                distance = (distance + 5.) * (1. - fraction);
                progress = next;
            }
            assert_eq!(distance, 0.);
            assert_eq!(step(0., Duration::from_secs(1)).1, 1.);
        }
    }

    #[test]
    fn follow_state_machine_anchors_disclosures_only_when_detached() {
        use super::{Follow, FollowEffect, FollowEvent};
        let (s, eff) = Follow::Following.step(FollowEvent::Disclosure { row: 4 });
        assert_eq!(s, Follow::Following);
        assert_eq!(eff, None);

        let (s, _) = s.step(FollowEvent::AtEnd(false));
        let (s, _) = s.step(FollowEvent::Far(true));
        assert!(s.far());

        let (s, eff) = s.step(FollowEvent::Disclosure { row: 4 });
        assert_eq!(s, Follow::Anchored { row: 4, far: true });
        assert_eq!(eff, Some(FollowEffect::KeepRow(4)));

        let (s, eff) = s.step(FollowEvent::StartReply {
            queued: true,
            empty: false,
        });
        assert_eq!(s, Follow::Anchored { row: 4, far: true });
        assert_eq!(eff, Some(FollowEffect::MarkNewContent));

        let (s, eff) = s.step(FollowEvent::AtEnd(true));
        assert_eq!(s, Follow::Following);
        assert_eq!(eff, Some(FollowEffect::EngageTail));
    }
}
