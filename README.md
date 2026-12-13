# RTTY - Remote TTY

Experimental Unix remote terminal, written in Rust. One client, one shell or command, one UDP port per session. No system service required.

## Try it locally

Use recent stable Rust, a C toolchain and CMake (AWS-LC). Run from a real terminal:

```sh
cargo build --release --workspace --locked
./target/release/rtty --local
./target/release/rtty --local --mode screen --fps 60 --stats -- top
./target/release/rtty --local -- sh -c 'printf "\033[2;3;38;2;200;130;255mDim italic RGB\033[0m\n"'
```

`--local` uses a private subprocess pipe instead of SSH, but still uses real QUIC, authentication and a PTY on loopback. Type `exit` or press Ctrl-D at a shell prompt. Ctrl-] by itself disconnects and ends the session. Arguments after `--` are passed as argv without shell expansion.

## Connect to another machine

1. Build and install `target/release/rtty` on both machines. The remote binary must be on the noninteractive SSH `PATH`. Use matching versions. Verify the host key independently and add it to known_hosts before use. Check `ssh user@host 'rtty --version'`.
2. Allow a UDP port from your client to the remote machine. By default the server chooses a free port on the address reported by `SSH_CONNECTION`. Specify `--port 60001` to fix the port. For NAT, forward that UDP port and pass `--address IP` to override the advertised IP. SSH jump hosts do not forward UDP automatically.
3. Connect with `rtty user@host`, `rtty --port 60001 user@host` or `rtty --mode screen --fps 120 user@host -- htop`.

### Faster repeat logins

RTTY honors OpenSSH connection sharing. To reuse authentication for two minutes after the last channel closes, put this host-specific block before broader defaults in the **client's** `~/.ssh/config` (replace `dev` with the host alias). Keep `~/.ssh` private to your user.

```sshconfig
Host dev
    ControlMaster auto
    ControlPath ~/.ssh/rtty-%C
    ControlPersist 2m
```

The first connection still authenticates normally. Each login starts a new PTY and QUIC session. `--require-pq` always starts fresh SSH to enforce the exchange algorithm. `rtty --stats dev` reports bootstrap and QUIC time before shell startup.

### Display modes

- **native** (default): reliable PTY bytes in both directions, including terminal queries, ANSI/SGR colors and styles, synchronized updates, hyperlinks and inline Kitty graphics. Uses the client's TERM, COLORTERM and cell/pixel geometry. The local terminal must support the sequences and the remote app may need the matching terminfo. Use direct image data, not remote file paths or shared memory. Native mode does not discard stale output; packet loss can stall later bytes.
- **screen** (experimental): server emulates a VT text grid; client reconstructs retained states and renders diffs. ANSI, indexed/RGB colors, dim, italic, mouse modes and bracketed paste are supported within `vt100`'s capabilities. Not a graphics, scrollback or full escape-sequence emulator. `--fps 1..120` sets the animation rate (default 60); idle screens do not redraw. The first PTY write after a short input bypasses the frame timer. This is a heuristic, not speculative echo: the actual application response can still arrive later.

Both modes currently limit dimensions to 512 columns, 256 rows and 65,536 cells. Use a trusted server: native mode passes through control sequences including clipboard requests, subject to your terminal's own policies.

### Security and roaming

Remote launch uses OpenSSH with your configured connection sharing and key exchange policies. New connections require a known host key. With multiplexing, the existing master's authentication and host verification apply. Recent OpenSSH defaults prefer hybrid key exchange. No new identity keys are needed. SSH delivers an ephemeral certificate and random 256-bit secret. QUIC uses TLS 1.3, preferring X25519MLKEM768 with X25519 available for compatibility. Each endpoint proves possession of the secret with a role-specific HMAC over TLS exporter material. No early data.

`--require-pq` restricts SSH to `mlkem768x25519-sha256` and QUIC to X25519MLKEM768. This protects key exchange, not identity signatures. The MVP has not been security audited.

If the initial QUIC handshake times out after five seconds, a native interactive login prints a warning and opens ordinary SSH instead. This keeps the same host-key and key exchange policy but loses QUIC roaming and RTTY-specific controls. Use `--quic-only` to opt out. Authentication failures, explicit commands, screen mode and established sessions never trigger a retry.

The bootstrap channel closes after delivering the ticket. An SSH master may remain open according to your OpenSSH configuration. Keep the client running during a temporary outage or network change. QUIC keeps stream positions and keys, and probes new UDP routes after traffic stalls. The shell stays in the same PTY as long as the session survives. Idle timeout is 15 minutes without peer traffic. The server address must remain reachable. Server policies that kill all processes on SSH logout are incompatible. Typing during an outage may queue input that will execute on recovery. There is no persistent session registry, client restart/reattach or resumption after QUIC closes.

### Crates

| Path | Responsibility |
| --- | --- |
| `crates/cli` | `rtty`, SSH launch, raw mode, keyboard and resize |
| `crates/protocol` | Bounded message format, dimensions, events, LZ4 frames |
| `crates/transport` | QUIC/TLS, session authentication, migration, stream and datagram I/O |
| `crates/server` | PTY lifecycle, shell, output scheduling |
| `crates/screen` | Server VT state, ACK-based diffs, client replica |
| `crates/bench` | PTY comparison runner and workload |

Screen updates are computed against an acknowledged state retained in a 24-frame history, not the previous transmitted frame. Small deltas use QUIC datagrams. Snapshots and large deltas use a reliable stream with one replaceable pending update. Stale frames are ignored. A lost final datagram is repaired with a reliable snapshot after a short ACK timeout. Input and resize events use the reliable return direction independently of the screen timer.

## Tests and benchmarks

```sh
cargo test --workspace --locked
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all --check
./target/release/rtty-bench --startup 21 --host user@host --targets native,ssh
./target/release/rtty-bench --targets direct,native,screen,mosh --rounds 4
./target/release/rtty-bench --host user@host --samples 100 --frames 180 --rounds 4
```

See [benchmarks](BENCHMARKS.md) for methodology, prerequisites and limitations.
