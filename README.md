# csi-snap

**Snap-sampling adaptation layer for WiFi CSI sensing.** Instead of
uplinking every CSI frame at a fixed rate, `csi-snap` emits a compact
event only when the signal *does something* — crosses a lattice
level, breaches a deadband, or a heartbeat comes due — under a hard
byte budget.

`#![no_std]`, `#![forbid(unsafe_code)]`, **zero dependencies**,
edition 2021, rust-version 1.70, MIT.

## Inspiration and attribution

WiFi CSI sensing systems such as
[RuView](https://github.com/ruvnet/RuView) (MIT) stream channel
state information from ESP32-S3 nodes — 56 subcarriers per frame —
to a host that infers presence, motion, and vitals (e.g. breathing)
from amplitude variation. `csi-snap` is the on-node adaptation layer
such a system is missing: it applies the snap-sampling result from
SuperInstance's constraint-theory work
([`sensor-geometry`](https://github.com/SuperInstance/sensor-geometry) —
level-crossing sampling beats fixed-rate sampling at equal byte
budget) to the CSI summary stream, before the radio spends a single
byte. All code here is original; RuView is an architectural
inspiration, not a source.

## What it does

Three components, one pipeline (`CsiSnapper`):

| Module | Piece | One-line semantics |
|---|---|---|
| `deadband` | `Deadband` | send-on-delta vs the last **sent** value; threshold `max(abs, rel·\|last_sent\|)`; sends iff delta `>=` threshold |
| `snap` | `SnapDetector` | lattice level-crossing detector, hysteresis band, optional 1-tick confirm that discards single-tick outliers |
| `ledger` | `BudgetLedger` | byte budget `gamma + H = C` with a heartbeat **floor** (reserve events can't touch) and a per-spend **ceiling** (refractory cap); refusals counted, never panics |
| `pipeline` | `CsiSnapper` | per-sample: confirmed crossing → deadband update → heartbeat, at most one 8-byte-charged record per sample |

The caller reduces each CSI frame to a scalar summary (e.g. mean
amplitude across the 56 subcarriers) and pushes it with a tick:

```rust
use csi_snap::pipeline::{CsiSnapper, EventKind};
use csi_snap::{BudgetLedger, Deadband, SnapDetector};

let mut s = CsiSnapper::new(
    Deadband::new(0.2, 0.01),          // 0.2 abs / 1% rel
    SnapDetector::new(0.5, 0.1, true), // step 0.5, hyst 0.1, confirm on
    BudgetLedger::new(2_000, 80, 64),  // 2 kB window, 80 B heartbeat reserve, 64 B cap
    100,                               // heartbeat every 100 ticks
);
assert!(s.push(0, 10.0).is_none());  // baseline only
assert!(s.push(1, 10.8).is_none());  // crossing candidate, awaiting confirm tick
let ev = s.push(2, 10.85).expect("confirmed crossing");
assert_eq!(ev.kind, EventKind::CrossingUp);
```

Full signatures, refusal table, and invariants: **[CONTRACT.md](CONTRACT.md)**.

## When to use it

- You run battery- or bandwidth-constrained CSI nodes (ESP32-S3
  class) and the uplink — not the sensing — is your scarce resource.
- Your downstream consumers need *events and levels* (presence edges,
  motion onsets, a breathing-rate estimate from a reconstructed
  level signal), not raw frames.
- Your channel has single-tick outliers you must not uplink or act
  on (the confirm tick exists for exactly this).

## When NOT to use it

- **You need the raw frames.** Phase-coherent processing, per-
  subcarrier machine learning, and Doppler spectrograms need data
  this layer deliberately throws away. Run it *beside* a raw tap,
  not instead of one.
- **Your signal of interest lives inside the deadband.** A 0.05-
  amplitude respiration ripple under a 0.2 deadband is erased, not
  compressed. Size the deadband below your smallest signal of
  interest — or don't deadband that channel.
- **Hard real-time guarantees per sample.** The confirm tick adds
  exactly one sample of latency to every crossing; a refused record
  is dropped, not queued. If every event must arrive, this is the
  wrong shape.
- **Non-scalar summaries.** This layer sees one `f32` per tick. If
  your summary isn't a scalar yet, that's a different crate's job
  (see near-miss routing).

## Near-miss routing (for agents)

| You actually need | Go to |
|---|---|
| The constraint theory: *why* level-crossing beats fixed-rate, the sampling-geometry proofs | `sensor-geometry` (SuperInstance) |
| Turning raw multi-subcarrier frames into perception summaries/features | `agent-perception` (SuperInstance) |
| Just a standalone send-on-delta primitive without the snap/ledger machinery | `deadband-primitive` (SuperInstance) |
| The host-side presence/vitals inference itself | a RuView-style host; `csi-snap` ends at the uplink |

## Measured results — host simulation (not on-device)

`experiments/sim.py` (pure stdlib Python, deterministic, seed
20261227; raw output in `experiments/sim-results.json`) synthesises
a CSI-like amplitude summary: 100 Hz, 120 s, baseline + 0.25 Hz
breathing during two presence windows (20–70 s, 85–115 s), motion
bursts, Gaussian noise (σ = 0.15), single-tick outliers (0.2%).
Both uplinks are scored with the *same* causal rolling-variance
presence detector (3 s window, threshold 0.06) run on each stream as
received; the snap stream is reconstructed by zero-order hold on a
10 Hz grid, and the breathing peak is recovered by DFT over
25–65 s on that reconstruction.

| Metric | Fixed 10 Hz full frame | csi-snap events | Verdict |
|---|---|---|---|
| Total uplink bytes | 134,400 (1,200 frames × 112 B) | **23,584** (2,948 records × 8 B) | **5.70× fewer bytes — win** |
| Presence-edge latency, window 1 | 1.1 s | **0.7 s** | win (small) |
| Presence-edge latency, window 2 | 0.2 s | 0.3 s | **loss (0.1 s — the confirm tick's cost, visible)** |
| Mean edge latency | 0.65 s | **0.50 s** | win (small, n = 2 — do not over-read) |
| Breathing peak recovered | 0.25 Hz | 0.25 Hz | tie — both exact vs the 0.25 Hz truth |
| Spurious detector edges | 2 (71.2 s tail, 85.4 s duplicate) | 1 (117.0 s, after presence ended) | win, but **neither stream is clean** |

**Losses and caveats, plainly:**

- 2,948 records in 120 s is ~25 records/s — at σ = 0.15 noise
  against a 0.2 deadband, most records are *noise-driven level
  updates*, not signal. The 5.70× byte win is real but it is not
  the ~14× the record/frame size ratio (8 B vs 112 B) would give on
  a quiet channel. Widen the deadband and the win grows; narrow it
  and csi-snap degenerates toward fixed-rate with extra steps.
- Presence-edge latency is a wash within noise (one window each
  way). Snap sampling's win here is bytes, not latency.
- The detector is a simple rolling variance over a *scalar
  summary*; a real 56-subcarrier host detector would behave
  differently. These numbers validate the adaptation layer's
  byte/latency trade, not any particular sensing accuracy.
- **This is a host simulation of a synthetic stream. Nothing here
  was measured on an ESP32-S3 or on real CSI.** The envelope table
  below is state/op accounting, not a device benchmark.

## ESP32-S3 envelope (accounting, not a benchmark)

| Item | Value | Source |
|---|---|---|
| Total pipeline state (`CsiSnapper`) | **80 bytes** | `cargo run --example footprint` (host, aarch64) |
| — `Deadband` / `SnapDetector` / `BudgetLedger` | 16 B / 20 B / 32 B | same |
| Event record (`EventRecord`) | 16 B in memory, 8 B charged on the wire budget | same / `RECORD_BYTES` |
| Allocation | none, ever | by construction (`no_std`, no containers) |
| Per-sample work, quiet path | O(1): ~a dozen comparisons, 2–3 float ops, no division | counted from source |
| Per-sample work, crossing path | + 1 float division (level computation) | counted from source |
| Dependencies | 0 | `Cargo.toml` |

## Invariants (summary)

`gamma + H = C` at all times · no operation panics, including at
`u32::MAX` · deadband compares to last-**sent**, bounding receiver
error · hysteresis makes one level visit produce at most one
crossing pair · event traffic can never spend the heartbeat reserve
· `NaN` never emits and never corrupts a baseline. Full list in
[CONTRACT.md](CONTRACT.md).

## Development

```sh
cargo test            # 36 unit tests + 5 doctests
cargo clippy --all-targets -- -D warnings
cargo fmt --check
cargo run --example footprint
python3 experiments/sim.py
```

Verified to build for `thumbv7em-none-eabihf` (see release notes /
repo CI log for the toolchain used).

## License

MIT. Original code by SuperInstance; architectural inspiration from
RuView (MIT, ruvnet) is gratefully acknowledged.
