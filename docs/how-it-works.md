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
