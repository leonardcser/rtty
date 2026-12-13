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

For a local check, omit `--host` and use `--targets direct,native,screen`.
Use one round per target to rotate the order. Keep the same network and SSH
connection-sharing settings for all targets. Report all runs, including failures.

## What to look for

- **Key / loaded:** time until the server replies, idle or during redraws.
  Check p99, maximum and replies over 100 ms. Below 100 samples, p99 is the maximum.
- **Stalls:** gaps longer than one frame interval plus 50 ms. Check markers seen
  and final lateness too. High FPS can hide skipped updates or backlog.
- **Burst:** full redraws switch to counters halfway through. Catch-up time runs
  from that point to the first counter no more than one frame interval later
  than the unloaded median key latency would predict.
- **Startup:** launch to first remote output. Reusing an SSH connection can
  shorten repeat logins. The startup probe needs `sh`, not remote `rtty-bench`.

The runner observes a 100x30 PTY, not the display. Several updates can arrive in
one read, so missing markers do not necessarily mean lost data.

## Sample results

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

Per-cell RGB generates about 45 Mbps at 60 Hz. On the simulated 24 Mbps link,
screen mode caught up in 114-128 ms. Native was still 102-149 ms behind at the
end of the clip. During the loaded typing test, 11/40 screen replies and 21/40
native replies exceeded 100 ms. These short runs on a busy host do not show
how RTTY compares with SSH on your network.

The README's 120 Hz test measured FPS between the first and last markers.
The current runner measures the whole clip, including the trigger round trip.
