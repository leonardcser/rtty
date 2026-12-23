# What helps on a slow link?

The two useful levers were sending small recovery packets **only after loss**
and keeping less stale output queued. Neither needs local prediction. Both
preserve native mode's ordered byte stream.

This study predates copying every key and
[compression with history](../docs/how-it-works.md#compression). "Current" means
the build at that time.

## Controlled comparison

Four runs per cell with the same release benchmark and three RTTY builds:
`82fab5d` (stream only), a prototype copying every message up to 1,024 bytes
after 8 ms, and the [current transport](../docs/how-it-works.md#lost-packets).
Each build ran on both ends. All 96 sessions completed. Numbers are milliseconds
from a key to visible progress, pooled across runs. These are separate from the
[client comparison](README.md). The samples within a session are correlated;
small differences and extreme percentiles are not stable estimates.

| Workload | Downlink / RTT / loss | Metric | Stream | Always copy | Current |
| --- | --- | --- | ---: | ---: | ---: |
| Bash | 20 Mbps / 50 ms / 0% | p95 | 50.5 | 50.5 | 50.5 |
| Bash | 20 Mbps / 50 ms / 5% | p95 | 179.6 | 59.5 | 53.5 |
| Line scroll | 20 Mbps / 50 ms / 5% | p95 | 135.2 | 60.4 | 68.1 |
| Line scroll | 20 Mbps / 50 ms / burst | p95 | 101.6 | 78.3 | 101.2 |
| Line scroll | 128 kbit/s / 75 ms / 0% | median | 75.9 | 341.5 | 75.8 |
| Page scroll | 256 kbit/s / 50 ms / 0% | median | 463.6 | 2067.5 | 514.5 |
| Page scroll | 2 Mbps / 100 ms / 5% | p95 | 349.2 | 467.6 | 306.3 |
| Animation | 2 Mbps / 100 ms / 5% | median | 866.6 | 1007.8 | 533.8 |

Loss percentages are independent per direction. `burst` is uplink only: 2%
chance per packet of entering a blackout and 40% of leaving it. The copy can
be lost in the same outage. Even with independent loss, the first loss can
still stall a key: Bash p99 at 5% was 184 ms with both stream-only and current
RTTY. Always copying brought it down to 60 ms but flooded narrow links.

### Traffic and backlog

Mean router egress per session, including login, headers and retransmissions.
This measures what left the router, not just the text or what was offered to
the bottleneck.

| Workload | Stream | Always copy | Current |
| --- | ---: | ---: | ---: |
| Bash, clean, downstream packets | 98 | 191 | 99 |
| Line scroll, 128 kbit/s, downstream KiB | 58.8 | 77.6 | 58.8 |
| Line scroll, 20 Mbps, 5% loss, downstream KiB | 56.3 | 93.1 | 89.3 |
| Same, upstream KiB | 31.2 | 42.2 | 41.4 |
| Page scroll, 256 kbit/s, downstream KiB | 103.1 | 157.3 | 104.7 |

At 256 kbit/s the router dropped 8 to 12 packets per run even with **no injected
loss**. Paging at 30 Hz saturated the queue. QUIC reports congestion losses too,
so extra copies can hurt. Distinguishing queue growth from random loss is the
next useful experiment. A smaller copy budget or a screen that can skip updates
may be preferable there.

### Reproduce a cell

Use `BUILD` to point at a directory with the selected `rtty` and the **same**
`rtty-bench`. Run one client at a time. Use `type` with 48 keys at 12/s, `scroll`
with 90 at 30/s, `page` with 60 at 30/s, or `busy` with 24 at 8/s. For example:

```sh
for i in 1 2 3 4; do
    benchmarks/measure.sh 20 50 5 --workload scroll --keys 90 --rate 30 --clients rtty
done
```

## Other experiments

Exploratory tests used two to four runs per configuration, often shorter than
those above. Their purpose was to reject poor trade-offs, not rank algorithms.

- **Queue size:** aim for one congestion window plus 4 KiB, with a 12 KiB floor,
  instead of 32 KiB of headroom and a 64 KiB floor. The PTY still blocks when
  the link is full. Shrinking its own queue to one read made little difference
  on the 2 Mbps animation (549 vs 550 ms). No native output is skipped.
- **Congestion control:** with the smaller send window and a 256-byte copy cap,
  BBR increased animation median from 129 to 393 ms at 10 Mbps, 50 ms RTT and
  1% loss (80 keys each). It sometimes helped paging. NewReno, fixing MTU at
  1,200, disabling segmentation offload, changing the initial RTT and packet
  loss threshold, and requesting faster ACKs did not justify changing defaults.
- **Compression:** Zstd levels 3 and 5, compressing from 64 bytes, a fixed ANSI
  dictionary and merging queued PTY reads showed no consistent benefit. Keep
  independently compressed blocks without sharing history across reads.
- **Screen sync:** a prototype run at 256 kbit/s reached a 207 ms median paging
  at 30 Hz (90 keys). This is a different contract: intermediate output may be
  skipped, and arbitrary graphics and scrollback are not preserved.
- **Startup:** on clean links, a reused SSH master cut median launch-to-prompt
  from 753 to 240 ms at 50 ms RTT and from 2,053 to 639 ms at 150 ms RTT
  (four starts each, nearest rank, excluding master creation). [Opt in through
  OpenSSH](../docs/how-it-works.md#faster-repeat-logins). It does not change
  in-session latency.
