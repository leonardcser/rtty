# Making native mode feel local

Three things still felt remote in native mode: coming back after an outage,
redraws on slow links, and typing in full-screen programs. This compares the
build before those changes (`d4d098f`) with the current one. The
[measurements](native.csv) cover every cell below.

## Outages

An agent streams its answer at 25 updates per second while the link loses every
packet for a few seconds. Nobody types during the outage. Each cell is the extra
freeze in ms: the longest pause between visible updates, minus the length of the
outage. It gives the range of five runs at 20 Mbps and 50 ms RTT.

| Outage | Before | Native | Screen |
| --- | ---: | ---: | ---: |
| 2 s | 124-2162 | 127-221 | 89-212 |
| 3 s | 314-2624 | 69-151 | 273-521 |
| 4.5 s | 1612-4838 | 112-350 | 227-279 |
| 7 s | 2276-3270 | 106-167 | 201-268 |

QUIC probes ever less often during an outage, and a full congestion window blocks
everything else. Extra datagrams made this worse, because they fill the window
too. What works is [one packet at a steady pace](../docs/how-it-works.md#outages),
allowed past the window.

To repeat the 3 s row, run the [outage example](README.md#run-it) and subtract
3000 from its `longest pause`.

## Typing in full-screen programs

Median / p95 in ms from a key to its visible effect, two runs per cell.

| Workload | Downlink / RTT | Before | Now | `--predict` | Mosh |
| --- | --- | ---: | ---: | ---: | ---: |
| `insert` | 20 Mbps / 50 ms | 52 / 59 | 52 / 63 | 0.3 / 4.0 | 0.2 / 3.4 |
| `chat` | 128 kbit/s / 125 ms | 279 / 1386 | 128 / 140 | 0.8 / 11.8 | 0.5 / 29 |

Neither RTTY build showed a missing or misplaced character. In `normal`, where
keys move the cursor instead of adding text, `--predict` made no wrong guess.

## Slow links

| Workload | Downlink / RTT | | Before | Now |
| --- | --- | --- | ---: | ---: |
| `chat` | 128 kbit/s / 125 ms | downstream KiB | 153 | 49 |
| `page` | 1 Mbps / 75 ms | downstream KiB | 93 | 65 |
| `page` | 1 Mbps / 75 ms | median / p95 ms | 83 / 116 | 80 / 106 |
| `page` | 1 Mbps / 75 ms | incomplete ms | 35 | 20 |

Remembering recent output accounts for the smaller traffic. Joining the pieces
in which a PTY hands over one large write makes a partly drawn page rarer. For
`flood` and `busy`, six runs of builds with and without each change differed by
no more than the noise.

## Rejected

- **Skipping stale redraws in native mode:** a lot of code for little gain once
  output is compressed with history.
- **Smaller send windows:** worse on lossy links.
- **Wrapping each update in synchronized output:** no gain over joining reads.

## How far to trust this

The machine was busy, which adds noise to every client. The differences in
outages, traffic and `chat` are far larger than that. A few milliseconds, as in
`page`, mean nothing.

In the CSV, `background_pauses_ms` lists the longest pause of each run, and
`flood` leaves out the first key. `rtty-unjoined` and `rtty-without-history` each
lack one change. The `flood` and `busy` rows for `rtty-predict` predate a fix that
made prediction much cheaper. See the [workloads](README.md#workloads).
