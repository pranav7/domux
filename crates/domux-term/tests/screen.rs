//! A pane's screen crosses to another machine as VT sequences (decision 0069). A snapshot
//! has no compatibility guarantee across Ghostty commits and the two machines can run
//! different pins, so the screen is written as the sequences any Ghostty reads. What a fresh
//! emulator draws after reading them must be the screen that went in.

use domux_term::{
    Emulator, EmulatorConfig, GhosttyEmulator, Grid, Key, KeyEvent, Mode, Mods, Rgb, ScrollbackPos,
    Size,
};
use std::path::PathBuf;

fn fresh(size: Size) -> GhosttyEmulator {
    GhosttyEmulator::new(EmulatorConfig {
        size,
        scrollback_lines: 1000,
        default_fg: Rgb {
            r: 0xcd,
            g: 0xd6,
            b: 0xf4,
        },
        default_bg: Rgb {
            r: 0x1e,
            g: 0x1e,
            b: 0x2e,
        },
    })
    .expect("ghostty emulator")
}

/// Encodes the screen of `e` and feeds it to a fresh emulator of the same size.
fn replayed(e: &GhosttyEmulator, size: Size) -> GhosttyEmulator {
    let bytes = e.encode_screen().expect("the screen encodes");
    let mut back = fresh(size);
    back.feed(&bytes);
    back
}

fn grid(e: &mut GhosttyEmulator) -> Grid {
    let mut g = Grid::new(e.size());
    e.snapshot_grid(&mut g);
    g
}

fn row_text(g: &Grid, row: u16) -> String {
    g.row(row)
        .iter()
        .filter(|c| c.width > 0)
        .map(|c| c.text.as_str())
        .collect::<String>()
        .trim_end()
        .to_string()
}

fn key_bytes(e: &mut GhosttyEmulator, key: KeyEvent) -> Vec<u8> {
    let mut out = Vec::new();
    e.encode_key(&key, &mut out);
    out
}

#[test]
fn a_screen_fed_to_a_fresh_emulator_draws_the_same_grid() {
    let size = Size { cols: 30, rows: 8 };
    let mut e = fresh(size);
    e.feed(b"\x1b[1mbold\x1b[0m \x1b[38;5;202morange\x1b[0m ");
    e.feed(b"\x1b[38;2;10;200;30;48;2;1;2;3mtrue\x1b[0m \x1b[4m\x1b[58;2;250;0;0munder\x1b[0m\r\n");
    // A soft wrap: 40 characters in 30 columns.
    e.feed(b"0123456789012345678901234567890123456789\r\n");
    e.feed(b"\x1b]8;;https://example.com/x\x1b\\after\x1b]8;;\x1b\\ the wrap\r\n");
    // A cell with only a background survives at the end of a row.
    e.feed(b"end\x1b[44m   \x1b[0m");
    e.feed(b"\x1b[4;8H");
    let mut back = replayed(&e, size);
    assert_eq!(grid(&mut back), grid(&mut e), "every cell");
    assert_eq!(back.cursor(), e.cursor());
    // The 40 digits wrapped over rows 1 and 2, and the wrap is still a wrap.
    assert_eq!(back.logical_line(1), (1, 2));
    assert_eq!(back.logical_line(1), e.logical_line(1));
    assert_eq!(back.logical_line(3), (3, 3));
    // The text under an OSC 8 link crosses and the link does not: this Ghostty's VT formatter
    // writes hyperlinks for HTML only. When a bump makes this fail, the link crosses, and the
    // doc comment on `encode_screen` stops listing it.
    let on_link = ScrollbackPos { row: 3, col: 1 };
    assert_eq!(row_text(&grid(&mut back), 3), "after the wrap");
    assert_eq!(
        e.hyperlink_at(on_link).as_deref(),
        Some("https://example.com/x")
    );
    assert_eq!(back.hyperlink_at(on_link), None);
}

#[test]
fn a_screen_keeps_the_rows_below_its_last_line_of_text() {
    let size = Size { cols: 20, rows: 6 };
    let mut e = fresh(size);
    // 30 lines, then a bottom row of styled spaces and the cursor in the middle.
    for n in 0..30 {
        e.feed(format!("line {n}\r\n").as_bytes());
    }
    e.feed(b"\x1b[6;1H\x1b[44m   \x1b[0m\x1b[3;5H");
    let mut back = replayed(&e, size);
    assert_eq!(back.scrollback_len(), e.scrollback_len());
    assert_eq!(grid(&mut back), grid(&mut e), "every cell");
    assert_eq!(back.cursor(), e.cursor());
    // The same with the blank rows plain.
    let mut e = fresh(size);
    for n in 0..30 {
        e.feed(format!("line {n}\r\n").as_bytes());
    }
    e.feed(b"\x1b[2;3H");
    let mut back = replayed(&e, size);
    assert_eq!(back.scrollback_len(), e.scrollback_len());
    assert_eq!(grid(&mut back), grid(&mut e), "every cell");
    assert_eq!(back.cursor(), e.cursor());
}

#[test]
fn a_screen_carries_the_modes_a_program_set() {
    let size = Size { cols: 20, rows: 4 };
    let mut e = fresh(size);
    e.feed(b"\x1b[?2004h\x1b[?1004h\x1b[?1000h\x1b[?1006h\x1b[?1h\x1b[>1u");
    e.feed(b"primary");
    e.feed(b"\x1b[?1049h\x1b[Halternate");
    let mut back = replayed(&e, size);
    for mode in [
        Mode::AltScreen,
        Mode::BracketedPaste,
        Mode::FocusEvents,
        Mode::AppCursor,
        Mode::MouseTracking,
        Mode::AlternateScroll,
    ] {
        assert_eq!(back.mode_active(mode), e.mode_active(mode), "{mode:?}");
    }
    assert!(
        back.mode_active(Mode::BracketedPaste),
        "the set modes are on"
    );
    let (mut a, mut b) = (Vec::new(), Vec::new());
    e.encode_paste("x", &mut a);
    back.encode_paste("x", &mut b);
    assert_eq!(b, a, "paste");
    let chord = KeyEvent::press(Key::Char('a'), Mods::CTRL | Mods::SHIFT);
    let from_e = key_bytes(&mut e, chord);
    assert_eq!(
        key_bytes(&mut back, chord),
        from_e,
        "the kitty flags crossed"
    );
    assert!(!from_e.is_empty());
    assert_eq!(row_text(&grid(&mut back), 0), "alternate");
    assert_eq!(grid(&mut back), grid(&mut e));
}

#[test]
fn a_screen_carries_the_working_directory() {
    let size = Size { cols: 20, rows: 4 };
    let mut e = fresh(size);
    e.feed(b"\x1b]7;file:///tmp/x\x07");
    let back = replayed(&e, size);
    assert_eq!(back.cwd(), Some(PathBuf::from("/tmp/x")));
}

#[test]
fn a_screen_carries_the_scrollback() {
    let size = Size { cols: 20, rows: 24 };
    let mut e = fresh(size);
    for n in 0..200 {
        e.feed(format!("line {n}\r\n").as_bytes());
    }
    let mut back = replayed(&e, size);
    assert!(e.scrollback_len() > 100);
    assert_eq!(back.scrollback_len(), e.scrollback_len());
    let start = ScrollbackPos { row: 5, col: 0 };
    let end = ScrollbackPos { row: 5, col: 19 };
    assert_eq!(back.text_in_range(start, end), e.text_in_range(start, end));
    assert_eq!(
        back.text_in_range(start, end).as_deref().map(str::trim_end),
        Some("line 5")
    );
}

#[test]
fn a_screen_keeps_its_rows_with_a_scrolling_region_set() {
    let size = Size { cols: 20, rows: 6 };
    let mut e = fresh(size);
    // The region is set after the text, and the cursor is moved inside it, with blank rows
    // below the last line of text.
    for n in 0..30 {
        e.feed(format!("line {n}\r\n").as_bytes());
    }
    e.feed(b"\x1b[1;5r\x1b[3;5H");
    let mut back = replayed(&e, size);
    assert_eq!(back.scrollback_len(), e.scrollback_len());
    assert_eq!(grid(&mut back), grid(&mut e), "every cell");
    assert_eq!(back.cursor(), e.cursor());
    // The region crossed: a line feed at its bottom row scrolls only inside it.
    for screen in [&mut e, &mut back] {
        screen.feed(b"\x1b[5;1H\nmore");
    }
    assert_eq!(
        grid(&mut back),
        grid(&mut e),
        "after a scroll inside the region"
    );
}

#[test]
fn a_screen_keeps_a_wrapped_line_when_the_program_turned_autowrap_off() {
    let size = Size { cols: 30, rows: 6 };
    let mut e = fresh(size);
    e.feed(b"0123456789012345678901234567890123456789\r\nnext");
    e.feed(b"\x1b[?7l");
    let mut back = replayed(&e, size);
    assert_eq!(grid(&mut back), grid(&mut e), "every cell");
    assert_eq!(back.cursor(), e.cursor());
    // Autowrap is still off on the receiver: a long line overwrites the last column.
    for screen in [&mut e, &mut back] {
        screen.feed(b"\r\n0123456789012345678901234567890123456789");
    }
    assert_eq!(grid(&mut back), grid(&mut e), "after more text");
}
