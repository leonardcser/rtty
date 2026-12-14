# RTTY

RTTY (Remote TTY) is a remote terminal written in Rust. It uses SSH to log in
and encrypted QUIC to keep your shell connected when you switch networks.

> [!NOTE]
> RTTY is still in early development. Expect occasional bugs and breaking
> changes. Feedback is welcome!

## Why I built RTTY

I spend most of my day in a terminal over SSH. Two things break my flow: waiting
for a busy terminal to catch up with my typing, and losing my shell when I
switch networks.

Mosh solves the roaming problem, but I also want my local terminal to handle
things like Kitty graphics, hyperlinks and synchronized redraws. I built RTTY to
keep those features, stay responsive during heavy output and ride out brief
outages. It uses my existing SSH keys and starts a server only when I connect.

## Install

With recent stable Rust, a C toolchain and CMake, run this on **both machines**:

```sh
cargo install --locked --git https://github.com/leonardcser/rtty rtty
```

Make sure `ssh user@host 'rtty --version'` finds the remote binary.

## Usage

```sh
rtty user@host                           # open a shell
rtty user@host -- htop                   # run a command
rtty --port 60001 user@host              # fix the UDP port
rtty --mode screen --fps 120 user@host   # screen mode
```

Try `rtty --local` without a server. Press `Ctrl-]` to disconnect.

Each session needs one reachable UDP port. The server picks a free port in
**60000-61000** by default. Behind NAT, forward a fixed port and use `--port`
with `--address <public-ip>`. SSH jump hosts do not forward UDP.

## Modes

- **Native** (default) delivers every byte in order. Large output blocks use
  lossless LZ4 when it saves space. Small updates go straight through.
- **Screen** (experimental) can skip stale redraws on slow links. It supports
  text only, without graphics or scrollback.

## Benchmarks

How much does compression help on a slow link? Each native build ran twice on a
simulated 24 Mbps link with 40 ms added round-trip latency. Each run measured 16
keystrokes under load and, separately, recovery after a one-second burst of 60
Hz RGB redraws.

| Metric                        |    Without LZ4 |   With LZ4 |
| ----------------------------- | -------------: | ---------: |
| Median key latency under load |     100-117 ms |   84-96 ms |
| Keys over 100 ms              |          20/32 |       8/32 |
| Time for output to catch up   | Not within 1 s | 397-404 ms |

These short tests measure terminal output, not displayed pixels. See the
[benchmark guide](BENCHMARKS.md) to compare RTTY with SSH on your network.

## Security

RTTY has not undergone a security audit.

- SSH authenticates the connection and hands over a one-time certificate and
  secret. No new keys needed.
- QUIC uses TLS 1.3. Each side proves it knows the secret.
- `--require-pq` enforces post-quantum key exchange for both SSH and QUIC.
- Use a trusted server. Native mode passes control sequences through, including
  clipboard requests.

## Limitations

- Sessions end when QUIC closes or after `--idle-timeout` seconds without a
  response (5-900, default 900). After a long sleep RTTY probes before giving up.
- Queued input runs if the same connection recovers, not on a fresh attach.
- `--transport-status` reserves exit 255 for timeouts and 254 for SSH bootstrap
  failures (including authentication errors). Remote exits 254 and 255 map to 1.
  RTTY never reattaches. Only retry commands that are safe to repeat.
- Only native interactive logins fall back to plain SSH on a five-second initial
  QUIC timeout. Use `--quic-only` to disable this.
- Servers that kill all processes on SSH logout are not supported.
- The terminal must fit all three limits: 512 columns, 256 rows and 65,536
  cells.

## Development

```sh
cargo test --workspace --locked
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all --check
```
