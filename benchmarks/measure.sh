#!/bin/bash
# Run rtty-bench across one simulated network, in a disposable container.
# usage: measure.sh <Mbps or Nkbit> <round-trip ms> <loss % each way or burst> [rtty-bench options]
# BUILD selects another directory with rtty and rtty-bench, to compare builds.
set -euo pipefail
here=$(dirname "$(realpath "$0")")
build=$(realpath "${BUILD:-$here/../target/release}")
network=("${@:1:3}")
shift 3

podman build --quiet --tag rtty-benchmarks "$here" >/dev/null
exec podman run --rm --network none --cap-add NET_ADMIN,SYS_ADMIN \
    --env RATES --env OUTAGE \
    --sysctl net.ipv4.ip_forward=1 --volume "$build:/rtty:ro" \
    rtty-benchmarks "${network[@]}" \
    rtty-bench --host server --log /dev/stderr "$@"
