//! Causal Adaptive Drip state machine for smoothing streaming assistant replies.
//!
//! Smooths bursty 32–200 ms upstream CLI delta batches into a steady per-frame byte flow:
//! - strictly causal (`cursor <= arrived`)
//! - strictly monotonic (`shown >= prev_shown`)
//! - Markdown-safe via [`super::snap`] (withholding unclosed block prefixes, partial table rows,
//!   and short unclosed inline markers up to `HOLD_MAX_SECS`)
//! - drains remaining buffered bytes linearly over `DRAIN_SECS` (90 ms) when a turn ends.

use std::time::Duration;

use super::snap::{FenceScan, initial_stream_seed, snap_stream_slice};

/// How long remaining buffered bytes drain once a turn ends: 90 ms, linearly.
const DRAIN_SECS: f64 = 0.09;
/// Main-thread freeze threshold above which buffered bytes transition into smooth draining.
const STALL_SNAP_SECS: f64 = 0.25;
/// Quiet pause after which held partial Markdown constructs (tables, inline markers) release.
const HOLD_MAX_SECS: f64 = 0.18;
/// Per-step integration clamp during streaming (below `HOLD_MAX_SECS` and `STALL_SNAP_SECS`).
const MAX_STREAM_DT: f64 = 0.14;
/// Upper bound on boundary-aligned streaming wakes.
const MAX_BOUNDARY_WAIT: f64 = 0.12;
/// Small safety margin so scheduled wakes land on or after the target threshold.
const WAKE_MARGIN: f64 = 0.0005;
/// Target high-refresh step interval (120 Hz).
const STEP_DT: f64 = 1.0 / 120.0;

/// Explicit lifecycle phase for one streaming assistant reply.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) enum DripPhase {
    #[default]
    Idle,
    Streaming,
    /// Cursor reached arrived bytes, but trailing Markdown syntax (incomplete table row or
    /// unclosed inline marker) is held until more bytes arrive or `release_at` elapses.
    Holding {
        release_at: f64,
    },
    /// Turn ended (or hitched past `STALL_SNAP_SECS`) with buffered bytes; drains over `DRAIN_SECS`.
    Draining {
        started_at: f64,
        from: usize,
    },
    Done,
}

/// Output of one [`Drip::step`] transition.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct DripStep {
    /// Total byte prefix of the arrived text safe to display now.
    pub(crate) shown: usize,
    /// Whether `shown` advanced on this step.
    pub(crate) changed: bool,
    /// Earliest delay to wake again for the next revealable boundary, or `None` when settled.
    pub(crate) next_wake: Option<Duration>,
}

/// Continuous leaky-bucket Adaptive Drip state for the active streaming reply.
#[derive(Clone, Debug, Default)]
pub(crate) struct Drip {
    scan: FenceScan,
    phase: DripPhase,
    cursor: f64,
    rate: f64,
    arr_rate: f64,
    last_len: usize,
    last_arrival: f64,
    ema_batch_dt: f64,
    last_tick: f64,
    shown: usize,
}

impl Drip {
    pub(crate) fn reset(&mut self) {
        *self = Self::default();
    }

    /// Immediately reveals all bytes up to `len` and clears any pending pacing state.
    pub(crate) fn flush_to(&mut self, len: usize, now: f64, live: bool) -> DripStep {
        self.scan = FenceScan::default();
        let changed = self.shown != len;
        self.snap_to_end(len, now);
        self.phase = if len == 0 && live {
            DripPhase::Idle
        } else if live {
            DripPhase::Streaming
        } else {
            DripPhase::Done
        };
        DripStep {
            shown: self.shown,
            changed,
            next_wake: None,
        }
    }

    /// Advances the state machine at monotonic timestamp `now` (seconds since turn start).
    pub(crate) fn step(&mut self, text: &str, live: bool, instant: bool, now: f64) -> DripStep {
        let len = text.len();
        if len == 0 {
            let changed = self.shown != 0;
            self.reset();
            if !live {
                self.phase = DripPhase::Done;
            }
            return DripStep {
                shown: 0,
                changed,
                next_wake: None,
            };
        }

        if instant || len < self.last_len {
            return self.flush_to(len, now, live);
        }

        // First non-empty arrival of a live turn: seed the opening word immediately so
        // frame 0 renders text instead of an empty container.
        if matches!(self.phase, DripPhase::Idle) {
            if !live {
                return self.flush_to(len, now, false);
            }
            let seed = initial_stream_seed(text);
            let init_rate = ((len as f64) / 0.08).clamp(90.0, 420.0);
            self.cursor = seed as f64;
            self.rate = init_rate;
            self.arr_rate = init_rate;
            self.last_len = len;
            self.last_arrival = now;
            self.ema_batch_dt = 0.065;
            self.last_tick = now;
            self.shown = seed;
            self.phase = if seed < len && seed == snap_stream_slice(text, len, false) {
                DripPhase::Holding {
                    release_at: now + HOLD_MAX_SECS,
                }
            } else {
                DripPhase::Streaming
            };
            let next_wake = self.compute_next_wake(text, seed, false, now);
            return DripStep {
                shown: self.shown,
                changed: self.shown > 0,
                next_wake,
            };
        }

        let was_behind = (matches!(self.phase, DripPhase::Streaming)
            && self.cursor < self.last_len as f64)
            || (matches!(self.phase, DripPhase::Draining { .. }) && self.shown < self.last_len);
        let stalled = was_behind && (now - self.last_tick) > STALL_SNAP_SECS;

        if len > self.last_len {
            let added = (len - self.last_len) as f64;
            let gap = (now - self.last_arrival).clamp(0.016, 0.35);
            let inst_rate = (added / gap).clamp(24.0, 2400.0);
            let weight = 1.0 - (-gap / 0.28).exp();
            self.arr_rate += (inst_rate - self.arr_rate) * weight;
            self.ema_batch_dt = self.ema_batch_dt * 0.65 + gap * 0.35;
            self.last_arrival = now;
            self.last_len = len;
        }

        self.phase = if stalled && self.shown < len {
            DripPhase::Draining {
                started_at: now,
                from: self.shown,
            }
        } else {
            match (self.phase, live) {
                (DripPhase::Draining { started_at, from }, _) if self.shown < len => {
                    DripPhase::Draining { started_at, from }
                }
                (_, true) => DripPhase::Streaming,
                (DripPhase::Streaming | DripPhase::Holding { .. }, false) if self.shown < len => {
                    DripPhase::Draining {
                        started_at: now,
                        from: self.shown,
                    }
                }
                _ => DripPhase::Done,
            }
        };

        let dt = if was_behind {
            (now - self.last_tick).clamp(0.0, MAX_STREAM_DT)
        } else {
            STEP_DT
        };
        self.last_tick = now;

        let target = match self.phase {
            DripPhase::Streaming | DripPhase::Holding { .. } => {
                if self.cursor < len as f64 {
                    let (arr_rate, rate, cursor) = self.advance_streaming(len, now, dt);
                    self.arr_rate = arr_rate;
                    self.rate = rate;
                    self.cursor = cursor;
                }
                self.cursor.floor() as usize
            }
            DripPhase::Draining { started_at, from } => {
                if now >= started_at + DRAIN_SECS {
                    self.cursor = len as f64;
                    len
                } else {
                    let progress = ((now - started_at) / DRAIN_SECS).clamp(0.0, 1.0);
                    let next = from as f64 + (len.saturating_sub(from) as f64) * progress;
                    self.cursor = next.max(self.cursor).min(len as f64);
                    self.cursor.floor() as usize
                }
            }
            DripPhase::Idle | DripPhase::Done => {
                self.cursor = len as f64;
                len
            }
        };

        let quiet_release = target >= len && now - self.last_arrival >= HOLD_MAX_SECS;
        let draining = matches!(self.phase, DripPhase::Draining { .. });
        let snapped = if target >= len && (draining || matches!(self.phase, DripPhase::Done)) {
            self.phase = if live {
                DripPhase::Streaming
            } else {
                DripPhase::Done
            };
            len
        } else {
            self.scan
                .snap(text, target, quiet_release || draining)
                .max(self.shown.min(len))
        };

        if matches!(self.phase, DripPhase::Streaming)
            && target >= len
            && !quiet_release
            && snapped < self.scan.snap(text, len, true)
        {
            self.phase = DripPhase::Holding {
                release_at: self.last_arrival + HOLD_MAX_SECS,
            };
        }

        let changed = snapped != self.shown;
        self.shown = snapped;
        if self.shown >= len {
            self.phase = if live {
                DripPhase::Streaming
            } else {
                DripPhase::Done
            };
        }

        let next_wake = self.compute_next_wake(text, target, quiet_release, now);
        DripStep {
            shown: self.shown,
            changed,
            next_wake,
        }
    }

    fn compute_next_wake(
        &self,
        text: &str,
        target: usize,
        quiet_release: bool,
        now: f64,
    ) -> Option<Duration> {
        let len = text.len();
        let secs = match self.phase {
            DripPhase::Streaming if self.cursor < len as f64 => {
                let next_k = self
                    .scan
                    .next_reveal_offset(text, target, self.shown, quiet_release);
                Some(self.wake_dt_to_boundary(len, now, next_k))
            }
            DripPhase::Holding { release_at } => Some((release_at - now + WAKE_MARGIN).max(0.001)),
            DripPhase::Draining { started_at, from } if self.shown < len => {
                let rem = (started_at + DRAIN_SECS - now).max(0.0);
                let next_k = self.scan.next_reveal_offset(text, target, self.shown, true);
                let dt_to_next = if next_k >= len || len <= from {
                    rem + WAKE_MARGIN
                } else {
                    let frac = (next_k.saturating_sub(from) as f64) / ((len - from) as f64);
                    (started_at + frac * DRAIN_SECS - now).max(0.0) + WAKE_MARGIN
                };
                Some(dt_to_next.max(STEP_DT).min(rem + WAKE_MARGIN))
            }
            _ => None,
        }?;
        Some(Duration::from_secs_f64(secs.max(0.0)))
    }

    /// Evaluates one leaky-bucket advance of `dt` seconds at timestamp `at`.
    fn advance_streaming(&self, len: usize, at: f64, dt: f64) -> (f64, f64, f64) {
        let quiet_threshold = self.ema_batch_dt * 1.25;
        let dt_post = ((at - self.last_arrival) - quiet_threshold).clamp(0.0, dt.max(0.0));
        let arr_rate = if dt_post > 0.0 {
            (self.arr_rate * (-dt_post / 0.45).exp()).max(24.0)
        } else {
            self.arr_rate
        };
        let backlog = len as f64 - self.cursor;
        let tau = (self.ema_batch_dt * 1.45).clamp(0.075, 0.260);
        let c_des = arr_rate * (self.ema_batch_dt * 0.65).clamp(0.025, 0.140);
        let v_target = if backlog >= c_des {
            arr_rate + (backlog - c_des) / tau
        } else {
            (arr_rate * (backlog / c_des.max(8.0)))
                .max(backlog / tau)
                .max(18.0)
        };
        let smooth_tau = if v_target > self.rate { 0.065 } else { 0.140 };
        let alpha = if dt > 0.0 {
            1.0 - (-dt / smooth_tau).exp()
        } else {
            0.0
        };
        let rate = self.rate + (v_target - self.rate) * alpha;
        let cursor = if dt > 0.0 {
            (self.cursor + rate * dt).min(len as f64)
        } else {
            self.cursor
        };
        (arr_rate, rate, cursor)
    }

    /// 10-step monotonic bisection (~120 µs resolution) for the earliest wake delay
    /// at which `cursor` crosses `next_k`.
    fn wake_dt_to_boundary(&self, len: usize, now: f64, next_k: usize) -> f64 {
        let max_wait = MAX_BOUNDARY_WAIT.max(STEP_DT);
        let goal = next_k.min(len) as f64;
        let reaches = |dt: f64| self.advance_streaming(len, now + dt, dt).2 >= goal;
        let min_probe = (STEP_DT - WAKE_MARGIN).max(0.0);
        if reaches(min_probe) {
            return STEP_DT;
        }
        let max_probe = (max_wait - WAKE_MARGIN).max(min_probe);
        if !reaches(max_probe) {
            return max_wait;
        }
        let (mut lo, mut hi) = (min_probe, max_probe);
        for _ in 0..10 {
            let mid = 0.5 * (lo + hi);
            if reaches(mid) {
                hi = mid;
            } else {
                lo = mid;
            }
        }
        (hi + WAKE_MARGIN).clamp(STEP_DT, max_wait)
    }

    fn snap_to_end(&mut self, len: usize, now: f64) {
        self.cursor = len as f64;
        self.shown = len;
        self.last_len = len;
        self.last_arrival = now;
        self.last_tick = now;
    }
}

#[cfg(test)]
mod tests {
    use super::{DRAIN_SECS, Drip, HOLD_MAX_SECS};

    #[test]
    fn long_chinese_first_batch_has_a_valid_seed() {
        let text = "中".repeat(22);
        let first = super::Drip::default().step(&text, true, false, 0.0);
        assert!(first.shown > 0 && text.is_char_boundary(first.shown));
    }

    #[test]
    fn paces_bursty_batches_monotonically_and_drains_on_end() {
        let mut drip = Drip::default();
        let mut text = String::new();
        let mut now = 0.0;
        let mut prev_shown = 0usize;

        for batch in [
            "Hello world this is a bursty streaming response ",
            "arriving every hundred milliseconds with 中文测试 ",
            "and some **formatted** output.",
        ] {
            text.push_str(batch);
            let first = drip.step(&text, true, false, now);
            assert!(first.shown >= prev_shown && first.shown <= text.len());
            prev_shown = first.shown;
            // Advance frames over the 100 ms gap between upstream batches.
            let target_t = now + 0.10;
            while now < target_t {
                now += 1.0 / 60.0;
                let s = drip.step(&text, true, false, now);
                assert!(s.shown >= prev_shown && s.shown <= text.len());
                assert!(text.is_char_boundary(s.shown));
                prev_shown = s.shown;
            }
        }

        // Turn finishes: remaining buffer must drain completely within DRAIN_SECS.
        let end_start = now;
        let mut drained = drip.step(&text, false, false, now);
        while drained.shown < text.len() {
            now += 1.0 / 120.0;
            drained = drip.step(&text, false, false, now);
            assert!(drained.shown >= prev_shown && drained.shown <= text.len());
            prev_shown = drained.shown;
            assert!(now - end_start <= DRAIN_SECS + 0.02);
        }
        assert_eq!(drained.shown, text.len());
        assert_eq!(drained.next_wake, None);
    }

    #[test]
    fn releases_held_partial_table_row_after_quiet_timeout() {
        let mut drip = Drip::default();
        let text = "引言\n| col1 | col2";
        let s0 = drip.step(text, true, false, 0.0);
        assert!(s0.shown <= "引言".len());

        // Step until cursor reaches end of arrived bytes; table row stays withheld.
        let mut t = 0.0;
        let mut last = s0;
        while t < HOLD_MAX_SECS - 0.02 {
            t += 1.0 / 60.0;
            last = drip.step(text, true, false, t);
            assert_eq!(last.shown, "引言".len());
        }
        assert!(last.next_wake.is_some());

        // Once HOLD_MAX_SECS elapses without more bytes, the held row releases.
        let released = drip.step(text, true, false, HOLD_MAX_SECS + 0.01);
        assert_eq!(released.shown, text.len());
    }

    #[test]
    fn instant_mode_bypasses_buffering_completely() {
        let mut drip = Drip::default();
        let text = "A very long chunk with **unclosed and | table";
        let s = drip.step(text, true, true, 0.0);
        assert_eq!(s.shown, text.len());
        assert_eq!(s.next_wake, None);
    }

    #[test]
    fn single_short_word_seeds_immediately() {
        let mut drip = Drip::default();
        let s = drip.step("abcdef", true, false, 0.0);
        assert_eq!(s.shown, 6);
        assert!(s.changed);
        assert_eq!(s.next_wake, None);
    }
}
