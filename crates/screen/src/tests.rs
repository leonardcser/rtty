use super::*;

fn size() -> Size {
    Size::new(80, 24).unwrap()
}
fn render(r: &mut Replica, f: Frame) -> String {
    let Update::Render(s) = r.apply(f).unwrap() else {
        panic!("expected rendering");
    };
    s
}
fn text(r: &Replica) -> String {
    r.history.get(r.id).unwrap().contents()
}

#[test]
fn dropping_and_reordering_does_not_corrupt_the_screen() {
    let mut t = Terminal::new(size());
    let mut r = Replica::default();
    t.process(b"A");
    render(&mut r, t.frame(false).unwrap());
    t.acknowledge(1);
    t.process(b"B");
    let lost = t.frame(false).unwrap();
    t.process(b"C");
    let newer = t.frame(false).unwrap();
    assert_eq!(newer.base, 1);
    render(&mut r, newer);
    assert_eq!(r.apply(lost).unwrap(), Update::Stale);
    assert_eq!(text(&r), "ABC");
}

#[test]
fn delta_reverts_a_change_from_an_unacknowledged_frame() {
    let mut t = Terminal::new(size());
    let mut r = Replica::default();
    let mut display = Parser::default();
    for output in [b"a".as_slice(), b"\rb", b"\ra"] {
        t.process(output);
        display.process(render(&mut r, t.frame(false).unwrap()).as_bytes());
        t.acknowledge(1);
    }
    assert_eq!(display.screen().contents(), "a");
}

#[test]
fn scrolling_from_an_acked_view_preserves_status_lines_and_attributes() {
    let mut t = Terminal::new(size());
    let mut r = Replica::default();
    let mut display = Parser::default();
    // Application margins are not part of a formatted replica snapshot.
    t.process(b"\x1b[3;21r");
    for (top, shift) in [(9, ""), (10, "\x1b[1S"), (12, "\x1b[3S"), (7, "\x1b[2T")] {
        for row in 1..24 {
            t.process(
                format!(
                    "\x1b[{row};1H\x1b[3{}m{:02} {}\x1b[m",
                    (row + top) % 7,
                    row + top,
                    "界λ".repeat(20)
                )
                .as_bytes(),
            );
        }
        t.process(format!("\x1b[24;1H\x1b[7mstatus {top}\x1b[K\x1b[m").as_bytes());
        let f = t.frame(false).unwrap();
        if top != 9 {
            assert_eq!(f.base, 1);
            assert!(f.bytes().unwrap().starts_with(shift.as_bytes()));
        }
        if top == 10 {
            continue;
        }
        display.process(render(&mut r, f).as_bytes());
        t.acknowledge(1);
        assert_eq!(
            display.screen().state_formatted(),
            t.parser.screen().state_formatted()
        );
    }
}

#[test]
fn missing_base_requires_keyframe() {
    let mut t = Terminal::new(size());
    let mut r = Replica::default();
    t.process(b"test");
    t.frame(false).unwrap();
    t.acknowledge(1);
    assert_eq!(
        r.apply(t.frame(false).unwrap()).unwrap(),
        Update::NeedSnapshot
    );
    render(&mut r, t.frame(true).unwrap());
    assert_eq!(text(&r), "test");
}

#[test]
fn history_eviction_falls_back_to_full_screen() {
    let mut t = Terminal::new(size());
    t.frame(false).unwrap();
    t.acknowledge(1);
    for _ in 0..30 {
        t.frame(false).unwrap();
    }
    assert_eq!(t.frame(false).unwrap().base, 0);
}

#[test]
fn resize_invalidates_old_acks() {
    let mut t = Terminal::new(size());
    t.frame(false).unwrap();
    t.resize(Size::new(40, 12).unwrap());
    t.acknowledge(1);
    let f = t.frame(false).unwrap();
    assert_eq!(f.base, 0);
    assert_eq!(f.size, Size::new(40, 12).unwrap());
}

#[test]
fn color_unicode_modes_and_alternate_screen_survive_splits() {
    let mut t = Terminal::new(size());
    let mut r = Replica::default();
    let mut display = Parser::default();
    for chunk in [
        "shell",
        "\x1b[?1049h\x1b[?25l\x1b[?2004h\x1b[38;2;1;2;3m界",
        "\x1b[2;3Hλ",
        "\x1b[?1049l\x1b[?25h\x1b[?2004l",
    ] {
        for b in chunk.bytes() {
            t.process(&[b]);
        }
        display.process(render(&mut r, t.frame(false).unwrap()).as_bytes());
        t.acknowledge(r.id);
        assert_eq!(
            display.screen().state_formatted(),
            t.parser.screen().state_formatted()
        );
    }
}

#[test]
fn screen_preserves_dim_italic_and_both_color_palettes() {
    let mut t = Terminal::new(size());
    let mut r = Replica::default();
    t.process(b"\x1b[2;3;38;2;100;150;200;48;5;123mA");
    render(&mut r, t.frame(false).unwrap());
    let cell = r.history.get(r.id).unwrap().cell(0, 0).unwrap();
    assert!(cell.dim() && cell.italic());
    assert_eq!(cell.fgcolor(), vt100::Color::Rgb(100, 150, 200));
    assert_eq!(cell.bgcolor(), vt100::Color::Idx(123));
}

#[test]
fn synchronized_redraws_can_span_pty_reads() {
    let mut t = Terminal::new(size());
    assert_eq!(t.process(b"\x1b[?2026$p"), b"\x1b[?2026;2$y");
    t.process(b"\x1b[?202");
    assert!(!t.holding_redraw());
    t.process(b"6h\x1b[2Jhello");
    assert!(t.holding_redraw());
    assert_eq!(t.process(b"\x1b[?2026$p"), b"\x1b[?2026;1$y");
    assert_eq!(t.process(b"\x1b[5n\x1b[?2026"), b"\x1b[0n");
    assert!(t.holding_redraw());
    t.process(b"l");
    assert!(!t.holding_redraw());
}

#[test]
fn adjacent_redraws_publish_only_the_completed_screen() {
    let mut t = Terminal::new(size());
    t.process(b"\x1b[?2026hfirst\x1b[?2026l\x1b[?2026h\rhalf");
    assert!(!t.holding_redraw());
    let mut r = Replica::default();
    render(&mut r, t.frame(false).unwrap());
    assert_eq!(r.history.get(r.id).unwrap().contents(), "first");
    assert!(t.holding_redraw());
    t.process(b"way\x1b[?2026l");
    render(&mut r, t.frame(false).unwrap());
    assert_eq!(r.history.get(r.id).unwrap().contents(), "halfway");
}

#[test]
fn terminal_queries_are_answered_and_clipboard_is_not_forwarded() {
    let mut t = Terminal::new(size());
    assert!(t.process(b"hello\x1b[").is_empty());
    assert_eq!(t.process(b"6n"), b"\x1b[1;6R");
    t.process(b"\x1b]52;c;Zm9v\x07");
    let frame = t.frame(true).unwrap();
    assert!(
        !str::from_utf8(frame.bytes().unwrap())
            .unwrap()
            .contains("Zm9v")
    );
}
