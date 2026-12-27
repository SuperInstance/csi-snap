//! Lattice level-crossing ("snap") detector with hysteresis and an
//! optional 1-tick confirmation.
//!
//! The signal is quantised to a lattice of levels `k * step`
//! (`k` an integer). The detector holds a *confirmed level* and emits
//! a [`Crossing`] only when the signal commits to a different level:
//!
//! * **Up:** `v >= (level + 1) * step + hysteresis`
//! * **Down:** `v <= level * step - hysteresis`
//!
//! The hysteresis band means a signal wobbling on a level boundary
//! does not chatter: after crossing up into level `k`, it must fall
//! below `k * step - hysteresis` to cross back down. Keep
//! `hysteresis < step / 2` so the up and down bands never overlap.
//!
//! With `confirm = true`, a candidate crossing must be seen on **two
//! consecutive ticks** before it is emitted. A single-tick spike —
//! the classic CSI outlier — produces a candidate that is gone next
//! tick and is silently discarded. The cost is exactly one tick of
//! latency on every real crossing. With `confirm = false`, crossings
//! emit on the tick they are first seen.
//!
//! A multi-level jump emits a single [`Crossing`] carrying both the
//! origin and destination levels; intermediate levels are not
//! replayed.

/// `floor(num / step)` without std float math: the `as` cast
/// truncates toward zero, so negative non-integer quotients are
/// adjusted down by one. Out-of-range quotients saturate via the
/// cast, which is acceptable for a level index.
fn floor_quotient(num: f32, step: f32) -> i32 {
    let q = num / step;
    let t = q as i32;
    if q < 0.0 && t as f32 != q {
        t - 1
    } else {
        t
    }
}

/// Direction of a lattice crossing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    /// Signal moved to a higher lattice level.
    Up,
    /// Signal moved to a lower lattice level.
    Down,
}

/// A confirmed lattice level crossing.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Crossing {
    /// Direction of travel.
    pub direction: Direction,
    /// Confirmed level before the crossing.
    pub from_level: i32,
    /// Confirmed level after the crossing.
    pub to_level: i32,
    /// The sample value that completed the crossing.
    pub value: f32,
}

/// Lattice level-crossing detector. Fixed-size state.
///
/// ```
/// use csi_snap::snap::{Direction, SnapDetector};
///
/// let mut det = SnapDetector::new(0.5, 0.1, false);
/// assert!(det.observe(10.0).is_none()); // baseline: level 20
/// assert!(det.observe(10.59).is_none()); // below 10.5 + 0.1 hysteresis
/// let c = det.observe(10.6).expect("crossing up");
/// assert_eq!(c.direction, Direction::Up);
/// assert_eq!((c.from_level, c.to_level), (20, 21));
/// assert!(det.observe(10.45).is_none()); // hysteresis: no chatter back
/// let c = det.observe(10.4).expect("crossing down");
/// assert_eq!(c.direction, Direction::Down);
/// ```
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SnapDetector {
    step: f32,
    hysteresis: f32,
    confirm: bool,
    level: Option<i32>,
    pending: Option<Direction>,
}

impl SnapDetector {
    /// Create a detector. `step` is the lattice spacing (a
    /// non-positive or `NaN` step is replaced by `1.0`). `hysteresis`
    /// is clamped into `[0, step / 2)`. `confirm` enables the 1-tick
    /// outlier guard.
    pub fn new(step: f32, hysteresis: f32, confirm: bool) -> Self {
        let step = if step > 0.0 { step } else { 1.0 };
        let hysteresis = if hysteresis < 0.0 {
            0.0
        } else if hysteresis >= step * 0.5 {
            step * 0.25
        } else {
            hysteresis
        };
        SnapDetector {
            step,
            hysteresis,
            confirm,
            level: None,
            pending: None,
        }
    }

    /// The current confirmed lattice level, once a baseline exists.
    pub fn level(&self) -> Option<i32> {
        self.level
    }

    /// Whether a candidate crossing is waiting for its confirm tick.
    pub fn has_pending(&self) -> bool {
        self.pending.is_some()
    }

    /// Set the baseline level from `v` without emitting a crossing.
    /// Used for the first sample of a stream.
    pub fn prime(&mut self, v: f32) {
        self.level = Some(floor_quotient(v, self.step));
        self.pending = None;
    }

    /// Feed one sample. Returns a [`Crossing`] on the tick a crossing
    /// is confirmed, otherwise `None`. The first sample only sets the
    /// baseline level. `NaN` samples never cross and clear any
    /// pending candidate.
    pub fn observe(&mut self, v: f32) -> Option<Crossing> {
        let level = match self.level {
            None => {
                self.prime(v);
                return None;
            }
            Some(l) => l,
        };
        if v.is_nan() {
            self.pending = None;
            return None;
        }
        let up_threshold = (level + 1) as f32 * self.step + self.hysteresis;
        let down_threshold = level as f32 * self.step - self.hysteresis;
        let candidate: Option<(Direction, i32)> = if v >= up_threshold {
            let target = floor_quotient(v - self.hysteresis, self.step);
            if target > level {
                Some((Direction::Up, target))
            } else {
                None
            }
        } else if v <= down_threshold {
            let target = floor_quotient(v, self.step);
            if target < level {
                Some((Direction::Down, target))
            } else {
                None
            }
        } else {
            None
        };
        match candidate {
            None => {
                self.pending = None;
                None
            }
            Some((dir, target)) => {
                if self.confirm && self.pending != Some(dir) {
                    // First sighting: hold for one tick as an
                    // outlier guard.
                    self.pending = Some(dir);
                    return None;
                }
                self.pending = None;
                self.level = Some(target);
                Some(Crossing {
                    direction: dir,
                    from_level: level,
                    to_level: target,
                    value: v,
                })
            }
        }
    }

    /// Forget the baseline; the next sample re-primes silently.
    pub fn reset(&mut self) {
        self.level = None;
        self.pending = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_sample_primes_without_event() {
        let mut det = SnapDetector::new(0.5, 0.1, false);
        assert!(det.observe(10.0).is_none());
        assert_eq!(det.level(), Some(20));
    }

    #[test]
    fn crossing_up_at_exact_threshold() {
        let mut det = SnapDetector::new(0.5, 0.1, false);
        det.observe(10.0);
        let c = det.observe(10.6).expect("10.6 >= 10.5 + 0.1");
        assert_eq!(c.direction, Direction::Up);
        assert_eq!((c.from_level, c.to_level), (20, 21));
        assert_eq!(det.level(), Some(21));
    }

    #[test]
    fn hysteresis_blocks_chatter() {
        let mut det = SnapDetector::new(0.5, 0.1, false);
        det.observe(10.0);
        det.observe(10.6); // up to 21
                           // Down threshold is 21*0.5 - 0.1 = 10.4; 10.45 must not cross.
        assert!(det.observe(10.45).is_none());
        assert!(det.observe(10.55).is_none());
        let c = det.observe(10.4).expect("10.4 <= 10.4 crosses down");
        assert_eq!(c.direction, Direction::Down);
        assert_eq!((c.from_level, c.to_level), (21, 20));
    }

    #[test]
    fn multi_level_jump_is_one_crossing() {
        let mut det = SnapDetector::new(0.5, 0.1, false);
        det.observe(10.0);
        let c = det.observe(12.3).expect("jump");
        assert_eq!(c.from_level, 20);
        // floor((12.3 - 0.1) / 0.5) = floor(24.4) = 24
        assert_eq!(c.to_level, 24);
    }

    #[test]
    fn confirm_holds_one_tick() {
        let mut det = SnapDetector::new(0.5, 0.1, true);
        det.observe(10.0);
        assert!(det.observe(10.8).is_none());
        assert!(det.has_pending());
        let c = det.observe(10.85).expect("second tick confirms");
        assert_eq!(c.to_level, 21);
        assert!(!det.has_pending());
    }

    #[test]
    fn confirm_discards_single_tick_outlier() {
        let mut det = SnapDetector::new(0.5, 0.1, true);
        det.observe(10.0);
        assert!(det.observe(13.0).is_none()); // spike: candidate only
        assert!(det.observe(10.1).is_none()); // gone next tick: discarded
        assert_eq!(det.level(), Some(20));
        assert!(!det.has_pending());
    }

    #[test]
    fn confirm_reversal_replaces_pending() {
        let mut det = SnapDetector::new(0.5, 0.1, true);
        det.observe(10.0);
        assert!(det.observe(10.8).is_none()); // pending Up
        assert!(det.observe(9.3).is_none()); // candidate Down replaces it
        let c = det.observe(9.35).expect("down confirms");
        assert_eq!(c.direction, Direction::Down);
        // floor(9.35 / 0.5) = floor(18.7) = 18
        assert_eq!(c.to_level, 18);
    }

    #[test]
    fn nan_clears_pending_and_never_crosses() {
        let mut det = SnapDetector::new(0.5, 0.1, true);
        det.observe(10.0);
        det.observe(10.8);
        assert!(det.has_pending());
        assert!(det.observe(f32::NAN).is_none());
        assert!(!det.has_pending());
        assert_eq!(det.level(), Some(20));
    }

    #[test]
    fn bad_step_falls_back_to_one() {
        let mut det = SnapDetector::new(0.0, 0.1, false);
        det.observe(3.2);
        assert_eq!(det.level(), Some(3));
    }

    #[test]
    fn negative_values_cross_symmetrically() {
        let mut det = SnapDetector::new(0.5, 0.1, false);
        det.observe(-10.0);
        assert_eq!(det.level(), Some(-20));
        let c = det.observe(-10.6).expect("down");
        assert_eq!(c.direction, Direction::Down);
        // floor(-10.6 / 0.5) = floor(-21.2) = -22, consistent with prime()
        assert_eq!(c.to_level, -22);
    }
}
