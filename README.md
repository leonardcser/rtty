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
rtty --predict user@host                 # local echo (experimental)
```

Try `rtty --local` without a server. Press `Ctrl-]` to disconnect.

Leave `--predict` off when entering secrets. It guesses when the remote program
will echo your typing and can briefly display private input.

Each session needs one reachable UDP port, by default a free one in
**60000-61000**. Behind NAT, forward a fixed port and use `--port` with
`--address <public-ip>`. SSH jump hosts do not forward UDP.

## Modes

- **Native** (default) delivers every byte in order, compressed when that saves
  space.
- **Screen** (experimental) can skip stale redraws on slow links. It supports
  text only, without graphics or scrollback.

## Benchmarks

Time from pressing a key to seeing its full effect, with a 50 ms round trip:

![Paging through Neovim at 1 Mbps takes 52 ms with RTTY, 69 ms with Mosh and 1.4 s with SSH. At 5% loss, p95 line scrolling takes 101 ms with RTTY, 198 ms with Mosh and 158 ms with SSH.](benchmarks/plot.png)

Median times on a fast network (100 Mbps, 10 ms round trip) and a poor one
(2 Mbps, 100 ms, 5% packet loss each way):

|                       | Fast: SSH |  Mosh |  RTTY | Poor: SSH |   Mosh |   RTTY |
| --------------------- | --------: | ----: | ----: | --------: | -----: | -----: |
| Typing                |     20 ms | 20 ms | 10 ms |    148 ms | 0.1 ms | 100 ms |
| Neovim, line by line  |     20 ms | 23 ms | 11 ms |    152 ms | 149 ms | 103 ms |
| Neovim, page by page  |     21 ms | 24 ms | 12 ms |     5.0 s | 141 ms | 137 ms |
| Typing, busy screen   |     23 ms | 41 ms | 10 ms |      18 s |    n/a | 696 ms |

Mosh predicts typing before the server replies. With experimental `--predict`,
RTTY also showed typed characters in 0.1 ms at the Bash prompt on the poor
network. That measures local display, not a faster server response.

Measured with OpenSSH 10.6p2, Mosh 1.4.0 and RTTY 0.1.0, all with default
settings. `n/a` means the test never detected a stable starting screen. See the
[benchmark guide](benchmarks/README.md) for the method, more results and how
to run it.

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
