#!/bin/bash
# Run a command on a client that reaches "server" through a simulated router.
# Downlink in Mbps or with a kbit suffix. Loss is a percentage per direction
# or "burst" for correlated loss on the client-to-server path only.
set -euo pipefail
mbps=$1 rtt=$2 loss=$3
shift 3

# This container is the router. The client and server get their own networks.
unshare --net sleep infinity & client=$!
unshare --net sleep infinity & server=$!
trap 'kill $client $server' EXIT
until [ "$(readlink /proc/$client/ns/net)" != "$(readlink /proc/self/ns/net)" ] &&
    [ "$(readlink /proc/$server/ns/net)" != "$(readlink /proc/self/ns/net)" ]; do
    sleep 0.01
done
on() { nsenter --target "$1" --net "${@:2}"; }

connect() { # <router interface> <namespace> <subnet>
    ip link add "$1" type veth peer name eth0 netns "$2"
    ip address add "$3.1/24" dev "$1"
    on "$2" ip address add "$3.2/24" dev eth0
    ip link set "$1" up
    on "$2" ip link set lo up
    on "$2" ip link set eth0 up
    on "$2" ip route add default via "$3.1"
    # Real links carry packets, not 64 KiB segments.
    ethtool -K "$1" tso off gso off gro off >/dev/null
    on "$2" ethtool -K eth0 tso off gso off gro off >/dev/null
}
connect client "$client" 10.0.1
connect server "$server" 10.0.2

# Server output is rate limited with a 100 ms queue. The delay is applied on
# the way up, which leaves the round trip unchanged.
case $mbps in
    *kbit) kbps=${mbps%kbit} ;;
    *) kbps=$((mbps * 1000)) ;;
esac
downlink() { # add|change, kbit/s
    local bytes=$(($2 * 125))
    # Keep room for at least three full packets even below 360 kbit/s.
    tc qdisc "$1" dev client root tbf rate "${2}kbit" \
        burst "$((bytes / 500 > 3000 ? bytes / 500 : 3000))" \
        limit "$((bytes / 10 > 4500 ? bytes / 10 : 4500))"
}
downlink add "$kbps"
uplink=()
if [[ $loss == burst ]]; then
    # Enter a complete outage with probability 2%, leave with probability 40%.
    # Mean run: 2.5 lost packets. Long-run uplink loss: about 4.8%.
    uplink=(loss gemodel 2% 40% 100% 0%)
    loss=0
fi
tc qdisc add dev server root netem delay "${rtt}ms" "${uplink[@]}" limit 100000
# Drop at the router, so that neither sender learns about a loss locally.
nft add table inet link
nft add chain inet link forward '{ type filter hook forward priority 0; }'
if [ "$loss" != 0 ]; then
    nft add rule inet link forward numgen random mod 1000 \< "$((loss * 10))" drop
fi

mkdir -p /run/sshd
on "$server" /usr/sbin/sshd
first_key() { until [[ -f $RTTY_BENCH_START ]]; do sleep .005; done; }
# Optional downlink changes: seconds since the previous event and new kbit/s.
# Use one client so the start marker identifies a single navigation burst.
if [[ -n ${RATES:-} ]]; then
    read -ra steps <<<"$RATES"
    for step in "${steps[@]}"; do
        [[ $step =~ ^[0-9]+([.][0-9]+)?:[1-9][0-9]*$ ]] || { echo "expected seconds:kbit, got $step" >&2; exit 1; }
    done
    export RTTY_BENCH_START=/run/first-key
    (
        first_key
        for step in "${steps[@]}"; do
            sleep "${step%:*}"
            downlink change "${step#*:}"
            echo "downlink: ${step#*:}kbit"
        done
    ) & changes=$!
fi
# Optional outage: seconds after the first key, then its length in seconds.
if [[ -n ${OUTAGE:-} ]]; then
    [[ $OUTAGE =~ ^[0-9.]+:[0-9.]+$ ]] || { echo "expected start:seconds, got $OUTAGE" >&2; exit 1; }
    export RTTY_BENCH_START=/run/first-key
    (
        first_key
        sleep "${OUTAGE%:*}"
        nft add table inet outage
        nft add chain inet outage forward '{ type filter hook forward priority 0; policy drop; }'
        sleep "${OUTAGE#*:}"
        nft delete table inet outage
        echo "outage over"
    ) & outage=$!
fi
on "$client" "$@" || status=$?
if [[ -n ${outage:-} ]] && kill "$outage" 2>/dev/null; then
    echo 'client exited before the outage was over' >&2
    status=${status:-1}
fi
if [[ -n ${changes:-} ]]; then
    if kill "$changes" 2>/dev/null; then
        echo 'client exited before all downlink changes' >&2
        status=${status:-1}
    fi
    wait "$changes" || status=${status:-1}
fi
# Egress counters include setup, headers, retransmissions and all clients in this run.
for dev in client server; do
    tc -s qdisc show dev "$dev" | awk -v dev="$dev" '$1 == "Sent" {print "to", dev ":", $2, "bytes,", $4, "packets"}'
done
exit "${status:-0}"
