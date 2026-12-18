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
Tested with Neovim 0.12.6 and 0.13.0, Lazygit 0.57.0, Git 2.53 and less 668. Use
the same app versions when comparing builds. Synthetic `--per-cell` is a stress
test, not a model of typical scrolling.

## Compare apps over SSH, Mosh and RTTY

This is how the README table was measured. `--app` starts the app locally, so a
wrapper sends it through each client to a `bench` SSH host. Both ends must share
a filesystem, because the app reads local fixtures. Use a Linux container with
its own network (`--network none --cap-add NET_ADMIN` in Podman) so that traffic
shaping never touches the host.

Inside it, run `sshd` on `127.0.0.2` with `rtty` and `mosh-server` on its
`PATH`, and add it to `~/.ssh/config` as `bench`. Then shape the link: 40 ms round trip, and 2 Mbps from the server with a 100 ms
queue.

```sh
ip link set lo mtu 1500
ip link set lo gso_max_segs 1
tc qdisc add dev lo root handle 1: htb default 20
tc class add dev lo parent 1: classid 1:10 htb rate 2mbit burst 3000 cburst 3000
tc class add dev lo parent 1: classid 1:20 htb rate 10gbit
tc qdisc add dev lo parent 1:10 bfifo limit 25000
tc qdisc add dev lo parent 1:20 netem delay 40ms limit 10000
tc filter add dev lo parent 1: protocol ip u32 match ip src 127.0.0.2/32 flowid 1:10
```

Save this wrapper as `nvim`, `lazygit` and `less` in one directory:

```bash
#!/bin/bash
app=$(basename "$0")
{
    printf 'cd %q\n' "$PWD"
    export -p
    printf 'exec %q ' "$(which -a "$app" | sed -n 2p)"
    printf '%q ' "$@"
} > "$HOME/remote.sh"
case $(cat /tmp/client) in
    ssh) exec ssh -tt bench bash "$HOME/remote.sh" ;;
    mosh) exec mosh --predict=never --no-ssh-pty -- bench bash "$HOME/remote.sh" ;;
    rtty) exec rtty bench -- bash "$HOME/remote.sh" ;;
esac
```

Put that directory first on your `PATH`, choose a client and run an app with the
samples and rates above:

```sh
echo rtty > /tmp/client   # or ssh, mosh
PATH=/path/to/wrappers:$PATH "$bench" --app nvim-page --targets direct \
    --samples 60 --fps 60
```

The table reports the range of p50s from two rounds with rotated client order,
on a machine at least 80% idle before and after each round. Two more rounds were
discarded because other jobs used the CPU. Versions: Neovim 0.13.0, Lazygit
0.57.0, OpenSSH 10.2p1 and a local fork of Mosh 1.4.0 with prediction disabled.

SSH ran with default settings. `ssh -C` was not measured and may do better on
slow links. At 60 pages/s, Neovim sends more than 2 Mbps before compression, so
plain SSH falls further behind with every page.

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

## Simulate a slow link (Linux, RTTY only)

```sh
"$bench" --rtt-ms 40 --mbps 24 --targets native,screen --burst --per-cell \
    --fps 60 --frames 120 --samples 20 --rounds 2
```

Per-cell RGB generates about 45 Mbps at 60 Hz before compression. Remove
`--per-cell` for ordinary row-level RGB. The one-second burst leaves one second
to observe recovery. FPS covers the whole clip, from the trigger to the final
marker.

Results with `--targets native --samples 16 --rounds 1`, as the range of two
runs:

| Workload     | Metric             |         RTTY |
| ------------ | ------------------ | -----------: |
| RGB per row  | Loaded key p50     | 43.9-44.3 ms |
| RGB per cell | Loaded key p50     | 44.5-48.7 ms |
| RGB per cell | Keys over 100 ms   |         0/32 |
| RGB per cell | Burst markers seen |      120/120 |
| RGB per cell | Catch-up           |     60-62 ms |

On plain loopback, Neovim paging takes 4.8-5.0 ms.
