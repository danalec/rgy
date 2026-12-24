// SPDX-License-Identifier: AGPL-3.0-only

//! Oracle tests comparing `rgy_search_ui::term` escapes and key decoding

use crossterm::cursor::{Hide, MoveTo, Show};
use crossterm::event::{
    KeyCode as OracleKeyCode, KeyEvent as OracleKeyEvent, KeyEventKind as OracleKeyEventKind,
    KeyModifiers as OracleKeyModifiers,
};
use crossterm::style::{
    Color as OracleColour, PrintStyledContent, ResetColor, SetBackgroundColor, SetForegroundColor,
};
use crossterm::terminal::{Clear, ClearType, EnterAlternateScreen, LeaveAlternateScreen};

use rgy_search_ui::term::{
    self, Color, Decoded, Decoder, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, Paint, Screen,
};

/// Force ANSI output from `crossterm` regardless of host console/NO_COLOR state.
fn the_terminal_is_one() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        // SAFETY: the variables are set once, to one value, before any test in this binary reaches the oracle: every test calls this first,
        unsafe {
            std::env::set_var("TERM", "xterm-256color");
            // `NO_COLOR` changes crossterm's write-time reset (`\x1b[m` vs `\x1b[39m`);
            std::env::remove_var("NO_COLOR");
        }
    });
}

fn oracle_bytes(command: impl crossterm::Command) -> String {
    let mut bytes = String::new();
    command
        .write_ansi(&mut bytes)
        .expect("a string cannot fail to be written");
    bytes
}

fn written(write: impl FnOnce(&mut Screen<&mut Vec<u8>>) -> std::io::Result<()>) -> Vec<u8> {
    let mut out: Vec<u8> = Vec::new();
    {
        let mut screen = Screen::new(&mut out);
        write(&mut screen).expect("writing to a vector cannot fail");
    }
    out
}

fn oracle_colour(colour: Color) -> OracleColour {
    match colour {
        Color::Reset => OracleColour::Reset,
        Color::Black => OracleColour::Black,
        Color::DarkGrey => OracleColour::DarkGrey,
        Color::Red => OracleColour::Red,
        Color::DarkRed => OracleColour::DarkRed,
        Color::Green => OracleColour::Green,
        Color::DarkGreen => OracleColour::DarkGreen,
        Color::Yellow => OracleColour::Yellow,
        Color::DarkYellow => OracleColour::DarkYellow,
        Color::Blue => OracleColour::Blue,
        Color::DarkBlue => OracleColour::DarkBlue,
        Color::Magenta => OracleColour::Magenta,
        Color::DarkMagenta => OracleColour::DarkMagenta,
        Color::Cyan => OracleColour::Cyan,
        Color::DarkCyan => OracleColour::DarkCyan,
        Color::White => OracleColour::White,
        Color::Grey => OracleColour::Grey,
        Color::Rgb { r, g, b } => OracleColour::Rgb { r, g, b },
    }
}

fn colours() -> Vec<Color> {
    vec![
        Color::Reset,
        Color::Black,
        Color::DarkGrey,
        Color::Red,
        Color::DarkRed,
        Color::Green,
        Color::DarkGreen,
        Color::Yellow,
        Color::DarkYellow,
        Color::Blue,
        Color::DarkBlue,
        Color::Magenta,
        Color::DarkMagenta,
        Color::Cyan,
        Color::DarkCyan,
        Color::White,
        Color::Grey,
        Color::Rgb {
            r: 19,
            g: 18,
            b: 21,
        },
        Color::Rgb {
            r: 255,
            g: 255,
            b: 255,
        },
    ]
}

#[test]
fn the_cursor_move_is_the_oracles_bytes() {
    the_terminal_is_one();
    // 0-based input -> 1-based ANSI wire coordinate, so 65535 overflows in both impls.
    for (x, y) in [(0u16, 0u16), (0, 1), (3, 7), (79, 24), (65534, 65534)] {
        let mine = written(|screen| screen.move_to(x, y));
        let oracle = oracle_bytes(MoveTo(x, y));
        assert_eq!(
            String::from_utf8_lossy(&mine),
            oracle,
            "the move to ({x}, {y}) is not the oracle's bytes"
        );
    }
}

#[test]
fn the_clears_are_the_oracles_bytes() {
    the_terminal_is_one();
    let all = written(|screen| screen.clear_all());
    assert_eq!(
        String::from_utf8_lossy(&all),
        oracle_bytes(Clear(ClearType::All))
    );
    let line = written(|screen| screen.clear_line());
    assert_eq!(
        String::from_utf8_lossy(&line),
        oracle_bytes(Clear(ClearType::CurrentLine))
    );
}

#[test]
fn the_cursors_visibility_is_the_oracles_bytes() {
    the_terminal_is_one();
    let hidden = written(|screen| screen.hide());
    assert_eq!(String::from_utf8_lossy(&hidden), oracle_bytes(Hide));
    let shown = written(|screen| screen.show());
    assert_eq!(String::from_utf8_lossy(&shown), oracle_bytes(Show));
}

#[test]
fn the_alternate_screen_is_the_oracles_bytes() {
    the_terminal_is_one();
    let entered = written(|screen| screen.enter_alternate_screen());
    assert_eq!(
        String::from_utf8_lossy(&entered),
        oracle_bytes(EnterAlternateScreen)
    );
    let left = written(|screen| screen.leave_alternate_screen());
    assert_eq!(
        String::from_utf8_lossy(&left),
        oracle_bytes(LeaveAlternateScreen)
    );
}

#[test]
fn the_colours_are_the_oracles_bytes() {
    the_terminal_is_one();
    for colour in colours() {
        let mine = written(|screen| screen.foreground(colour));
        let oracle = oracle_bytes(SetForegroundColor(oracle_colour(colour)));
        assert_eq!(
            String::from_utf8_lossy(&mine),
            oracle,
            "the foreground {colour:?} is not the oracle's bytes"
        );

        let mine = written(|screen| screen.background(colour));
        let oracle = oracle_bytes(SetBackgroundColor(oracle_colour(colour)));
        assert_eq!(
            String::from_utf8_lossy(&mine),
            oracle,
            "the background {colour:?} is not the oracle's bytes"
        );
    }
}

#[test]
fn the_reset_is_the_oracles_bytes() {
    the_terminal_is_one();
    let mine = written(|screen| screen.reset_colour());
    assert_eq!(String::from_utf8_lossy(&mine), oracle_bytes(ResetColor));
}

/// Exercise `Paint`/`Styled`'s `Display` output (including `reverse` and trailing reset).
#[test]
fn the_attributes_are_the_oracles_bytes() {
    the_terminal_is_one();
    let bold_oracle = oracle_bytes(PrintStyledContent(crossterm::style::Stylize::bold(
        "zen-rs".to_string(),
    )));
    let dim_oracle = oracle_bytes(PrintStyledContent(crossterm::style::Stylize::dim(
        "zen-rs".to_string(),
    )));
    let reverse_oracle = oracle_bytes(PrintStyledContent(crossterm::style::Stylize::reverse(
        "zen-rs".to_string(),
    )));
    assert_eq!("zen-rs".bold().to_string(), bold_oracle);
    assert_eq!("zen-rs".dim().to_string(), dim_oracle);
    assert_eq!("zen-rs".reverse().to_string(), reverse_oracle);
    assert!(
        "zen-rs".reverse().to_string().ends_with("\x1b[0m"),
        "the reverse span does not reset the attributes"
    );
}

#[test]
fn the_text_is_the_oracles_bytes() {
    the_terminal_is_one();
    for text in ["", "zen-rs", "❯ query", ">copy", "a path with a space"] {
        let mine = written(|screen| screen.print(text));
        let oracle = oracle_bytes(crossterm::style::Print(text));
        assert_eq!(
            String::from_utf8_lossy(&mine),
            oracle,
            "the text {text:?} is not the oracle's bytes"
        );
    }
}

#[test]
fn a_styled_span_is_the_oracles_bytes() {
    the_terminal_is_one();
    let combinations = [
        (false, false, false),
        (true, false, false),
        (false, true, false),
        (false, false, true),
        (true, true, true),
    ];
    for colour in colours() {
        for (bold, dim, reverse) in combinations {
            let mut mine = "zen-rs".with(colour);
            if bold {
                mine = mine.bold();
            }
            if dim {
                mine = mine.dim();
            }
            if reverse {
                mine = mine.reverse();
            }
            let mine = mine.to_string();
            let oracle = oracle_bytes(PrintStyledContent(oracle_span(
                "zen-rs", colour, bold, dim, reverse,
            )));
            assert_eq!(
                mine, oracle,
                "the span {colour:?} (bold: {bold}, dim: {dim}, reverse: {reverse}) is not the oracle's bytes"
            );
        }
    }
}

/// Fully qualified because `rgy_search_ui::term::Paint` shares method names.
fn oracle_span(
    text: &str,
    colour: Color,
    bold: bool,
    dim: bool,
    reverse: bool,
) -> crossterm::style::StyledContent<String> {
    let styled = crossterm::style::Stylize::with(text.to_string(), oracle_colour(colour));
    let styled = if bold {
        crossterm::style::Stylize::bold(styled)
    } else {
        styled
    };
    let styled = if dim {
        crossterm::style::Stylize::dim(styled)
    } else {
        styled
    };
    if reverse {
        crossterm::style::Stylize::reverse(styled)
    } else {
        styled
    }
}

fn oracle_key(event: &KeyEvent) -> (OracleKeyCode, OracleKeyModifiers, OracleKeyEventKind) {
    let code = match event.code {
        KeyCode::Backspace => OracleKeyCode::Backspace,
        KeyCode::Enter => OracleKeyCode::Enter,
        KeyCode::Left => OracleKeyCode::Left,
        KeyCode::Right => OracleKeyCode::Right,
        KeyCode::Up => OracleKeyCode::Up,
        KeyCode::Down => OracleKeyCode::Down,
        KeyCode::Home => OracleKeyCode::Home,
        KeyCode::End => OracleKeyCode::End,
        KeyCode::PageUp => OracleKeyCode::PageUp,
        KeyCode::PageDown => OracleKeyCode::PageDown,
        KeyCode::Delete => OracleKeyCode::Delete,
        KeyCode::Esc => OracleKeyCode::Esc,
        KeyCode::Tab => OracleKeyCode::Tab,
        KeyCode::Char(c) => OracleKeyCode::Char(c),
        KeyCode::F(n) => OracleKeyCode::F(n),
    };
    let mut modifiers = OracleKeyModifiers::NONE;
    if event.modifiers.contains(KeyModifiers::SHIFT) {
        modifiers |= OracleKeyModifiers::SHIFT;
    }
    if event.modifiers.contains(KeyModifiers::CONTROL) {
        modifiers |= OracleKeyModifiers::CONTROL;
    }
    if event.modifiers.contains(KeyModifiers::ALT) {
        modifiers |= OracleKeyModifiers::ALT;
    }
    let kind = match event.kind {
        KeyEventKind::Press => OracleKeyEventKind::Press,
        KeyEventKind::Repeat => OracleKeyEventKind::Repeat,
        KeyEventKind::Release => OracleKeyEventKind::Release,
    };
    (code, modifiers, kind)
}

struct Case {
    bytes: &'static [u8],
    key: OracleKeyEvent,
}

fn corpus() -> Vec<Case> {
    let plain = |code| OracleKeyEvent::new(code, OracleKeyModifiers::NONE);
    let control = |code| OracleKeyEvent::new(code, OracleKeyModifiers::CONTROL);
    vec![
        Case {
            bytes: b"a",
            key: plain(OracleKeyCode::Char('a')),
        },
        Case {
            bytes: b"z",
            key: plain(OracleKeyCode::Char('z')),
        },
        Case {
            bytes: b">",
            key: plain(OracleKeyCode::Char('>')),
        },
        Case {
            bytes: b" ",
            key: plain(OracleKeyCode::Char(' ')),
        },
        Case {
            bytes: b"A",
            key: OracleKeyEvent::new(OracleKeyCode::Char('A'), OracleKeyModifiers::SHIFT),
        },
        Case {
            bytes: "❯".as_bytes(),
            key: plain(OracleKeyCode::Char('❯')),
        },
        Case {
            bytes: "ç".as_bytes(),
            key: plain(OracleKeyCode::Char('ç')),
        },
        Case {
            bytes: "ã".as_bytes(),
            key: plain(OracleKeyCode::Char('ã')),
        },
        Case {
            bytes: b"\x01",
            key: control(OracleKeyCode::Char('a')),
        },
        Case {
            bytes: b"\x03",
            key: control(OracleKeyCode::Char('c')),
        },
        Case {
            bytes: b"\x0e",
            key: control(OracleKeyCode::Char('n')),
        },
        Case {
            bytes: b"\x15",
            key: control(OracleKeyCode::Char('u')),
        },
        Case {
            bytes: b"\x17",
            key: control(OracleKeyCode::Char('w')),
        },
        Case {
            bytes: b"\r",
            key: plain(OracleKeyCode::Enter),
        },
        // In raw mode Enter sends `\r`; `\n` decodes as Ctrl+J.
        Case {
            bytes: b"\n",
            key: control(OracleKeyCode::Char('j')),
        },
        Case {
            bytes: b"\t",
            key: plain(OracleKeyCode::Tab),
        },
        Case {
            bytes: b"\x7f",
            key: plain(OracleKeyCode::Backspace),
        },
        Case {
            bytes: b"\x1b[A",
            key: plain(OracleKeyCode::Up),
        },
        Case {
            bytes: b"\x1b[B",
            key: plain(OracleKeyCode::Down),
        },
        Case {
            bytes: b"\x1b[C",
            key: plain(OracleKeyCode::Right),
        },
        Case {
            bytes: b"\x1b[D",
            key: plain(OracleKeyCode::Left),
        },
        Case {
            bytes: b"\x1bOA",
            key: plain(OracleKeyCode::Up),
        },
        Case {
            bytes: b"\x1bOD",
            key: plain(OracleKeyCode::Left),
        },
        Case {
            bytes: b"\x1b[H",
            key: plain(OracleKeyCode::Home),
        },
        Case {
            bytes: b"\x1b[F",
            key: plain(OracleKeyCode::End),
        },
        Case {
            bytes: b"\x1b[1~",
            key: plain(OracleKeyCode::Home),
        },
        Case {
            bytes: b"\x1b[4~",
            key: plain(OracleKeyCode::End),
        },
        Case {
            bytes: b"\x1bOH",
            key: plain(OracleKeyCode::Home),
        },
        Case {
            bytes: b"\x1bOF",
            key: plain(OracleKeyCode::End),
        },
        Case {
            bytes: b"\x1b[3~",
            key: plain(OracleKeyCode::Delete),
        },
        Case {
            bytes: b"\x1b[5~",
            key: plain(OracleKeyCode::PageUp),
        },
        Case {
            bytes: b"\x1b[6~",
            key: plain(OracleKeyCode::PageDown),
        },
        Case {
            bytes: b"\x1b[1;5A",
            key: control(OracleKeyCode::Up),
        },
        Case {
            bytes: b"\x1b[1;5C",
            key: control(OracleKeyCode::Right),
        },
        Case {
            bytes: b"\x1b[3;5~",
            key: control(OracleKeyCode::Delete),
        },
        Case {
            bytes: b"\x1bx",
            key: OracleKeyEvent::new(OracleKeyCode::Char('x'), OracleKeyModifiers::ALT),
        },
        Case {
            bytes: b"\x1b",
            key: plain(OracleKeyCode::Esc),
        },
    ]
}

#[test]
fn the_bytes_are_the_oracles_keys() {
    for case in corpus() {
        let decoded = term::decode(case.bytes, false);
        let Decoded::Key(event, len) = decoded else {
            panic!(
                "the bytes {:?} are not a key, but the oracle calls them {:?}",
                case.bytes, case.key
            );
        };
        assert_eq!(
            len,
            case.bytes.len(),
            "the key of {:?} took the wrong number of bytes",
            case.bytes
        );
        assert_eq!(
            oracle_key(&event),
            (case.key.code, case.key.modifiers, case.key.kind),
            "the bytes {:?} are not the key the oracle calls them",
            case.bytes
        );
    }
}

#[test]
fn a_sequence_that_is_not_whole_is_not_a_key() {
    assert_eq!(term::decode(b"\x1b", true), Decoded::Incomplete);
    assert_eq!(term::decode(b"\x1b[", true), Decoded::Incomplete);
    assert_eq!(term::decode(b"\x1b[1;", true), Decoded::Incomplete);
    assert_eq!(term::decode(b"", false), Decoded::Incomplete);
    assert!(matches!(
        term::decode(b"\x1b[1;5A", true),
        Decoded::Key(_, _)
    ));
}

/// Incomplete UTF-8 returns `Unknown` when `more_may_come` is false so `imp::read` cannot block.
#[test]
fn a_cut_off_character_is_dropped_at_the_end_of_a_run() {
    // 0xc3 starts the two-byte 'é'; 0xe2 0x82 starts the three-byte '€'.
    assert_eq!(term::decode(b"\xc3", false), Decoded::Unknown(1));
    assert_eq!(term::decode(b"\xc3", true), Decoded::Incomplete);
    assert_eq!(term::decode(b"\xe2\x82", false), Decoded::Unknown(2));
    assert_eq!(term::decode(b"\xe2\x82", true), Decoded::Incomplete);
    assert!(matches!(
        term::decode("é".as_bytes(), false),
        Decoded::Key(_, 2)
    ));
}

#[test]
fn a_bracketed_paste_is_delivered_as_text() {
    assert_eq!(term::decode(b"\x1b[999~", false), Decoded::Unknown(6));
    assert_eq!(term::decode(b"\x1b[999~", true), Decoded::Unknown(6));

    // `\r` inside a bracketed paste stays `Char('\r')`, not `Enter`.
    let keys = pasted_keys(b"\x1b[200~a\rb\x1b[201~");
    let codes: Vec<KeyCode> = keys.iter().map(|key| key.code).collect();
    assert_eq!(
        codes,
        vec![KeyCode::Char('a'), KeyCode::Char('\r'), KeyCode::Char('b')],
        "a paste is literal text, not keys"
    );
    assert!(
        !codes.contains(&KeyCode::Enter),
        "a carriage return inside a paste must not be the enter key"
    );

    let mut decoder = Decoder::new();
    assert_eq!(
        decoder.decode(b"\r", false),
        Decoded::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 1)
    );
}

#[test]
fn a_paste_split_across_reads_still_delivers_its_text() {
    let mut decoder = Decoder::new();
    let mut buffer: Vec<u8> = Vec::new();
    buffer.extend_from_slice(b"\x1b[200~a\rb\x1b[20");
    let first = drain(&mut decoder, &mut buffer, true);
    let codes: Vec<KeyCode> = first.iter().map(|key| key.code).collect();
    assert_eq!(
        codes,
        vec![KeyCode::Char('a'), KeyCode::Char('\r'), KeyCode::Char('b')]
    );
    assert_eq!(
        buffer.as_slice(),
        &b"\x1b[20"[..],
        "the unfinished marker waits for more"
    );

    buffer.extend_from_slice(b"1~");
    let second = drain(&mut decoder, &mut buffer, false);
    assert!(second.is_empty(), "the closing marker carries no key");
    assert!(buffer.is_empty(), "the whole marker was consumed");

    assert_eq!(
        decoder.decode(b"\r", false),
        Decoded::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 1)
    );
}

fn drain(decoder: &mut Decoder, buffer: &mut Vec<u8>, more_may_come: bool) -> Vec<KeyEvent> {
    let mut keys = Vec::new();
    loop {
        if buffer.is_empty() {
            break;
        }
        let decoded = decoder.decode(buffer.as_slice(), more_may_come);
        match decoded {
            Decoded::Key(event, len) => {
                keys.push(event);
                buffer.drain(..len);
            }
            Decoded::Unknown(len) => {
                buffer.drain(..len);
            }
            Decoded::Incomplete => break,
        }
    }
    keys
}

fn pasted_keys(bytes: &[u8]) -> Vec<KeyEvent> {
    let mut decoder = Decoder::new();
    let mut buffer = bytes.to_vec();
    drain(&mut decoder, &mut buffer, false)
}

#[test]
fn bracketed_paste_is_switched_on_and_off() {
    assert_eq!(
        written(|screen| screen.enable_bracketed_paste()),
        b"\x1b[?2004h".to_vec()
    );
    assert_eq!(
        written(|screen| screen.disable_bracketed_paste()),
        b"\x1b[?2004l".to_vec()
    );
}
