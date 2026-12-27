#!/usr/bin/env python3
"""Host simulation for csi-snap (deterministic, stdlib only).

Synthetic CSI-like amplitude summary stream at 100 Hz for 120 s:
baseline + 0.25 Hz breathing during presence windows + motion bursts
+ Gaussian noise + single-tick outliers.

Compares:
  A) fixed-rate uplink: full 56-subcarrier frame (56 x 2 B) at 10 Hz
  B) csi-snap uplink: deadband + lattice snap + heartbeat event
     records (8 B each), mirroring the Rust crate's semantics

Metrics: total uplink bytes; presence-edge detection latency using a
causal rolling-variance detector run on each stream *as received*
(the snap stream is reconstructed by zero-order hold on a 10 Hz
grid); breathing-peak recovery by DFT over a presence window on the
zero-order-hold reconstruction.

Run: python3 experiments/sim.py   (prints a JSON summary)
"""
import json
import math
import random

SEED = 20261227
FS = 100.0            # native sample rate (Hz)
DUR = 120.0           # seconds
N = int(FS * DUR)
PRESENCE = [(20.0, 70.0), (85.0, 115.0)]   # seconds
BREATH_HZ = 0.25
FRAME_BYTES = 56 * 2  # one full CSI frame: 56 subcarriers x 2 B
FIXED_HZ = 10.0
RECORD_BYTES = 8      # csi-snap EventRecord wire size

# csi-snap parameters (mirror the Rust pipeline configuration)
DB_ABS, DB_REL = 0.20, 0.01
STEP, HYST, CONFIRM = 0.5, 0.1, True
HEARTBEAT_TICKS = 100           # 1 Hz at 100 Hz sampling
LEDGER_C = 200_000              # generous window budget: not the constraint here


def synth():
    rng = random.Random(SEED)
    x = []
    for i in range(N):
        t = i / FS
        v = 10.0
        if any(a <= t < b for a, b in PRESENCE):
            v += 0.6 * math.sin(2.0 * math.pi * BREATH_HZ * t)
        # motion bursts: raised noise inside two short windows
        sigma = 0.15
        if (30.0 <= t < 33.0) or (90.0 <= t < 92.0):
            sigma = 0.9
        v += rng.gauss(0.0, sigma)
        if rng.random() < 0.002:  # single-tick outliers
            v += rng.choice([-1.0, 1.0]) * rng.uniform(2.0, 4.0)
        x.append(v)
    return x


class Deadband:
    def __init__(self, abs_, rel):
        self.abs, self.rel, self.last = abs_, rel, None

    def prime(self, v):
        self.last = v

    def offer(self, v):
        if self.last is None:
            self.last = v
            return True
        thr = max(self.abs, self.rel * abs(self.last))
        if abs(v - self.last) >= thr:
            self.last = v
            return True
        return False


class Snap:
    def __init__(self, step, hyst, confirm):
        self.step, self.hyst, self.confirm = step, hyst, confirm
        self.level, self.pending = None, None

    def prime(self, v):
        self.level = math.floor(v / self.step)
        self.pending = None

    def observe(self, v):
        if self.level is None:
            self.prime(v)
            return None
        lvl = self.level
        up = (lvl + 1) * self.step + self.hyst
        down = lvl * self.step - self.hyst
        cand = None
        if v >= up:
            tgt = math.floor((v - self.hyst) / self.step)
            if tgt > lvl:
                cand = ("up", tgt)
        elif v <= down:
            tgt = math.floor(v / self.step)
            if tgt < lvl:
                cand = ("down", tgt)
        if cand is None:
            self.pending = None
            return None
        if self.confirm and self.pending != cand[0]:
            self.pending = cand[0]
            return None
        self.pending = None
        self.level = cand[1]
        return cand


def run_snap(x):
    """Returns (records, n_bytes). records: list of (tick, value)."""
    db, snap = Deadband(DB_ABS, DB_REL), Snap(STEP, HYST, CONFIRM)
    db.prime(x[0])
    snap.prime(x[0])
    last_event = 0
    records = []
    for i, v in enumerate(x):
        if i == 0:
            continue
        c = snap.observe(v)
        if c is not None:
            records.append((i, v))
            last_event = i
            continue
        if snap.pending is not None:
            continue
        if db.offer(v):
            records.append((i, v))
            last_event = i
            continue
        if i - last_event >= HEARTBEAT_TICKS:
            records.append((i, v))
            last_event = i
    return records, len(records) * RECORD_BYTES


def zoh_on_grid(records, native_first, grid_hz=FIXED_HZ):
    """Zero-order-hold reconstruction of the snap stream on a grid.
    The receiver starts from the first native sample (baseline frame
    is assumed known out of band, as in the crate's prime())."""
    step = int(FS / grid_hz)
    out = []
    cur = native_first
    ri = 0
    rec = sorted(records)
    for g in range(0, N, step):
        while ri < len(rec) and rec[ri][0] <= g:
            cur = rec[ri][1]
            ri += 1
        out.append(cur)
    return out  # grid_hz samples per second


def rolling_variance_edges(sig, grid_hz, win_s=3.0, thr=0.06):
    """Causal rolling-variance presence detector. Returns the list of
    rising-edge times (s) where variance crosses thr from below."""
    w = int(win_s * grid_hz)
    edges = []
    above = False
    buf = []
    for i, v in enumerate(sig):
        buf.append(v)
        if len(buf) > w:
            buf.pop(0)
        if len(buf) == w:
            m = sum(buf) / w
            var = sum((b - m) ** 2 for b in buf) / w
            now = var > thr
            if now and not above:
                edges.append(i / grid_hz)
            above = now
    return edges


def edge_latencies(edges):
    lats = []
    for start, _end in PRESENCE:
        after = [e for e in edges if start <= e <= start + 15.0]
        lats.append(round(after[0] - start, 3) if after else None)
    return lats


def dft_peak(sig, grid_hz, t0, t1, f_lo=0.10, f_hi=0.50):
    seg = sig[int(t0 * grid_hz):int(t1 * grid_hz)]
    n = len(seg)
    mean = sum(seg) / n
    seg = [s - mean for s in seg]
    best_f, best_p = None, -1.0
    k = 1
    while True:
        f = k * grid_hz / n
        if f > f_hi:
            break
        if f >= f_lo:
            re = sum(seg[i] * math.cos(2 * math.pi * f * i / grid_hz) for i in range(n))
            im = sum(seg[i] * math.sin(2 * math.pi * f * i / grid_hz) for i in range(n))
            p = re * re + im * im
            if p > best_p:
                best_p, best_f = p, f
        k += 1
    return round(best_f, 4)


def main():
    x = synth()

    # A) fixed-rate full-frame uplink, decimated to 10 Hz as received
    fixed_sig = x[:: int(FS / FIXED_HZ)]
    fixed_bytes = len(fixed_sig) * FRAME_BYTES

    # B) csi-snap event uplink
    records, snap_bytes = run_snap(x)
    snap_sig = zoh_on_grid(records, x[0])

    fixed_edges = rolling_variance_edges(fixed_sig, FIXED_HZ)
    snap_edges = rolling_variance_edges(snap_sig, FIXED_HZ)

    out = {
        "seed": SEED,
        "duration_s": DUR,
        "native_rate_hz": FS,
        "fixed": {
            "bytes": fixed_bytes,
            "frames": len(fixed_sig),
            "presence_edges_s": fixed_edges,
            "edge_latency_s": edge_latencies(fixed_edges),
            "breathing_peak_hz": dft_peak(fixed_sig, FIXED_HZ, 25.0, 65.0),
        },
        "csi_snap": {
            "bytes": snap_bytes,
            "records": len(records),
            "presence_edges_s": snap_edges,
            "edge_latency_s": edge_latencies(snap_edges),
            "breathing_peak_hz": dft_peak(snap_sig, FIXED_HZ, 25.0, 65.0),
        },
        "true_breathing_hz": BREATH_HZ,
        "bytes_ratio_fixed_over_snap": round(fixed_bytes / snap_bytes, 2),
    }
    print(json.dumps(out, indent=2))


if __name__ == "__main__":
    main()
