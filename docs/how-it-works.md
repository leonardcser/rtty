# How RTTY works

SSH, Mosh and RTTY all log in over SSH. They differ in what carries the session
afterwards, and in what happens when your network changes.

## RTTY

SSH starts the server and returns a certificate and a one-time secret, then its
part is done. The session runs over QUIC, where both sides prove they know the
secret. When your network changes, the same QUIC connection continues from your
new address. Output that was in flight is sent again, so none is lost.

This shows native mode. Screen mode sends screen changes instead of every byte.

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

A lost key can take an extra round trip or more to retransmit. When both ends
support recovery, each sender watches for loss reported by QUIC. After a loss,
it schedules a second copy of small messages (up to 256 bytes framed) in a QUIC
datagram about 2 ms later. After 128 sent packets without further observed loss,
it stops copying. The first loss on a clean link still needs normal recovery.

The ordered stream carries every message. A datagram can fill a gap early but
cannot skip one. The receiver delivers each message once. Screen updates have
their own datagrams and do not use this mechanism.

### Typing prediction

With `--predict`, native mode shows typed characters before the server echoes
them. This is experimental and only used when the round trip is 30 ms or more. It
is deliberately cautious:

- It looks for a literal echo of recently typed ASCII that advanced the cursor
  on the same line. It avoids alternate screens, hidden cursors and occupied cells.
- It erases guesses before writing server output and stops guessing on edits,
  unexpected output, a resize or a pause.

This is a heuristic. RTTY cannot tell when a remote program disables echo. A
wrong guess can leave a visual artifact or briefly show private input. Leave
prediction off when entering secrets.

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
