//! Navigation policy for the GPUI transcript. The list owns offsets and
//! tail following, including resuming after a wheel scroll back to the end.
use super::*;
use gpui_kit::base::motion::{Easing, Timing};
use std::time::Instant;

// A typical answer page contains about twelve 21 px code lines. Use the
// estimate only for unmeasured rows. GPUI substitutes actual sizes on layout.
const ROW_HINT: Pixels = px(250.);
const RETURN_TIME: Duration = Duration::from_millis(180);

#[derive(Default)]
pub(in crate::view) struct Navigation {
    returning: Option<Return>,
    pub(super) new_content: bool,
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

pub(super) fn restore(list: &ListState, count: usize) {
    let old = list.item_count();
    let preserve = old > 0 && count > 0 && !list.is_following_tail();
    let mut anchor = list.logical_scroll_top();
    list.reset_with_uniform_height(count, ROW_HINT);
    if preserve {
        anchor.item_ix = anchor.item_ix.min(count - 1);
        list.scroll_to(anchor);
    } else {
        list.set_follow_mode(FollowMode::Tail);
    }
}

pub(super) fn splice(list: &ListState, old: std::ops::Range<usize>, added: usize) {
    // As in GPUI Kit's MessageScroller, offscreen appends otherwise have
    // zero height. Avoid re-indexing on ordinary, visible tail updates.
    let hint = added > old.len()
        && (!list.is_following_tail()
            || ROW_HINT * added as f32 > list.viewport_bounds().size.height);
    list.splice(old, added);
    if hint {
        list.clone().with_uniform_item_height(ROW_HINT);
    }
}

impl Navigation {
    pub(super) fn start_reply(&mut self, list: &ListState, start: usize, queued: bool) {
        // A direct send navigates to the new question. Automatic execution
        // must leave a reader who is looking at earlier messages alone.
        let follow = !queued || list.item_count() == 0 || list.is_following_tail();
        splice(list, start..list.item_count(), 1);
        if follow {
            *self = Self::default();
            list.set_follow_mode(FollowMode::Tail);
        } else {
            self.new_content = true;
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

    pub(super) fn manual_scroll(desk: &WeakEntity<Self>, window: &mut Window, cx: &mut App) {
        // ListState is borrowed by its wheel callback, so inspect it only
        // after layout has had a chance to re-engage tail following.
        let refresh = desk.update(cx, |s, _| {
            s.reading.navigation.returning = None;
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
                cx.notify(desk.entity_id());
            }
        });
    }

    pub(in crate::view) fn show_row(&mut self, row: usize) {
        self.reading.navigation.returning = None;
        self.transcript_list.scroll_to(ListOffset {
            item_ix: row,
            offset_in_item: px(0.),
        });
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
        } else {
            list.set_follow_mode(FollowMode::Tail);
            self.reading.navigation = Navigation::default();
        }
        cx.notify();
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
            let state = desk.read(cx);
            if state.reading.navigation.new_content
                && (state.transcript_list.is_following_tail()
                    || (remaining(&state.transcript_list) > px(1.)) != below)
            {
                cx.notify(desk.entity_id());
            }
        });
        below
    }

    pub(in crate::view) fn update_navigation(&mut self, window: &Window, cx: &App) {
        let list = &self.transcript_list;
        let visible = self.transcript_visible() && self.find.is_none();
        let nav = &mut self.reading.navigation;
        if list.is_following_tail() {
            *nav = Navigation::default();
            return;
        }
        let Some(motion) = nav.returning.as_mut() else {
            return;
        };
        if !visible || list.is_scrollbar_dragging() {
            nav.returning = None;
            return;
        }
        let distance = remaining(list);
        let (progress, fraction) = step(motion.progress, motion.start.elapsed());
        if fraction >= 1.
            || distance <= px(1.)
            || cx.reduce_motion()
            || !window.is_visible()
            || !window.is_window_active()
        {
            list.set_follow_mode(FollowMode::Tail);
            *nav = Navigation::default();
        } else {
            list.scroll_by(distance * fraction);
            motion.progress = progress;
            window.request_animation_frame();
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
        let list = ListState::new(0, ListAlignment::Top, px(300.));
        let mut nav = Navigation::default();
        restore(&list, 60);
        let position = ListOffset {
            item_ix: 9,
            offset_in_item: px(73.),
        };
        list.scroll_to(position);
        nav.start_reply(&list, 60, true);
        splice(&list, 61..61, 24);
        assert_eq!(list.logical_scroll_top(), position);
        assert!(!list.is_following_tail());
        assert!(nav.new_content);
        restore(&list, 88);
        assert_eq!(list.logical_scroll_top(), position);
        assert!(!list.is_following_tail());
        nav.start_reply(&list, 88, false);
        assert!(list.is_following_tail());
        assert!(!nav.new_content);
    }

    #[test]
    fn explicit_pause_and_auto_follow_survive_queue_handoff() {
        let list = ListState::new(0, ListAlignment::Top, px(300.));
        let mut nav = Navigation::default();
        nav.start_reply(&list, 0, true);
        nav.start_reply(&list, 1, true);
        assert!(list.is_following_tail());
        list.set_follow_mode(FollowMode::Normal);
        nav.start_reply(&list, 2, true);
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
}
