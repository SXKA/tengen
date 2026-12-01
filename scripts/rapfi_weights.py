"""Convert one rule of Rapfi's classical model into a Tengen weights file.

Usage: python3 scripts/rapfi_weights.py MODEL.bin BASE_WEIGHTS.txt OUT.txt [SLOT]

SLOT is Rapfi's table: 0 freestyle (the default), 1 standard, 2 renju for
Black, 3 renju for White.

MODEL.bin is a Rapfi classical model (LZ4 stream, e.g. model260809.bin from
https://github.com/dhbloo/rapfi); BASE_WEIGHTS.txt supplies the move-ordering
tables, which are kept. Needs the lz4 package.

Tengen's line patterns are Rapfi's, in the same order, so pattern codes
match one to one. The tables stay in Rapfi's raw units, with the scaling
factor as Tengen's `unit` (in millionths, like the readout knots then):
Tengen blends and reads out the raw value as Rapfi does and converts only
the result. Freestyle never makes an overline pattern (OL); the caro rules,
which use the freestyle weights, neither, but any other rule given them
gets OL valued as a dead line.
"""
import itertools
import struct
import sys

import lz4.frame

PATTERNS = ["DEAD", "OL", "B1", "F1", "B2", "F2", "F2A", "F2B", "B3", "B3S", "F3", "F3S",
            "B4", "B4S", "F4", "F5"]
# Rapfi's blend of the current pattern value, the one before the last move and
# the threat term (ClassicalValueBlendWeights in eval/eval.cpp), and its value
# readout knots (value_readout_knots* in config.toml), per table; the model
# file holds neither.
BLEND = [[149, 106, 267], [155, 116, 268], [137, 122, 263], [138, 125, 261]]
READOUT = [
    [0.0, 0.6655556577647762, 1.3147595695713945, 2.6539860186512536, 4.91760799866031, 7.3644430081849706],
    [0.0, 0.5376945460648732, 1.2355266357499173, 2.82156114592412, 5.68564079623083, 7.323674507742356],
    [0.0, 0.5396545700569862, 1.1969488359289335, 2.773769303482245, 5.6805632983918555, 8.580906646954922],
    [0.0, 0.5407858527740186, 1.1381487167274864, 2.721783913646255, 5.6300009341782165, 8.7169953036721],
]
SLOT_NAMES = ["Freestyle", "Standard", "Renju (Black)", "Renju (White)"]


def codes(n):
    """Return {sorted 4-tuple: code} in lexicographic multiset order."""
    out = {}
    for t in itertools.combinations_with_replacement(range(n), 4):
        out[t] = len(out)
    return out


def main(model, base, out, slot=0):
    data = lz4.frame.decompress(open(model, "rb").read())
    sf = struct.unpack_from("<d", data, 0)[0]
    rc = codes(len(PATTERNS))
    pn = len(rc)
    evals = struct.unpack_from(f"<{4 * pn}h", data, 8)
    off = 8 + 8 * pn
    threats = struct.unpack_from(f"<{4 * 2048}h", data, off)
    ev = evals[slot * pn:(slot + 1) * pn]
    th = threats[slot * 2048:(slot + 1) * 2048]
    ol, dead = PATTERNS.index("OL"), PATTERNS.index("DEAD")
    pcode = [0] * pn
    for t, c in rc.items():
        if slot == 0:
            t = tuple(sorted(dead if p == ol else p for p in t))
        pcode[c] = ev[rc[t]]
    threat = [0] * 8192
    for m in range(8192):
        b = lambda i: (m >> i) & 1
        r = (b(12) << 0 | b(0) << 1 | b(6) << 2 | (b(1) | b(2)) << 3 | b(3) << 4
             | b(4) << 5 | b(5) << 6 | (b(7) | b(8)) << 7 | b(9) << 8 | b(10) << 9
             | b(11) << 10)
        threat[m] = th[r]
    keep = [l for l in open(base).read().splitlines()
            if l.split(" ", 1)[0] in ("policy_own", "policy_opp", "policy_cross")]
    with open(out, "w") as f:
        f.write(f"# {SLOT_NAMES[slot]} evaluation converted from Rapfi's classical model\n")
        f.write("# (https://github.com/dhbloo/rapfi, GPL-3.0) by scripts/rapfi_weights.py,\n")
        f.write(f"# in Rapfi's raw units (scaling factor {sf:.5f}).\n")
        f.write("pcode " + " ".join(map(str, pcode)) + "\n")
        f.write("pcode_late " + " ".join(map(str, pcode)) + "\n")
        f.write("threat " + " ".join(map(str, threat)) + "\n")
        for l in keep:
            f.write(l + "\n")
        f.write("blend " + " ".join(map(str, BLEND[slot])) + "\n")
        f.write("readout " + " ".join(str(round(1e6 * x)) for x in READOUT[slot]) + "\n")
        f.write(f"unit {round(1e6 * sf)}\n")
    print("scale", sf, "pcode range", min(pcode), max(pcode), "threat range", min(threat), max(threat))


if __name__ == "__main__":
    main(*sys.argv[1:4], *(int(x) for x in sys.argv[4:5]))
