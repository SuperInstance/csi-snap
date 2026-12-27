//! A byte-budget ledger with the invariant `gamma + H = C`.
//!
//! * `C` — the window capacity in bytes (fixed at construction).
//! * `gamma` — bytes spent in the current window.
//! * `H` — headroom, always exactly `C - gamma`.
//!
//! Two guards shape spending:
//!
//! * **Floor.** `heartbeat_reserve` bytes of the budget are reserved
//!   for heartbeat traffic. Event spends may not touch the reserve,
//!   so a burst of crossings can never starve the heartbeat that
//!   proves the node is alive. Heartbeat spends may use the reserve.
//! * **Ceiling.** A single event spend larger than `max_burst` is
//!   refused outright, however much headroom remains — a refractory
//!   cap that stops one pathological frame from draining the window.
//!
//! Every refusal is counted ([`BudgetLedger::refusals`]) with its
//! reason available in the returned [`Refusal`]. All arithmetic is
//! saturating or checked: **no operation on this ledger can panic**,
//! including at `u32` extremes. Call [`BudgetLedger::refill_window`]
//! at each window boundary to reset `gamma` and restore the reserve.

/// Why a spend was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// The spend exceeds the per-spend ceiling (`max_burst`).
    OverCeiling,
    /// The spend exceeds the headroom available to its kind
    /// (events may not use the heartbeat reserve).
    OverBudget,
}

/// Which kind of traffic is spending.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpendKind {
    /// Signal-driven event traffic; bounded by the ceiling and by
    /// the floor (may not touch the heartbeat reserve).
    Event,
    /// Heartbeat traffic; may use the reserve, exempt from the
    /// per-spend ceiling.
    Heartbeat,
}

/// Byte-budget ledger. Fixed-size state.
///
/// ```
/// use csi_snap::ledger::{BudgetLedger, Refusal, SpendKind};
///
/// let mut led = BudgetLedger::new(1_000, 100, 900);
/// assert_eq!(led.try_spend(150, SpendKind::Event), Ok(()));
/// // 850 headroom, 100 reserved: events may use at most 750 more.
/// assert_eq!(led.try_spend(751, SpendKind::Event), Err(Refusal::OverBudget));
/// assert_eq!(led.try_spend(901, SpendKind::Event), Err(Refusal::OverCeiling));
/// // Heartbeats may use the reserve:
/// assert_eq!(led.try_spend(100, SpendKind::Heartbeat), Ok(()));
/// assert_eq!(led.spent() + led.headroom(), led.capacity()); // gamma + H = C
/// assert_eq!(led.refusals(), 2);
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BudgetLedger {
    capacity: u32,
    reserve_total: u32,
    reserve_left: u32,
    max_burst: u32,
    spent: u32,
    refusals: u64,
}

impl BudgetLedger {
    /// Create a ledger with window capacity `capacity` bytes,
    /// `heartbeat_reserve` bytes held back for heartbeats, and a
    /// per-event-spend ceiling of `max_burst` bytes. A reserve larger
    /// than the capacity is clamped to the capacity.
    pub const fn new(capacity: u32, heartbeat_reserve: u32, max_burst: u32) -> Self {
        let reserve_total = if heartbeat_reserve > capacity {
            capacity
        } else {
            heartbeat_reserve
        };
        BudgetLedger {
            capacity,
            reserve_total,
            reserve_left: reserve_total,
            max_burst,
            spent: 0,
            refusals: 0,
        }
    }

    /// Total window capacity `C`.
    pub fn capacity(&self) -> u32 {
        self.capacity
    }

    /// Bytes spent this window (`gamma`).
    pub fn spent(&self) -> u32 {
        self.spent
    }

    /// Headroom `H = C - gamma`.
    pub fn headroom(&self) -> u32 {
        self.capacity - self.spent
    }

    /// Heartbeat reserve still unspent this window.
    pub fn heartbeat_reserve_left(&self) -> u32 {
        self.reserve_left
    }

    /// Total refused spends since construction (all windows).
    pub fn refusals(&self) -> u64 {
        self.refusals
    }

    /// Headroom available to a spend of the given kind, before the
    /// ceiling is considered.
    fn available(&self, kind: SpendKind) -> u32 {
        match kind {
            SpendKind::Event => self.headroom().saturating_sub(self.reserve_left),
            SpendKind::Heartbeat => self.headroom(),
        }
    }

    /// Attempt to spend `bytes`. On success `gamma` grows by `bytes`
    /// (and a heartbeat spend draws down the reserve first). On
    /// refusal nothing changes except the refusal counter.
    pub fn try_spend(&mut self, bytes: u32, kind: SpendKind) -> Result<(), Refusal> {
        if kind == SpendKind::Event && bytes > self.max_burst {
            self.refusals = self.refusals.saturating_add(1);
            return Err(Refusal::OverCeiling);
        }
        if bytes > self.available(kind) {
            self.refusals = self.refusals.saturating_add(1);
            return Err(Refusal::OverBudget);
        }
        // bytes <= headroom <= capacity - spent, so this cannot overflow.
        self.spent += bytes;
        if kind == SpendKind::Heartbeat {
            self.reserve_left = self.reserve_left.saturating_sub(bytes);
        }
        Ok(())
    }

    /// Start a new window: `gamma` returns to 0 and the heartbeat
    /// reserve is restored in full. The refusal counter is *not*
    /// reset — it is a lifetime diagnostic.
    pub fn refill_window(&mut self) {
        self.spent = 0;
        self.reserve_left = self.reserve_total;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invariant_gamma_plus_h_equals_c() {
        let mut led = BudgetLedger::new(500, 50, 100);
        for _ in 0..10 {
            let _ = led.try_spend(37, SpendKind::Event);
            let _ = led.try_spend(11, SpendKind::Heartbeat);
            assert_eq!(led.spent() + led.headroom(), led.capacity());
            assert!(led.spent() <= led.capacity());
        }
    }

    #[test]
    fn ceiling_refuses_oversize_event_even_with_headroom() {
        let mut led = BudgetLedger::new(10_000, 0, 64);
        assert_eq!(
            led.try_spend(65, SpendKind::Event),
            Err(Refusal::OverCeiling)
        );
        assert_eq!(led.try_spend(64, SpendKind::Event), Ok(()));
        assert_eq!(led.refusals(), 1);
    }

    #[test]
    fn heartbeat_is_exempt_from_ceiling() {
        let mut led = BudgetLedger::new(10_000, 500, 64);
        assert_eq!(led.try_spend(500, SpendKind::Heartbeat), Ok(()));
    }

    #[test]
    fn floor_protects_heartbeat_reserve() {
        let mut led = BudgetLedger::new(200, 80, 1_000);
        // Events may use 200 - 80 = 120 bytes, no more.
        assert_eq!(led.try_spend(120, SpendKind::Event), Ok(()));
        assert_eq!(led.try_spend(1, SpendKind::Event), Err(Refusal::OverBudget));
        // The heartbeat can still spend its reserve.
        assert_eq!(led.try_spend(80, SpendKind::Heartbeat), Ok(()));
        assert_eq!(led.headroom(), 0);
        assert_eq!(
            led.try_spend(1, SpendKind::Heartbeat),
            Err(Refusal::OverBudget)
        );
    }

    #[test]
    fn heartbeat_draws_reserve_down() {
        let mut led = BudgetLedger::new(200, 80, 1_000);
        assert_eq!(led.try_spend(30, SpendKind::Heartbeat), Ok(()));
        assert_eq!(led.heartbeat_reserve_left(), 50);
        // Freed reserve (headroom beyond the remaining reserve) is
        // now available to events: 170 headroom - 50 reserve = 120.
        assert_eq!(led.try_spend(120, SpendKind::Event), Ok(()));
    }

    #[test]
    fn refill_restores_budget_and_reserve_but_not_refusals() {
        let mut led = BudgetLedger::new(100, 40, 1_000);
        assert_eq!(led.try_spend(60, SpendKind::Event), Ok(()));
        assert_eq!(led.try_spend(1, SpendKind::Event), Err(Refusal::OverBudget));
        led.refill_window();
        assert_eq!(led.spent(), 0);
        assert_eq!(led.headroom(), 100);
        assert_eq!(led.heartbeat_reserve_left(), 40);
        assert_eq!(led.refusals(), 1);
    }

    #[test]
    fn extremes_never_panic() {
        let mut led = BudgetLedger::new(u32::MAX, u32::MAX, u32::MAX);
        assert_eq!(led.try_spend(u32::MAX, SpendKind::Heartbeat), Ok(()));
        assert_eq!(
            led.try_spend(u32::MAX, SpendKind::Heartbeat),
            Err(Refusal::OverBudget)
        );
        let mut zero = BudgetLedger::new(0, 0, 0);
        assert_eq!(zero.try_spend(0, SpendKind::Event), Ok(()));
        assert_eq!(
            zero.try_spend(1, SpendKind::Heartbeat),
            Err(Refusal::OverBudget)
        );
    }

    #[test]
    fn reserve_clamped_to_capacity() {
        let led = BudgetLedger::new(10, 999, 5);
        assert_eq!(led.heartbeat_reserve_left(), 10);
    }

    #[test]
    fn zero_byte_event_spend_is_free_but_counted_by_ceiling_only() {
        let mut led = BudgetLedger::new(10, 10, 0);
        // max_burst = 0 refuses any positive event spend...
        assert_eq!(
            led.try_spend(1, SpendKind::Event),
            Err(Refusal::OverCeiling)
        );
        // ...but a zero-byte spend is within the ceiling and the
        // (fully reserved) budget because it needs no headroom.
        assert_eq!(led.try_spend(0, SpendKind::Event), Ok(()));
    }
}
