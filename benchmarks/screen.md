# How soon does a complete view arrive?

The unit here is a key press, not a packet. If a view jumps from page 3 to
page 6, keys 4 through 6 finish at the same time, each measured from its own
press. That's **one** visible advance. A fast client that rarely shows an
intermediate position can still feel jerky.

## Comparison

[All measurements](screen.csv) include p50, p95, p99, keys over 250 ms,
distinct advances, gaps, incomplete markers and traffic. `e30ea6a-screen`
is the checkpoint, `rtty` is native and `rtty-screen` is the new screen mode.

All 635 sessions in that comparison finished, with 24,500 key timings.
The worst input scheduling slip was 3.5 ms. The following are **p95 key to
visible progress in milliseconds** on the 2 Mbps, 100 ms RTT link with 5%
independent loss each way, at the higher input rates.

| Workload | SSH | Mosh | Native | Screen before | Screen now |
| --- | ---: | ---: | ---: | ---: | ---: |
| Neovim lines | 325 | 328 | 215 | 191 | 140 |
| Neovim pages | 7,288 | 286 | 379 | 176 | 149 |
| LazyGit files | 329 | 182 | 159 | 173 | 179 |
| LazyGit diff | 308 | 195 | 244 | 143 | 189 |
| htop | 500 | 356 | 263 | 181 | 207 |
| Agent, incremental | 287 | 212 | 108 | 135 | 110 |
| Agent, repaint | 1,450 | 240 | 239 | 121 | 150 |

Out of 864 presses per client on this link, 335 took over 250 ms with SSH,
51 with Mosh, 54 with native and 3 with screen mode. Screen mode showed
804 distinct advances versus 639 for Mosh. Across the two agent workloads
it also showed 357 of 366 observed background steps. The old screen mode
already did well here: 1 slow key and 819 distinct advances. Its paging
traffic was higher, averaging 145,146 bytes downstream per run versus 74,582
now. Mosh needed only 48,074 bytes.

**Bandwidth limits change the result.** At 256 kbit/s and 75 ms RTT, screen
mode paging went from 222 to 81 ms median and from 101 to 144 visible pages
out of 144. At 128 kbit/s and 125 ms RTT, line scrolling went from 570 to
131 ms median, showing all 180 advances. Paging at that rate still backed up:
382 ms median versus Mosh's 200 ms. On burst loss Mosh also won some tails:
LazyGit diff p95 was 108 ms versus 178 ms with screen mode.

**What about flicker?** On a clean 10 ms link, the htop selection marker
was missing or inconsistent for an average of 228 ms per checkpoint run
versus 0 ms now. But LazyGit file changes still had 18 ms of incomplete
markers per run. The same batching that helped htop added about 5 ms to
already-complete agent redraws. Native is still preferable for light updates
and for terminal fidelity.

**Stress case, outside the CSV:** the synthetic `busy` workload fills the
terminal with changing RGB cells at 60 Hz. At 2 Mbps, 100 ms RTT, 5% loss,
screen mode took 499 ms median versus 2,587 ms native over two 16-key runs
at 8/s. Neither felt interactive. In separate single trials SSH showed only
9 of 16 keys before timeout and Mosh never reached stable readiness. Those
failures are not latency scores. At 256 kbit/s, screen mode showed just two
distinct advances per run on average.

## What made the difference

- **Batch related writes.** One key can trigger several redraws, even when
  the app marks individual redraws as synchronized. A fixed 4 ms window from
  the first eligible write lets the app finish more of the work. Further
  writes don't extend it. In two exploratory runs switching files on a 10 ms
  link, a 1 ms window took 31 ms at the median. A 4 ms window took 17 ms.
  The trade-off is a small delay even when the first write was complete.
- **Compress independent updates.** Zstd level 1 reduces the number of
  updates that need the reliable stream. The decoder never needs compression
  history from a lost packet. Older peers retain LZ4. With a 1 ms window,
  paging at 256 kbit/s took 190 ms with LZ4 versus 87 ms with Zstd. Using
  Zstd without batching wasn't enough.
- **Move rows offscreen.** A large diff with many matching rows can reuse
  them by scrolling a copy of the acknowledged view and patching the rest.
  This works even if the current visible screen is newer than that base.
  The client still presents the result as a single synchronized repaint.
  At 128 kbit/s, a prototype without row reuse took 397 ms to scroll one
  line at the median. Adding it cut that to 131 ms.

### Alternatives

First pass on Neovim paging at 256 kbit/s, 75 ms RTT, no injected loss.
Two runs of 48 keys at 24/s per variant, before batching. Lower is better for
both latency columns; more views means fewer skipped pages.

| Variant | p50 ms | p95 ms | Mean views / 48 |
| --- | ---: | ---: | ---: |
| LZ4, single datagram with stream fallback | 225 | 299 | 34 |
| No compression | 535 | 767 | 17 |
| Zstd level 1 | 222 | 271 | 45 |
| Reliable stream only | 437 | 686 | 28 |
| Reliable full snapshots | 418 | 566 | 31 |
| Split deltas into 1,100-byte datagram chunks | 388 | 641 | 34 |
| Split plus one XOR repair chunk | 322 | 484 | 30 |

Fragments were reassembled before presentation, with a reliable idle repair.
Losing a fragment can waste the rest; parity also consumes downlink capacity.
Even with batching and Zstd on the 2 Mbps lossy link, the parity variant's
paging p95 was 152 ms versus 163 ms without splitting. It used 75 vs 70 KiB
and showed about the same number of pages. That small, noisy difference did
not justify a new fragmentation protocol.

We also tried extra datagram copies, fixed 15 and 120 Hz clocks, draining queued
PTY reads, suppressing early key responses, stronger compression and pacing
based on acknowledgments. Pacing helped when paging overwhelmed the 128 kbit/s
link. One controller cut median latency from 382 to 195 ms but showed only
33 instead of 40 pages out of 48. It also slowed ordinary scrolling under
loss. None of these switches is in the shipped protocol.

## Reproduce a measurement

Build the [benchmark](README.md) and run each client separately so that
traffic counts belong to one session:

```sh
cargo build --release --workspace --locked
for client in ssh mosh rtty rtty-screen; do
  benchmarks/measure.sh 256kbit 75 0 --workload page --keys 48 --rate 24 --clients "$client"
done
```

- Clients: OpenSSH 10.6p2, Mosh 1.4.0 with its default prediction, and RTTY
  without prediction. Applications: Neovim 0.13.0, LazyGit 0.68.0, htop 3.4.1
  and a synthetic patch reviewer with a 20 Hz tool transcript. The agent
  tests measure terminal rendering, not a model. To compare a previous build,
  set `BUILD` to a directory with its `rtty` and the **same** `rtty-bench`.
- Workloads (keys at keys/s): `scroll` 60 at 30, `page` 48 at 24, `files`
  28 at 14, `diff` 48 at 24, `htop` 32 at 16, `agent` and `repaint` 36 at 12.
  Three runs per client on each of five links. Also three runs of `scroll` and
  `page` at 128 kbit/s and two runs of 16 keys at 6/s on four workloads over
  random and burst loss.
- `downlink` is Mbps unless marked `kbit`. `loss` is independent percent in
  each direction except `burst`, which loses runs of uplink packets only.
  See [network details](README.md#method). One isolated Podman network per
  session, multiple sessions in parallel on a 12-core host. Job order was
  shuffled within each batch. The final RTTY binaries ran in separate batches
  from the controls. Random losses were not identical between clients.
- Percentiles use nearest rank over pooled keys. The CSV sums views, keys,
  slow keys and background counts. Traffic, longest gap and incomplete time
  are means per run. Traffic includes setup. Counters observe PTY output,
  not pixels. The marker checks detect some partial redraws, not every visual
  glitch. Background steps count only the span between observed sequence
  numbers, not unseen updates after the last one. Short trials and packet
  loss make tail estimates noisy. Don't read small differences as wins.
