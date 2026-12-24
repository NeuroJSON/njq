#!/usr/bin/env python3
# Copyright (c) 2026 Qianqian Fang. All rights reserved.
# Dual-licensed under BSD-3-Clause or GPL-3.0-or-later.
"""Benchmark njq against a reference jq on the same programs and data.

    python3 bench/bench.py [--jq JQ] [--jq-label NAME] [--njq NJQ] [--runs N] [--scale S]
                           [--work DIR] [--md FILE]

The datasets are generated with njq, deterministically (--scale multiplies
their size): an array of records as JSON and BJData, the same records as
JSON Lines, a large array of numbers as JSON and as a typed BJData array,
and map features whose coordinates have more digits than a double holds. Each case runs once to warm up and then --runs times; the table
gives the median wall time and the largest peak memory (RSS) of each tool,
and whether their outputs are identical. Rows marked "njq only" read the
binary copy of the data, which jq cannot read.
"""

import argparse
import hashlib
import os
import platform
import resource
import statistics
import subprocess
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)

# the type of each member and item, items' types joined: many small calls
SHAPE = """
def join_types($a; $b):
  if $a == null or $a == $b then $b
  elif ($a | type) == "object" and ($b | type) == "object" then
    reduce ((($a | keys) + ($b | keys)) | unique)[] as $k ({}; .[$k] = join_types($a[$k]; $b[$k]))
  elif ($a | type) == "array" and ($b | type) == "array" then [join_types($a[0]; $b[0])]
  else "any" end;
def shape:
  if type == "object" then map_values(shape)
  elif type == "array" then [reduce .[] as $x (null; join_types(.; $x | shape))]
  else type end;
shape"""

# name, data file, program, extra arguments
CASES = [
    ("parse and print", "records.json", ".", []),
    ("compact print", "records.json", ".", ["-c"]),
    ("length", "records.json", "length", []),
    ("select / filter", "records.json", "map(select(.v > 500)) | length", []),
    ("sum a field", "records.json", "map(.v) | add", []),
    ("sort_by", "records.json", "sort_by(.v) | .[0].id, .[-1].id", []),
    ("group_by", "records.json", "group_by(.nested.a.b) | map(length)", []),
    ("unique_by", "records.json", "unique_by(.name[0:3]) | length", []),
    ("build objects (reduce)", "records.json", "reduce .[] as $x ({}; .[$x.name[0:3]] += 1) | length", []),
    ("from_entries", "records.json", "map({key: .name, value: .id}) | from_entries | length", []),
    ("regex test", "records.json", "[.[] | select(.name | test(\"7[0-9]$\"))] | length", []),
    ("string ops", "records.json", "map(.tags | join(\",\") | ascii_upcase) | add | length", []),
    ("paths", "records.json", "[paths] | length", []),
    ("tojson", "records.json", "tojson | length", []),
    ("update |=", "records.json", "map(.v |= . * 2) | map(.v) | max", []),
    ("del", "records.json", "del(.[].tags) | length", []),
    ("to_entries", "records.json", "[.[] | to_entries[] | .key] | length", []),
    ("JSON Lines, stream", "records.jsonl", "select(.v > 900) | .id", ["-c"]),
    ("JSON Lines, slurp", "records.jsonl", "length", ["-s"]),
    ("JSON Lines, first", "records.jsonl", "first(inputs) | .id", ["-n"]),
    ("--stream, all events", "records.json", "select(length == 2)", ["-c", "--stream"]),
    ("--stream, first match", "records.json",
     "first(inputs | select(.[0] == [1000, \"id\"])) | .[1]", ["-n", "--stream"]),
    ("numbers: add", "numbers.json", "add", []),
    ("numbers: min/max", "numbers.json", "min, max", []),
    ("numbers: map", "numbers.json", "map(. * 2) | length", []),
    ("long decimals: length", "geo.json", ".features | length", []),
    ("long decimals: print", "geo.json", ".", ["-c"]),
    ("long decimals: bounds", "geo.json", "[.features[].geometry.coordinates[][0]] | min, max", []),
    ("type inference, records", "records.json", SHAPE, []),
    ("type inference, geo", "geo.json", SHAPE, []),
]

# njq on the binary copy of the data: name, file, program, args
NJQ_ONLY = [
    ("records (BJData): select", "records.bjd", "map(select(.v > 500)) | length", []),
    ("records (BJData): group_by", "records.bjd", "group_by(.nested.a.b) | map(length)", []),
    ("numbers (typed BJData): add", "numbers.bjd", "add", []),
    ("numbers (typed BJData): min/max", "numbers.bjd", "min, max", []),
    ("numbers (typed BJData): map", "numbers.bjd", "map(. * 2) | length", []),
]


def limit_memory():
    # no case may take more than 8 GB of address space
    resource.setrlimit(resource.RLIMIT_AS, (8 << 30, 8 << 30))


def run(cmd, cwd):
    """Wall time (s), peak RSS (MB) and the output's digest of one run."""
    t0 = time.perf_counter()
    p = subprocess.Popen(cmd, cwd=cwd, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                         preexec_fn=limit_memory)
    h = hashlib.sha256()
    for chunk in iter(lambda: p.stdout.read(1 << 20), b""):
        h.update(chunk)
    err = p.stderr.read()
    _, status, ru = os.wait4(p.pid, 0)
    p.returncode = os.waitstatus_to_exitcode(status)
    dt = time.perf_counter() - t0
    if p.returncode != 0:
        return dt, ru.ru_maxrss / 1024, "exit %d: %s" % (p.returncode, err.decode()[:120])
    return dt, ru.ru_maxrss / 1024, h.hexdigest()


def measure(cmd, cwd, runs):
    run(cmd, cwd)  # warm the page cache
    times, mem, digest = [], 0.0, None
    for _ in range(runs):
        dt, rss, d = run(cmd, cwd)
        times.append(dt)
        mem = max(mem, rss)
        digest = d
    return statistics.median(times), mem, digest


def write_geo(f, n):
    """Write map features with coordinates of 18 digits, a feature at a time:
    a child's peak memory is never less than ours was when it started."""
    x = 1

    def digits(k):
        nonlocal x
        x = (x * 6364136223846793005 + 1442695040888963407) % (1 << 64)
        return "%0*d" % (k, (x >> 4) % 10 ** k)

    def feature(i):
        points = ", ".join("[ -122.%s1, 37.%s1, 0.0 ]" % (digits(14), digits(14)) for _ in range(5 + i % 4))
        return ('{ "type": "Feature", "properties": { "LOT": "%06d", "STREET": "S%d", "TYPE": %s }, '
                '"geometry": { "type": "Polygon", "coordinates": [ %s ] } }'
                % (i, i % 997, "null" if i % 5 == 0 else '"ST"', points))

    f.write('{ "type": "FeatureCollection", "features": [\n')
    for i in range(n):
        f.write((",\n" if i else "") + feature(i) + "\n")
    f.write("] }\n")


def generate(njq, work, scale):
    os.makedirs(work, exist_ok=True)
    n = int(200_000 * scale)
    m = int(2_000_000 * scale)
    rec = (
        "[range(%d) | {id: ., name: \"item\\(. * 7919 %% 100000)\", "
        "v: (. * 37 %% 1000 + (. %% 7) / 8), tags: [range(. %% 4) | \"t\\(.)\"], "
        "nested: {a: {b: (. %% 13)}}, ok: (. %% 3 == 0)}]" % n
    )
    files = {
        "records.json": ([njq, "-n", "-c", rec], None),
        "records.jsonl": ([njq, "-c", ".[]", "records.json"], None),
        "records.bjd": ([njq, "-O", "bjd", ".", "records.json"], None),
        "numbers.json": ([njq, "-n", "-c", "[range(%d) | . * 1.5 %% 977]" % m], None),
        "numbers.bjd": ([njq, "-O", "bjd", "ndarray(\"double\")", "numbers.json"], None),
    }
    for name, (cmd, _) in files.items():
        path = os.path.join(work, name)
        if not os.path.exists(path):
            with open(path, "wb") as f:
                subprocess.run(cmd, cwd=work, stdout=f, check=True, preexec_fn=limit_memory)
    path = os.path.join(work, "geo.json")
    if not os.path.exists(path):
        with open(path, "w") as f:
            write_geo(f, int(50_000 * scale))
    return {k: os.path.getsize(os.path.join(work, k)) for k in [*files, "geo.json"]}


def version(tool):
    out = subprocess.run([tool, "--version"], capture_output=True, text=True)
    return (out.stdout or out.stderr).strip() or "?"


def main():
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    ap.add_argument("--jq", default="jq")
    ap.add_argument("--njq", default=os.path.join(ROOT, "target", "release", "njq"))
    ap.add_argument("--runs", type=int, default=5)
    ap.add_argument("--scale", type=float, default=1.0)
    ap.add_argument("--work", default=os.path.join(ROOT, "target", "bench"))
    ap.add_argument("--md", help="also write the table to this file")
    ap.add_argument("--jq-label", help="the reference jq's name in the table (default: its --version)")
    a = ap.parse_args()

    njq = os.path.abspath(a.njq)
    sizes = generate(njq, a.work, a.scale)
    lines = [
        "%s vs %s, on %s (%s, %d CPUs), median of %d runs" % (
            version(njq), a.jq_label or version(a.jq), platform.node(), platform.processor() or platform.machine(),
            os.cpu_count(), a.runs),
        "",
        "data: " + ", ".join("%s %.1f MB" % (k, v / 1e6) for k, v in sizes.items()),
        "",
        "| case | jq (s) | njq (s) | speedup | jq MB | njq MB | same output |",
        "|---|---:|---:|---:|---:|---:|:---:|",
    ]
    print("\n".join(lines), flush=True)
    speedups = []
    for name, data, prog, args in CASES:
        jt, jm, jd = measure([a.jq] + args + [prog, data], a.work, a.runs)
        nt, nm, nd = measure([njq] + args + [prog, data], a.work, a.runs)
        same = "yes" if jd == nd and len(jd) == 64 else "NO"
        if len(jd) != 64:
            same = "jq failed"
        sp = jt / nt
        speedups.append(sp)
        row = "| %s | %.3f | %.3f | %.2fx | %.0f | %.0f | %s |" % (name, jt, nt, sp, jm, nm, same)
        lines.append(row)
        print(row, flush=True)
    geo = statistics.geometric_mean(speedups)
    lines.append("| **geometric mean** | | | **%.2fx** | | | |" % geo)
    print(lines[-1])
    lines += ["", "njq on the binary (BJData) copy of the same data; jq cannot read it:", "",
              "| case | njq (s) | njq MB | same output as from JSON |", "|---|---:|---:|:---:|"]
    print("\n".join(lines[-5:]), flush=True)
    for name, data, prog, args in NJQ_ONLY:
        nt, nm, nd = measure([njq] + args + [prog, data], a.work, a.runs)
        jsonf = data.replace(".bjd", ".json")
        _, _, ref = run([njq] + args + [prog, jsonf], a.work)
        row = "| %s | %.3f | %.0f | %s |" % (name, nt, nm, "yes" if nd == ref else "NO")
        lines.append(row)
        print(row, flush=True)
    if a.md:
        with open(a.md, "w") as f:
            f.write("\n".join(lines) + "\n")
    return 0


if __name__ == "__main__":
    sys.exit(main())
