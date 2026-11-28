"""Check a recorded Binance Spot `*-bbo.mpack` file and compare it with the
depth file recorded beside it.

usage: python scripts/check_bbo.py <base>/binance_spot/<symbol>/<date>-bbo.mpack

Each 100 ms depth frame's best prices must equal either the latest book-ticker
state received before it, or one the ticker shows within 300 ms after it (the
two streams are not ordered relative to each other on the wire).
"""
import bisect
import struct
import sys
from pathlib import Path

import msgpack


def read(path):
    out = []
    with open(path, "rb") as f:
        while header := f.read(4):
            (n,) = struct.unpack("<I", header)
            out.append(msgpack.unpackb(f.read(n), raw=False))
    return out


bbo_path = Path(sys.argv[1])
bbo = read(bbo_path)
depth = read(bbo_path.with_name(bbo_path.name.replace("-bbo", "")))
seq = [r["sequence"] for r in bbo]
ts = [r["recv_timestamp"] for r in bbo]
px = [(r["bids"][0][0], r["asks"][0][0]) for r in bbo]
dur = (ts[-1] - ts[0]) / 1e9
changes = sum(1 for a, b in zip(px, px[1:]) if a != b)

print(f"{bbo_path.parent.name}: {len(bbo)} messages in {dur:.1f}s = {len(bbo) / dur:.0f}/s")
print("  one level per side       :", all(len(r["bids"]) == 1 and len(r["asks"]) == 1 for r in bbo))
print("  update ids strictly incr :", all(b > a for a, b in zip(seq, seq[1:])))
print("  ex_timestamp == 0        :", all(r["ex_timestamp"] == 0 for r in bbo))
print("  recv_timestamp ordered   :", all(b >= a for a, b in zip(ts, ts[1:])))
print("  bid < ask, sizes > 0     :", all(
    r["bids"][0][0] < r["asks"][0][0] and r["bids"][0][1] > 0 and r["asks"][0][1] > 0 for r in bbo))
print(f"  best-price changes       : {changes} ({100 * changes / len(bbo):.1f}% of messages)")

before = after = never = 0
for d in depth:
    t = d["recv_timestamp"]
    if t < ts[0] or t > ts[-1] - 3e8 or not d["bids"] or not d["asks"]:
        continue
    top = (d["bids"][0][0], d["asks"][0][0])
    i = bisect.bisect_right(ts, t)
    if i > 0 and px[i - 1] == top:
        before += 1
    elif top in px[i:bisect.bisect_right(ts, t + 3e8)]:
        after += 1
    else:
        never += 1
total = before + after + never
print(f"  depth frames compared    : {total}")
print(f"    equal to latest ticker : {before}")
print(f"    ticker shows it ≤300ms later: {after}")
print(f"    never matched (should be 0) : {never}")
