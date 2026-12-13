# Terminal benchmark

Build with `cargo build --release --workspace --locked`. Run from the workspace root:

```sh
# Startup only: first launch and p50/p95 of the next 10 launches
./target/release/rtty-bench --startup 11 --targets direct,native,screen
./target/release/rtty-bench --startup 11 --host user@host --targets native,ssh

# Compare all four remote targets. Keep clip duration constant.
for hz in 60 120; do
    ./target/release/rtty-bench --host user@host --rounds 4 \
        --samples 100 --frames $((3 * hz)) --fps "$hz"
done

# Spaced keys instead of a burst
./target/release/rtty-bench --host user@host --rounds 4 --gap-ms 125 --samples 40
```

The runner expects `rtty` beside `rtty-bench`. For interactive comparisons install matching binaries on the remote PATH as well. Start with a known host key and working noninteractive SSH login. For Mosh install `mosh` locally and `mosh-server` on the target, with a UTF-8 locale and reachable UDP ports. Local Mosh uses `--local`; SSH requires `--host`.

## How to compare

- Pick targets, clip length, samples and rounds before running. `--rounds 4` rotates the starting target by one each round. Use a multiple of the target count so each client runs in every position. Runs are sequential, in new PTYs. Keep every round, including outliers and failures. A failed target makes the command fail, not score zero.
- Use the same binaries, terminal size, SSH policy and network path. Record the build, client versions, CPU load, RTT, jitter and loss. Avoid concurrent builds. Use direct PTY to check local scheduling and observer overhead, not as a remote competitor. Do not subtract its latency from other results.
- Repeat on loopback, a LAN, a higher-RTT route and a variable or lossy route. For controlled tests apply the same impairment **both ways to TCP and UDP** on an isolated link. Adding sleeps to keystrokes is not network emulation. Record which regimes actually ran.
- Compare typical and slow responses separately. Report the median and range across rounds, not the best run. Percentiles within a run use nearest rank. With fewer than 100 observations p99 is the maximum; use hundreds of samples for tail claims. Don't pool runs or interpret a median of p95s as the p95 of all keys.
- For smoothness look at the count and the longest gaps, not just average FPS. At 60/120 Hz a frame budget is 16.67/8.33 ms. A client that skips work can appear fast while showing very few updates.

## Startup

`--startup N` launches N separate clients per target. The timer starts at client process spawn and stops at the first complete marker from a short `sh` command inside the remote PTY. It includes authentication, transport setup and PTY launch, but not interactive shell plugins, teardown or the first input round trip. Only `sh` is needed for the probe; no remote `rtty-bench` install is required. Use `--targets native` to test RTTY alone.

The first result is reported separately from p50 and p95 of the remaining N-1 launches. First does not necessarily mean cold: a previous target or round may have warmed the SSH master. For cold comparisons use a test host alias with `ControlPath none` and `ControlMaster no`. For warm comparisons pre-open the shared master and use it for every target. Startup probes pass an explicit command, so RTTY cannot silently fall back to plain SSH.

Native RTTY, Linux release builds, `--startup 21`, isolated OpenSSH server on loopback. Each row started without an existing master. These are RTTY startup times, not SSH terminal or WAN results.

| Bootstrap | First ms | Repeat p50 ms | Repeat p95 ms |
| --- | ---: | ---: | ---: |
| Fresh SSH, baseline `a9e0372` | 138.09 | 132.59 | 137.81 |
| Fresh SSH, overlapping startup | 107.61 | 108.53 | 112.26 |
| OpenSSH `ControlMaster auto`, `ControlPersist 2m` | 108.44 | 36.75 | 39.65 |

## Interactive workloads

The Rust worker and observer run in separate processes. Every client is launched inside a 100x30 PTY. The observer parses its output as VT, including incremental updates. A phase tag surrounds two copies of the same frame count to reject partial updates. Use the same runner build on both ends. Startup is excluded.

- **Key p50/p95/p99**: time from writing a single key to observing its server-generated counter. One key outstanding at a time. `--gap-ms 0` measures sustained responses. `--gap-ms 125` gives the connection a pause before each key; the pause isn't timed. Prediction is disabled in Mosh because the question is when the server replies, not how soon a local echo appears.
- **Sparse / dense FPS**: a moving character or 28 rows of changing RGB text. Both use absolute deadlines. Rate = (markers seen - 1) / seconds from first to last observed marker. This excludes initial trigger RTT. With fewer than two markers the rate is unavailable.
- **Seen and gap p95/max**: observed markers out of scheduled frames, and intervals between successive visible counters. The observer samples at PTY read boundaries. Coalesced updates can be undercounted, bursts can exceed the target rate, and the observer itself can stall. Counters do not prove whole frames were rendered. These are not display FPS, pixel correctness or key-to-photon measurements.
- **Load p50/p95 (ms)**: key round trips while the worker independently redraws 28 RGB rows at the requested rate. The observer continues to consume output between keys, with deterministic 25-43 ms gaps to vary the input phase. Row 1 is reserved for immediate replies. These are separate from the dense FPS test.
- **PTY KiB**: client output observed across the workloads, not encrypted network traffic. A lower count may also mean more skipped updates. The load phase runs until all key samples finish, so slower clients can receive more bytes.

## Sample loopback runs

Linux x86-64, Rust 1.100.1 release builds, 12 logical CPUs, Mosh 1.4.0 `6c301bc` (local fork). One-minute load averages sampled between blocks ranged from 1.62 to 2.62. No traffic shaping. Four rotated rounds per regime, 48 sessions total. These short clips are spot checks, not sustained performance guarantees.

```sh
bench=./target/release/rtty-bench
targets=direct,native,screen,mosh
for hz in 60 120; do
    "$bench" --targets "$targets" --rounds 4 --samples 60 --fps "$hz" --frames "$hz"
done
"$bench" --targets "$targets" --rounds 4 --samples 20 --gap-ms 125 --fps 60 --frames 60
```

Medians of the four per-run results. Brackets give the minimum and maximum per-run loaded p95. The last column is the **worst** dense gap across all rounds. Times in ms.

| Hz | Client | Key p50 | Load p50 | Load p95 [range] | Dense FPS | Worst gap |
| ---: | --- | ---: | ---: | ---: | ---: | ---: |
| 60 | Direct PTY | 0.04 | 0.11 | 0.14 [0.13-0.15] | 60.00 | 17.37 |
| 60 | Native | 0.32 | 0.47 | 0.62 [0.57-0.66] | 60.00 | 17.21 |
| 60 | Screen | 0.39 | 0.52 | 0.74 [0.69-0.84] | 60.00 | 26.69 |
| 60 | Mosh | 19.84 | 11.80 | 21.96 [21.85-22.69] | 48.06 | 24.72 |
| 120 | Direct PTY | 0.04 | 0.10 | 0.15 [0.13-0.18] | 120.00 | 9.81 |
| 120 | Native | 0.28 | 0.42 | 0.54 [0.46-0.67] | 120.00 | 9.19 |
| 120 | Screen | 0.40 | 0.65 | 0.89 [0.64-11.19] | 120.00 | 16.69 |
| 120 | Mosh | 19.91 | 12.45 | 21.93 [21.45-22.26] | 49.30 | 21.20 |

At 120 Hz, native showed 120/120 dense markers in every round, screen 119-120 and Mosh 50. Similar median FPS hid a longer stall and a high loaded p95 in one screen run.

With 125 ms pauses at 60 Hz, median key p50 [range] was 0.12 [0.12-0.13] ms direct, 0.59 [0.56-0.61] native, 0.81 [0.79-0.87] screen and 9.80 [9.78-9.83] Mosh. The sustained test alone understates RTTY latency and overstates Mosh latency for this cadence.

The unprivileged loopback sshd could not create a normal login PTY. There is no comparable SSH measurement here. Run `--host user@host --targets ssh,native,screen` against a regular server before drawing conclusions about SSH.

For meaningful comparisons, repeat the same command on both a LAN and a higher-latency connection. Record RTT, packet loss, SSH configuration, client versions and CPU load. Loopback results cannot establish performance on congested networks.
