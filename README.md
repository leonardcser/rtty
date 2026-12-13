# RTTY

A remote terminal that stays responsive on bad networks and keeps your
terminal's features working. Written in Rust.

> **Experimental.** Not security audited.

## Why

I spend most of my day in a terminal over SSH. SSH is reliable and universal,
but it drops when your network changes. Mosh fixes that, but it gives up a lot
of modern terminal features along the way.

RTTY aims for the best of both: you log in over SSH, then the session moves to
QUIC. You get roaming and fast, smooth output, and your terminal keeps working
as it should.

## Features

- **Roaming.** Switch networks without restarting the shell while the QUIC
  session is alive.
- **Native terminal support.** Truecolor, hyperlinks, inline Kitty graphics and
  synchronized updates.
- **Uses your SSH setup.** Same keys, same known hosts, no new identity to
  manage.
- **Encrypted transport.** QUIC with TLS 1.3 prefers hybrid X25519MLKEM768
  and allows X25519 for compatibility.
- **No daemon.** The server starts on demand, one UDP port per session.

## How it compares

|                           | SSH                        | Mosh                                  | RTTY                                    |
| ------------------------- | -------------------------- | ------------------------------------- | --------------------------------------- |
| Roaming and reconnect     | No                         | Yes                                   | Yes                                     |
| Transport                 | TCP                        | UDP, custom protocol                  | QUIC                                    |
| Terminal features         | All                        | Limited to what its emulator supports | All in native mode                      |
| Output model              | Every byte, in order       | Screen state, adaptive updates        | Your choice: every byte or screen diffs |
| Login                     | SSH                        | SSH, then its own UDP session         | Plain SSH, then QUIC, with SSH fallback |

What is different:

- **Input and output.** Native mode handles keystrokes while output is in
  flight. Visible replies still follow earlier output. Screen mode can send
  the next redraw after a short input before the regular frame deadline.
- **Two modes.** Native forwards raw bytes like SSH, so graphics, hyperlinks and
  truecolor work. Screen skips obsolete frames like Mosh. Mosh has only the
  second.
- **Synchronized redraws.** Screen mode waits up to 150 ms for an application
  to finish a synchronized update. This reduces partial redraws on terminals
  that support DEC mode 2026.
- **Lost updates are repaired.** Small diffs use unreliable datagrams. If one is
  lost at the end of a burst, a reliable snapshot follows shortly after.

## Benchmarks

Loopback, 120 Hz, medians of 4 rounds. Mosh was a local fork. FPS here
counts PTY updates between the first and last markers, not displayed frames.

| Client      | Key latency (p50) | Latency under load (p95) | Dense redraw FPS |
| ----------- | ----------------: | -----------------------: | ---------------: |
| RTTY native |           0.28 ms |                  0.54 ms |              120 |
| RTTY screen |           0.40 ms |                  0.89 ms |              120 |
| Mosh        |          19.91 ms |                 21.93 ms |               49 |

These are short spot checks on loopback, not real-world network results. See
[BENCHMARKS.md](BENCHMARKS.md) for methodology and more numbers.

## Install

You need recent stable Rust, a C toolchain and CMake.

```sh
cargo build --release --workspace --locked
```

Install `target/release/rtty` on **both** machines, with matching versions. The
remote binary must be on the SSH `PATH`.

## Usage

```sh
rtty user@host                           # open a shell
rtty user@host -- htop                   # run a command
rtty --port 60001 user@host              # fix the UDP port
rtty --mode screen --fps 120 user@host   # screen mode
```

Each session uses one UDP port. By default the server picks a free port in
**60000-61000**, the same range as Mosh. If only one port is reachable, use
`--port` to select it. Behind NAT, forward that port and pass
`--address <public-ip>`. SSH jump hosts do not forward UDP.

To try it without a remote machine, run `rtty --local`.

Press `Ctrl-]` to disconnect.

### Faster repeat logins

Add this to the client's `~/.ssh/config` to reuse authentication:

```sshconfig
Host dev
    ControlMaster auto
    ControlPath ~/.ssh/rtty-%C
    ControlPersist 2m
```

Repeat logins took about 40 ms in a loopback test. Network latency and
shell startup still matter. `--require-pq` always starts a fresh SSH connection.

## Modes

| Mode                      | Best for            | Notes                                                                                                     |
| ------------------------- | ------------------- | --------------------------------------------------------------------------------------------------------- |
| **native** (default)      | Full fidelity       | Every byte is delivered in order. Packet loss can briefly stall output.                                   |
| **screen** (experimental) | Lossy or slow links | The server tracks the screen and sends only changes. It can skip stale frames. No graphics or scrollback. |

Native mode uses lossless LZ4 when both ends support it and it saves bytes.
It never waits to fill a block. PTY reads under 1 KiB go straight through.

For the smoothest redraws, use a terminal that supports synchronized output (DEC
mode 2026).

## Security

- SSH authenticates the connection and hands over a one-time certificate and
  secret. No new keys needed.
- QUIC uses TLS 1.3. Each side proves it knows the secret.
- `--require-pq` enforces post-quantum key exchange for both SSH and QUIC.
- Use a trusted server. Native mode passes control sequences through, including
  clipboard requests.

## Limitations

- Sessions end when QUIC closes or after 15 minutes without traffic. There is no
  reattach.
- Input typed during an outage is queued and runs on recovery.
- Only native interactive logins fall back to plain SSH on a five-second
  initial QUIC timeout. Use `--quic-only` to disable this.
- Servers that kill all processes on SSH logout are not supported.
- The terminal must fit all three limits: 512 columns, 256 rows and 65,536 cells.

## How it works

SSH starts the remote server and exchanges a secret. The client then connects
over QUIC for the session. Native mode forwards the raw PTY stream. Screen mode
sends diffs against the last state the client acknowledged.

| Crate       | Role                               |
| ----------- | ---------------------------------- |
| `cli`       | Client, SSH launch, raw mode       |
| `protocol`  | Message format and compression     |
| `transport` | QUIC, TLS, authentication, roaming |
| `server`    | PTY and shell                      |
| `screen`    | Screen state and diffs             |
| `bench`     | Benchmark runner                   |

## Development

```sh
cargo test --workspace --locked
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all --check
```
