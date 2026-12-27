//! Send-on-delta deadband, compared against the last **sent** value.
//!
//! A deadband suppresses samples that have not moved enough from the
//! last value actually transmitted — not the last value *seen*. The
//! distinction matters: comparing against the last seen value lets a
//! slow ramp drift forever without ever sending (each step is small);
//! comparing against the last sent value bounds the receiver's error
//! by the threshold at all times.
//!
//! The effective threshold for a candidate `v` against last-sent `s`
//! is `max(abs, rel * |s|)`. A sample is sent iff
//! `|v - s| >= threshold` — the comparison is exactly `>=`, so a delta
//! precisely equal to the threshold sends. The first sample after
//! construction (or after [`Deadband::reset`]) always sends, unless it
//! was consumed by [`Deadband::prime`].

/// Send-on-delta filter with absolute and relative thresholds.
///
/// ```
/// use csi_snap::Deadband;
///
/// let mut db = Deadband::new(0.5, 0.0);
/// assert_eq!(db.offer(10.0), Some(10.0)); // first sample always sends
/// assert_eq!(db.offer(10.4), None);       // 0.4 < 0.5: suppressed
/// assert_eq!(db.offer(10.5), Some(10.5)); // exactly at threshold: sends (>=)
/// assert_eq!(db.offer(10.9), None);       // vs last SENT (10.5), not last seen
/// ```
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Deadband {
    abs: f32,
    rel: f32,
    last_sent: Option<f32>,
}

impl Deadband {
    /// Create a deadband. `abs` is the absolute threshold, `rel` the
    /// relative threshold as a fraction of `|last_sent|`
    /// (e.g. `0.01` = 1%). Negative inputs are treated as their
    /// absolute values; `NaN` thresholds suppress everything after the
    /// first send (every `>=` comparison against `NaN` is false).
    pub const fn new(abs: f32, rel: f32) -> Self {
        Deadband {
            abs: if abs < 0.0 { -abs } else { abs },
            rel: if rel < 0.0 { -rel } else { rel },
            last_sent: None,
        }
    }

    /// The effective threshold against the current last-sent value:
    /// `max(abs, rel * |last_sent|)`, or `abs` before the first send.
    pub fn threshold(&self) -> f32 {
        match self.last_sent {
            Some(s) => {
                let rel_part = self.rel * s.abs();
                if self.abs > rel_part {
                    self.abs
                } else {
                    rel_part
                }
            }
            None => self.abs,
        }
    }

    /// Offer a sample. Returns `Some(v)` (and records `v` as the new
    /// last-sent value) iff `v` should be transmitted:
    /// `|v - last_sent| >= threshold`, with the first sample always
    /// transmitted. A `NaN` sample never transmits after priming.
    pub fn offer(&mut self, v: f32) -> Option<f32> {
        match self.last_sent {
            None => {
                self.last_sent = Some(v);
                Some(v)
            }
            Some(s) => {
                if (v - s).abs() >= self.threshold() {
                    self.last_sent = Some(v);
                    Some(v)
                } else {
                    None
                }
            }
        }
    }

    /// Set the last-sent baseline to `v` *without* transmitting.
    /// Used when a baseline is established out of band (e.g. the
    /// first frame of a stream, already known to the receiver).
    pub fn prime(&mut self, v: f32) {
        self.last_sent = Some(v);
    }

    /// The last value actually sent, if any.
    pub fn last_sent(&self) -> Option<f32> {
        self.last_sent
    }

    /// Forget the last-sent value; the next offered sample sends.
    pub fn reset(&mut self) {
        self.last_sent = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_sample_always_sends() {
        let mut db = Deadband::new(100.0, 0.0);
        assert_eq!(db.offer(0.0), Some(0.0));
    }

    #[test]
    fn exact_threshold_sends() {
        let mut db = Deadband::new(0.5, 0.0);
        assert_eq!(db.offer(10.0), Some(10.0));
        assert_eq!(db.offer(10.5), Some(10.5));
        assert_eq!(db.offer(10.0), Some(10.0)); // downward, exactly 0.5
    }

    #[test]
    fn just_below_threshold_suppressed() {
        let mut db = Deadband::new(0.5, 0.0);
        db.offer(10.0);
        assert_eq!(db.offer(10.499), None);
        assert_eq!(db.offer(9.501), None);
    }

    #[test]
    fn compares_against_last_sent_not_last_seen() {
        // A slow ramp of 0.3 steps against a 0.5 deadband: comparing
        // to last-seen would never send; last-sent sends at 10.6.
        let mut db = Deadband::new(0.5, 0.0);
        assert_eq!(db.offer(10.0), Some(10.0));
        assert_eq!(db.offer(10.3), None);
        assert_eq!(db.offer(10.6), Some(10.6));
    }

    #[test]
    fn relative_threshold_scales_with_last_sent() {
        let mut db = Deadband::new(0.1, 0.10); // 10% dominates at |s| > 1
        assert_eq!(db.offer(100.0), Some(100.0));
        assert_eq!(db.offer(109.9), None); // needs >= 10.0
        assert_eq!(db.offer(110.0), Some(110.0)); // exactly 10%
    }

    #[test]
    fn abs_dominates_for_small_values() {
        let mut db = Deadband::new(0.5, 0.10);
        assert_eq!(db.offer(1.0), Some(1.0));
        assert_eq!(db.offer(1.4), None); // rel part is 0.1, abs 0.5 rules
        assert_eq!(db.offer(1.5), Some(1.5));
    }

    #[test]
    fn prime_suppresses_first_send() {
        let mut db = Deadband::new(0.5, 0.0);
        db.prime(10.0);
        assert_eq!(db.offer(10.2), None);
        assert_eq!(db.last_sent(), Some(10.0));
        assert_eq!(db.offer(10.6), Some(10.6));
    }

    #[test]
    fn reset_restores_first_send() {
        let mut db = Deadband::new(0.5, 0.0);
        db.offer(10.0);
        db.reset();
        assert_eq!(db.last_sent(), None);
        assert_eq!(db.offer(10.1), Some(10.1));
    }

    #[test]
    fn nan_sample_never_sends_after_prime() {
        let mut db = Deadband::new(0.5, 0.0);
        db.prime(10.0);
        assert_eq!(db.offer(f32::NAN), None);
        assert_eq!(db.last_sent(), Some(10.0));
    }
}
