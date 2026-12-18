"""Convert Rapfi's classical freestyle model into a Tengen weights file.

Usage: python3 scripts/rapfi_weights.py MODEL.bin BASE_WEIGHTS.txt OUT.txt [RULE]

RULE is freestyle (the default) or standard: which of the model's tables,
blends and readout knots to convert (renju's need a table per colour,
which Tengen's weights cannot hold yet).

MODEL.bin is a Rapfi classical model (LZ4 stream, e.g. model260809.bin from
https://github.com/dhbloo/rapfi). The move-ordering tables are Rapfi's
too (its classical move picker's scores and cross table); BASE_WEIGHTS.txt
supplies only the options set by hand (forbidden_value, forbidden_order),
which are kept. Needs the lz4 package.

Tengen's line patterns are Rapfi's, in the same order, so pattern codes
match one to one. The tables stay in Rapfi's raw units, with the scaling
factor as Tengen's `unit` (in millionths, like the readout knots then):
Tengen blends and reads out the raw value as
Rapfi does and converts only the result. Freestyle never makes an overline
pattern (OL); the other rules, which use these weights too unless they
have their own, get OL valued as a dead line.
"""
import itertools
import struct
import sys

import lz4.frame

PATTERNS = ["DEAD", "OL", "B1", "F1", "B2", "F2", "F2A", "F2B", "B3", "B3S", "F3", "F3S",
            "B4", "B4S", "F4", "F5"]
# Rapfi's freestyle blend of the current pattern value, the one before the last
# move and the threat term (eval/eval.cpp), and its value readout knots
# (value_readout_knots in config.toml), which the model file does not hold.
BLEND = {"freestyle": [149, 106, 267], "standard": [155, 116, 268]}
READOUT = {
    "freestyle": [0.0, 0.6655556577647762, 1.3147595695713945, 2.6539860186512536,
                  4.91760799866031, 7.3644430081849706],
    "standard": [0.0, 0.5376945460648732, 1.2355266357499173, 2.82156114592412,
                 5.68564079623083, 7.323674507742356],
}
# The model's table slot for each rule (renju has one per colour after).
SLOT = {"freestyle": 0, "standard": 1}
# Rapfi's freestyle blend of a cell's self-attack, self-defence, opponent-attack
# and opponent-defence scores into its move score, in 256ths
# (ClassicalPolicyBlendWeights in eval/classicalpolicy.h).
POLICY_BLEND = {"freestyle": [235, 264, -25, 121], "standard": [292, 265, 14, 16]}
# Rapfi's Pattern4 values without its FORBID, as stored in the model's cross
# table, and Tengen's Pattern4 count (with Forbidden after None).
CROSS_PATTERNS, PATTERN4_COUNT = 13, 14


def codes(n):
    """Return {sorted 4-tuple: code} in lexicographic multiset order."""
    out = {}
    for t in itertools.combinations_with_replacement(range(n), 4):
        out[t] = len(out)
    return out


def main(model, base, out, rule="freestyle"):
    slot = SLOT[rule]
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
    # Freestyle's table never sees an overline (it makes five there), so
    # overline codes take the dead line's value; standard's has its own.
    fold = (lambda p: dead if p == ol else p) if rule == "freestyle" else (lambda p: p)
    pcode = [0] * pn
    for t, c in rc.items():
        pcode[c] = ev[rc[tuple(sorted(fold(p) for p in t))]]
    threat = [0] * 8192
    for m in range(8192):
        b = lambda i: (m >> i) & 1
        r = (b(12) << 0 | b(0) << 1 | b(6) << 2 | (b(1) | b(2)) << 3 | b(3) << 4
             | b(4) << 5 | b(5) << 6 | (b(7) | b(8)) << 7 | b(9) << 8 | b(10) << 9
             | b(11) << 10)
        threat[m] = th[r]
    # Move ordering: Rapfi's per-cell attack and defence scores, blended as
    # its move picker does, and its cross table of the two sides' Pattern4
    # by context. The quiet and forbidden rows stay zero.
    off += 4 * 2048 * 2
    scores = struct.unpack_from(f"<{4 * pn * 2}h", data, off)
    own = lambda c: scores[2 * (slot * pn + c)]
    opp = lambda c: scores[2 * (slot * pn + c) + 1]
    w_sa, w_sd, w_oa, w_od = POLICY_BLEND[rule]
    # Overline codes take the dead line's scores, as in pcode above: Rapfi's
    # freestyle tables never see one, but the other rules use these tables.
    as_dead = [rc[tuple(sorted(fold(p) for p in t))] for t in sorted(rc, key=rc.get)]
    policy_own = [round((w_sa * own(as_dead[c]) + w_od * opp(as_dead[c])) / 256) for c in range(pn)]
    policy_opp = [round((w_sd * opp(as_dead[c]) + w_oa * own(as_dead[c])) / 256) for c in range(pn)]
    off += 4 * pn * 4
    assert data[off:off + 8] == b"RFCLMOD1", "no move-ordering block in the model"
    header = struct.unpack_from("<6I", data, off + 8)
    assert (header[2], header[3], header[5]) == (4, 5, CROSS_PATTERNS), header
    contexts = header[3]
    cross = struct.unpack_from(f"<{4 * contexts * CROSS_PATTERNS ** 2}h", data, off + 32)
    to_p4 = lambda i: i + (i >= 1)  # skip Tengen's Forbidden
    policy_cross = [0] * (6 * PATTERN4_COUNT ** 2)
    i = slot * contexts * CROSS_PATTERNS ** 2
    for ctx in range(contexts):
        for s in range(CROSS_PATTERNS):
            for o in range(CROSS_PATTERNS):
                policy_cross[(ctx * PATTERN4_COUNT + to_p4(s)) * PATTERN4_COUNT + to_p4(o)] = cross[i]
                i += 1
    # Options set by hand (forbidden_value, forbidden_order) carry over.
    keep = [l for l in open(base).read().splitlines()
            if l.split(" ", 1)[0] in ("forbidden_value", "forbidden_order")]
    with open(out, "w") as f:
        f.write(f"# {rule.capitalize()} evaluation converted from Rapfi's classical model\n")
        f.write("# (https://github.com/dhbloo/rapfi, GPL-3.0) by scripts/rapfi_weights.py,\n")
        f.write(f"# in Rapfi's raw units (scaling factor {sf:.5f}).\n")
        f.write("pcode " + " ".join(map(str, pcode)) + "\n")
        f.write("pcode_late " + " ".join(map(str, pcode)) + "\n")
        f.write("threat " + " ".join(map(str, threat)) + "\n")
        f.write("policy_own " + " ".join(map(str, policy_own)) + "\n")
        f.write("policy_opp " + " ".join(map(str, policy_opp)) + "\n")
        f.write("policy_cross " + " ".join(map(str, policy_cross)) + "\n")
        f.write("blend " + " ".join(map(str, BLEND[rule])) + "\n")
        f.write("readout " + " ".join(str(round(1e6 * x)) for x in READOUT[rule]) + "\n")
        f.write(f"unit {round(1e6 * sf)}\n")
        for l in keep:
            f.write(l + "\n")
    print("scale", sf, "pcode range", min(pcode), max(pcode), "threat range", min(threat), max(threat))


if __name__ == "__main__":
    main(*sys.argv[1:5])
