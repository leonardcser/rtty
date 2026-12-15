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

- **Native** (default) delivers every byte in order. RTTY compresses output
  blocks of 192 bytes or more with Zstd when it saves space. It never waits to
  fill a block. Older peers automatically use LZ4 or uncompressed output.
- **Screen** (experimental) can skip stale redraws on slow links. It supports
  text only, without graphics or scrollback.

## Benchmarks

How long from a keypress to the new content reaching the terminal? These are
median times from two runs per native build on a simulated 2 Mbps link with 40
ms added round-trip latency.

| Workload                    | Previous (LZ4) | Current (Zstd) |
| --------------------------- | -------------: | -------------: |
| Neovim, 60 lines/s          |   48.1-48.2 ms |   45.7-46.0 ms |
| Neovim, 60 pages/s          |   55.1-55.2 ms |   51.9-52.6 ms |
| Lazygit, 30 diff scrolls/s  |   53.4-53.8 ms |   50.4-50.8 ms |
| Lazygit, 20 file switches/s |   63.8-68.8 ms |   55.7-56.0 ms |
| less, 60 lines/s            |   43.9-44.4 ms |   43.9-44.1 ms |

Compression can cost time on fast links. On plain loopback, Neovim paging went
from 3.9-4.7 ms to 4.8-5.0 ms. These tests measure terminal output, not pixels.
See the [benchmark guide](BENCHMARKS.md) to reproduce them or compare with SSH.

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
  response (5-900, default 900). After a long sleep RTTY probes before giving
  up.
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
