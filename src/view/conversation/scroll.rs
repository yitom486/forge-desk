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
    return_frame_scheduled: std::rc::Rc<std::cell::Cell<bool>>,
    pub(super) new_content: bool,
    last_scroll_at: Option<Instant>,
    quiet_task: Option<Task<()>>,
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

pub(super) fn splice(
    list: &ListState,
    old: std::ops::Range<usize>,
    added: usize,
    row_hint: Pixels,
) {
    // As in GPUI Kit's MessageScroller, offscreen appends otherwise have
    // zero height. Avoid re-indexing on ordinary, visible tail updates.
    let hint = added > old.len()
        && (!list.is_following_tail()
            || row_hint * added as f32 > list.viewport_bounds().size.height);
    list.splice(old, added);
    if hint {
        list.clone().with_uniform_item_height(row_hint);
    }
}

impl Navigation {
    pub(crate) fn clear_transient(&mut self) {
        self.returning = None;
        self.return_frame_scheduled = Default::default();
        self.last_scroll_at = None;
        self.quiet_task = None;
    }

    pub(crate) fn is_scroll_active(&self, list: &ListState) -> bool {
        self.returning.is_some()
            || list.is_scrollbar_dragging()
            || self
                .last_scroll_at
                .is_some_and(|at| at.elapsed() < SCROLL_QUIET_WINDOW)
    }

    pub(crate) fn note_scroll(&mut self) {
        self.last_scroll_at = Some(Instant::now());
        self.returning = None;
    }

    pub(super) fn sync_from_list(&mut self, list: &ListState) {
        let at_end = list.is_following_tail();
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
        splice(list, start..list.item_count(), 1, row_hint);
        match effect {
            Some(FollowEffect::EngageTail) => {
                self.returning = None;
                self.new_content = false;
                list.set_follow_mode(FollowMode::Tail);
            }
            Some(FollowEffect::MarkNewContent) => {
                self.new_content = true;
            }
            Some(FollowEffect::KeepRow(_)) | None => {}
        }
    }
}

impl Desk {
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
            s.reading.navigation.note_scroll();
            // Arm a quiet-window wake so any background work deferred during active scrolling
            // (cross-window reloads or disk draft backups) flushes once scrolling settles.
            s.reading.navigation.quiet_task = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(SCROLL_QUIET_WINDOW).await;
                let _ = this.update(cx, |s, cx| {
                    s.reading.navigation.quiet_task = None;
                    s.flush_deferred_after_scroll(cx);
                });
            }));
            let load_older = !s.transcript_list.is_following_tail()
                && s.transcript_list.logical_scroll_top().item_ix == 0
                && s.data.oldest_cursor.is_some()
                && !s.loading_older;
            if load_older {
                s.load_older_turns(crate::store::OLDER_PAGE_TURNS, cx);
            }
            s.job.is_some()
        });
        if !matches!(refresh, Ok(true)) {
            return;
        }
        let desk = desk.clone();
        window.on_next_frame(move |_, cx| {
            // The progress controls move between the footer and the pinned
            // bar in both directions, including when no more deltas arrive.
            if let Some(desk) = desk.upgrade() {
                desk.update(cx, |s, cx| {
                    s.reading.navigation.sync_from_list(&s.transcript_list);
                    s.notify_timeline(cx);
                });
            }
        });
    }

    pub(in crate::view) fn has_content_below(&self) -> bool {
        self.reading.navigation.new_content && remaining(&self.transcript_list) > px(1.)
    }

    pub(in crate::view) fn show_row(&mut self, row: usize) {
        self.reading.navigation.returning = None;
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

    pub(in crate::view) fn new_content_below(&self, window: &Window, cx: &Context<Self>) -> bool {
        if !self.reading.navigation.new_content {
            return false;
        }
        // The toolbar renders before the variable-height rows are measured.
        // Check once after layout in case a single delta crossed the viewport edge.
        let below = remaining(&self.transcript_list) > px(1.);
        let desk = cx.weak_entity();
        window.on_next_frame(move |_, cx| {
            let Some(desk) = desk.upgrade() else { return };
            let changed = {
                let state = desk.read(cx);
                state.reading.navigation.new_content
                    && (state.transcript_list.is_following_tail()
                        || (remaining(&state.transcript_list) > px(1.)) != below)
            };
            if changed {
                desk.update(cx, |s, cx| s.notify_header(cx));
            }
        });
        below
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
        if list.is_following_tail() {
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
        restore, splice, step,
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
        splice(&list, 61..61, 24, hint);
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
