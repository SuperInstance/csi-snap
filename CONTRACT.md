# csi-snap — Contract

Version: crate `csi-snap` 0.1.0. License: MIT. `#![no_std]`,
`#![forbid(unsafe_code)]`, zero dependencies, rust-version 1.70.

This contract is the normative description of the public API. If the
code and this contract disagree, the code's tests win and the
contract is a bug.

## Signatures

```rust
// deadband
pub struct Deadband { /* private */ }
impl Deadband {
    pub const fn new(abs: f32, rel: f32) -> Self;
    pub fn offer(&mut self, v: f32) -> Option<f32>;
    pub fn prime(&mut self, v: f32);
    pub fn threshold(&self) -> f32;
    pub fn last_sent(&self) -> Option<f32>;
    pub fn reset(&mut self);
}

// snap
pub enum Direction { Up, Down }
pub struct Crossing { pub direction: Direction, pub from_level: i32,
                      pub to_level: i32, pub value: f32 }
pub struct SnapDetector { /* private */ }
impl SnapDetector {
    pub fn new(step: f32, hysteresis: f32, confirm: bool) -> Self;
    pub fn observe(&mut self, v: f32) -> Option<Crossing>;
    pub fn prime(&mut self, v: f32);
    pub fn level(&self) -> Option<i32>;
    pub fn has_pending(&self) -> bool;
    pub fn reset(&mut self);
}

// ledger
pub enum SpendKind { Event, Heartbeat }
pub enum Refusal { OverCeiling, OverBudget }
pub struct BudgetLedger { /* private */ }
impl BudgetLedger {
    pub const fn new(capacity: u32, heartbeat_reserve: u32, max_burst: u32) -> Self;
    pub fn try_spend(&mut self, bytes: u32, kind: SpendKind) -> Result<(), Refusal>;
    pub fn refill_window(&mut self);
    pub fn capacity(&self) -> u32;              // C
    pub fn spent(&self) -> u32;                 // gamma
    pub fn headroom(&self) -> u32;              // H
    pub fn heartbeat_reserve_left(&self) -> u32;
    pub fn refusals(&self) -> u64;
}

// pipeline
pub const RECORD_BYTES: u32 = 8;
pub enum EventKind { CrossingUp, CrossingDown, LevelUpdate, Heartbeat }
pub struct EventRecord { pub tick: u32, pub kind: EventKind,
                         pub level: i32, pub value: f32 }
pub struct CsiSnapper { /* private */ }
impl CsiSnapper {
    pub fn new(deadband: Deadband, snap: SnapDetector,
               ledger: BudgetLedger, heartbeat_interval: u32) -> Self;
    pub fn push(&mut self, tick: u32, value: f32) -> Option<EventRecord>;
    pub fn ledger(&self) -> &BudgetLedger;
    pub fn ledger_mut(&mut self) -> &mut BudgetLedger;
    pub fn refill_window(&mut self);
}
```

## Example

```rust
use csi_snap::pipeline::{CsiSnapper, EventKind};
use csi_snap::{BudgetLedger, Deadband, SnapDetector};

let mut s = CsiSnapper::new(
    Deadband::new(0.2, 0.01),
    SnapDetector::new(0.5, 0.1, true),
    BudgetLedger::new(2_000, 80, 64),
    100,
);
assert!(s.push(0, 10.0).is_none());  // baseline only
assert!(s.push(1, 10.8).is_none());  // candidate, awaiting confirm
let ev = s.push(2, 10.85).expect("confirmed crossing");
assert_eq!(ev.kind, EventKind::CrossingUp);
```

## Semantics

- **Deadband** compares against the last **sent** value. A sample
  sends iff `|v - last_sent| >= max(abs, rel * |last_sent|)`. The
  comparison is exactly `>=`: a delta equal to the threshold sends.
  The first sample after construction/`reset` always sends, unless
  consumed by `prime`.
- **Snap** levels are `k * step`. Up-crossing threshold from level
  `k`: `(k + 1) * step + hysteresis`. Down-crossing threshold:
  `k * step - hysteresis`. With `confirm = true` a candidate must
  persist for one further consecutive tick in the same direction or
  it is discarded as an outlier. A multi-level jump emits one
  `Crossing` with the true `from_level`/`to_level`.
- **Ledger** windows are caller-driven: nothing resets until
  `refill_window` is called.
- **Pipeline** emits at most one record per `push`, in priority
  order: confirmed crossing > deadband level update > heartbeat.
  While a crossing candidate is pending confirmation, all other
  emission is deferred by that tick.

## Refusals

Refusals are values, never panics and never silent:

| Refusal | Raised when | Effect |
|---|---|---|
| `Refusal::OverCeiling` | an `Event` spend exceeds `max_burst` | spend not taken; `refusals()` + 1 |
| `Refusal::OverBudget` | a spend exceeds the headroom available to its kind (events may not use the heartbeat reserve) | spend not taken; `refusals()` + 1 |

In the pipeline, a refused record is dropped and `push` returns
`None`; the underlying snap/deadband state has already advanced.
There is no queue and no replay.

## Invariants

1. `spent() + headroom() == capacity()` at all times (`gamma + H = C`).
2. No public operation panics, including at `u32::MAX` inputs and a
   zero capacity. Arithmetic on spend paths is checked or saturating.
3. `Deadband` receiver error is bounded by the effective threshold:
   the receiver's last value differs from the true signal by less
   than the threshold plus one sample's movement — the deadband
   compares to last-sent precisely to keep this bound.
4. `SnapDetector` never emits two crossings for one level visit:
   after crossing into level `k`, the opposite crossing requires
   passing the far side of the hysteresis band.
5. A heartbeat spend can always be attempted against the reserve:
   event traffic can never consume `heartbeat_reserve` bytes.
6. `CsiSnapper` state is fixed-size; `push` performs O(1) work and
   no allocation, ever.
7. `NaN` samples never emit, never cross, and clear any pending
   crossing candidate. They do not corrupt baselines.
