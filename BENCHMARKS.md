# Benchmarks

## Compare RTTY with SSH

Use the same release on both machines. The server needs `rtty` and `rtty-bench`
on its `PATH` and a working noninteractive SSH login. Run on the client:

```sh
cargo build --release --workspace --locked
bench=./target/release/rtty-bench

# Typing under load and recovery after a burst
"$bench" --host user@host --targets ssh,native --rounds 2 \
    --samples 200 --fps 60 --frames 360 --burst

# Startup: first launch, then p50/p95 of the next 10
"$bench" --host user@host --targets ssh,native --startup 11
```

For a local check, omit `--host` and use `--targets direct,native,screen`. Use
one round per target to rotate the order. Keep the same network and SSH
connection-sharing settings for all targets. Report all runs, including
failures.

## Real terminal apps (local)

Use `--app` with `direct` or `native`. Install the app being tested on your
`PATH`. The runner uses disposable fixtures, not your files or Git index.

```sh
# Everyday scrolling, then rapid full-page redraws
"$bench" --app nvim --targets direct,native --rounds 2 --samples 60 --fps 60
"$bench" --app nvim-page --rtt-ms 40 --mbps 2 --samples 60 --fps 60

# Switch between large diffs, or scroll plain text
"$bench" --app lazygit --rtt-ms 40 --mbps 2 --samples 20 --fps 20
"$bench" --app lazygit-diff --rtt-ms 40 --mbps 2 --samples 30 --fps 30
"$bench" --app less --samples 60 --fps 60
```

`--samples` is the number of actions and `--fps` is the repeat rate. The runner
sends keys without waiting for replies. It times visible positions, not the
first byte of a redraw. If multiple positions arrive together, earlier actions
are credited at the next observed position. Check positions seen alongside
latency. Final action measures the delay from the last key to the target view.
Max send slip shows how late the runner was in sending any key. PTY KiB counts
terminal output through the final observed position, not encrypted traffic.

Neovim uses a generated C file with its bundled Tree-sitter parser and a clean
configuration. `nvim` scrolls one line (Ctrl-E), `nvim-page` one page (Ctrl-F).
Lazygit needs Git and switches files with `j`, waiting for the diff content
rather than the selection highlight. `lazygit-diff` scrolls the unstaged diff
with `J`. Both support up to 256 actions. `less` scrolls one line with `j`.
Tested with Neovim 0.12.6, Lazygit 0.57.0, Git 2.53 and less 668. Use the same
app versions when comparing builds. Synthetic `--per-cell` is a stress test, not
a model of typical scrolling.

To reproduce the README comparison on Linux, put a copy of the current release
`rtty-bench` next to each release `rtty` (revision `4c02334` and current). Run
each workload in old, new, new, old order. Use the samples and rates above with
`--targets native --rtt-ms 40 --mbps 2` for each. Omit the two link flags to
measure plain loopback. The table reports the range of the two p50s.

## Input with a blocked terminal

```sh
cargo test --locked --release -p rtty --test backpressure -- --nocapture
```

This local test stops reading a real PTY during a 1 MiB write. It measures when
the command receives a key, not when the echo becomes visible. The test requires
Bash with network redirection and uses only loopback. It checks that the key
arrives before reading resumes, then verifies the output and exit code.

## What to look for

- **Key / loaded:** time until the server replies, idle or during redraws. Check
  p99, maximum and replies over 100 ms. Below 100 samples, p99 is the maximum.
- **Stalls:** gaps longer than one frame interval plus 50 ms. Check markers seen
  and final lateness too. High FPS can hide skipped updates or backlog.
- **Burst:** full redraws switch to counters halfway through. Catch-up time runs
  from that point to the first counter no more than one frame interval later
  than the unloaded median key latency would predict.
- **Startup:** launch to first remote output. Reusing an SSH connection can
  shorten repeat logins. The startup probe needs `sh`, not remote `rtty-bench`.

The runner observes a 100x30 PTY, not the display. Several updates can arrive in
one read, so missing markers do not necessarily mean lost data.

## Earlier loopback results (before Zstd)

Linux loopback, three rotated rounds, 100 keys per phase, 120 frames at 60 Hz
with `--burst`. Mosh was a local fork with prediction disabled.

| Client | Loaded key p99 (ms) | Worst loaded key (ms) | Burst markers seen | Catch-up (ms) |
| ------ | ------------------: | --------------------: | -----------------: | ------------: |
| Native |           4.27-8.55 |                 16.74 |            119-120 |         17-24 |
| Screen |         12.42-21.85 |                 30.26 |            119-120 |         18-22 |
| Mosh   |         25.12-27.52 |                 33.82 |              93-96 |         27-40 |

## Simulate a slow link (Linux, RTTY only)

```sh
"$bench" --rtt-ms 40 --mbps 24 --targets native,screen --burst --per-cell \
    --fps 60 --frames 120 --samples 20 --rounds 2
```

Per-cell RGB generates about 45 Mbps at 60 Hz before compression. Remove
`--per-cell` for ordinary row-level RGB. The one-second burst leaves one second
to observe recovery. FPS covers the whole clip, from the trigger to the final
marker.

With the same two builds and order as the app tests, replace the target, sample
and round options above with `--targets native --samples 16 --rounds 1`. Ranges
below cover both runs, not a confidence interval.

| Workload     | Metric             |          LZ4 |         Zstd |
| ------------ | ------------------ | -----------: | -----------: |
| RGB per row  | Loaded key p50     | 43.7-43.8 ms | 43.9-44.3 ms |
| RGB per cell | Loaded key p50     | 85.9-87.8 ms | 44.5-48.7 ms |
| RGB per cell | Keys over 100 ms   |         6/32 |         0/32 |
| RGB per cell | Burst markers seen |      100/120 |      120/120 |
| RGB per cell | Catch-up           |   387-388 ms |     60-62 ms |
