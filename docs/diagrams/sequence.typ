// Absolute drawing helpers. Coordinates are points from the top left.
#let t(x, y, body, a: center + horizon, w: 500, h: 60) = {
  let dx = if a.x == left { 0 } else if a.x == right { -w } else { -w / 2 }
  let dy = if a.y == top { 0 } else if a.y == bottom { -h } else { -h / 2 }
  place(top + left, dx: (x + dx) * 1pt, dy: (y + dy) * 1pt,
    box(width: w * 1pt, height: h * 1pt, align(a, body)))
}
#let ln(x1, y1, x2, y2, s: 1pt) = place(top + left,
  line(start: (x1 * 1pt, y1 * 1pt), end: (x2 * 1pt, y2 * 1pt), stroke: s))
#let bx(x, y, w, h, s: none) = place(top + left, dx: x * 1pt, dy: y * 1pt,
  rect(width: w * 1pt, height: h * 1pt, stroke: s))
#let poly(fill, ..p) = place(top + left,
  polygon(fill: fill, stroke: none, ..p.pos().map(q => (q.at(0) * 1pt, q.at(1) * 1pt))))
// Horizontal or vertical arrow. k is the head length; the shaft stops inside it.
#let arr(x1, y1, x2, y2, c: black, w: 1, k: 9, both: false) = {
  let len = calc.sqrt(calc.pow(x2 - x1, 2) + calc.pow(y2 - y1, 2))
  let (ux, uy) = ((x2 - x1) / len, (y2 - y1) / len)
  let head(x, y, ux, uy) = poly(c, (x, y),
    (x - ux * k - uy * k * .5, y - uy * k + ux * k * .5),
    (x - ux * k + uy * k * .5, y - uy * k - ux * k * .5))
  let i = k * .8
  let a = if both { i } else { 0 }
  ln(x1 + ux * a, y1 + uy * a, x2 - ux * i, y2 - uy * i, s: w * 1pt + c)
  head(x2, y2, ux, uy)
  if both { head(x1, y1, -ux, -uy) }
}
#let cross(x, y, r, s) = { ln(x - r, y - r, x + r, y + r, s: s); ln(x - r, y + r, x + r, y - r, s: s) }

// Shared sequence diagram: every client uses the same rows, so they compare directly.
#let thin = .8pt + black
#let dash = (paint: black, thickness: .8pt, dash: "dashed")
#let setup(w, h, size: 17pt, body) = {
  set page(width: w * 1pt, height: h * 1pt, margin: 0pt, fill: white)
  set text(font: "New Computer Modern", size: size, fill: black)
  body
}
#let actor(x, name, w: 150) = { bx(x - w / 2, 30, w, 38, s: thin); t(x, 49, name) }
#let msg(x1, x2, y, body, both: false) = {
  arr(x1, y, x2, y, w: .8, k: 9, both: both)
  t((x1 + x2) / 2, y - 13, body)
}
#let outage(x1, x2, y) = {
  bx(x1 + 14, y, x2 - x1 - 28, 46, s: dash)
  t((x1 + x2) / 2, y + 23, [_network changes_])
}
#let phase(x, y1, y2, body) = {
  ln(x, y1, x, y2, s: thin); ln(x, y1, x + 7, y1, s: thin); ln(x, y2, x + 7, y2, s: thin)
  t(x - 12, (y1 + y2) / 2, strong(body), a: right + horizon, w: 130)
}
#let phases = {
  phase(142, 90, 212)[Log in]
  phase(142, 236, 366)[Work]
  phase(142, 384, 548)[Switch]
}
// SSH only bootstraps Mosh and RTTY, then leaves.
#let bootstrap(c, s, r, server, secret) = {
  actor(c)[Your terminal]; actor(s)[SSH]; actor(r, server)
  ln(c, 68, c, 560, s: thin)
  ln(s, 68, s, 212, s: thin); cross(s, 212, 6, thin)
  ln(r, 68, r, 148, s: dash); ln(r, 148, r, 560, s: thin)
  msg(c, s, 112)[log in]
  msg(s, r, 148)[start]
  msg(r, s, 188, secret); msg(s, c, 188, secret)
}
