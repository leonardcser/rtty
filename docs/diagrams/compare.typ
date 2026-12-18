#import "sequence.typ": *
// All three at once. The SSH bootstrap is folded into the first row.
#show: setup.with(840, 450, size: 15pt)
#let panel(x, name, login, out, lost: false) = {
  let (c, r) = (x, x + 196)
  t(x + 98, 30, text(size: 21pt, strong(name)))
  t(c, 64)[terminal]; t(r, 64)[server]
  ln(c, 78, c, 420, s: thin)
  ln(r, 78, r, if lost { 350 } else { 420 }, s: thin)
  msg(c, r, 120, both: true, login)
  msg(c, r, 178)[keys]
  msg(r, c, 222, out)
  outage(c, r, 254)
  if lost {
    ln(c, 350, c + 92, 350, s: dash); cross(c + 98, 350, 6, thin); cross(r, 350, 6, thin)
    t(x + 98, 331)[connection lost]
    msg(c, r, 394, both: true)[log in again]
    ln(r, 394, r, 420, s: thin)
  } else {
    msg(c, r, 350, both: true)[same session]
    msg(r, c, 394, out)
  }
}
#panel(48, [SSH], [SSH login], [every byte], lost: true)
#panel(322, [Mosh], [SSH login, then UDP], [screen changes])
#panel(596, [RTTY], [SSH login, then QUIC], [every byte])
