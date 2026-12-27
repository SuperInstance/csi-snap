//! # csi-snap
//!
//! A snap-sampling adaptation layer for WiFi CSI (channel state
//! information) sensing, in the spirit of systems such as RuView
//! (ESP32-S3 nodes streaming 56-subcarrier CSI to a host). Instead of
//! uplinking every frame at a fixed rate, `csi-snap` sits between the
//! radio and the radio's uplink and emits a compact event only when
//! the signal *does something*: crosses a lattice level, moves past a
//! deadband, or a heartbeat comes due.
//!
//! Three small, composable pieces, one pipeline:
//!
//! * [`deadband::Deadband`] — send-on-delta against the last **sent**
//!   value, with absolute and relative thresholds and exact `>=`
//!   semantics.
//! * [`snap::SnapDetector`] — lattice level-crossing detector with
//!   hysteresis and an optional 1-tick confirmation (outlier guard).
//! * [`ledger::BudgetLedger`] — a byte budget `gamma + H = C` with a
//!   guaranteed floor (heartbeat reserve) and a ceiling (per-spend
//!   refractory cap). Refusals are counted, never panics.
//! * [`pipeline::CsiSnapper`] — the three wired together over a
//!   per-subcarrier summary stream. Fixed-size state, no allocation.
//!
//! The crate is `#![no_std]`, forbids `unsafe`, and has zero
//! dependencies, so it fits an ESP32-S3-class envelope (see the README
//! for the measured state/op budget).
//!
//! ## Quick start
//!
//! ```
//! use csi_snap::pipeline::{CsiSnapper, EventKind};
//! use csi_snap::deadband::Deadband;
//! use csi_snap::snap::SnapDetector;
//! use csi_snap::ledger::BudgetLedger;
//!
//! // Summary stream: deadband 0.2 abs / 1% rel; lattice step 0.5,
//! // hysteresis 0.1, 1-tick confirm; 2_000-byte window budget,
//! // 80 bytes reserved for heartbeats, 64-byte per-spend cap;
//! // heartbeat every 100 ticks.
//! let mut snapper = CsiSnapper::new(
//!     Deadband::new(0.2, 0.01),
//!     SnapDetector::new(0.5, 0.1, true),
//!     BudgetLedger::new(2_000, 80, 64),
//!     100,
//! );
//!
//! assert!(snapper.push(0, 10.0).is_none()); // first sample: baseline only
//! assert!(snapper.push(1, 10.8).is_none()); // candidate: awaiting confirm tick
//! let ev = snapper.push(2, 10.85).expect("confirmed crossing emits");
//! assert_eq!(ev.kind, EventKind::CrossingUp);
//! assert_eq!(ev.tick, 2);
//! ```

#![no_std]
#![forbid(unsafe_code)]

pub mod deadband;
pub mod ledger;
pub mod pipeline;
pub mod snap;

pub use deadband::Deadband;
pub use ledger::{BudgetLedger, Refusal, SpendKind};
pub use pipeline::{CsiSnapper, EventKind, EventRecord};
pub use snap::{Crossing, Direction, SnapDetector};
