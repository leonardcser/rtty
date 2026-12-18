# Keeping screen mode current

Use native mode when terminal fidelity matters. Bandwidth alone can't tell us
whether it's safe to replace output. The same link can keep up with line
scrolling and fall behind on paging. In `--mode screen`, we can wait to
publish a new view while continuing to process every input and PTY write.

## What changed

The server measures the time from publishing a frame until the client
acknowledges its repaint. It keeps send times for at most 32 frames. The first
frame sent without outstanding work sets a baseline; faster replies can lower
it. Two consecutive samples over baseline by more than 25 ms let the queue
drain. While waiting, the server builds up the latest terminal state, not a
list of intervening redraws. An ACK can release the wait early. A missing ACK
can't extend it beyond the retry deadline (twice QUIC's RTT estimate, clamped
to 80-1,000 ms from the last send). Resync, resize, idle repair and exit don't
wait for this controller. Neither peer needs application names or a new
protocol message.

## Results

[Measurements](adaptive.csv) compare `screen-before`, the **optimized**
[screen study](screen.md) build with batching, Zstd and row reuse, to
`rtty-screen` with feedback. `rtty` denotes native. The two studies have
different controls; don't subtract their timings. All 902 comparison sessions
finished (60,050 timed keys, worst input scheduling slip 3.2 ms). These are a
subset of 2,814 sessions including exploration and rejected builds.

**10 Mbps falling to 96 kbit/s, 75 ms RTT, no injected loss.** Three
runs per client and workload. Each cell shows **median key latency / mean
catch-up in ms / total distinct advances**. Lower is better for both times.
More advances means fewer intermediate positions skipped.

| Workload | Keys | Screen before | Screen now | Mosh |
| --- | ---: | ---: | ---: | ---: |
| Neovim lines | 450 | 105 / 418 / 358 | 81 / 124 / 409 | 114 / 112 / 393 |
| Neovim pages | 360 | 441 / 455 / 237 | 197 / 182 / 211 | 215 / 211 / 225 |
| Changing grid | 360 | 436 / 710 / 177 | 312 / 244 / 158 | 678 / 663 / 84 |
| Mixed updates | 360 | 339 / 372 / 218 | 94 / 81 / 238 | 512 / 670 / 128 |

Paging showed fewer positions but the mean longest gap fell from 179 to
161 ms. After release, 1.7 intermediate views arrived on average instead of
5.7. Mixed updates got faster **and** showed more positions. The mixed p95
was still 475 ms; the median alone hides substantial stalls.

**Recovery.** With a two-second dip to 128 kbit/s, Neovim page p95 during
the dip fell from 373 to 233 ms. For keys scheduled in the first half-second
back at 10 Mbps it fell from 149 to 82 ms. The rest of the run was 82 ms
either way. This groups keys by scheduled input time, not by arrival time.
Line scrolling showed all 450 advances both ways.

**Same link, different demand.** At a steady 128 kbit/s and 125 ms RTT,
paging at 5/s showed all 48 positions and took 131 ms median with or without
feedback. At 24/s the median fell from 383 to 200 ms and catch-up from 447 to
248 ms, but advances fell from 116 to 97 of 144. Mosh also showed 97, with a
similar 201 ms median and a better p95 (231 vs 350 ms). At 50/s even line
scrolling backed up: feedback cut its median from 386 to 211 ms. At 256 kbit/s
and 75 ms RTT, paging at 24/s stayed at 81 ms with all 144 advances.

**Limits.** Both builds showed every advance on the clean 10 and 280 ms
links, with jitter, and when RTT jumped from 25 to 180 ms. A jump from 80 to
240 ms with work already in flight did cause a temporary slowdown: paging
p95 rose from 248 to 388 ms, showing 321 rather than 360 advances. Catch-up
was 246 ms either way. On 64 kbit/s with 1% loss the grid p95 got worse
(880 to 1,041 ms). No scheduler can send arbitrary full redraws over that
link at the input rate.

**Loss alone isn't a reason to slow down.** In the first three runs of each
of ten workloads at 2 Mbps, 100 ms RTT and 5% independent loss, 13 of 1,272
keys exceeded 250 ms with feedback versus 8 without it, 76 with Mosh, 78
with native and 447 with SSH. The feedback build showed 1,180 advances versus
1,173 without it and 935 with Mosh. Most of the advantage over SSH and Mosh
on this link was already present without feedback.

The CSV also includes seven extra screen runs per build on four loss-sensitive
workloads. At 512 kbit/s, 150 ms RTT and 5% loss, mixed updates showed a
real trade-off across ten trials: p95 rose from 274 to 346 ms, with 507 vs
559 advances, even as mean catch-up fell from 270 to 157 ms. The 60 Hz RGB
stress workload remained unusable at 256 kbit/s: six advances in 32 keys
with either build. The controller is not a general fix for packet loss or
large, incompressible screens.

## Alternatives

Exploration covered 77 configurations including parameter variations, not 77
independent algorithms. We varied fixed spacing, in-flight limits, estimated
bandwidth from QUIC's congestion window, ACK intervals, queue age, delay
trends, feedback gains, filtering and when to relearn the baseline. We also
tried bypassing batching. These prototypes aren't settings in the client.

One exploratory run each of paging, panels and mixed at 24 keys/s per policy.
The drop column pools 360 keys; the loss column pools 160. Each cell is **p95
ms / distinct advances**. These small samples illustrate trade-offs, not a
ranking under random loss.

| Policy | 10 Mbps to 96 kbit/s | 2 Mbps, 100 ms, 5% loss |
| --- | ---: | ---: |
| No feedback | 565 / 212 | 183 / 141 |
| One outstanding frame, with timeout | 265 / 158 | 281 / 63 |
| Two outstanding frames, with timeout | 411 / 190 | 183 / 125 |
| At least 60 ms between frames | 569 / 186 | 183 / 105 |
| Estimate spacing from congestion window | 580 / 207 | 177 / 142 |
| Proportional-integral delay control | 415 / 188 | 158 / 141 |
| Limit outstanding frames as smoothed RTT rises | 341 / 186 | 149 / 145 |

The last two looked promising until RTT changed from 25 to 180 ms with no
bandwidth change. On paging they showed just 46 and 50 of 120 positions
respectively, versus all 120 without feedback. An old minimum RTT can make
an uncongested path look permanently overloaded. We also rejected treating a
single late ACK as enough evidence or assuming a timeout means the queue
emptied.

## Reproduction

Use [measure.sh](measure.sh) with one client and the same release
observer throughout. Runs use the [screen study's fixtures](screen.md),
OpenSSH 10.6p2, Mosh 1.4.0 and isolated Linux networks. Run order was shuffled
within batches. Loss draws weren't paired. The CSV pools successful key
observations by nearest rank; views, slow keys and background counts are
sums. Catch-up is the mean latency of the last key per run. Trailing views
count intermediate advances after the last press, not all of them avoidable.
Gaps include time to first progress. Incomplete markers are not pixel checks.

Use `--keys` equal to `keys / runs` in the CSV and `--rate` equal to `rate`.
There are three runs per cell except `busy` (two) and the screen builds on
`page`, `mixed`, `scroll` and `repaint` under `poor`, `bad` and `burst` (ten).
The CSV gives the starting downlink (Mbps unless suffixed), RTT in ms and
independent percent loss each way, or `burst` for correlated uplink loss.
For changing links use these `RATES` schedules relative to the first key:

| Profile | `RATES` | Input duration |
| --- | --- | ---: |
| `drop` | `0.8:96` | 5 s |
| `dip` | `1:128 2:10000` | 5 s |
| `rise` | `1.5:10000` | 5 s |
| `swing` | `0.8:160 1.2:1500 1:96 1:10000` | 6 s |

Additional router-only tests used uplink netem during 5 s of keys. `jitter`
uses `delay 80ms 12ms 25%`. After 1 s, `roam` changes delay from 25 to 180 ms,
`queue` from 80 to 240 ms, and `glitch` drops all uplink packets for 1 s.
These are delay and loss steps, not actual IP address changes.
