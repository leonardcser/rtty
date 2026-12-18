# RTTY

RTTY (Remote TTY) is a remote terminal written in Rust. It uses SSH to log in
and encrypted QUIC to keep your shell connected when you switch networks.

> [!NOTE]
> RTTY is in early development. Expect bugs and breaking changes. Feedback is
> welcome!

## Why I built RTTY

I spend most of my day in a terminal over SSH. Two things break my flow: waiting
for a busy terminal to catch up with my typing, and losing my shell when I
switch networks.

Mosh solves roaming, but I also want Kitty graphics, hyperlinks and synchronized
redraws. RTTY keeps those, stays responsive during heavy output and rides out
brief outages. It uses my existing SSH keys and starts a server only when I
connect.

## How it works

RTTY sends every byte like SSH and keeps your session like Mosh.

![SSH loses the connection when the network changes. Mosh keeps the session but sends screen changes. RTTY keeps the session and sends every byte.](docs/diagrams/compare.png)

See [how it works](docs/how-it-works.md) for each one in detail.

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

Each session needs one reachable UDP port, by default a free one in
**60000-61000**. Behind NAT, forward a fixed port and use `--port` with
`--address <public-ip>`. SSH jump hosts do not forward UDP.

## Modes

- **Native** (default) delivers every byte in order, compressed when that saves
  space.
- **Screen** (experimental) can skip stale redraws on slow links. It supports
  text only, without graphics or scrollback.

## Benchmarks

Median time from a keypress to the new content reaching the terminal, on a
simulated 2 Mbps link with 40 ms round-trip latency:

| Workload                    |          SSH |     Mosh |     RTTY |
| --------------------------- | -----------: | -------: | -------: |
| Neovim, 60 lines/s          |     50-51 ms |    61 ms | 41-42 ms |
| Neovim, 60 pages/s          | 2063-2521 ms |    63 ms |    43 ms |
| Lazygit, 30 diff scrolls/s  |     60-63 ms | 54-55 ms |    42 ms |
| Lazygit, 20 file switches/s |   380-388 ms | 50-66 ms | 44-45 ms |
| less, 60 lines/s            |     50-51 ms |    61 ms |    41 ms |

Ranges cover two runs. SSH uses its default settings, without compression. Mosh
is a local fork with prediction disabled. RTTY uses native mode, where
compression can cost a little time on fast links. See the
[benchmark guide](BENCHMARKS.md) for the setup and limits.

## Security

RTTY has not undergone a security audit.

- SSH authenticates the connection and hands over a one-time certificate and
  secret. No new keys needed.
- QUIC uses TLS 1.3, and each side proves it knows the secret.
- `--require-pq` enforces post-quantum key exchange for both SSH and QUIC.
- Use a trusted server. Native mode passes control sequences through, including
  clipboard requests.

## Limitations

- RTTY never reattaches. Sessions end when QUIC closes or after `--idle-timeout`
  seconds without a response (5-900, default 900). After a long sleep, RTTY
  probes before giving up.
- Queued input runs if the same connection recovers, but not in a new session.
- If QUIC does not connect within five seconds, native interactive logins fall
  back to plain SSH. Use `--quic-only` to disable this.
- `--transport-status` reserves exit 255 for timeouts and 254 for SSH bootstrap
  failures, including authentication errors. Remote exits 254 and 255 map to 1.
  Only retry commands that are safe to repeat.
- Servers that kill all processes on SSH logout are not supported.
- The terminal can be at most 512 columns, 256 rows and 65,536 cells.

## Development

```sh
cargo test --workspace --locked
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all --check
```
