#!/bin/bash
# Compare SSH, Mosh and RTTY across networks, then write summary.csv.
# usage: sweep.sh [raw.csv]   (an existing raw file is resumed)
set -euo pipefail
cd "$(dirname "$0")"
raw=$(realpath "${1:-raw.csv}")
if [[ $# == 0 && -s $raw ]]; then
    echo 'raw.csv already exists. Pass its name explicitly to resume, or choose a new file.' >&2
    exit 1
fi
rounds=4
# Rotate the order, so that no client always goes first.
orders=(ssh,mosh,rtty mosh,rtty,ssh rtty,ssh,mosh)

# workload, keys, keys per second
type="type 80 8" scroll="scroll 90 30" page="page 60 30" busy="busy 40 8"
# Each run is a workload, then Mbps, round-trip ms and loss %.
runs=()
for mbps in 1 2 5 10 20 50 100; do runs+=("$page $mbps 50 0"); done
for loss in 0 1 2 5 10; do runs+=("$type 20 50 $loss" "$scroll 20 50 $loss"); done
for network in "100 10 0" "10 50 1" "2 100 5"; do
    for workload in "$type" "$scroll" "$page" "$busy"; do runs+=("$workload $network"); done
done

cpu() { awk '/^cpu / { print $5, $2 + $3 + $4 + $5 + $6 + $7 + $8 + $9 }' /proc/stat; }

# Accept a complete series or one explicit failure per client. Never resume
# from a truncated cell, nor silently pool partial runs with successful ones.
validate() {
    awk -F, -v clients="$clients" -v keys="$keys" '
        BEGIN { n = split(clients, expected, ","); i = 1; key = 0 }
        NF != 3 || i > n || $1 != expected[i] || $2 != key { exit 1 }
        $3 == "failed" && key == 0 { i++; next }
        $3 !~ /^[0-9]+[.][0-9]+$/ { exit 1 }
        ++key > keys { i++; key = 0 }
        END { if (i != n + 1) exit 1 }' "$out/keys" || {
        echo "invalid or incomplete results for $label" >&2
        exit 1
    }
}

touch "$raw"
out=$(mktemp -d)
trap 'rm -r "$out"' EXIT
for ((round = 1; round <= rounds; round++)); do
    for ((i = 0; i < ${#runs[@]}; i++)); do
        read -r workload keys rate mbps rtt loss <<<"${runs[i]}"
        clients=${orders[(round + i) % 3]}
        [ "$workload" = type ] && clients+=,rtty-predict
        label="$round,$workload,$mbps,$rtt,$loss"
        if grep "^$label," "$raw" | cut -d, -f6- >"$out/keys"; then
            validate
            continue
        fi
        while true; do
            read -r idle0 all0 < <(cpu)
            status=0
            ./measure.sh "$mbps" "$rtt" "$loss" --workload "$workload" --keys "$keys" \
                --rate "$rate" --clients "$clients" \
                >"$out/report" 2>"$out/log" || status=$?
            read -r idle1 all1 < <(cpu)
            idle=$(((idle1 - idle0) * 100 / (all1 - all0)))
            # Other work on this machine would show up as latency.
            [ "$idle" -ge 70 ] && break
            echo "machine busy ($idle% idle), trying again"
            sleep 20
        done
        echo "$label ($idle% idle)"
        cat "$out/report"
        # A client that fails is a result. Having no results at all is not.
        if ((status != 0)) && ! grep -q ',0,failed$' "$out/log"; then
            cat "$out/log" >&2
            exit "$status"
        fi
        grep -E '^[a-z-]+,[0-9]+,' "$out/log" >"$out/keys" || { cat "$out/log" >&2; exit 1; }
        validate
        sed "s/^/$label,/" "$out/keys" >>"$raw"
    done
done

# Pool all rounds, then take nearest-rank percentiles. Key 0 holds the time to
# a ready prompt, which is reported as a workload of its own.
{
    echo workload,mbps,rtt_ms,loss_percent,client,samples,p50_ms,p95_ms,failed_runs
    awk -F, -v OFS=, '$7 > 0 || $8 == "failed" { print $2, $3, $4, $5, $6, $8 }
        $7 == 0 && $2 == "type" { print "start", $3, $4, $5, $6, $8 }' "$raw" |
        sort -t, -k1,1 -k2,2n -k3,3n -k4,4n -k5,5 -k6,6g |
        awk -F, '
            function rank(p, i) { i = int((n * p + 99) / 100); return v[i] }
            function ms(p) { return n ? sprintf("%.1f", rank(p)) : "" }
            function flush() { if (n || failed) print key "," n "," ms(50) "," ms(95) "," failed }
            { k = $1 "," $2 "," $3 "," $4 "," $5 }
            k != key { flush(); key = k; n = failed = 0 }
            $6 == "failed" { failed++; next }
            { v[++n] = $6 }
            END { flush() }'
} >summary.csv
