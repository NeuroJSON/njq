#!/usr/bin/env python3
# Copyright (c) 2026 Qianqian Fang. All rights reserved.
# Dual-licensed under BSD-3-Clause or GPL-3.0-or-later.
"""How much binary JSON speeds njq up: the same data as JSON, BJData and
MessagePack, the same programs, each input with JSON output and with output
in its own format.

    python3 bench/formats.py [--njq NJQ] [--runs N] [--scale S] [--work DIR] [--md FILE]

Datasets (generated with njq, deterministic; --scale multiplies them):
records, an array of small objects; numbers, a flat array of doubles; and
volume, a 3-D array of 8-bit integers (an image), which BJData stores as one
typed block. For each program the table gives the median wall time of
JSON->JSON, and for BJData and MessagePack input their times with JSON
output and with binary output, and the speedup over JSON->JSON. Every
combination must give the same result: JSON outputs byte for byte, binary
outputs after converting them back to JSON.
"""

import argparse
import hashlib
import os
import resource
import statistics
import subprocess
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)

# dataset, case name, program
CASES = [
    ("records", "identity (convert)", "."),
    ("records", "select", "map(select(.v > 500))"),
    ("records", "update", "map(.v |= . * 2)"),
    ("records", "group_by + count", "group_by(.nested.a.b) | map(length)"),
    ("records", "sum a field", "map(.v) | add"),
    ("numbers", "identity (convert)", "."),
    ("numbers", "add", "add"),
    ("numbers", "min, max", "[min, max]"),
    ("numbers", "map(. * 2)", "map(. * 2)"),
    ("numbers", "slice", ".[1000:2000]"),
    ("volume", "identity (convert)", "."),
    ("volume", "one slice", ".[64]"),
    ("volume", "sum", "flatten | add"),
    ("volume", "max", "flatten | max"),
    ("volume", "shape", "[length, (.[0] | length), (.[0][0] | length)]"),
]

FORMATS = [("bjd", "bjd"), ("msgpack", "msgpack")]


def limit_memory():
    resource.setrlimit(resource.RLIMIT_AS, (8 << 30, 8 << 30))


def run(cmd, cwd):
    t0 = time.perf_counter()
    p = subprocess.run(cmd, cwd=cwd, capture_output=True, preexec_fn=limit_memory)
    dt = time.perf_counter() - t0
    if p.returncode != 0:
        raise SystemExit("failed: %s\n%s" % (" ".join(cmd), p.stderr.decode()[:300]))
    return dt, p.stdout


def measure(cmd, cwd, runs):
    run(cmd, cwd)  # warm up
    times, out = [], b""
    for _ in range(runs):
        dt, out = run(cmd, cwd)
        times.append(dt)
    return statistics.median(times), out


def generate(njq, work, scale):
    os.makedirs(work, exist_ok=True)
    n = int(200_000 * scale)
    m = int(2_000_000 * scale)
    side = max(8, int(128 * scale ** (1 / 3)))
    gens = {
        "records.json": [njq, "-n", "-c",
                         "[range(%d) | {id: ., name: \"item\\(. * 7919 %% 100000)\", "
                         "v: (. * 37 %% 1000 + (. %% 7) / 8), tags: [range(. %% 4) | \"t\\(.)\"], "
                         "nested: {a: {b: (. %% 13)}}, ok: (. %% 3 == 0)}]" % n],
        "numbers.json": [njq, "-n", "-c", "[range(%d) | . * 1.5 %% 977]" % m],
        # values 0..255 in a side^3 cube; packed as uint8 in the binary copies
        "volume.json": [njq, "-n", "-c",
                        "[range(%d) as $i | [range(%d) as $j | [range(%d) as $k | ($i * 7 + $j * 3 + $k) %% 256]]]"
                        % (side, side, side)],
    }
    for name, cmd in gens.items():
        path = os.path.join(work, name)
        if not os.path.exists(path):
            with open(path, "wb") as f:
                subprocess.run(cmd, cwd=work, stdout=f, check=True, preexec_fn=limit_memory)
    # the binary copies: typed arrays where the data is numeric and rectangular
    conv = {
        "records": ".",
        "numbers": "ndarray(\"double\")",
        "volume": "ndarray(\"uint8\")",
    }
    for base, prog in conv.items():
        for ext, fmt in FORMATS:
            path = os.path.join(work, "%s.%s" % (base, ext))
            if not os.path.exists(path):
                with open(path, "wb") as f:
                    subprocess.run([njq, "-O", fmt, prog, base + ".json"], cwd=work, stdout=f,
                                   check=True, preexec_fn=limit_memory)
    return {f: os.path.getsize(os.path.join(work, f)) for f in sorted(os.listdir(work))
            if f.split(".")[0] in conv}


def main():
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    ap.add_argument("--njq", default=os.path.join(ROOT, "target", "release", "njq"))
    ap.add_argument("--runs", type=int, default=5)
    ap.add_argument("--scale", type=float, default=1.0)
    ap.add_argument("--work", default=os.path.join(ROOT, "target", "bench-formats"))
    ap.add_argument("--md")
    a = ap.parse_args()
    njq = os.path.abspath(a.njq)
    sizes = generate(njq, a.work, a.scale)

    lines = ["njq on the same data as JSON, BJData and MessagePack; median of %d runs, seconds" % a.runs,
             "",
             "| file | size (MB) |", "|---|---:|"]
    lines += ["| %s | %.2f |" % (f, s / 1e6) for f, s in sizes.items()]
    lines += ["",
              "| data | program | JSON→JSON | BJData→JSON | BJData→BJData | MsgPack→JSON | MsgPack→MsgPack |",
              "|---|---|---:|---:|---:|---:|---:|"]
    print("\n".join(lines), flush=True)
    for data, name, prog in CASES:
        base, ref = measure([njq, "-c", prog, data + ".json"], a.work, a.runs)
        refd = hashlib.sha256(ref).hexdigest()
        cells = ["%.3f" % base]
        for ext, fmt in FORMATS:
            src = "%s.%s" % (data, ext)
            t_json, out = measure([njq, "-c", prog, src], a.work, a.runs)
            ok_json = hashlib.sha256(out).hexdigest() == refd
            t_bin, outb = measure([njq, "-O", fmt, prog, src], a.work, a.runs)
            # the binary output, back to JSON, must equal the JSON result
            back = subprocess.run([njq, "-c", "-I", fmt, "."], input=outb, capture_output=True,
                                  preexec_fn=limit_memory).stdout
            ok_bin = hashlib.sha256(back).hexdigest() == refd
            for t, ok in ((t_json, ok_json), (t_bin, ok_bin)):
                cells.append("%.3f (%.1fx)%s" % (t, base / t, "" if ok else " **DIFFERS**"))
        row = "| %s | %s | %s |" % (data, name, " | ".join(cells))
        lines.append(row)
        print(row, flush=True)
    lines.append("")
    lines.append("(x) = speedup over JSON→JSON for the same program.")
    if a.md:
        with open(a.md, "w") as f:
            f.write("\n".join(lines) + "\n")
    return 0


if __name__ == "__main__":
    sys.exit(main())
