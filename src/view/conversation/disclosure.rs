//! Critically damped spring disclosure animations with soft bottom edge feathering.
//!
//! Aligned with OpenCode's disclosure motion (`response = 200 ms`, damping ratio `zeta = 1.0`,
//! zero overshoot, `24 pt` moving-edge feather):
//! - Uses the exact closed-form critically damped harmonic solution, so trajectories are
//!   frame-rate independent (60 / 120 / 144 / 180 Hz) and preserve instantaneous velocity
//!   when reversed mid-flight.
//! - Retains active entries only while moving (`0 B` steady-state overhead, zero idle frames).
//! - Immediately settles under `reduce_motion()` or when the window is inactive/hidden.

use std::collections::HashMap;
use std::time::Instant;

use gpui_kit::{
    Div, IntoElement, ParentElement, Pixels, Styled, div, linear_color_stop, linear_gradient, px,
    rgb,
};

/// Critically damped spring response duration (200 ms, ease-out, zero bounce).
const RESPONSE_SECS: f32 = 0.20;
/// Natural angular frequency `omega = 2 * pi / response`.
const OMEGA: f32 = std::f32::consts::TAU / RESPONSE_SECS;
/// Position tolerance for snapping cleanly to rest.
const SETTLE_POS_EPS: f32 = 0.004;
/// Velocity tolerance (normalized units/s) for snapping cleanly to rest.
const SETTLE_VEL_EPS: f32 = 0.02;
/// Clamp single frame dt to prevent large visual jumps after a debugger/OS pause.
const MAX_DT_SECS: f32 = 0.05;
/// Moving bottom-edge feather depth in logical pixels (matches OpenCode `FOLD_FEATHER = 24 pt`).
pub(super) const FEATHER_PX: f32 = 24.0;
/// Cap animated disclosure travel so very tall replies fold briskly without sweeping thousands of px.
pub(super) const MAX_FOLD_TRAVEL_PX: f32 = 440.0;

/// Identifies one collapsible disclosure slot within a conversation turn.
#[derive(Clone, Debug, Hash, PartialEq, Eq)]
pub(crate) enum DisclosureKey {
    /// Inline recent-tools drawer under the agent header.
    InlineTools(String),
    Trace(String, &'static str),
    /// Long user question bubble (`preview <-> full`).
    Question(String),
    /// Long completed assistant answer (`folded summary <-> expanded body`).
    Answer(String),
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Direction {
    Opening,
    Shutting,
}

#[derive(Clone, Copy, Debug)]
struct SpringTrack {
    direction: Direction,
    /// Normalized openness in `[0.0, 1.0]`.
    progress: f32,
    /// Instantaneous velocity in normalized units/s (preserved across mid-flight reversals).
    velocity: f32,
    /// Collapsed height floor in pixels (`0` for drawers, ~28 px for folded summary / ~180 px for question preview).
    min_height: f32,
    /// Expanded travel ceiling in pixels (clamped to [`MAX_FOLD_TRAVEL_PX`]).
    max_height: f32,
    /// Turn row index to remeasure while this disclosure animates.
    turn_ix: usize,
    last_tick: Instant,
}

/// Active disclosure geometry sampled for the current render frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct DisclosureFrame {
    pub(super) current_height: f32,
    pub(super) shutting: bool,
    pub(super) feather_alpha: f32,
}

/// Evaluates the exact closed-form critically damped spring (`zeta = 1`) over `dt` seconds.
/// Returns `(next_pos, next_vel, settled)`.
pub(crate) fn step_critically_damped(pos: f32, vel: f32, target: f32, dt: f32) -> (f32, f32, bool) {
    let dt = dt.clamp(0.0, MAX_DT_SECS);
    if dt <= 0.0 {
        let settled = (pos - target).abs() <= SETTLE_POS_EPS && vel.abs() <= SETTLE_VEL_EPS;
        return if settled {
            (target, 0.0, true)
        } else {
            (pos, vel, false)
        };
    }
    let x0 = pos - target;
    let decay = (-OMEGA * dt).exp();
    let c2 = vel + OMEGA * x0;
    let next_pos = (target + decay * (x0 + c2 * dt)).clamp(0.0, 1.0);
    let next_vel = decay * (vel - OMEGA * c2 * dt);
    if (next_pos - target).abs() <= SETTLE_POS_EPS && next_vel.abs() <= SETTLE_VEL_EPS {
        (target, 0.0, true)
    } else {
        (next_pos, next_vel, false)
    }
}

/// Tracks only actively animating timeline disclosures (`0` entries at rest).
#[derive(Default)]
pub(crate) struct Disclosures {
    active: HashMap<DisclosureKey, SpringTrack>,
}

/// Summary of one animation tick: which turn indices need remeasurement and whether more frames
/// are needed.
pub(crate) struct TickResult {
    pub(crate) dirty_turns: Vec<usize>,
    pub(crate) still_active: bool,
}

impl Disclosures {
    pub(crate) fn is_empty(&self) -> bool {
        self.active.is_empty()
    }

    pub(crate) fn clear(&mut self) {
        self.active.clear();
    }

    /// Starts or smoothly redirects a disclosure spring. Preserves current position and velocity
    /// when toggled mid-flight.
    pub(crate) fn toggle(
        &mut self,
        key: DisclosureKey,
        opening: bool,
        min_height: f32,
        max_height: f32,
        turn_ix: usize,
        now: Instant,
    ) {
        let min_h = min_height.max(0.0);
        let max_h = max_height.max(min_h + 16.0).min(min_h + MAX_FOLD_TRAVEL_PX);
        let direction = if opening {
            Direction::Opening
        } else {
            Direction::Shutting
        };
        if let Some(existing) = self.active.get_mut(&key) {
            existing.direction = direction;
            existing.min_height = min_h;
            existing.max_height = max_h;
            existing.turn_ix = turn_ix;
            existing.last_tick = now;
            return;
        }
        let start = if opening { 0.0 } else { 1.0 };
        self.active.insert(
            key,
            SpringTrack {
                direction,
                progress: start,
                velocity: 0.0,
                min_height: min_h,
                max_height: max_h,
                turn_ix,
                last_tick: now,
            },
        );
    }

    /// Immediately clears all active springs (used under `reduce_motion()` or inactive windows)
    /// and returns the turn indices that should be remeasured one final time.
    pub(crate) fn settle_all(&mut self) -> Vec<usize> {
        let mut turns: Vec<usize> = self.active.drain().map(|(_, t)| t.turn_ix).collect();
        turns.sort_unstable();
        turns.dedup();
        turns
    }

    /// Advances all active springs to `now`, pruning any that settled at rest.
    pub(crate) fn tick(&mut self, now: Instant) -> TickResult {
        let mut dirty_turns = Vec::with_capacity(self.active.len());
        self.active.retain(|_, track| {
            let dt = now.saturating_duration_since(track.last_tick).as_secs_f32();
            track.last_tick = now;
            let target = match track.direction {
                Direction::Opening => 1.0,
                Direction::Shutting => 0.0,
            };
            let (pos, vel, settled) =
                step_critically_damped(track.progress, track.velocity, target, dt);
            track.progress = pos;
            track.velocity = vel;
            dirty_turns.push(track.turn_ix);
            !settled
        });
        dirty_turns.sort_unstable();
        dirty_turns.dedup();
        TickResult {
            dirty_turns,
            still_active: !self.active.is_empty(),
        }
    }

    /// Returns active animation geometry for `key`, or `None` when settled at rest.
    pub(super) fn frame(&self, key: &DisclosureKey) -> Option<DisclosureFrame> {
        let track = self.active.get(key)?;
        let current_height =
            track.min_height + (track.max_height - track.min_height) * track.progress;
        // Fade the 24 pt feather out smoothly near both endpoints so resting states are crisp.
        let edge_proximity = (track.progress * (1.0 - track.progress) * 4.0).clamp(0.0, 1.0);
        Some(DisclosureFrame {
            current_height,
            shutting: track.direction == Direction::Shutting,
            feather_alpha: edge_proximity.sqrt(),
        })
    }

    /// Returns true while `key` is actively animating shut (so callers keep content mounted inside
    /// the shrinking clip wrapper until settled).
    pub(super) fn is_shutting(&self, key: &DisclosureKey) -> bool {
        self.active
            .get(key)
            .is_some_and(|track| track.direction == Direction::Shutting)
    }
}

/// Wraps a disclosing element in a clipped container with a moving 24 pt bottom feather gradient
/// while the spring is in flight; passes through unclipped once settled.
pub(super) fn animated_clip(
    child: impl IntoElement,
    frame: Option<DisclosureFrame>,
    fade_bg: u32,
) -> Div {
    let Some(frame) = frame else {
        return div().w_full().min_w_0().child(child);
    };
    let h: Pixels = px(frame.current_height.max(1.0));
    let mut wrapper = div()
        .w_full()
        .min_w_0()
        .relative()
        .overflow_hidden()
        .max_h(h)
        .child(child);
    if frame.feather_alpha > 0.02 && frame.current_height > 8.0 {
        let feather_h = px(FEATHER_PX.min(frame.current_height * 0.5));
        wrapper = wrapper.child(
            div()
                .absolute()
                .left_0()
                .right_0()
                .bottom_0()
                .h(feather_h)
                .bg(linear_gradient(
                    180.,
                    linear_color_stop(rgb(fade_bg), 0.0).opacity(0.0),
                    linear_color_stop(rgb(fade_bg), 1.0).opacity(frame.feather_alpha),
                )),
        );
    }
    wrapper
}

#[cfg(test)]
mod tests {
    use super::{DisclosureKey, Disclosures, step_critically_damped};
    use std::time::{Duration, Instant};

    #[test]
    fn critically_damped_spring_reaches_target_monotonically_without_overshoot() {
        let (mut pos, mut vel) = (0.0f32, 0.0f32);
        let dt = 1.0 / 120.0;
        let mut steps = 0;
        loop {
            let (next_pos, next_vel, settled) = step_critically_damped(pos, vel, 1.0, dt);
            assert!(next_pos >= pos, "must never move backwards while opening");
            assert!(
                next_pos <= 1.0,
                "critically damped spring must not overshoot"
            );
            pos = next_pos;
            vel = next_vel;
            steps += 1;
            if settled {
                break;
            }
            assert!(steps < 200, "spring should settle well within 1.5s");
        }
        assert_eq!(pos, 1.0);
        assert_eq!(vel, 0.0);
        // Should settle smoothly near ~200-350 ms (24-45 frames at 120 Hz).
        assert!((18..=55).contains(&steps), "settled in {steps} frames");
    }

    #[test]
    fn mid_flight_reversal_preserves_position_and_settles_shut() {
        let mut disclosures = Disclosures::default();
        let key = DisclosureKey::InlineTools("req-1".into());
        let t0 = Instant::now();
        disclosures.toggle(key.clone(), true, 0.0, 120.0, 0, t0);

        let t1 = t0 + Duration::from_millis(45);
        let r1 = disclosures.tick(t1);
        assert!(r1.still_active);
        let mid = disclosures.frame(&key).unwrap();
        assert!(mid.current_height > 10.0 && mid.current_height < 115.0);
        assert!(!mid.shutting);

        // Reverse direction mid-flight: position must stay continuous (no jump to 120 px).
        disclosures.toggle(key.clone(), false, 0.0, 120.0, 0, t1);
        let after_flip = disclosures.frame(&key).unwrap();
        assert!((after_flip.current_height - mid.current_height).abs() < 0.01);
        assert!(after_flip.shutting);

        // Step to completion: track removes itself cleanly once shut.
        let mut t = t1;
        for _ in 0..80 {
            t += Duration::from_millis(8);
            if !disclosures.tick(t).still_active {
                break;
            }
        }
        assert!(disclosures.is_empty());
    }

    #[test]
    fn settle_all_clears_active_entries_and_dedups_turn_indices() {
        let mut disclosures = Disclosures::default();
        let now = Instant::now();
        disclosures.toggle(
            DisclosureKey::InlineTools("a".into()),
            true,
            0.0,
            100.0,
            2,
            now,
        );
        disclosures.toggle(DisclosureKey::Answer("a".into()), true, 28.0, 320.0, 2, now);
        disclosures.toggle(
            DisclosureKey::Question("b".into()),
            false,
            160.0,
            360.0,
            0,
            now,
        );
        assert_eq!(disclosures.settle_all(), vec![0, 2]);
        assert!(disclosures.is_empty());
    }
}
