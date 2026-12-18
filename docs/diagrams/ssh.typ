#import "sequence.typ": *
#show: setup.with(840, 590)
#let (c, r) = (240, 720)
#actor(c)[Your terminal]
#actor(r)[SSH server]
#ln(c, 68, c, 560, s: thin)
#ln(r, 68, r, 466, s: thin)
#cross(r, 466, 6, thin)
#msg(c, r, 150, both: true)[log in over TCP]
#msg(c, r, 290)[keys]
#msg(r, c, 338)[output, _every byte_]
#outage(c, r, 384)
#ln(c, 466, 470, 466, s: dash)
#cross(476, 466, 6, thin)
#t(358, 453)[connection lost]
#msg(c, r, 522, both: true)[log in again, _new shell_]
#ln(r, 522, r, 560, s: thin)
#phases
