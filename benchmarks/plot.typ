// Response time across networks, drawn from summary.csv.
#let rows = csv("summary.csv", row-type: dictionary)
#set page(width: 840pt, height: 340pt, margin: 0pt, fill: white)
#set text(font: "New Computer Modern", size: 15pt, fill: black)

#let put(x, y, body, a: center + horizon, w: 400) = {
  let dx = if a.x == left { 0 } else if a.x == right { -w } else { -w / 2 }
  place(top + left, dx: (x + dx) * 1pt, dy: (y - 20) * 1pt,
    box(width: w * 1pt, height: 40pt, align(a, body)))
}
#let seg(a, b, s) = place(top + left,
  line(start: a.map(v => v * 1pt), end: b.map(v => v * 1pt), stroke: s))

// Identity comes from the dash, the marker and a direct label, never from color.
#let clients = (
  ssh: (name: "SSH", ink: luma(110), dash: "dashed", width: 1.5pt, shape: "square"),
  mosh: (name: "Mosh", ink: luma(110), dash: "solid", width: 1.5pt, shape: "hollow"),
  rtty: (name: "RTTY", ink: black, dash: "solid", width: 2.5pt, shape: "dot"),
)
#let marker(x, y, c) = {
  let r = if c.shape == "dot" { 4.5 } else { 4 }
  let fill = if c.shape == "hollow" { white } else { c.ink }
  let body = if c.shape == "square" {
    rect(width: 2 * r * 1pt, height: 2 * r * 1pt, fill: fill, stroke: 1.5pt + white)
  } else {
    circle(radius: r * 1pt, fill: fill, stroke: if c.shape == "hollow" { 1.5pt + c.ink } else { 1.5pt + white })
  }
  place(top + left, dx: (x - r) * 1pt, dy: (y - r) * 1pt, body)
}

#let height = 188
#let top-edge = 84
// One panel: categories on x, logarithmic milliseconds on y.
#let panel(x0, width, title, sub, unit, xs, pick, column, ticks) = {
  let (lo, hi) = (calc.log(ticks.first()), calc.log(ticks.last()))
  let px(i) = x0 + width * i / (xs.len() - 1)
  let py(v) = top-edge + height * (1 - (calc.log(v) - lo) / (hi - lo))
  put(x0 - 4, 24, text(size: 18pt, strong(title)), a: left + horizon)
  put(x0 - 4, 47, text(fill: luma(80), sub), a: left + horizon)
  for v in ticks {
    seg((x0, py(v)), (x0 + width, py(v)), .6pt + luma(if v == ticks.first() { 60 } else { 215 }))
    put(x0 - 12, py(v), text(size: 14pt, if v >= 1000 { [#(v / 1000) s] } else { [#v ms] }), a: right + horizon)
  }
  for (i, x) in xs.enumerate() {
    put(px(i), top-edge + height + 18, text(size: 14pt, str(x)), w: 60)
  }
  put(x0 + width / 2, top-edge + height + 44, text(fill: luma(80), unit))
  let ends = ()
  for (key, c) in clients {
    let points = xs.enumerate().map(((i, x)) => {
      let row = rows.find(r => r.client == key and pick(r, x))
      (px(i), py(calc.max(float(row.at(column)), ticks.first())))
    })
    for (a, b) in points.windows(2) {
      seg(a, b, (paint: c.ink, thickness: c.width, dash: c.dash))
    }
    for (x, y) in points { marker(x, y, c) }
    ends.push((points.last().at(1), if key == "rtty" { strong(c.name) } else { c.name }))
  }
  // Keep labels in line order but far enough apart to read.
  ends = ends.sorted(key: e => e.at(0))
  let gap = 18
  let ys = ends.map(e => e.at(0))
  for i in range(1, ys.len()) { ys.at(i) = calc.max(ys.at(i), ys.at(i - 1) + gap) }
  let shift = (ys.sum() - ends.map(e => e.at(0)).sum()) / ys.len()
  for (y, (_, name)) in ys.zip(ends) {
    put(x0 + width + 12, y - shift, name, a: left + horizon)
  }
}
#let at-50ms(workload, ..fields) = (r, x) => {
  r.workload == workload and r.rtt_ms == "50" and fields.named().pairs().all(((k, v)) => r.at(k) == v(x))
}
#panel(66, 276, [Paging through Neovim], [median, 30 pages per second], [connection speed (Mbps)],
  (1, 2, 5, 10, 20, 50, 100),
  at-50ms("page", mbps: x => str(x), loss_percent: _ => "0"),
  "p50_ms", (30, 100, 300, 1000, 3000))
#panel(496, 276, [Scrolling in Neovim], [95th percentile, 30 lines per second], [packets lost each way (%)],
  (0, 1, 2, 5, 10),
  at-50ms("scroll", mbps: _ => "20", loss_percent: x => str(x)),
  "p95_ms", (30, 100, 300, 1000, 3000))
