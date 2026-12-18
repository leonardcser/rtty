#import "sequence.typ": *
#show: setup.with(840, 590)
#let (c, s, r) = (240, 480, 720)
#bootstrap(c, s, r)[Mosh server][session key]
#msg(c, r, 290)[keys over UDP]
#msg(r, c, 338)[screen changes, _no graphics_]
#outage(c, r, 384)
#msg(c, r, 474, both: true)[same session, new address]
#msg(r, c, 522)[latest screen]
#phases
