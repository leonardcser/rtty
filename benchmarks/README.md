# Benchmarks

How long does a key take to show its effect? `rtty-bench` opens a client in a
100x30 terminal, presses keys at a fixed rate and times each one until the
result is fully on screen.

See the [alternate-screen study](screen.md) for the screen-mode comparison,
including LazyGit, htop and the simulated coding agent. The follow-up
[scheduling study](adaptive.md) measures catch-up and smoothness as the link
changes. Both are separate from the native-mode sweep below.

## Run it

You need Linux, Podman and a release build:

```sh
cargo build --release --workspace --locked

# One network: 10 Mbps, 50 ms round trip, 1% loss each way
benchmarks/measure.sh 10 50 1 --workload type --clients ssh,mosh,rtty

# One client below 1 Mbps, including traffic counters
benchmarks/measure.sh 128kbit 75 0 --workload scroll --keys 90 --rate 30 --clients rtty

# Bursts of lost packets on the uplink only, 2.5 packets per burst on average
benchmarks/measure.sh 20 50 burst --workload scroll --keys 90 --rate 30 --clients rtty

# After 1 s of keys drop to 128 kbit/s, then recover 2 s later
RATES='1:128 2:10000' benchmarks/measure.sh 10 75 0 --clients rtty-screen \
    --workload mixed --keys 120 --rate 24

# Everything in summary.csv, about 50 minutes on a quiet machine
benchmarks/sweep.sh
# To resume an interrupted sweep with the same build: benchmarks/sweep.sh raw.csv

# The plot in the main README
typst compile --ppi 144 benchmarks/plot.typ benchmarks/plot.png
```

`RATES` takes space-separated `seconds:kbit` steps with one client per run.
The first delay starts just before the first key. Each subsequent delay starts
at the previous rate change. Keep the schedule within the input burst.

Without a network, to compare two builds or look for regressions:

```sh
target/release/rtty-bench --workload busy --clients direct,rtty,rtty-screen
```

To use a real network, put `rtty-bench` and `rtty` in the server's `PATH` and add
`--host user@server`.

## Workloads

| Name     | What happens                                           | Keys      |
| -------- | ------------------------------------------------------ | --------- |
| `type`   | Type at a Bash prompt                                  | 8 per s   |
| `scroll` | Scroll highlighted source code in Neovim, line by line | 30 per s  |
| `page`   | The same, page by page                                 | 30 per s  |
| `busy`   | Press keys while the whole screen redraws at 60 Hz     | 8 per s   |
| `files`  | Select the next changed file in LazyGit                | 14 per s  |
| `diff`   | Scroll a LazyGit diff two lines at a time              | 24 per s  |
| `htop`   | Move the selection through fixture processes           | 16 per s  |
| `agent`  | Review patches while simulated tool output streams     | 12 per s  |
| `repaint` | Same as `agent`, with full redraws instead of edits   | 12 per s  |
| `panels` | Replace a 26-row numeric dashboard on every key       | 24 per s  |
| `mixed`  | Alternate grid updates and selection moves in blocks of 16 | 24 per s |

These rates describe the studies. Pass `--rate` explicitly (default 8).
`htop` supports up to 96 keys, `files` and `diff` up to 256. The image pins
LazyGit and Neovim. The coding agent is a synthetic alternate-screen UI, not
a model benchmark. Its tool output advances at 20 Hz.

Workloads are grouped by application in
[`crates/bench/src/workload`](../crates/bench/src/workload). Each specifies what to run,
which keys to press and how to read progress from the screen. To add one,
implement `Run` and list it in `Workload`.

## Method

- **Network:** [`network.sh`](network.sh) puts a router between a client and a
  server, each with its own network. The router adds the delay, limits server
  output with a 100 ms queue (minimum 4,500 bytes) and drops random packets in
  both directions. The round-trip delay is all on the client-to-server path.
- **Traffic:** router egress counters in both directions include setup, packet
  headers, retransmissions and teardown up to client exit, but not packets
  dropped before transmission. Run one client per invocation to isolate it.
- **Clients:** released SSH and Mosh and the local RTTY build, using defaults.
  SSH does not compress by default. Mosh predicts typing by default, and a
  predicted character counts as visible.
- **Time:** runs until the terminal has received the complete result. It does
  not include drawing pixels. If several keys take effect in one update, each is
  timed from its own press. While synchronized output is open, no new position
  counts as visible. `views` counts distinct advances, not keys. `longest gap`
  includes the delay to first progress. Catch-up is the last key's latency.
  Intermediate views count advances after that key, excluding its final result.
  Even an empty network queue can have several such updates in flight.
  `incomplete` is time spent observing
  missing, impossible or regressing progress markers at PTY read boundaries,
  not a pixel-level flicker measurement. For the agent, background counts are
  distinct advances versus the change in tool sequence number during navigation.
- **Sweep:** four rounds with the client order rotated. Percentiles pool all
  keys. A run is repeated if other work used more than 30% of the CPU.

## Results

[`summary.csv`](summary.csv) pools keys from completed runs only. See
`failed_runs` for failures, including a readiness marker that never settled,
missing responses, or a client that did not exit. The report gives the reason.
A failed run contributes no key timings. `start` is launch to the ready shell
prompt; with only four samples per network, its p95 is the maximum.

Measured on December 18, 2026 with OpenSSH 10.6p2, Mosh 1.4.0, RTTY 0.1.0 and
Neovim 0.13.0 on a 12-core machine. For the published run we scheduled up to
10 separate networks in parallel, with clients in each network run serially.
The script runs networks serially and uses the same workloads and rotation.

What the medians miss:

- **Typing on slow networks:** Mosh shows its prediction in 0.1 ms. RTTY waits for
  the server unless you use `--predict`.
- **Busy screens:** at 10 Mbps, 50 ms RTT and 1% loss, RTTY and Mosh had similar
  medians (147 and 153 ms). On the 2 Mbps, 100 ms RTT, 5% loss link, the Mosh
  readiness marker did not settle within 60 seconds. This is a startup failure
  in the test, not a measurement of key latency.
- **Paging on that same poor link:** medians are close, but p95 is 323 ms for
  RTTY and 262 ms for Mosh.
- **Starting:** at 20 Mbps, 50 ms RTT and no loss, a prompt took 755 ms with
  RTTY, 620 ms with SSH and 976 ms with Mosh. RTTY also opens a QUIC connection.

The comparison uses independent random loss. Real networks often lose several
packets in a row. For separate experiments with burst loss, traffic costs and
queue sizes, see the [transport study](transport.md).
