# How RTTY works

SSH, Mosh and RTTY all log in over SSH. They differ in what carries the session
afterwards, and in what happens when your network changes.

## RTTY

SSH starts the server and returns a certificate and a one-time secret, then its
part is done. The session runs over QUIC, where both sides prove they know the
secret. When your network changes, the same QUIC connection continues from your
new address. Output that was in flight is sent again, so none is lost.

This shows native mode. Screen mode sends screen changes instead of every byte.
In both modes, keyboard input travels independently of terminal writes. A slow
local repaint can delay what you see, but not the next key you send.

![RTTY: SSH shares a one-time secret, then QUIC carries every byte and survives a network change](diagrams/rtty.png)

### Faster repeat logins

RTTY honors OpenSSH connection sharing for the bootstrap. If you already use
`ControlMaster` and `ControlPersist` for a host, a second session can skip the
SSH handshake. Each shell still gets fresh credentials and a new QUIC connection.
`--require-pq` disables sharing so that SSH negotiates a fresh key exchange.

To try it for one host, put this in `~/.ssh/config`. Use a socket directory only
you can access. The authenticated master stays open for one minute after its
last session closes.

```sshconfig
Host my-server
    ControlMaster auto
    ControlPath ~/.ssh/rtty-%C
    ControlPersist 1m
```

### Lost packets

A lost key can take an extra round trip or more to resend. So the client sends
every key twice: in the ordered stream, and about 2 ms later in a QUIC datagram.

Other small messages (up to 256 bytes framed) are copied only after a loss, until
128 packets pass without another. The first one lost still needs a normal resend.
Both ends must support this.

The receiver delivers each message once and in order. Screen updates have their
own datagrams and do not use this mechanism.

### Outages

While a network is down, QUIC waits longer and longer between probes, so it can
notice seconds late that the network is back. RTTY probes every 250 ms instead,
or every second after half a minute. Both ends start after half a second plus two
round trips without a confirmation. An idle session sends nothing extra.

### Compression

Native mode compresses output with Zstd as it is sent. Both ends remember the
last 64 KiB, so drawing recent text again costs almost nothing. Older peers use
Zstd or LZ4 without this memory.

A PTY splits large writes into pieces of about 4 KiB. RTTY joins them, waiting at
most 1 ms for the next, so fewer redraws appear half drawn.

### Screen mode

`--mode screen` keeps keystrokes ordered, but lets a newer view replace a
pending one. The server parses every PTY byte. It groups writes for up to
4 ms when starting a redraw or responding to a key. This helps when an app
clears the selection and draws its replacement in separate writes. It also
honors synchronized output, with a 150 ms timeout for a missing end marker.

A delta describes the change from a screen the client has acknowledged. For
scrolling, it can tell the client's offscreen copy to shift rows, then patch
what changed, including fixed status bars. The client compares that complete
view with what's actually visible and wraps the repaint in synchronized output.
It never scrolls the physical terminal just because a packet said to shift rows.

Peers negotiate Zstd for independent screen updates, or LZ4 with older peers.
A delta that fits one QUIC datagram can skip a lost predecessor. If updates
stop before the last one is acknowledged, the server sends a reliable snapshot.
Large updates and the final screen use the reliable stream. A write already in
that stream can still delay a newer view.

The server times updates until the client acknowledges the repaint. If two
successive replies take more than 25 ms longer than the baseline, the server
lets outstanding views drain before publishing another. It still reads the PTY
and handles input. The wait ends by the usual repair deadline, even if an ACK
never arrives. The first frame sent with no updates outstanding establishes a
fresh baseline, so a longer round trip need not mean permanent throttling.
See the [scheduling measurements](../benchmarks/adaptive.md).

Screen mode is experimental. It can't preserve arbitrary terminal graphics,
scrollback or side effects. Use native mode when every byte matters. See the
[alternate-screen measurements](../benchmarks/screen.md).

### Typing prediction

With `--predict`, native mode shows typed characters before the server echoes
them, at a shell prompt or in a full-screen program such as an editor. This is
experimental and only used when the round trip is 30 ms or more. It is
deliberately cautious:

- It starts once the program has echoed a key in the expected place. It starts
  over after a pause, a wrong guess or any key other than printable ASCII.
- It only adds text at a visible cursor. It never guesses an insert, a delete or
  a line wrap.
- Server output and remaining guesses appear in one update, so text does not
  flicker and wrong guesses are replaced.

This is a heuristic. RTTY cannot tell when a remote program disables echo, so a
wrong guess can briefly show private input. Leave prediction off when entering
secrets.

## SSH

One TCP connection carries both the login and the session. It is tied to your
network address, so a network change ends the session.

![SSH: one TCP connection carries every byte and is lost when the network changes](diagrams/ssh.png)

## Mosh

SSH starts the server and returns a session key. Mosh then syncs the screen over
UDP. It survives network changes, but only passes on what its own terminal
emulator supports, so graphics are lost.

![Mosh: SSH shares a session key, then UDP carries screen changes and survives a network change](diagrams/mosh.png)

## Edit the diagrams

The sources are in [diagrams](diagrams). With [Typst](https://typst.app)
installed, run this from the repository root:

```sh
for name in compare rtty ssh mosh; do
    typst compile --ppi 144 "docs/diagrams/$name.typ" "docs/diagrams/$name.png"
done
```
