//! The wired pipeline: one summary sample in, at most one compact
//! event record out.
//!
//! The caller reduces each CSI frame to a scalar summary (for
//! example the mean amplitude across the 56 subcarriers — reduction
//! is the caller's job; see the README's near-miss routing).
//! [`CsiSnapper::push`] then runs, in priority order:
//!
//! 1. **Snap.** A confirmed lattice crossing emits a crossing record.
//!    While a crossing candidate is waiting for its confirm tick, all
//!    other emission is deferred — the crossing record next tick
//!    carries the freshest value, so nothing is lost.
//! 2. **Deadband.** A send-on-delta breach emits a level-update
//!    record carrying the new value.
//! 3. **Heartbeat.** If `heartbeat_interval` ticks have passed since
//!    the last emitted record of any kind, a heartbeat record is
//!    emitted. A heartbeat may slip past its due tick when a data
//!    event fires on that tick; it then fires on the next tick with
//!    no data event. The ledger's reserve guarantees its budget.
//!
//! Every emitted record costs [`RECORD_BYTES`] from the
//! [`BudgetLedger`](crate::ledger::BudgetLedger): crossings and level
//! updates spend as `Event`, heartbeats as `Heartbeat`. A record the
//! ledger refuses is dropped (and counted by the ledger); `push`
//! returns `None`. Note the snap/deadband state has already advanced
//! in that case — the pipeline favours a fresh receiver state over
//! replaying stale events.
//!
//! State is fixed-size: no allocation, no queues. If the caller does
//! not consume a record, it is gone.

use crate::deadband::Deadband;
use crate::ledger::{BudgetLedger, SpendKind};
use crate::snap::{Direction, SnapDetector};

/// Nominal wire size of one event record, in bytes: a compact
/// fixed-layout encoding (tick delta, kind, level, value). The
/// ledger charges this much per emitted record.
pub const RECORD_BYTES: u32 = 8;

/// What an [`EventRecord`] reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EventKind {
    /// Confirmed lattice crossing upward.
    CrossingUp,
    /// Confirmed lattice crossing downward.
    CrossingDown,
    /// Deadband breach: a new level value follows.
    LevelUpdate,
    /// Periodic liveness record.
    Heartbeat,
}

/// One compact event record.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EventRecord {
    /// Caller-supplied tick of the sample that produced the record.
    pub tick: u32,
    /// What happened.
    pub kind: EventKind,
    /// Confirmed lattice level after the event (for a heartbeat, the
    /// current level; `0` before any sample).
    pub level: i32,
    /// The sample value that produced the record.
    pub value: f32,
}

/// Deadband + snap + ledger over a scalar summary stream.
///
/// ```
/// use csi_snap::pipeline::{CsiSnapper, EventKind};
/// use csi_snap::{BudgetLedger, Deadband, SnapDetector};
///
/// let mut s = CsiSnapper::new(
///     Deadband::new(0.2, 0.0),
///     SnapDetector::new(0.5, 0.1, false),
///     BudgetLedger::new(2_000, 80, 64),
///     100, // heartbeat every 100 ticks
/// );
/// assert!(s.push(0, 10.0).is_none()); // baseline only
/// // No crossing (needs 10.6), but the deadband (0.2) is breached:
/// let ev = s.push(1, 10.3).expect("level update");
/// assert_eq!(ev.kind, EventKind::LevelUpdate);
/// // A quiet stream still heartbeats:
/// assert!(s.push(50, 10.31).is_none());
/// let hb = s.push(101, 10.31).expect("heartbeat due");
/// assert_eq!(hb.kind, EventKind::Heartbeat);
/// ```
#[derive(Debug, Clone, Copy)]
pub struct CsiSnapper {
    deadband: Deadband,
    snap: SnapDetector,
    ledger: BudgetLedger,
    heartbeat_interval: u32,
    last_event_tick: u32,
    primed: bool,
}

impl CsiSnapper {
    /// Wire the three components together. `heartbeat_interval` is in
    /// ticks (samples); `0` disables heartbeats.
    pub fn new(
        deadband: Deadband,
        snap: SnapDetector,
        ledger: BudgetLedger,
        heartbeat_interval: u32,
    ) -> Self {
        CsiSnapper {
            deadband,
            snap,
            ledger,
            heartbeat_interval,
            last_event_tick: 0,
            primed: false,
        }
    }

    /// Read-only access to the ledger (spend, headroom, refusals).
    pub fn ledger(&self) -> &BudgetLedger {
        &self.ledger
    }

    /// Mutable access to the ledger, e.g. to call
    /// [`BudgetLedger::refill_window`] at a window boundary.
    pub fn ledger_mut(&mut self) -> &mut BudgetLedger {
        &mut self.ledger
    }

    /// Start a new budget window (see
    /// [`BudgetLedger::refill_window`]).
    pub fn refill_window(&mut self) {
        self.ledger.refill_window();
    }

    fn emit(
        &mut self,
        tick: u32,
        kind: EventKind,
        value: f32,
        spend: SpendKind,
    ) -> Option<EventRecord> {
        if self.ledger.try_spend(RECORD_BYTES, spend).is_err() {
            return None;
        }
        self.last_event_tick = tick;
        Some(EventRecord {
            tick,
            kind,
            level: self.snap.level().unwrap_or(0),
            value,
        })
    }

    /// Push one summary sample at `tick`. Returns at most one event
    /// record; see the module docs for the priority order. The first
    /// sample only establishes baselines and never emits.
    pub fn push(&mut self, tick: u32, value: f32) -> Option<EventRecord> {
        if !self.primed {
            self.primed = true;
            self.deadband.prime(value);
            self.snap.prime(value);
            self.last_event_tick = tick;
            return None;
        }
        // 1. Snap crossings take priority.
        if let Some(c) = self.snap.observe(value) {
            let kind = match c.direction {
                Direction::Up => EventKind::CrossingUp,
                Direction::Down => EventKind::CrossingDown,
            };
            return self.emit(tick, kind, value, SpendKind::Event);
        }
        // A crossing candidate is pending its confirm tick: defer
        // everything else so the crossing record carries the value.
        if self.snap.has_pending() {
            return None;
        }
        // 2. Deadband send-on-delta.
        if self.deadband.offer(value).is_some() {
            return self.emit(tick, EventKind::LevelUpdate, value, SpendKind::Event);
        }
        // 3. Heartbeat, if due.
        if self.heartbeat_interval > 0
            && tick.wrapping_sub(self.last_event_tick) >= self.heartbeat_interval
        {
            return self.emit(tick, EventKind::Heartbeat, value, SpendKind::Heartbeat);
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapper() -> CsiSnapper {
        CsiSnapper::new(
            Deadband::new(0.2, 0.0),
            SnapDetector::new(0.5, 0.1, false),
            BudgetLedger::new(2_000, 80, 64),
            100,
        )
    }

    #[test]
    fn first_push_primes_only() {
        let mut s = snapper();
        assert!(s.push(0, 10.0).is_none());
        assert_eq!(s.ledger().spent(), 0);
    }

    #[test]
    fn crossing_beats_deadband() {
        let mut s = snapper();
        s.push(0, 10.0);
        // 10.8 both crosses the lattice (needs 10.6) and breaches the
        // deadband; the record must be the crossing.
        let ev = s.push(1, 10.8).expect("crossing");
        assert_eq!(ev.kind, EventKind::CrossingUp);
        assert_eq!(ev.level, 21);
        assert_eq!(s.ledger().spent(), RECORD_BYTES);
    }

    #[test]
    fn deadband_update_when_no_crossing() {
        let mut s = snapper();
        s.push(0, 10.0);
        let ev = s.push(1, 10.3).expect("deadband");
        assert_eq!(ev.kind, EventKind::LevelUpdate);
        assert!(s.push(2, 10.35).is_none());
    }

    #[test]
    fn heartbeat_fires_when_quiet() {
        let mut s = snapper();
        s.push(0, 10.0);
        for t in 1..100 {
            assert!(s.push(t, 10.0).is_none(), "tick {t}");
        }
        let hb = s.push(100, 10.0).expect("heartbeat at interval");
        assert_eq!(hb.kind, EventKind::Heartbeat);
        assert_eq!(hb.level, 20);
    }

    #[test]
    fn heartbeat_disabled_with_zero_interval() {
        let mut s = CsiSnapper::new(
            Deadband::new(0.2, 0.0),
            SnapDetector::new(0.5, 0.1, false),
            BudgetLedger::new(2_000, 80, 64),
            0,
        );
        s.push(0, 10.0);
        for t in 1..1_000 {
            assert!(s.push(t, 10.0).is_none());
        }
    }

    #[test]
    fn pending_crossing_defers_deadband() {
        let mut s = CsiSnapper::new(
            Deadband::new(0.2, 0.0),
            SnapDetector::new(0.5, 0.1, true), // confirm on
            BudgetLedger::new(2_000, 80, 64),
            100,
        );
        s.push(0, 10.0);
        // Candidate at tick 1: deadband (breached by 0.8) must wait.
        assert!(s.push(1, 10.8).is_none());
        let ev = s.push(2, 10.85).expect("confirmed crossing");
        assert_eq!(ev.kind, EventKind::CrossingUp);
        assert_eq!(ev.tick, 2);
    }

    #[test]
    fn ledger_refusal_drops_record_and_counts() {
        // Budget fits exactly one record; reserve 0, ceiling fine.
        let mut s = CsiSnapper::new(
            Deadband::new(0.2, 0.0),
            SnapDetector::new(0.5, 0.1, false),
            BudgetLedger::new(RECORD_BYTES, 0, 64),
            100,
        );
        s.push(0, 10.0);
        assert!(s.push(1, 10.8).is_some()); // spends the whole budget
        assert!(s.push(2, 11.4).is_none()); // crossing, but refused
        assert_eq!(s.ledger().refusals(), 1);
        s.refill_window();
        let ev = s.push(3, 10.0).expect("budget refilled");
        assert_eq!(ev.kind, EventKind::CrossingDown);
    }

    #[test]
    fn state_is_fixed_and_small() {
        // The whole pipeline state must stay envelope-sized; this
        // bound is deliberately loose but catches accidental growth
        // (e.g. someone adding a buffer).
        assert!(core::mem::size_of::<CsiSnapper>() <= 96);
        assert!(core::mem::size_of::<EventRecord>() <= 16);
    }
}
