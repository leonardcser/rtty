#import "sequence.typ": *
#show: setup.with(840, 590)
#let (c, s, r) = (240, 480, 720)
#bootstrap(c, s, r)[RTTY server][one-time secret]
#msg(c, r, 262, both: true)[QUIC handshake, _both prove the secret_]
#msg(c, r, 304)[keys]
#msg(r, c, 346)[output, _every byte_]
#outage(c, r, 384)
#msg(c, r, 474, both: true)[same session, new address]
#msg(r, c, 522)[output continues, _every byte_]
#phases
