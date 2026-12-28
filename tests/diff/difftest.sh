#!/bin/sh
# Copyright (c) 2026 Qianqian Fang. All rights reserved.
# Dual-licensed under BSD-3-Clause or GPL-3.0-or-later.
#
# Differential test: run every program of programs.txt through a reference
# jq and through njq on the same JSON, and compare outputs and exit codes.
# Then check that njq gives the same results on the BJData and MessagePack
# copies of the data, and (when pybj is found) that pybj reads njq's BJData
# as the same value.
#
#   tests/diff/difftest.sh [JQ [NJQ]]      defaults: jq, target/release/njq
#
# Known differences between older versions of jq and jq 1.8.2, and so njq, are
# listed in known.txt (one program per line); they are reported, not failed.
# The exit status is the number of unexpected differences (at most 255).

here=$(cd "$(dirname "$0")" && pwd)
JQ=${1:-jq}
NJQ=${2:-$here/../../target/release/njq}
work=${TMPDIR:-/tmp}/njq-diff.$$
mkdir -p "$work" || exit 2
trap 'rm -rf "$work"' EXIT
ulimit -v 4000000 2>/dev/null

"$JQ" -n '[range(500) | {id: ., name: "n\(.)", v: (. * 0.37),
    tags: [range(. % 4) | tostring], nested: {a: {b: (. % 7)}}}]' > "$work/data.json" || exit 2
"$NJQ" -O bjd . "$work/data.json" > "$work/data.bjd" || exit 2
"$NJQ" -O msgpack . "$work/data.json" > "$work/data.msgpack" || exit 2

bad=0
known=0
n=0
while IFS= read -r prog; do
    [ -z "$prog" ] && continue
    n=$((n + 1))
    "$JQ" -c "$prog" "$work/data.json" > "$work/want" 2>/dev/null
    wrc=$?
    "$NJQ" -c "$prog" "$work/data.json" > "$work/got" 2>/dev/null
    grc=$?
    # input_filename names the file, which is the same for both
    if [ $wrc -ne $grc ] || ! cmp -s "$work/want" "$work/got"; then
        if grep -qxF -- "$prog" "$here/known.txt" 2>/dev/null; then
            known=$((known + 1))
        else
            bad=$((bad + 1))
            echo "DIFF: $prog"
            echo "  jq  ($wrc): $(head -c 200 "$work/want")"
            echo "  njq ($grc): $(head -c 200 "$work/got")"
        fi
    fi
    case $prog in *input_filename*) continue ;; esac
    for f in bjd msgpack; do
        "$NJQ" -c "$prog" "$work/data.$f" > "$work/bin" 2>/dev/null
        if [ $? -ne $grc ] || ! cmp -s "$work/got" "$work/bin"; then
            bad=$((bad + 1))
            echo "BINARY ($f): $prog"
            echo "  json: $(head -c 200 "$work/got")"
            echo "  $f: $(head -c 200 "$work/bin")"
        fi
    done
done < "$here/programs.txt"

pybj=${PYBJ:-$here/../../../pybj}
if [ -d "$pybj/bjdata" ]; then
    python3 -I - "$pybj" "$work/data.bjd" "$work/data.json" <<'EOF' || bad=$((bad + 1))
import json, sys
sys.path.insert(0, sys.argv[1])
import bjdata
with open(sys.argv[2], "rb") as f:
    b = bjdata.load(f)
with open(sys.argv[3]) as f:
    j = json.load(f)
if b != j:
    print("PYBJ: pybj reads njq's BJData as a different value")
    sys.exit(1)
EOF
else
    echo "(pybj not found at $pybj: skipped)"
fi

echo "$n programs: $bad unexpected differences, $known known"
[ $bad -gt 255 ] && bad=255
exit $bad
