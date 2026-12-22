//! Interpolate discrete wheel notches before GPUI routes them to the deepest
//! scrollable element. Pixel deltas already have device/OS momentum.
use super::*;
use gpui_kit::InputEvent as _;
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    time::Instant,
};

const SETTLE: f32 = 0.105;

struct Glide {
    event: ScrollEvent,
    axis: Axis,
    remaining: f32,
    elapsed: f32,
    last: Instant,
}

impl Glide {
    // Match GPUI's drag threshold. Tiny drift must not discard a wheel notch.
    fn near(&self, position: Point<Pixels>) -> bool {
        (position - self.event.position).magnitude() <= 2.
    }

    fn advance(&mut self, now: Instant) -> (ScrollEvent, bool) {
        let dt = now.saturating_duration_since(self.last).as_secs_f32();
        self.last = now;
        let left = (SETTLE - self.elapsed).max(0.);
        self.elapsed += dt;
        let done = dt >= left;
        // Integrate the easing curve between actual presentation times. Preserve
        // the requested distance even after a dropped frame.
        let step = if done {
            self.remaining
        } else {
            self.remaining * (1. - (1. - dt / left).powi(2))
        };
        self.remaining -= step;
        let mut event = self.event.clone();
        event.delta = ScrollDelta::Lines(match self.axis {
            Axis::Vertical => point(0., step),
            Axis::Horizontal => point(step, 0.),
        });
        (event, done)
    }
}

#[derive(Default)]
struct Wheel {
    glide: RefCell<Option<Glide>>,
    queued: Cell<bool>,
    replaying: Cell<bool>,
}

fn enabled(cx: &App) -> bool {
    !cx.reduce_motion()
        && !cx
            .try_global::<Preferences>()
            .is_some_and(|p| p.direct_wheel)
}

impl Wheel {
    fn push(&self, event: &ScrollEvent, axis: Axis, lines: f32, now: Instant) {
        let mut slot = self.glide.borrow_mut();
        let mut remaining = lines;
        let mut last = now;
        if let Some(prev) = slot.as_ref()
            && prev.axis == axis
            && prev.event.modifiers == event.modifiers
            && prev.remaining.signum() == lines.signum()
            && prev.near(event.position)
        {
            remaining += prev.remaining;
            last = prev.last;
        }
        *slot = Some(Glide {
            event: event.clone(),
            axis,
            remaining,
            elapsed: 0.,
            last,
        });
    }

    fn schedule(self: &Rc<Self>, w: &Window) {
        if self.queued.replace(true) {
            return;
        }
        let this = self.clone();
        w.on_next_frame(move |w, cx| {
            this.queued.set(false);
            let Some(mut glide) = this.glide.take() else {
                return;
            };
            if !w.is_window_active()
                || !w.is_visible()
                || !enabled(cx)
                || !glide.near(w.mouse_position())
            {
                return;
            }
            let (mut event, done) = glide.advance(Instant::now());
            // GPUI updates the window pointer position from every scroll event.
            event.position = w.mouse_position();
            if !done {
                this.glide.replace(Some(glide));
            }
            this.replaying.set(true);
            w.dispatch_event(event.to_platform_input(), cx);
            this.replaying.set(false);
            if this.glide.borrow().is_some() {
                this.schedule(w);
            }
        });
    }
}

fn notch(event: &ScrollEvent) -> Option<(Axis, f32)> {
    let ScrollDelta::Lines(delta) = event.delta else {
        return None;
    };
    if event.source != ScrollSource::Pointer || !delta.x.is_finite() || !delta.y.is_finite() {
        return None;
    }
    // On Windows Shift+wheel arrives already mapped to horizontal lines.
    let mut modifiers = event.modifiers;
    if delta.y == 0. && delta.x != 0. {
        modifiers.shift = false;
        return (modifiers == Modifiers::default()).then_some((Axis::Horizontal, delta.x));
    }
    (delta.x == 0. && delta.y != 0. && modifiers == Modifiers::default())
        .then_some((Axis::Vertical, delta.y))
}

pub(super) fn listener(w: &mut Window, cx: &mut App) -> impl IntoElement + use<> {
    let state = w
        .use_keyed_state("window-wheel", cx, |_, _| Rc::new(Wheel::default()))
        .read(cx)
        .clone();
    canvas(
        |_, _, _| (),
        move |_, _, w, _| {
            let clicks = state.clone();
            w.on_mouse_event(move |_: &MouseDownEvent, phase, _, _| {
                if phase == DispatchPhase::Capture {
                    clicks.glide.take();
                }
            });
            w.on_mouse_event(move |e: &ScrollEvent, phase, w, cx| {
                if phase != DispatchPhase::Capture || state.replaying.get() {
                    return;
                }
                if let Some((axis, lines)) = notch(e)
                    && enabled(cx)
                    && w.is_window_active()
                    && w.is_visible()
                {
                    state.push(e, axis, lines, Instant::now());
                    state.schedule(w);
                    cx.stop_propagation();
                } else {
                    state.glide.take();
                }
            });
        },
    )
    .absolute()
    .size_0()
}

#[cfg(test)]
mod tests {
    use super::{Axis, Duration, Instant, ScrollDelta, ScrollEvent, Wheel, notch, point, px};

    #[test]
    fn horizontal_wheel_keeps_its_axis_and_leaves_precision_input_alone() {
        let now = Instant::now();
        let wheel = Wheel::default();
        let mut event = ScrollEvent {
            delta: ScrollDelta::Lines(point(-3., 0.)),
            ..Default::default()
        };
        event.modifiers.shift = true;
        let (axis, lines) = notch(&event).unwrap();
        wheel.push(&event, axis, lines, now);
        let mut glide = wheel.glide.take().unwrap();
        let (out, _) = glide.advance(now + Duration::from_millis(150));
        assert_eq!(out.delta.pixel_delta(px(20.)), point(px(-60.), px(0.)));
        event.modifiers.control = true;
        assert!(notch(&event).is_none());
        event.modifiers = Default::default();
        event.delta = ScrollDelta::Pixels(point(px(0.3), px(1.5)));
        assert!(notch(&event).is_none());
    }

    #[test]
    fn wheel_distance_is_independent_of_refresh_and_frame_loss() {
        for hz in [30, 60, 90, 120, 144, 165, 240] {
            let start = Instant::now();
            let wheel = Wheel::default();
            wheel.push(&ScrollEvent::default(), Axis::Vertical, 3., start);
            let mut glide = wheel.glide.take().unwrap();
            let mut sum = 0.;
            let mut samples = 0;
            for i in 1..=hz {
                let (e, done) =
                    glide.advance(start + Duration::from_secs_f32(i as f32 / hz as f32));
                let ScrollDelta::Lines(d) = e.delta else {
                    panic!()
                };
                assert!(d.y > 0.);
                sum += d.y;
                samples += 1;
                if done {
                    break;
                }
            }
            assert!((sum - 3.).abs() < 0.0001);
            assert!(samples >= hz / 10);
        }
    }

    #[test]
    fn small_pointer_jitter_keeps_momentum_but_moving_away_cancels_it() {
        let now = Instant::now();
        let wheel = Wheel::default();
        let mut event = ScrollEvent::default();
        wheel.push(&event, Axis::Vertical, 3., now);
        event.position.x += px(1.);
        wheel.push(&event, Axis::Vertical, 3., now);
        let glide = wheel.glide.take().unwrap();
        assert_eq!(glide.remaining, 6.);
        assert!(glide.near(event.position));
        event.position.x += px(3.);
        assert!(!glide.near(event.position));
        wheel.glide.replace(Some(glide));
        wheel.push(&event, Axis::Vertical, 3., now);
        assert_eq!(wheel.glide.take().unwrap().remaining, 3.);
    }

    #[test]
    fn notches_accumulate_and_reverse_without_residual_momentum() {
        let now = Instant::now();
        let wheel = Wheel::default();
        for _ in 0..2 {
            wheel.push(&ScrollEvent::default(), Axis::Vertical, 3., now);
        }
        assert_eq!(wheel.glide.borrow().as_ref().unwrap().remaining, 6.);
        wheel.push(&ScrollEvent::default(), Axis::Vertical, -3., now);
        let mut glide = wheel.glide.take().unwrap();
        let (event, done) = glide.advance(now + Duration::from_millis(200));
        assert!(done);
        assert_eq!(event.delta.pixel_delta(px(20.)).y, px(-60.));
    }
}
