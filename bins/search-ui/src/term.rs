// SPDX-License-Identifier: AGPL-3.0-only

//! Custom terminal I/O without `crossterm`, `libc`, or `windows-sys`.
//!
//! Provides ANSI escape sequences, key/mouse decoding, and raw mode on Unix
//! (termios + byte stream) and Windows (console modes + input records or VT bytes).
//! Dev-dependency `crossterm` is used only as the differential test oracle.

use std::collections::VecDeque;
use std::io::Write;
use std::sync::Mutex;

/// Decoded events buffered across reads so [`poll`] sees keys already consumed from
/// the OS buffer (e.g. multi-key pastes) while preserving key/mouse ordering.
static READY: Mutex<VecDeque<Event>> = Mutex::new(VecDeque::new());

fn take_ready() -> Option<Event> {
    let mut ready = READY.lock().unwrap_or_else(|e| e.into_inner());
    ready.pop_front()
}

fn has_ready() -> bool {
    !READY.lock().unwrap_or_else(|e| e.into_inner()).is_empty()
}

fn clear_ready() {
    READY.lock().unwrap_or_else(|e| e.into_inner()).clear();
}

const PASTE_END_WAIT: std::time::Duration = std::time::Duration::from_millis(50);

fn is_paste_end_prefix(bytes: &[u8]) -> bool {
    !bytes.is_empty() && PASTE_END.starts_with(bytes)
}

fn has_paste_end_prefix(bytes: &[u8]) -> bool {
    bytes
        .iter()
        .enumerate()
        .any(|(i, b)| *b == b'\x1b' && PASTE_END.starts_with(&bytes[i..]))
}

/// Drain complete events from `pending` and wait briefly if a bracketed paste
/// end marker may be split across reads.
fn flush_pending<E>(
    pending: &mut Vec<u8>,
    decoder: &mut Decoder,
    mut is_ready: impl FnMut() -> Result<bool, E>,
    mut wait_paste_end: impl FnMut(std::time::Duration) -> Result<bool, E>,
) -> Result<Option<Event>, E> {
    let more = is_ready()? || (decoder.in_paste() && has_paste_end_prefix(pending));
    let mut queue = READY.lock().unwrap_or_else(|e| e.into_inner());
    drain_ready(pending, decoder, more, &mut queue);
    drop(queue);
    if let Some(event) = take_ready() {
        return Ok(Some(event));
    }
    if decoder.in_paste() && is_paste_end_prefix(pending) && !wait_paste_end(PASTE_END_WAIT)? {
        let mut queue = READY.lock().unwrap_or_else(|e| e.into_inner());
        drain_ready(pending, decoder, false, &mut queue);
        drop(queue);
        return Ok(take_ready());
    }
    Ok(None)
}

/// Decodes complete events into `ready`; checks SGR mouse before keys so
/// `CSI < ... M/m` is not dropped as an unknown key sequence.
fn drain_ready(
    pending: &mut Vec<u8>,
    decoder: &mut Decoder,
    more_may_come: bool,
    ready: &mut VecDeque<Event>,
) {
    while !pending.is_empty() {
        match decode_mouse(pending) {
            MouseDecoded::Mouse(mouse, len) => {
                pending.drain(..len);
                ready.push_back(Event::Mouse(mouse));
                continue;
            }
            MouseDecoded::Incomplete => {
                if more_may_come {
                    break;
                }
                let len = pending.len();
                pending.drain(..len);
                continue;
            }
            MouseDecoded::NotMouse => {}
        }
        match decoder.decode(pending, more_may_come) {
            Decoded::Key(key, len) => {
                pending.drain(..len);
                ready.push_back(Event::Key(key));
            }
            Decoded::Unknown(len) => {
                pending.drain(..len);
            }
            Decoded::Incomplete => break,
        }
    }
}

#[cfg(test)]
mod ready_tests {
    use super::{
        Decoder, Event, KeyCode, KeyModifiers, MouseButton, MouseKind, READY, drain_ready,
        has_ready, take_ready,
    };

    fn key_code(event: &Event) -> KeyCode {
        match event {
            Event::Key(key) => key.code,
            other => panic!("a run of keys is not {other:?}"),
        }
    }

    #[test]
    fn every_key_in_one_run_is_produced_in_order() {
        let mut pending = b"abc".to_vec();
        let mut decoder = Decoder::new();
        let mut queue = std::collections::VecDeque::new();
        drain_ready(&mut pending, &mut decoder, true, &mut queue);
        assert!(pending.is_empty(), "the run was consumed");
        let codes: Vec<KeyCode> = queue.iter().map(key_code).collect();
        assert_eq!(
            codes,
            vec![KeyCode::Char('a'), KeyCode::Char('b'), KeyCode::Char('c')]
        );
    }

    #[test]
    fn a_bracketed_paste_run_keeps_its_carriage_return() {
        let mut pending = b"\x1b[200~a\rb\x1b[201~".to_vec();
        let mut decoder = Decoder::new();
        let mut queue = std::collections::VecDeque::new();
        drain_ready(&mut pending, &mut decoder, true, &mut queue);
        assert!(pending.is_empty(), "the burst was consumed");
        let codes: Vec<KeyCode> = queue.iter().map(key_code).collect();
        assert_eq!(
            codes,
            vec![KeyCode::Char('a'), KeyCode::Char('\r'), KeyCode::Char('b')],
            "no Enter, and the markers carry no key of their own"
        );
        assert!(!codes.contains(&KeyCode::Enter), "the paste did not submit");
    }

    #[test]
    fn alt_ctrl_and_shift_navigation_sequences_decode_cleanly() {
        use super::{Decoded, KeyEvent};
        let mut decoder = Decoder::new();
        assert_eq!(
            decoder.decode(b"\x1b\r", false),
            Decoded::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT), 2)
        );
        assert_eq!(
            decoder.decode(b"\x1bm", false),
            Decoded::Key(KeyEvent::new(KeyCode::Char('m'), KeyModifiers::ALT), 2)
        );
        assert_eq!(
            decoder.decode(b"\x1bp", false),
            Decoded::Key(KeyEvent::new(KeyCode::Char('p'), KeyModifiers::ALT), 2)
        );
        assert_eq!(
            decoder.decode(b"\x00", false),
            Decoded::Key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::CONTROL), 1)
        );
        assert_eq!(
            decoder.decode(b"\x1b[1;2A", false),
            Decoded::Key(KeyEvent::new(KeyCode::Up, KeyModifiers::SHIFT), 6)
        );
        assert_eq!(
            decoder.decode(b"\x1b[1;2B", false),
            Decoded::Key(KeyEvent::new(KeyCode::Down, KeyModifiers::SHIFT), 6)
        );
    }

    /// The back-tab is `ESC [ Z` on a unix terminal, and the interface
    /// switches its categories with `Tab`/`Shift+Tab` — the manual says so.
    /// The tests of the panel built the key ready-made; the decoder had no
    /// arm for the bytes, so on a real terminal the key did nothing.
    #[test]
    fn a_back_tab_is_shift_tab_and_a_cut_one_waits() {
        use super::{Decoded, KeyEvent};
        let mut decoder = Decoder::new();
        assert_eq!(
            decoder.decode(b"\x1b[Z", false),
            Decoded::Key(KeyEvent::new(KeyCode::Tab, KeyModifiers::SHIFT), 3)
        );
        assert_eq!(
            decoder.decode(b"\x1b[1;6Z", false),
            Decoded::Key(
                KeyEvent::new(
                    KeyCode::Tab,
                    KeyModifiers::SHIFT.union(KeyModifiers::CONTROL)
                ),
                6
            )
        );
        assert_eq!(decoder.decode(b"\x1b[", true), Decoded::Incomplete);

        // Through the queue the read loop drains, with a key after it.
        let mut pending = b"\x1b[Zx".to_vec();
        let mut queue = std::collections::VecDeque::new();
        drain_ready(&mut pending, &mut decoder, false, &mut queue);
        assert_eq!(
            queue.pop_front(),
            Some(Event::Key(KeyEvent::new(KeyCode::Tab, KeyModifiers::SHIFT)))
        );
        assert!(
            matches!(
                queue.pop_front(),
                Some(Event::Key(key)) if key.code == KeyCode::Char('x')
            ),
            "the key after the back-tab is still a key"
        );
    }

    #[test]
    fn a_cut_sequence_waits_while_more_may_come() {
        let mut pending = b"\xc3".to_vec();
        let mut decoder = Decoder::new();
        let mut queue = std::collections::VecDeque::new();
        drain_ready(&mut pending, &mut decoder, true, &mut queue);
        assert!(queue.is_empty(), "half a character is not a key");
        assert_eq!(pending, b"\xc3", "and the half is kept for the next read");
    }

    #[test]
    fn a_cut_sequence_with_nothing_more_is_dropped() {
        let mut pending = b"\xc3".to_vec();
        let mut decoder = Decoder::new();
        let mut queue = std::collections::VecDeque::new();
        drain_ready(&mut pending, &mut decoder, false, &mut queue);
        assert!(queue.is_empty(), "no key was invented");
        assert!(pending.is_empty(), "and nothing waits for ever");
    }

    #[test]
    fn the_ready_queue_is_what_poll_reads() {
        // Safe to mutate global READY: no other test touches it.
        READY.lock().unwrap_or_else(|e| e.into_inner()).clear();
        assert!(!has_ready(), "the queue starts empty");
        assert!(take_ready().is_none(), "and hands back nothing");
        READY
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push_back(Event::Key(super::KeyEvent::new(
                KeyCode::Char('x'),
                super::KeyModifiers::NONE,
            )));
        assert!(has_ready(), "a decoded key is a key waiting");
        assert_eq!(
            take_ready().map(|event| key_code(&event)),
            Some(KeyCode::Char('x'))
        );
        assert!(!has_ready(), "and it is taken once");
    }

    /// `CSI 1;5 P` decodes as Ctrl+Backspace; `0x08` decodes as Ctrl+h.
    #[test]
    fn the_control_of_the_backspace_has_two_spellings() {
        let mut pending = b"\x1b[1;5P".to_vec();
        let mut decoder = Decoder::new();
        let mut queue = std::collections::VecDeque::new();
        drain_ready(&mut pending, &mut decoder, true, &mut queue);
        assert!(pending.is_empty(), "the sequence was consumed");
        let keys: Vec<(KeyCode, super::KeyModifiers)> = queue
            .iter()
            .map(|event| match event {
                Event::Key(key) => (key.code, key.modifiers),
                other => panic!("a key sequence is not {other:?}"),
            })
            .collect();
        assert_eq!(
            keys,
            vec![(KeyCode::Backspace, super::KeyModifiers::CONTROL)],
            "the sequence is the Control of the Backspace"
        );

        let mut pending = b"\x08".to_vec();
        let mut decoder = Decoder::new();
        let mut queue = std::collections::VecDeque::new();
        drain_ready(&mut pending, &mut decoder, true, &mut queue);
        assert!(pending.is_empty(), "the byte was consumed");
        let keys: Vec<(KeyCode, super::KeyModifiers)> = queue
            .iter()
            .map(|event| match event {
                Event::Key(key) => (key.code, key.modifiers),
                other => panic!("a key byte is not {other:?}"),
            })
            .collect();
        assert_eq!(
            keys,
            vec![(KeyCode::Char('h'), super::KeyModifiers::CONTROL)],
            "the byte is the Control of the `h`"
        );
    }

    /// Function keys (`ESC O P`, `CSI 11 ~`) and extended shortcuts (`CSI u`
    /// and `modifyOtherKeys`) decode to their structured keys and modifiers.
    #[test]
    fn f1_and_extended_csi_shortcuts_decode() {
        assert_eq!(
            super::decode(b"\x1bOP", false),
            super::Decoded::Key(super::KeyEvent::new(KeyCode::F(1), KeyModifiers::NONE), 3)
        );
        assert_eq!(
            super::decode(b"\x1b[11~", false),
            super::Decoded::Key(super::KeyEvent::new(KeyCode::F(1), KeyModifiers::NONE), 5)
        );
        assert_eq!(
            super::decode(b"\x1b[44;5u", false),
            super::Decoded::Key(
                super::KeyEvent::new(KeyCode::Char(','), KeyModifiers::CONTROL),
                7
            )
        );
        assert_eq!(
            super::decode(b"\x1b[27;5;44~", false),
            super::Decoded::Key(
                super::KeyEvent::new(KeyCode::Char(','), KeyModifiers::CONTROL),
                10
            )
        );
        assert_eq!(
            super::decode(b"\x1b[13u", false),
            super::Decoded::Key(super::KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 5)
        );
        assert_eq!(
            super::decode(b"\x1b[9;2u", false),
            super::Decoded::Key(super::KeyEvent::new(KeyCode::Tab, KeyModifiers::SHIFT), 6)
        );
        assert_eq!(
            super::decode(b"\x1b[27u", false),
            super::Decoded::Key(super::KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE), 5)
        );
        assert_eq!(
            super::decode(b"\x1b[127;5u", false),
            super::Decoded::Key(
                super::KeyEvent::new(KeyCode::Backspace, KeyModifiers::CONTROL),
                8
            )
        );
        assert_eq!(
            super::decode(b"\x1b[27;5;13~", false),
            super::Decoded::Key(
                super::KeyEvent::new(KeyCode::Enter, KeyModifiers::CONTROL),
                10
            )
        );
        assert_eq!(
            super::decode(b"\x1b[109;3:1u", false),
            super::Decoded::Key(
                super::KeyEvent::new(KeyCode::Char('m'), KeyModifiers::ALT),
                10
            )
        );
        assert_eq!(
            super::decode(b"\x1b\xff", false),
            super::Decoded::Unknown(2)
        );
        // Tab shortcuts: Ctrl+Shift+T, Ctrl+Alt+T, Ctrl+1, Ctrl+Shift+PgUp/PgDn.
        assert_eq!(
            super::decode(b"\x1b[116;6u", false),
            super::Decoded::Key(
                super::KeyEvent::new(
                    KeyCode::Char('t'),
                    KeyModifiers::CONTROL.union(KeyModifiers::SHIFT)
                ),
                8
            )
        );
        assert_eq!(
            super::decode(b"\x1b\x14", false),
            super::Decoded::Key(
                super::KeyEvent::new(
                    KeyCode::Char('t'),
                    KeyModifiers::CONTROL.union(KeyModifiers::ALT)
                ),
                2
            )
        );
        assert_eq!(
            super::decode(b"\x1b[49;5u", false),
            super::Decoded::Key(
                super::KeyEvent::new(KeyCode::Char('1'), KeyModifiers::CONTROL),
                7
            )
        );
        assert_eq!(
            super::decode(b"\x1b[5;6~", false),
            super::Decoded::Key(
                super::KeyEvent::new(
                    KeyCode::PageUp,
                    KeyModifiers::CONTROL.union(KeyModifiers::SHIFT)
                ),
                6
            )
        );
        assert_eq!(
            super::decode(b"\x1b[6;6~", false),
            super::Decoded::Key(
                super::KeyEvent::new(
                    KeyCode::PageDown,
                    KeyModifiers::CONTROL.union(KeyModifiers::SHIFT)
                ),
                6
            )
        );
    }

    #[test]
    fn split_paste_end_stays_incomplete_while_more_may_come() {
        let mut decoder = Decoder::new();
        assert_eq!(
            decoder.decode(b"\x1b[200~", false),
            super::Decoded::Unknown(6)
        );
        assert!(decoder.in_paste());
        assert_eq!(decoder.decode(b"\x1b[20", true), super::Decoded::Incomplete);
        assert!(super::has_paste_end_prefix(b"abc\x1b[20"));
        assert!(super::is_paste_end_prefix(b"\x1b[20"));
        assert_eq!(
            decoder.decode(b"\x1b[201~", true),
            super::Decoded::Unknown(6)
        );
        assert!(!decoder.in_paste());
    }

    /// SGR mouse (`CSI < Cb;Cx;Cy M/m`) converts 1-based wire coords to 0-based.
    #[test]
    fn an_sgr_mouse_sequence_is_a_mouse_event_among_the_keys() {
        let mut pending = b"a\x1b[<65;11;4Mb".to_vec();
        let mut decoder = Decoder::new();
        let mut queue = std::collections::VecDeque::new();
        drain_ready(&mut pending, &mut decoder, true, &mut queue);
        assert!(pending.is_empty(), "the run was consumed");
        let events: Vec<Event> = queue.into_iter().collect();
        assert_eq!(events.len(), 3, "two keys and a notch: {events:?}");
        assert_eq!(key_code(&events[0]), KeyCode::Char('a'));
        assert_eq!(key_code(&events[2]), KeyCode::Char('b'));
        assert_eq!(
            events[1],
            Event::Mouse(super::MouseEvent {
                kind: MouseKind::ScrollDown,
                column: 10,
                row: 3,
                modifiers: KeyModifiers::NONE,
            }),
            "a notch down at the cell the wire named, counted from zero"
        );
    }

    #[test]
    fn the_wheel_carries_its_modifiers() {
        let notch = |bytes: &[u8]| {
            let mut pending = bytes.to_vec();
            let mut decoder = Decoder::new();
            let mut queue = std::collections::VecDeque::new();
            drain_ready(&mut pending, &mut decoder, false, &mut queue);
            assert!(pending.is_empty(), "the sequence was consumed");
            match queue.pop_front() {
                Some(Event::Mouse(mouse)) => mouse,
                other => panic!("a wheel notch is not {other:?}"),
            }
        };

        let up = notch(b"\x1b[<64;1;1M");
        assert_eq!(up.kind, MouseKind::ScrollUp, "64 is the wheel up");
        assert_eq!(up.modifiers, KeyModifiers::NONE);

        let held = notch(b"\x1b[<65;1;1M");
        assert_eq!(held.kind, MouseKind::ScrollDown, "65 is the wheel down");
        assert_eq!(held.modifiers, KeyModifiers::NONE);

        let control = notch(b"\x1b[<81;1;1M");
        assert_eq!(control.kind, MouseKind::ScrollDown);
        assert_eq!(control.modifiers, KeyModifiers::CONTROL);
        let control_meta = notch(b"\x1b[<89;1;1M");
        assert_eq!(control_meta.kind, MouseKind::ScrollDown);
        assert_eq!(
            control_meta.modifiers,
            KeyModifiers::CONTROL.union(KeyModifiers::ALT),
            "the meta bit is this face's alt"
        );
        let shift = notch(b"\x1b[<69;1;1M");
        assert_eq!(shift.kind, MouseKind::ScrollDown);
        assert_eq!(shift.modifiers, KeyModifiers::SHIFT);
    }

    #[test]
    fn a_press_and_a_release_are_told_apart() {
        let mouse = |bytes: &[u8]| {
            let mut pending = bytes.to_vec();
            let mut decoder = Decoder::new();
            let mut queue = std::collections::VecDeque::new();
            drain_ready(&mut pending, &mut decoder, false, &mut queue);
            match queue.pop_front() {
                Some(Event::Mouse(mouse)) => mouse,
                other => panic!("a mouse sequence is not {other:?}"),
            }
        };
        assert_eq!(
            mouse(b"\x1b[<0;1;1M").kind,
            MouseKind::Press(MouseButton::Left),
            "0 is the left button going down"
        );
        assert_eq!(
            mouse(b"\x1b[<0;1;1m").kind,
            MouseKind::Release(MouseButton::Left),
            "and the same code with a lowercase final byte is its release"
        );
        assert_eq!(
            mouse(b"\x1b[<2;1;1M").kind,
            MouseKind::Press(MouseButton::Right)
        );
        assert_eq!(
            mouse(b"\x1b[<1;1;1M").kind,
            MouseKind::Press(MouseButton::Middle)
        );
        // Drag (32) and plain move (35) are not button presses.
        assert_ne!(
            mouse(b"\x1b[<32;1;1M").kind,
            MouseKind::Press(MouseButton::Left),
            "a drag is not a press"
        );
    }

    #[test]
    fn a_cut_mouse_sequence_waits_and_then_drops() {
        let mut pending = b"\x1b[<65;11".to_vec();
        let mut decoder = Decoder::new();
        let mut queue = std::collections::VecDeque::new();
        drain_ready(&mut pending, &mut decoder, true, &mut queue);
        assert!(queue.is_empty(), "half a notch is not a notch");
        assert_eq!(
            pending, b"\x1b[<65;11",
            "and the half waits for the next read"
        );

        pending.extend_from_slice(b";4M");
        drain_ready(&mut pending, &mut decoder, true, &mut queue);
        assert!(pending.is_empty(), "the whole sequence was consumed");
        assert_eq!(queue.len(), 1, "and it produced the notch it named");

        let mut pending = b"\x1b[<65;11".to_vec();
        let mut decoder = Decoder::new();
        let mut queue = std::collections::VecDeque::new();
        drain_ready(&mut pending, &mut decoder, false, &mut queue);
        assert!(queue.is_empty(), "no notch was invented");
        assert!(pending.is_empty(), "and nothing waits for ever");
    }

    #[test]
    fn a_sequence_that_is_not_a_mouse_sequence_is_still_a_key() {
        let mut pending = b"\x1b[1;5P".to_vec();
        let mut decoder = Decoder::new();
        let mut queue = std::collections::VecDeque::new();
        drain_ready(&mut pending, &mut decoder, false, &mut queue);
        assert_eq!(queue.len(), 1);
        assert_eq!(key_code(&queue[0]), KeyCode::Backspace);
    }
}

// --- the colours ------------------------------------------------------------

/// ANSI SGR reset sequence.
pub const RESET: &str = "\x1b[0m";

/// ANSI 16-colour palette entry or 24-bit RGB colour.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Color {
    Reset,
    Black,
    DarkGrey,
    Red,
    DarkRed,
    Green,
    DarkGreen,
    Yellow,
    DarkYellow,
    Blue,
    DarkBlue,
    Magenta,
    DarkMagenta,
    Cyan,
    DarkCyan,
    White,
    Grey,
    Rgb { r: u8, g: u8, b: u8 },
}

/// Writes the SGR foreground (`38;`) or background (`48;`) colour escape.
/// `NO_COLOR` suppression belongs to the palette layer, not here.
fn write_colour_escape(
    f: &mut impl std::fmt::Write,
    foreground: bool,
    colour: Color,
) -> std::fmt::Result {
    f.write_str("\x1b[")?;
    match colour {
        Color::Reset => f.write_str(if foreground { "39m" } else { "49m" }),
        _ => {
            f.write_str(if foreground { "38;" } else { "48;" })?;
            match colour {
                Color::Black => f.write_str("5;0m"),
                Color::DarkGrey => f.write_str("5;8m"),
                Color::Red => f.write_str("5;9m"),
                Color::DarkRed => f.write_str("5;1m"),
                Color::Green => f.write_str("5;10m"),
                Color::DarkGreen => f.write_str("5;2m"),
                Color::Yellow => f.write_str("5;11m"),
                Color::DarkYellow => f.write_str("5;3m"),
                Color::Blue => f.write_str("5;12m"),
                Color::DarkBlue => f.write_str("5;4m"),
                Color::Magenta => f.write_str("5;13m"),
                Color::DarkMagenta => f.write_str("5;5m"),
                Color::Cyan => f.write_str("5;14m"),
                Color::DarkCyan => f.write_str("5;6m"),
                Color::White => f.write_str("5;15m"),
                Color::Grey => f.write_str("5;7m"),
                Color::Rgb { r, g, b } => write!(f, "2;{r};{g};{b}m"),
                Color::Reset => unreachable!(),
            }
        }
    }
}

fn write_colour_escape_io(
    out: &mut impl Write,
    foreground: bool,
    colour: Color,
) -> std::io::Result<()> {
    let mut buf = [0u8; 24];
    struct BufFmt<'a> {
        buf: &'a mut [u8],
        pos: usize,
    }
    impl std::fmt::Write for BufFmt<'_> {
        fn write_str(&mut self, s: &str) -> std::fmt::Result {
            let bytes = s.as_bytes();
            let end = self.pos + bytes.len();
            if end > self.buf.len() {
                return Err(std::fmt::Error);
            }
            self.buf[self.pos..end].copy_from_slice(bytes);
            self.pos = end;
            Ok(())
        }
    }
    let mut fmt = BufFmt {
        buf: &mut buf,
        pos: 0,
    };
    let _ = write_colour_escape(&mut fmt, foreground, colour);
    out.write_all(&fmt.buf[..fmt.pos])
}

// --- the style --------------------------------------------------------------

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Style {
    foreground: Option<Color>,
    background: Option<Color>,
    bold: bool,
    dim: bool,
    reverse: bool,
}

/// Owned text paired with its ANSI [`Style`].
pub struct Styled {
    style: Style,
    content: String,
}

impl std::fmt::Display for Styled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut reset_background = false;
        let mut reset_foreground = false;
        if let Some(background) = self.style.background {
            write_colour_escape(f, false, background)?;
            reset_background = true;
        }
        if let Some(foreground) = self.style.foreground {
            write_colour_escape(f, true, foreground)?;
            reset_foreground = true;
        }
        let attributes = self.style.bold || self.style.dim || self.style.reverse;
        if self.style.bold {
            f.write_str("\x1b[1m")?;
        }
        if self.style.dim {
            f.write_str("\x1b[2m")?;
        }
        if self.style.reverse {
            f.write_str("\x1b[7m")?;
        }
        f.write_str(&self.content)?;
        if attributes {
            f.write_str("\x1b[0m")
        } else {
            if reset_background {
                f.write_str("\x1b[49m")?;
            }
            if reset_foreground {
                f.write_str("\x1b[39m")?;
            }
            Ok(())
        }
    }
}

/// Strips `ESC [` CSI sequences and replaces other control chars with spaces so
/// untrusted names and previews cannot execute terminal escapes.
pub fn safe_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            if chars.peek() == Some(&'[') {
                chars.next();
                for c in chars.by_ref() {
                    if ('\x40'..='\x7e').contains(&c) {
                        break;
                    }
                }
            }
            continue;
        }
        if c.is_control() {
            out.push(' ');
            continue;
        }
        out.push(c);
    }
    out
}

/// Styling helper methods producing [`Styled`] text.
pub trait Paint {
    fn with(self, colour: Color) -> Styled;
    fn bold(self) -> Styled;
    fn dim(self) -> Styled;
    fn reverse(self) -> Styled;
}

impl Paint for &str {
    fn with(self, colour: Color) -> Styled {
        Styled {
            style: Style {
                foreground: Some(colour),
                ..Style::default()
            },
            content: self.to_string(),
        }
    }

    fn bold(self) -> Styled {
        Styled {
            style: Style {
                bold: true,
                ..Style::default()
            },
            content: self.to_string(),
        }
    }

    fn dim(self) -> Styled {
        Styled {
            style: Style {
                dim: true,
                ..Style::default()
            },
            content: self.to_string(),
        }
    }

    fn reverse(self) -> Styled {
        Styled {
            style: Style {
                reverse: true,
                ..Style::default()
            },
            content: self.to_string(),
        }
    }
}

impl Paint for String {
    fn with(self, colour: Color) -> Styled {
        Styled {
            style: Style {
                foreground: Some(colour),
                ..Style::default()
            },
            content: self,
        }
    }

    fn bold(self) -> Styled {
        Styled {
            style: Style {
                bold: true,
                ..Style::default()
            },
            content: self,
        }
    }

    fn dim(self) -> Styled {
        Styled {
            style: Style {
                dim: true,
                ..Style::default()
            },
            content: self,
        }
    }

    fn reverse(self) -> Styled {
        Styled {
            style: Style {
                reverse: true,
                ..Style::default()
            },
            content: self,
        }
    }
}

impl Paint for char {
    fn with(self, colour: Color) -> Styled {
        self.to_string().with(colour)
    }

    fn bold(self) -> Styled {
        self.to_string().bold()
    }

    fn dim(self) -> Styled {
        self.to_string().dim()
    }

    fn reverse(self) -> Styled {
        self.to_string().reverse()
    }
}

impl Paint for Styled {
    fn with(mut self, colour: Color) -> Styled {
        self.style.foreground = Some(colour);
        self
    }

    fn bold(mut self) -> Styled {
        self.style.bold = true;
        self
    }

    fn dim(mut self) -> Styled {
        self.style.dim = true;
        self
    }

    fn reverse(mut self) -> Styled {
        self.style.reverse = true;
        self
    }
}

// --- the screen -------------------------------------------------------------

/// Everything the interface turns on, turned off: the colour, the bracketed
/// paste, the mouse, the cursor, the alternate screen — in the order they
/// are turned off when the interface leaves.
///
/// It is one list on purpose. [`Screen::give_back`] writes it when the guard
/// goes, and on unix the fatal-signal handler writes it itself
/// (`imp::rescue_on_signal`), because a signal is the one way out that runs
/// no destructor; two lists of the same thing stop being the same thing.
pub const GIVE_BACK: &[u8] = b"\x1b[0m\x1b[?2004l\x1b[?1006l\x1b[?1000l\x1b[?25h\x1b[?1049l";

/// ANSI escape writer over an arbitrary [`Write`] sink.
pub struct Screen<W: Write> {
    out: W,
}

impl<W: Write> Screen<W> {
    pub fn new(out: W) -> Self {
        Screen { out }
    }

    /// Moves the cursor to zero-based cell `(x, y)`.
    pub fn move_to(&mut self, x: u16, y: u16) -> std::io::Result<()> {
        write!(self.out, "\x1b[{};{}H", y + 1, x + 1)?;
        Ok(())
    }

    pub fn hide(&mut self) -> std::io::Result<()> {
        self.out.write_all(b"\x1b[?25l")?;
        Ok(())
    }

    pub fn show(&mut self) -> std::io::Result<()> {
        self.out.write_all(b"\x1b[?25h")?;
        Ok(())
    }

    pub fn clear_all(&mut self) -> std::io::Result<()> {
        self.out.write_all(b"\x1b[2J")?;
        Ok(())
    }

    pub fn clear_line(&mut self) -> std::io::Result<()> {
        self.out.write_all(b"\x1b[2K")?;
        Ok(())
    }

    pub fn enter_alternate_screen(&mut self) -> std::io::Result<()> {
        self.out.write_all(b"\x1b[?1049h")?;
        Ok(())
    }

    pub fn leave_alternate_screen(&mut self) -> std::io::Result<()> {
        self.out.write_all(b"\x1b[?1049l")?;
        Ok(())
    }

    /// Enables bracketed paste (`?2004h`) so embedded newlines stay literal text.
    pub fn enable_bracketed_paste(&mut self) -> std::io::Result<()> {
        self.out.write_all(b"\x1b[?2004h")?;
        Ok(())
    }

    pub fn disable_bracketed_paste(&mut self) -> std::io::Result<()> {
        self.out.write_all(b"\x1b[?2004l")?;
        Ok(())
    }

    /// Enables button/wheel reporting (`?1000h`) with SGR encoding (`?1006h`) for
    /// modifiers and columns > 223; motion modes 1002/1003 stay off.
    pub fn enable_mouse_reporting(&mut self) -> std::io::Result<()> {
        self.out.write_all(b"\x1b[?1000h\x1b[?1006h")?;
        Ok(())
    }

    /// Disables SGR and basic mouse reporting in reverse order.
    pub fn disable_mouse_reporting(&mut self) -> std::io::Result<()> {
        self.out.write_all(b"\x1b[?1006l\x1b[?1000l")?;
        Ok(())
    }

    /// Turns off everything the interface turned on ([`GIVE_BACK`]).
    pub fn give_back(&mut self) -> std::io::Result<()> {
        self.out.write_all(GIVE_BACK)
    }

    pub fn background(&mut self, colour: Color) -> std::io::Result<()> {
        write_colour_escape_io(&mut self.out, false, colour)
    }

    pub fn foreground(&mut self, colour: Color) -> std::io::Result<()> {
        write_colour_escape_io(&mut self.out, true, colour)
    }

    pub fn reset_colour(&mut self) -> std::io::Result<()> {
        self.out.write_all(b"\x1b[0m")?;
        Ok(())
    }

    pub fn print(&mut self, text: &str) -> std::io::Result<()> {
        self.out.write_all(text.as_bytes())?;
        Ok(())
    }

    pub fn flush(&mut self) -> std::io::Result<()> {
        self.out.flush()
    }
}

// --- the keys ---------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyCode {
    Backspace,
    Enter,
    Left,
    Right,
    Up,
    Down,
    Home,
    End,
    PageUp,
    PageDown,
    Delete,
    Esc,
    Tab,
    F(u8),
    Char(char),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct KeyModifiers(u8);

impl KeyModifiers {
    pub const NONE: KeyModifiers = KeyModifiers(0);
    pub const SHIFT: KeyModifiers = KeyModifiers(0b0000_0001);
    pub const CONTROL: KeyModifiers = KeyModifiers(0b0000_0010);
    pub const ALT: KeyModifiers = KeyModifiers(0b0000_0100);

    pub fn contains(&self, other: KeyModifiers) -> bool {
        self.0 & other.0 == other.0
    }

    pub fn union(self, other: KeyModifiers) -> KeyModifiers {
        KeyModifiers(self.0 | other.0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyEventKind {
    Press,
    Repeat,
    Release,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    Key(KeyEvent),
    Mouse(MouseEvent),
    Resize(u16, u16),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseButton {
    Left,
    Middle,
    Right,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseKind {
    ScrollUp,
    ScrollDown,
    Press(MouseButton),
    Release(MouseButton),
    Drag(MouseButton),
    Moved,
}

/// Mouse event with zero-based coordinates (converted from SGR 1-based wire coords).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MouseEvent {
    pub kind: MouseKind,
    pub column: u16,
    pub row: u16,
    pub modifiers: KeyModifiers,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MouseDecoded {
    Mouse(MouseEvent, usize),
    NotMouse,
    Incomplete,
}

/// Decodes SGR mouse input (`CSI < Cb;Cx;Cy M/m`; X10 is unsupported).
/// `Cb` bits: 4=Shift, 8=Alt/Meta, 16=Ctrl, 32=motion, 64=wheel; `Cx`/`Cy` are 1-based.
fn decode_mouse(bytes: &[u8]) -> MouseDecoded {
    if !bytes.starts_with(b"\x1b[<") {
        return MouseDecoded::NotMouse;
    }
    let mut end = 3;
    while end < bytes.len() && (bytes[end].is_ascii_digit() || bytes[end] == b';') {
        end += 1;
    }
    if end == bytes.len() {
        return MouseDecoded::Incomplete;
    }
    let final_byte = bytes[end];
    if final_byte != b'M' && final_byte != b'm' {
        return MouseDecoded::NotMouse;
    }
    let length = end + 1;

    let mut parts = bytes[3..end].split(|b| *b == b';');
    let code = parts.next().and_then(number_of).unwrap_or(0);
    let column = parts.next().and_then(number_of).unwrap_or(1);
    let row = parts.next().and_then(number_of).unwrap_or(1);
    if parts.next().is_some() {
        return MouseDecoded::NotMouse;
    }

    let mut modifiers = KeyModifiers::NONE;
    if code & 4 != 0 {
        modifiers = modifiers.union(KeyModifiers::SHIFT);
    }
    if code & 8 != 0 {
        modifiers = modifiers.union(KeyModifiers::ALT);
    }
    if code & 16 != 0 {
        modifiers = modifiers.union(KeyModifiers::CONTROL);
    }

    let button = match code & 0b11 {
        0 => MouseButton::Left,
        1 => MouseButton::Middle,
        _ => MouseButton::Right,
    };
    let kind = if code & 64 != 0 {
        if code & 1 == 0 {
            MouseKind::ScrollUp
        } else {
            MouseKind::ScrollDown
        }
    } else if code & 32 != 0 {
        match code & 0b11 {
            3 => MouseKind::Moved,
            _ => MouseKind::Drag(button),
        }
    } else if final_byte == b'm' {
        MouseKind::Release(button)
    } else {
        MouseKind::Press(button)
    };

    MouseDecoded::Mouse(
        MouseEvent {
            kind,
            column: column.saturating_sub(1).min(u16::MAX as u32) as u16,
            row: row.saturating_sub(1).min(u16::MAX as u32) as u16,
            modifiers,
        },
        length,
    )
}

fn number_of(bytes: &[u8]) -> Option<u32> {
    std::str::from_utf8(bytes).ok()?.parse::<u32>().ok()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyEvent {
    pub code: KeyCode,
    pub modifiers: KeyModifiers,
    pub kind: KeyEventKind,
}

impl KeyEvent {
    pub fn new(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
        KeyEvent {
            code,
            modifiers,
            kind: KeyEventKind::Press,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decoded {
    Key(KeyEvent, usize),
    Unknown(usize),
    Incomplete,
}

const PASTE_START: &[u8] = b"\x1b[200~";
const PASTE_END: &[u8] = b"\x1b[201~";

/// Stateful byte decoder carrying bracketed-paste state across reads so embedded
/// `\r`/`\n` stay literal text.
#[derive(Debug, Clone, Copy, Default)]
pub struct Decoder {
    paste: bool,
}

impl Decoder {
    pub const fn new() -> Decoder {
        Decoder { paste: false }
    }

    pub const fn in_paste(&self) -> bool {
        self.paste
    }

    /// Decodes the first token; incomplete sequences wait only when `more_may_come`.
    pub fn decode(&mut self, bytes: &[u8], more_may_come: bool) -> Decoded {
        if bytes.is_empty() {
            return Decoded::Incomplete;
        }
        if self.paste {
            if bytes.starts_with(PASTE_END) {
                self.paste = false;
                return Decoded::Unknown(PASTE_END.len());
            }
            if PASTE_END.starts_with(bytes) && more_may_come {
                return Decoded::Incomplete;
            }
            return decode_char(bytes, more_may_come);
        }
        if bytes.starts_with(PASTE_START) {
            self.paste = true;
            return Decoded::Unknown(PASTE_START.len());
        }
        // Wait for a split paste-start marker before `decode_csi` drops it.
        if PASTE_START.starts_with(bytes) && more_may_come {
            return Decoded::Incomplete;
        }
        decode_key(bytes, more_may_come)
    }
}

/// Stateless single-token decoder (use [`Decoder`] across reads for bracketed paste).
pub fn decode(bytes: &[u8], more_may_come: bool) -> Decoded {
    Decoder::new().decode(bytes, more_may_come)
}

fn decode_key(bytes: &[u8], more_may_come: bool) -> Decoded {
    let Some(first) = bytes.first().copied() else {
        return Decoded::Incomplete;
    };
    match first {
        b'\x1b' => decode_escape(bytes, more_may_come),
        b'\r' => Decoded::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 1),
        // Raw mode sends `\r` for Enter; `\n` is Ctrl+J.
        b'\t' => Decoded::Key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE), 1),
        0x7f => Decoded::Key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE), 1),
        c @ 0x01..=0x1a => Decoded::Key(
            KeyEvent::new(
                KeyCode::Char((c - 0x01 + b'a') as char),
                KeyModifiers::CONTROL,
            ),
            1,
        ),
        c @ 0x1c..=0x1f => Decoded::Key(
            KeyEvent::new(
                KeyCode::Char((c - 0x1c + b'4') as char),
                KeyModifiers::CONTROL,
            ),
            1,
        ),
        0x00 => Decoded::Key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::CONTROL), 1),
        _ => decode_char(bytes, more_may_come),
    }
}

/// Decodes one UTF-8 scalar; drops truncated leads when `!more_may_come` to avoid blocking.
fn decode_char(bytes: &[u8], more_may_come: bool) -> Decoded {
    let width = utf8_width(bytes[0]);
    if bytes.len() < width {
        return if more_may_come {
            Decoded::Incomplete
        } else {
            Decoded::Unknown(bytes.len())
        };
    }
    let Ok(text) = std::str::from_utf8(&bytes[..width]) else {
        return Decoded::Unknown(width);
    };
    let Some(c) = text.chars().next() else {
        return Decoded::Unknown(width);
    };
    let modifiers = if c.is_uppercase() {
        KeyModifiers::SHIFT
    } else {
        KeyModifiers::NONE
    };
    Decoded::Key(KeyEvent::new(KeyCode::Char(c), modifiers), width)
}

fn utf8_width(first: u8) -> usize {
    match first {
        0x00..=0x7f => 1,
        0xc0..=0xdf => 2,
        0xe0..=0xef => 3,
        0xf0..=0xf7 => 4,
        _ => 1,
    }
}

fn decode_escape(bytes: &[u8], more_may_come: bool) -> Decoded {
    match bytes.get(1) {
        None => {
            if more_may_come {
                Decoded::Incomplete
            } else {
                Decoded::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE), 1)
            }
        }
        Some(b'O') => decode_ss3(bytes),
        Some(b'[') => decode_csi(bytes),
        Some(b'\x1b') => Decoded::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE), 1),
        Some(_) => match decode(&bytes[1..], more_may_come) {
            Decoded::Key(mut event, len) => {
                event.modifiers = event.modifiers.union(KeyModifiers::ALT);
                Decoded::Key(event, len + 1)
            }
            Decoded::Unknown(len) => Decoded::Unknown(len + 1),
            Decoded::Incomplete => Decoded::Incomplete,
        },
    }
}

/// Decodes `ESC O` application-mode keys.
fn decode_ss3(bytes: &[u8]) -> Decoded {
    let Some(final_byte) = bytes.get(2).copied() else {
        return Decoded::Incomplete;
    };
    let code = match final_byte {
        b'A' => KeyCode::Up,
        b'B' => KeyCode::Down,
        b'C' => KeyCode::Right,
        b'D' => KeyCode::Left,
        b'H' => KeyCode::Home,
        b'F' => KeyCode::End,
        b'P' => KeyCode::F(1),
        b'Q' => KeyCode::F(2),
        b'R' => KeyCode::F(3),
        b'S' => KeyCode::F(4),
        _ => return Decoded::Unknown(3),
    };
    Decoded::Key(KeyEvent::new(code, KeyModifiers::NONE), 3)
}

fn parse_csi_u32(param: &[u8]) -> Option<u32> {
    let head = param.split(|b| *b == b':').next().unwrap_or(param);
    std::str::from_utf8(head).ok()?.parse::<u32>().ok()
}

fn csi_key_code(code: u32) -> Option<KeyCode> {
    match code {
        9 => Some(KeyCode::Tab),
        13 => Some(KeyCode::Enter),
        27 => Some(KeyCode::Esc),
        127 => Some(KeyCode::Backspace),
        _ => char::from_u32(code).map(KeyCode::Char),
    }
}

fn decode_csi(bytes: &[u8]) -> Decoded {
    // ECMA-48 CSI: parameter bytes (0x30..=0x3F), intermediate bytes (0x20..=0x2F),
    // and final byte (0x40..=0x7E).
    let mut param_end = 2;
    while param_end < bytes.len() && (0x30..=0x3F).contains(&bytes[param_end]) {
        param_end += 1;
    }
    let mut end = param_end;
    while end < bytes.len() && (0x20..=0x2F).contains(&bytes[end]) {
        end += 1;
    }
    if end == bytes.len() {
        return Decoded::Incomplete;
    }
    let final_byte = bytes[end];
    let length = end + 1;
    if !(0x40..=0x7E).contains(&final_byte) {
        return Decoded::Unknown(length);
    }
    let params = &bytes[2..param_end];
    let has_private = params.first().is_some_and(|b| matches!(b, b'<'..=b'?'));
    if end > param_end || has_private {
        return Decoded::Unknown(length);
    }

    let mut parts = params.split(|b| *b == b';');
    let first = parts.next().unwrap_or(b"");
    let second = parts.next();
    let third = parts.next();
    let mut modifiers = second
        .and_then(parse_csi_u32)
        .and_then(|m| u8::try_from(m).ok())
        .map(modifiers_of)
        .unwrap_or(KeyModifiers::NONE);

    let code = match final_byte {
        b'A' => KeyCode::Up,
        b'B' => KeyCode::Down,
        b'C' => KeyCode::Right,
        b'D' => KeyCode::Left,
        b'H' => KeyCode::Home,
        b'F' => KeyCode::End,
        // `CSI Z` is the back-tab: Shift+Tab in every terminal that has the
        // key (`kcbt=\E[Z` in the terminfo of xterm, VTE, kitty, foot, tmux
        // and screen). The sequence carries no modifier of its own and the
        // key is Shift's by definition: a Tab without it completes a word
        // and steps a category forward. Until 2026-12-26 the arm was not
        // here, and the key the manual promises did nothing on unix.
        b'Z' => {
            modifiers = modifiers.union(KeyModifiers::SHIFT);
            KeyCode::Tab
        }
        // `CSI 1;5 P` is Ctrl+Backspace (`0x08` decodes as Ctrl+h).
        b'P' => KeyCode::Backspace,
        b'u' => {
            let Some(code) = parse_csi_u32(first).and_then(csi_key_code) else {
                return Decoded::Unknown(length);
            };
            code
        }
        b'~' => match first {
            b"1" | b"7" => KeyCode::Home,
            b"3" => KeyCode::Delete,
            b"4" | b"8" => KeyCode::End,
            b"5" => KeyCode::PageUp,
            b"6" => KeyCode::PageDown,
            b"11" => KeyCode::F(1),
            b"12" => KeyCode::F(2),
            b"13" => KeyCode::F(3),
            b"14" => KeyCode::F(4),
            b"15" => KeyCode::F(5),
            b"17" => KeyCode::F(6),
            b"18" => KeyCode::F(7),
            b"19" => KeyCode::F(8),
            b"20" => KeyCode::F(9),
            b"21" => KeyCode::F(10),
            b"23" => KeyCode::F(11),
            b"24" => KeyCode::F(12),
            b"27" => {
                let Some(code) = third.and_then(parse_csi_u32).and_then(csi_key_code) else {
                    return Decoded::Unknown(length);
                };
                code
            }
            _ => return Decoded::Unknown(length),
        },
        _ => return Decoded::Unknown(length),
    };
    Decoded::Key(KeyEvent::new(code, modifiers), length)
}

/// CSI modifier parameter is bitmask + 1 (1=none, 5=Ctrl).
fn modifiers_of(mask: u8) -> KeyModifiers {
    let bits = mask.saturating_sub(1);
    let mut modifiers = KeyModifiers::NONE;
    if bits & 1 != 0 {
        modifiers = modifiers.union(KeyModifiers::SHIFT);
    }
    if bits & 2 != 0 {
        modifiers = modifiers.union(KeyModifiers::ALT);
    }
    if bits & 4 != 0 {
        modifiers = modifiers.union(KeyModifiers::CONTROL);
    }
    modifiers
}

// --- the terminal -----------------------------------------------------------

pub fn enable_raw_mode() -> std::io::Result<()> {
    imp::enable_raw_mode()
}

pub fn disable_raw_mode() -> std::io::Result<()> {
    imp::disable_raw_mode()
}

/// Asks for the signals that end the process with no destructor run, so
/// that the terminal is given back before the process goes.
///
/// The guard restores the terminal in its `Drop`, and a panic unwinds
/// through it; a `SIGTERM`, a `SIGHUP` or a `SIGINT` from outside does not.
/// Measured on 2026-12-26 with the real interface on a pseudo-terminal: a
/// `SIGTERM` left the terminal in raw mode and on the alternate screen,
/// where an exit through the exit box left it cooked and on the main screen.
/// After the rescue the process dies as the signal said it would.
pub fn arm_the_rescue() {
    imp::arm_the_rescue();
}

/// Stops asking: the guard is giving the terminal back itself.
pub fn disarm_the_rescue() {
    imp::disarm_the_rescue();
}

pub fn size() -> std::io::Result<(u16, u16)> {
    imp::size()
}

pub fn poll(timeout: std::time::Duration) -> std::io::Result<bool> {
    imp::poll(timeout)
}

pub fn read() -> std::io::Result<Event> {
    imp::read()
}

/// Bounded wait interval (~100 ms) so idle resizes and async updates (previews,
/// daemon startup) repaint without needing Unix signal handlers.
pub(crate) const TICK: std::time::Duration = std::time::Duration::from_millis(100);

pub(crate) fn size_changed(drawn: (u16, u16), now: (u16, u16)) -> bool {
    drawn != now
}

/// Returns `Event::Resize` when `now` differs from `drawn`.
pub(crate) fn resize_event(drawn: (u16, u16), now: (u16, u16)) -> Option<Event> {
    size_changed(drawn, now).then_some(Event::Resize(now.0, now.1))
}

#[cfg(test)]
mod screen_tests {
    use super::{GIVE_BACK, Screen};

    /// The private modes in `bytes`: the digits of every `ESC [ ? <n> h`
    /// and `ESC [ ? <n> l`, with the letter that turned the mode on or off.
    fn private_modes(bytes: &[u8]) -> Vec<(Vec<u8>, u8)> {
        let mut found = Vec::new();
        let mut at = 0;
        while at + 3 <= bytes.len() {
            if bytes[at] == 0x1b && bytes[at + 1] == b'[' && bytes[at + 2] == b'?' {
                let mut end = at + 3;
                while end < bytes.len() && bytes[end].is_ascii_digit() {
                    end += 1;
                }
                if end < bytes.len() && matches!(bytes[end], b'h' | b'l') {
                    found.push((bytes[at + 3..end].to_vec(), bytes[end]));
                    at = end + 1;
                    continue;
                }
            }
            at += 1;
        }
        found
    }

    /// Every private mode the entry writes is written back with the other
    /// letter: a mode left on is a shell that scrolls the mouse and pastes by
    /// itself after the interface is gone. (The cursor is the odd one: it is
    /// hidden with `l`, so the goodbye shows it with `h`.)
    #[test]
    fn the_goodbye_turns_back_every_mode_the_entry_turns() {
        let mut sink = Vec::new();
        {
            let mut screen = Screen::new(&mut sink);
            screen.enter_alternate_screen().unwrap();
            screen.enable_bracketed_paste().unwrap();
            screen.enable_mouse_reporting().unwrap();
            screen.hide().unwrap();
        }
        let entry = private_modes(&sink);
        assert!(!entry.is_empty(), "the entry writes modes");
        let goodbye = private_modes(GIVE_BACK);
        for (number, letter) in &entry {
            let back = if *letter == b'h' { b'l' } else { b'h' };
            assert!(
                goodbye
                    .iter()
                    .any(|(theirs, state)| theirs == number && *state == back),
                "mode {} is written {} and the goodbye does not write it back",
                String::from_utf8_lossy(number),
                *letter as char
            );
        }
    }

    /// The one list is the five writes the guard always made, in their order.
    #[test]
    fn the_goodbye_is_what_the_screen_wrote_when_it_gave_back() {
        let mut one = Vec::new();
        {
            let mut screen = Screen::new(&mut one);
            screen.give_back().unwrap();
        }
        let mut five = Vec::new();
        {
            let mut screen = Screen::new(&mut five);
            screen.reset_colour().unwrap();
            screen.disable_bracketed_paste().unwrap();
            screen.disable_mouse_reporting().unwrap();
            screen.show().unwrap();
            screen.leave_alternate_screen().unwrap();
        }
        assert_eq!(one, GIVE_BACK);
        assert_eq!(one, five);
        // The alternate screen is left last: the shell's screen comes back
        // under a cursor that is already shown.
        assert!(GIVE_BACK.ends_with(b"\x1b[?25h\x1b[?1049l"));
    }
}

// --- the unix half ----------------------------------------------------------

#[cfg(unix)]
mod imp {
    use std::io;
    use std::os::fd::{AsRawFd, RawFd};
    use std::sync::atomic::{AtomicI32, AtomicU8, Ordering};
    use std::sync::{Mutex, OnceLock};
    use std::time::Duration;

    use super::{Decoder, Event, GIVE_BACK, clear_ready, flush_pending, has_ready, take_ready};

    /// Platform `termios` layout: Linux 60 B (`u32`, 32 `c_cc`), macOS 72 B (`u64`, 20 `c_cc`;
    /// 44 B overflows on `tcgetattr`), other BSDs/FreeBSD 44 B (`u32`, 20 `c_cc`).
    #[cfg(target_os = "linux")]
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Termios {
        c_iflag: u32,
        c_oflag: u32,
        c_cflag: u32,
        c_lflag: u32,
        c_line: u8,
        c_cc: [u8; 32],
        c_ispeed: u32,
        c_ospeed: u32,
    }

    #[cfg(target_os = "macos")]
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Termios {
        c_iflag: u64,
        c_oflag: u64,
        c_cflag: u64,
        c_lflag: u64,
        c_cc: [u8; 20],
        c_ispeed: u64,
        c_ospeed: u64,
    }

    #[cfg(all(not(target_os = "linux"), not(target_os = "macos")))]
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Termios {
        c_iflag: u32,
        c_oflag: u32,
        c_cflag: u32,
        c_lflag: u32,
        c_cc: [u8; 20],
        c_ispeed: u32,
        c_ospeed: u32,
    }

    impl Termios {
        fn cleared() -> Termios {
            Termios {
                c_iflag: 0,
                c_oflag: 0,
                c_cflag: 0,
                c_lflag: 0,
                #[cfg(target_os = "linux")]
                c_line: 0,
                c_cc: [0; Self::NCCS],
                c_ispeed: 0,
                c_ospeed: 0,
            }
        }

        #[cfg(target_os = "linux")]
        const NCCS: usize = 32;
        #[cfg(not(target_os = "linux"))]
        const NCCS: usize = 20;
    }

    // Pin platform struct sizes so `tcgetattr`/syscalls cannot overrun stack buffers.
    #[cfg(target_os = "linux")]
    const _: () = assert!(std::mem::size_of::<Termios>() == 60);
    #[cfg(target_os = "macos")]
    const _: () = assert!(std::mem::size_of::<Termios>() == 72);
    #[cfg(all(not(target_os = "linux"), not(target_os = "macos")))]
    const _: () = assert!(std::mem::size_of::<Termios>() == 44);
    const _: () = assert!(std::mem::size_of::<PollFd>() == 8);
    const _: () = assert!(std::mem::size_of::<Winsize>() == 8);

    #[cfg(target_os = "linux")]
    const VMIN: usize = 6;
    #[cfg(not(target_os = "linux"))]
    const VMIN: usize = 16;

    #[cfg(target_os = "linux")]
    const VTIME: usize = 5;
    #[cfg(not(target_os = "linux"))]
    const VTIME: usize = 17;

    /// Platform termios flags matching `libc` (Linux octal differs from BSD hex; e.g.
    /// `ICANON` is `0o2` on Linux vs `0x100` on BSD/macOS, and `u64` on macOS).
    #[cfg(target_os = "linux")]
    mod flags {
        pub type Flag = u32;
        pub const IGNBRK: Flag = 0o000001;
        pub const BRKINT: Flag = 0o000002;
        pub const PARMRK: Flag = 0o000010;
        pub const ISTRIP: Flag = 0o000040;
        pub const INLCR: Flag = 0o000100;
        pub const IGNCR: Flag = 0o000200;
        pub const ICRNL: Flag = 0o000400;
        pub const IXON: Flag = 0o002000;
        pub const OPOST: Flag = 0o000001;
        pub const ISIG: Flag = 0o000001;
        pub const ICANON: Flag = 0o000002;
        pub const ECHO: Flag = 0o000010;
        pub const ECHONL: Flag = 0o000100;
        pub const IEXTEN: Flag = 0o100000;
        pub const CSIZE: Flag = 0o000060;
        pub const PARENB: Flag = 0o000400;
        pub const CS8: Flag = 0o000060;
    }

    #[cfg(not(target_os = "linux"))]
    mod flags {
        /// `tcflag_t` is `c_ulong` on Darwin, `c_uint` on the other BSDs.
        #[cfg(target_os = "macos")]
        pub type Flag = u64;
        #[cfg(not(target_os = "macos"))]
        pub type Flag = u32;

        pub const IGNBRK: Flag = 0x00000001;
        pub const BRKINT: Flag = 0x00000002;
        pub const PARMRK: Flag = 0x00000008;
        pub const ISTRIP: Flag = 0x00000020;
        pub const INLCR: Flag = 0x00000040;
        pub const IGNCR: Flag = 0x00000080;
        pub const ICRNL: Flag = 0x00000100;
        pub const IXON: Flag = 0x00000200;
        pub const OPOST: Flag = 0x00000001;
        pub const ISIG: Flag = 0x00000080;
        pub const ICANON: Flag = 0x00000100;
        pub const ECHO: Flag = 0x00000008;
        pub const ECHONL: Flag = 0x00000010;
        pub const IEXTEN: Flag = 0x00000400;
        pub const CSIZE: Flag = 0x00000300;
        pub const PARENB: Flag = 0x00001000;
        pub const CS8: Flag = 0x00000300;
    }

    #[cfg(test)]
    mod termios_tests {
        use super::*;

        #[test]
        fn the_flags_are_the_platforms_own() {
            #[cfg(target_os = "linux")]
            {
                assert_eq!(flags::ICANON, 0o000002);
                assert_eq!(flags::ISIG, 0o000001);
                assert_eq!(flags::IEXTEN, 0o100000);
            }
            #[cfg(not(target_os = "linux"))]
            {
                assert_eq!(flags::ICANON, 0x00000100);
                assert_eq!(flags::ISIG, 0x00000080);
                assert_eq!(flags::IEXTEN, 0x00000400);
            }
        }

        #[test]
        fn the_struct_is_the_platforms_size() {
            #[cfg(target_os = "linux")]
            assert_eq!(std::mem::size_of::<Termios>(), 60);
            #[cfg(target_os = "macos")]
            assert_eq!(std::mem::size_of::<Termios>(), 72);
            #[cfg(all(not(target_os = "linux"), not(target_os = "macos")))]
            assert_eq!(std::mem::size_of::<Termios>(), 44);
        }

        /// `TIOCGWINSZ` (`_IOR('t', 104, winsize)` = `0x40087468` on BSD) was removed from
        /// `libc` on Apple after 0.2.186, so pin the hand-declared values here.
        #[test]
        fn the_terminal_numbers_are_the_platforms_own() {
            #[cfg(target_os = "linux")]
            {
                assert_eq!(TIOCGWINSZ, 0x5413);
                assert_eq!(Termios::NCCS, 32);
                assert_eq!((VMIN, VTIME), (6, 5));
            }
            #[cfg(not(target_os = "linux"))]
            {
                assert_eq!(TIOCGWINSZ, 0x4008_7468);
                assert_eq!(Termios::NCCS, 20);
                assert_eq!((VMIN, VTIME), (16, 17));
            }
            assert_eq!(TCSANOW, 0);
            assert_eq!(POLLIN, 0x001);
        }

        #[test]
        fn raw_mode_clears_the_local_flags() {
            let mut attributes = Termios::cleared();
            attributes.c_lflag = !0;
            attributes.c_iflag = !0;
            attributes.c_oflag = !0;
            raw(&mut attributes);
            assert_eq!(
                attributes.c_lflag
                    & (flags::ECHO | flags::ECHONL | flags::ICANON | flags::ISIG | flags::IEXTEN),
                0
            );
            assert_eq!(attributes.c_oflag & flags::OPOST, 0);
            assert_eq!(attributes.c_cc[VMIN], 1);
            assert_eq!(attributes.c_cc[VTIME], 0);
        }
    }

    const TCSANOW: i32 = 0;

    #[cfg(target_os = "linux")]
    const TIOCGWINSZ: u64 = 0x5413;
    #[cfg(not(target_os = "linux"))]
    const TIOCGWINSZ: u64 = 0x4008_7468;

    const POLLIN: i16 = 0x001;

    /// `nfds_t`: `u64` on Linux, `u32` on BSD/macOS.
    #[cfg(target_os = "linux")]
    type Count = u64;
    #[cfg(not(target_os = "linux"))]
    type Count = u32;

    unsafe extern "C" {
        fn tcgetattr(fd: i32, attributes: *mut Termios) -> i32;
        fn tcsetattr(fd: i32, actions: i32, attributes: *const Termios) -> i32;
        fn ioctl(fd: i32, request: u64, ...) -> i32;
        #[link_name = "poll"]
        fn poll_fds(fds: *mut PollFd, count: Count, timeout: i32) -> i32;
        #[link_name = "read"]
        fn read_bytes(fd: i32, buffer: *mut core::ffi::c_void, count: usize) -> isize;
        #[link_name = "write"]
        fn write_bytes(fd: i32, buffer: *const core::ffi::c_void, count: usize) -> isize;
        /// `signal(2)`: the handler is a function pointer, passed as `usize`.
        fn signal(signum: i32, handler: usize) -> usize;
        fn raise(sig: i32) -> i32;
    }

    // --- the rescue: a signal ends the process and no destructor runs --------

    /// The signals that end the process then and there. Their numbers are
    /// the same `1`, `2` and `15` on Linux, on macOS and on FreeBSD.
    const SIGHUP: i32 = 1;
    const SIGINT: i32 = 2;
    const SIGTERM: i32 = 15;
    const FATAL: [i32; 3] = [SIGHUP, SIGINT, SIGTERM];
    /// `SIG_DFL`, the platform's own answer to a signal.
    const DEFAULT: usize = 0;
    /// The handler, in the type the platform takes it in before it is a
    /// `usize`.
    const HANDLER: unsafe extern "C" fn(i32) = rescue_on_signal;

    /// The size of [`Termios`] in bytes, as the handler copies it.
    const TERMIOS_BYTES: usize = std::mem::size_of::<Termios>();

    /// The terminal the handler gives back, and its mode as it was before
    /// raw mode — published by `enable_raw_mode` before the handler is in
    /// place.
    ///
    /// They are atomics and not a lock because the handler may interrupt the
    /// very thread that holds `ORIGINAL`: a lock taken in a signal handler
    /// is a deadlock. The bytes are stored first and the fd last, with a
    /// release that the handler's read of the fd acquires: a handler that
    /// sees an fd sees the whole mode. `-1` means there is nothing to give back.
    static RESCUE_FD: AtomicI32 = AtomicI32::new(-1);
    static RESCUE: [AtomicU8; TERMIOS_BYTES] = [const { AtomicU8::new(0) }; TERMIOS_BYTES];

    /// Copy the mode the handler restores into the rescue. Called with the
    /// handler disarmed, or about to be.
    fn publish_rescue(fd: RawFd, attributes: &Termios) {
        let bytes: [u8; TERMIOS_BYTES] = unsafe { core::mem::transmute_copy(attributes) };
        for (slot, byte) in RESCUE.iter().zip(bytes) {
            slot.store(byte, Ordering::Relaxed);
        }
        RESCUE_FD.store(fd, Ordering::Release);
    }

    /// Ask for the signals that end the process with no destructor run.
    pub fn arm_the_rescue() {
        for number in FATAL {
            unsafe { signal(number, HANDLER as usize) };
        }
    }

    /// Stop asking, and forget what there was to give back: the guard is
    /// giving the terminal back itself.
    pub fn disarm_the_rescue() {
        for number in FATAL {
            unsafe { signal(number, DEFAULT) };
        }
        RESCUE_FD.store(-1, Ordering::Release);
    }

    /// `write` until the whole goodbye is out: a short write is not its end.
    ///
    /// Async-signal-safe (`write` only).
    unsafe fn write_all(fd: RawFd, bytes: &[u8]) {
        let mut left = bytes;
        while !left.is_empty() {
            let written = unsafe { write_bytes(fd, left.as_ptr().cast(), left.len()) };
            if written <= 0 {
                return;
            }
            left = &left[written as usize..];
        }
    }

    /// Gives the terminal back, then lets the signal end the process as it
    /// would have: the default disposition is put back and the signal is
    /// raised again, so the exit status is the signal's own.
    ///
    /// Async-signal-safe only: `tcsetattr`, `write`, `signal`, `raise`, and
    /// atomics. Nothing that allocates, nothing that locks.
    unsafe extern "C" fn rescue_on_signal(number: i32) {
        let fd = RESCUE_FD.load(Ordering::Acquire);
        if fd >= 0 {
            let mut attributes = Termios::cleared();
            let bytes = core::ptr::addr_of_mut!(attributes).cast::<u8>();
            for (offset, slot) in RESCUE.iter().enumerate() {
                unsafe { bytes.add(offset).write(slot.load(Ordering::Relaxed)) };
            }
            unsafe {
                tcsetattr(fd, TCSANOW, &attributes);
                write_all(fd, GIVE_BACK);
            }
        }
        unsafe {
            signal(number, DEFAULT);
            raise(number);
        }
    }

    #[repr(C)]
    struct PollFd {
        fd: i32,
        events: i16,
        revents: i16,
    }

    #[repr(C)]
    struct Winsize {
        ws_row: u16,
        ws_col: u16,
        ws_xpixel: u16,
        ws_ypixel: u16,
    }

    enum Tty {
        Standard,
        Opened(std::fs::File),
    }

    impl Tty {
        fn fd(&self) -> RawFd {
            match self {
                Tty::Standard => 0,
                Tty::Opened(file) => file.as_raw_fd(),
            }
        }
    }

    /// Falls back to `/dev/tty` when stdin is piped.
    fn tty() -> io::Result<&'static Tty> {
        static TTY: OnceLock<io::Result<Tty>> = OnceLock::new();
        TTY.get_or_init(|| {
            let mut attributes = Termios::cleared();
            if unsafe { tcgetattr(0, &mut attributes) } == 0 {
                return Ok(Tty::Standard);
            }
            let file = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open("/dev/tty")?;
            Ok(Tty::Opened(file))
        })
        .as_ref()
        .map_err(|e| io::Error::other(e.to_string()))
    }

    static ORIGINAL: Mutex<Option<Termios>> = Mutex::new(None);

    static PENDING: Mutex<Vec<u8>> = Mutex::new(Vec::new());

    /// Carries bracketed-paste state across reads.
    static DECODER: Mutex<Decoder> = Mutex::new(Decoder::new());

    fn raw(attributes: &mut Termios) {
        // Local import avoids unused-const warnings across platforms.
        use self::flags::*;
        attributes.c_iflag &= !(IGNBRK | BRKINT | PARMRK | ISTRIP | INLCR | IGNCR | ICRNL | IXON);
        attributes.c_oflag &= !OPOST;
        attributes.c_lflag &= !(ECHO | ECHONL | ICANON | ISIG | IEXTEN);
        attributes.c_cflag &= !(CSIZE | PARENB);
        attributes.c_cflag |= CS8;
        attributes.c_cc[VMIN] = 1;
        attributes.c_cc[VTIME] = 0;
    }

    pub fn enable_raw_mode() -> io::Result<()> {
        let fd = tty()?.fd();
        let mut original = ORIGINAL.lock().unwrap_or_else(|e| e.into_inner());
        if original.is_some() {
            return Ok(());
        }
        let mut attributes = Termios::cleared();
        if unsafe { tcgetattr(fd, &mut attributes) } != 0 {
            return Err(io::Error::last_os_error());
        }
        let mut raw_attributes = attributes;
        raw(&mut raw_attributes);
        if unsafe { tcsetattr(fd, TCSANOW, &raw_attributes) } != 0 {
            return Err(io::Error::last_os_error());
        }
        *original = Some(attributes);
        publish_rescue(fd, &attributes);
        Ok(())
    }

    pub fn disable_raw_mode() -> io::Result<()> {
        // Nothing for a handler to give back from here on: the guard disarms
        // the rescue first, and a rescue that arrives late finds no fd.
        RESCUE_FD.store(-1, Ordering::Release);
        let fd = tty()?.fd();
        let mut original = ORIGINAL.lock().unwrap_or_else(|e| e.into_inner());
        let Some(attributes) = original.take() else {
            return Ok(());
        };
        if unsafe { tcsetattr(fd, TCSANOW, &attributes) } != 0 {
            return Err(io::Error::last_os_error());
        }
        // Drop pending bytes and paste state between sessions.
        PENDING.lock().unwrap_or_else(|e| e.into_inner()).clear();
        *DECODER.lock().unwrap_or_else(|e| e.into_inner()) = Decoder::new();
        clear_ready();
        Ok(())
    }

    pub fn size() -> io::Result<(u16, u16)> {
        let fd = tty()?.fd();
        let mut size = Winsize {
            ws_row: 0,
            ws_col: 0,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        if unsafe { ioctl(fd, TIOCGWINSZ, &mut size) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok((size.ws_col, size.ws_row))
    }

    fn ready(fd: RawFd) -> io::Result<bool> {
        let mut fds = PollFd {
            fd,
            events: POLLIN,
            revents: 0,
        };
        loop {
            fds.revents = 0;
            let ready = unsafe { poll_fds(&mut fds, 1, 0) };
            if ready < 0 {
                let err = io::Error::last_os_error();
                if err.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(err);
            }
            return Ok(ready > 0);
        }
    }

    pub fn poll(timeout: Duration) -> io::Result<bool> {
        // Report already-decoded buffered events even if the fd has nothing new.
        if has_ready() {
            return Ok(true);
        }
        let fd = tty()?.fd();
        let deadline = std::time::Instant::now() + timeout;
        let mut fds = PollFd {
            fd,
            events: POLLIN,
            revents: 0,
        };
        loop {
            fds.revents = 0;
            let rem = deadline.saturating_duration_since(std::time::Instant::now());
            let millis = rem.as_millis().min(i32::MAX as u128) as i32;
            let ready = unsafe { poll_fds(&mut fds, 1, millis) };
            if ready < 0 {
                let err = io::Error::last_os_error();
                if err.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(err);
            }
            return Ok(ready > 0);
        }
    }

    pub fn read() -> io::Result<Event> {
        let fd = tty()?.fd();
        let drawn = size()?;
        let mut pending = PENDING.lock().unwrap_or_else(|e| e.into_inner());
        let mut decoder = DECODER.lock().unwrap_or_else(|e| e.into_inner());
        let mut chunk = [0u8; 64];
        loop {
            if let Some(event) = take_ready() {
                return Ok(event);
            }
            if !pending.is_empty()
                && let Some(event) = flush_pending(&mut pending, &mut decoder, || ready(fd), poll)?
            {
                return Ok(event);
            }
            // Check idle resize on each tick expiry.
            if !poll(super::TICK)? {
                let now = size()?;
                if let Some(event) = super::resize_event(drawn, now) {
                    return Ok(event);
                }
                continue;
            }
            let count = loop {
                let n = unsafe { read_bytes(fd, chunk.as_mut_ptr().cast(), chunk.len()) };
                if n < 0 {
                    let err = io::Error::last_os_error();
                    if err.kind() == io::ErrorKind::Interrupted {
                        continue;
                    }
                    return Err(err);
                }
                break n;
            };
            if count == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "the terminal closed",
                ));
            }
            pending.extend_from_slice(&chunk[..count as usize]);
        }
    }
}

// --- the Windows half -------------------------------------------------------

#[cfg(windows)]
mod imp {
    use std::io;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    #[cfg(test)]
    use super::Decoded;
    use super::{
        Decoder, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent,
        MouseKind,
    };

    pub type Handle = *mut core::ffi::c_void;

    fn invalid() -> Handle {
        usize::MAX as Handle
    }

    const STD_INPUT_HANDLE: u32 = 0xFFFF_FFF6;
    const STD_OUTPUT_HANDLE: u32 = 0xFFFF_FFF5;

    const ENABLE_PROCESSED_INPUT: u32 = 0x0001;
    const ENABLE_LINE_INPUT: u32 = 0x0002;
    const ENABLE_ECHO_INPUT: u32 = 0x0004;
    /// Required for `WINDOW_BUFFER_SIZE_EVENT` on the key-record path.
    const ENABLE_WINDOW_INPUT: u32 = 0x0008;
    /// Required to receive `MOUSE_EVENT` records (including wheel).
    const ENABLE_MOUSE_INPUT: u32 = 0x0010;
    /// Quick Edit consumes clicks for selection; cleared during the session.
    const ENABLE_QUICK_EDIT_MODE: u32 = 0x0040;
    /// Required for `SetConsoleMode` to honour clearing Quick Edit.
    const ENABLE_EXTENDED_FLAGS: u32 = 0x0080;

    const ENABLE_VIRTUAL_TERMINAL_PROCESSING: u32 = 0x0004;

    /// Enables VT byte input for `ReadFile` (does not affect `ReadConsoleInputW`).
    const ENABLE_VIRTUAL_TERMINAL_INPUT: u32 = 0x0200;

    const RIGHT_ALT_PRESSED: u32 = 0x0001;
    const LEFT_ALT_PRESSED: u32 = 0x0002;
    const RIGHT_CTRL_PRESSED: u32 = 0x0004;
    const LEFT_CTRL_PRESSED: u32 = 0x0008;
    const SHIFT_PRESSED: u32 = 0x0010;
    const CAPSLOCK_ON: u32 = 0x0080;

    const VK_BACK: u16 = 0x08;
    const VK_TAB: u16 = 0x09;
    const VK_RETURN: u16 = 0x0D;
    const VK_SHIFT: u16 = 0x10;
    const VK_CONTROL: u16 = 0x11;
    const VK_MENU: u16 = 0x12;
    const VK_ESCAPE: u16 = 0x1B;
    const VK_PRIOR: u16 = 0x21;
    const VK_NEXT: u16 = 0x22;
    const VK_END: u16 = 0x23;
    const VK_HOME: u16 = 0x24;
    const VK_LEFT: u16 = 0x25;
    const VK_UP: u16 = 0x26;
    const VK_RIGHT: u16 = 0x27;
    const VK_DOWN: u16 = 0x28;
    const VK_DELETE: u16 = 0x2E;

    const KEY_EVENT: u16 = 1;
    const MOUSE_EVENT: u16 = 2;
    const WINDOW_BUFFER_SIZE_EVENT: u16 = 4;

    const MOUSE_MOVED: u32 = 0x0001;
    const MOUSE_WHEELED: u32 = 0x0004;
    const MOUSE_HWHEELED: u32 = 0x0008;

    const FROM_LEFT_1ST_BUTTON_PRESSED: u32 = 0x0001;
    const RIGHTMOST_BUTTON_PRESSED: u32 = 0x0002;
    const FROM_LEFT_2ND_BUTTON_PRESSED: u32 = 0x0004;

    const WAIT_OBJECT_0: u32 = 0;
    const WAIT_TIMEOUT: u32 = 0x0102;

    unsafe extern "system" {
        fn GetStdHandle(which: u32) -> Handle;
        fn GetConsoleMode(handle: Handle, mode: *mut u32) -> i32;
        fn SetConsoleMode(handle: Handle, mode: u32) -> i32;
        fn GetConsoleScreenBufferInfo(handle: Handle, info: *mut ScreenBufferInfo) -> i32;
        fn ReadConsoleInputW(
            handle: Handle,
            buffer: *mut InputRecord,
            length: u32,
            read: *mut u32,
        ) -> i32;
        fn ReadFile(
            handle: Handle,
            buffer: *mut u8,
            count: u32,
            read: *mut u32,
            overlapped: *mut core::ffi::c_void,
        ) -> i32;
        fn WaitForSingleObject(handle: Handle, millis: u32) -> u32;
        fn GetConsoleWindow() -> Handle;
    }

    type Window = *mut core::ffi::c_void;

    type Layout = *mut core::ffi::c_void;

    // Resolves Ctrl+key characters via the foreground window's keyboard layout.
    #[link(name = "user32")]
    unsafe extern "system" {
        fn GetForegroundWindow() -> Window;
        fn GetClassNameW(window: Window, buffer: *mut u16, max: i32) -> i32;
        fn GetWindowThreadProcessId(window: Window, process: *mut u32) -> u32;
        fn GetKeyboardLayout(thread: u32) -> Layout;
        fn ToUnicodeEx(
            virtual_key: u32,
            scan_code: u32,
            key_state: *const u8,
            buffer: *mut u16,
            count: i32,
            flags: u32,
            layout: Layout,
        ) -> i32;
    }

    const DONT_CHANGE_KERNEL_KEYBOARD_STATE: u32 = 0x0004;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Coord {
        x: i16,
        y: i16,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct SmallRect {
        left: i16,
        top: i16,
        right: i16,
        bottom: i16,
    }

    #[repr(C)]
    struct ScreenBufferInfo {
        size: Coord,
        cursor_position: Coord,
        attributes: u16,
        window: SmallRect,
        maximum_window_size: Coord,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    union KeyChar {
        character: u16,
        ascii: u8,
    }

    /// Win32 `KEY_EVENT_RECORD` (16 bytes; `dwControlKeyState` at offset 12).
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct KeyEventRecord {
        key_down: i32,
        repeat_count: u16,
        virtual_key_code: u16,
        virtual_scan_code: u16,
        character: KeyChar,
        control_key_state: u32,
    }

    impl KeyEventRecord {
        fn cleared() -> KeyEventRecord {
            KeyEventRecord {
                key_down: 0,
                repeat_count: 0,
                virtual_key_code: 0,
                virtual_scan_code: 0,
                character: KeyChar { character: 0 },
                control_key_state: 0,
            }
        }
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct MouseEventRecord {
        position: Coord,
        button_state: u32,
        control_key_state: u32,
        event_flags: u32,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    union ConsoleEvent {
        key: KeyEventRecord,
        mouse: MouseEventRecord,
    }

    impl ConsoleEvent {
        /// Zeroes the full union via its widest arm.
        fn cleared() -> ConsoleEvent {
            ConsoleEvent {
                key: KeyEventRecord::cleared(),
            }
        }
    }

    #[repr(C)]
    struct InputRecord {
        event_type: u16,
        padding: u16,
        event: ConsoleEvent,
    }

    // Pin Win32 ABI struct sizes and offsets.
    const _: () = assert!(std::mem::size_of::<KeyEventRecord>() == 16);
    const _: () = assert!(std::mem::offset_of!(KeyEventRecord, control_key_state) == 12);
    const _: () = assert!(std::mem::size_of::<MouseEventRecord>() == 16);
    const _: () = assert!(std::mem::size_of::<ConsoleEvent>() == 16);
    const _: () = assert!(std::mem::size_of::<InputRecord>() == 20);
    const _: () = assert!(std::mem::size_of::<ScreenBufferInfo>() == 22);

    fn standard_handle(which: u32) -> io::Result<Handle> {
        let handle = unsafe { GetStdHandle(which) };
        if handle.is_null() || handle == invalid() {
            return Err(io::Error::last_os_error());
        }
        Ok(handle)
    }

    fn input_handle() -> io::Result<Handle> {
        standard_handle(STD_INPUT_HANDLE)
    }

    fn output_handle() -> io::Result<Handle> {
        standard_handle(STD_OUTPUT_HANDLE)
    }

    fn console_mode(handle: Handle) -> io::Result<u32> {
        let mut mode = 0u32;
        if unsafe { GetConsoleMode(handle, &mut mode) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(mode)
    }

    /// Saved input/output modes restored verbatim on exit.
    static ORIGINAL_MODES: Mutex<Option<ConsoleModes>> = Mutex::new(None);

    #[derive(Clone, Copy)]
    struct ConsoleModes {
        input: u32,
        /// `None` when stdout is redirected (no console mode).
        output: Option<u32>,
    }

    /// True when `ENABLE_VIRTUAL_TERMINAL_INPUT` was accepted (`ReadFile` + `Decoder`).
    static VT_INPUT: AtomicBool = AtomicBool::new(false);

    /// Clears line/echo/processed/Quick Edit and enables mouse/window/extended flags.
    /// Keeps `ENABLE_WINDOW_INPUT` for the key-record fallback (`ReadFile` filters those records).
    fn raw_input_mode(input_mode: u32, vt: bool) -> u32 {
        let mut mode = (input_mode
            & !(ENABLE_LINE_INPUT
                | ENABLE_ECHO_INPUT
                | ENABLE_PROCESSED_INPUT
                | ENABLE_QUICK_EDIT_MODE))
            | ENABLE_WINDOW_INPUT
            | ENABLE_MOUSE_INPUT
            | ENABLE_EXTENDED_FLAGS;
        if vt {
            mode |= ENABLE_VIRTUAL_TERMINAL_INPUT;
        } else {
            // Clear VT flag even if originally set when falling back.
            mode &= !ENABLE_VIRTUAL_TERMINAL_INPUT;
        }
        mode
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum InputPath {
        VtBytes,
        KeyRecords,
    }

    /// Prefers VT bytes; falls back to key records without error if VT is refused.
    fn input_path(vt_accepted: bool, raw_accepted: bool) -> Option<InputPath> {
        match (vt_accepted, raw_accepted) {
            (true, _) => Some(InputPath::VtBytes),
            (false, true) => Some(InputPath::KeyRecords),
            (false, false) => None,
        }
    }

    /// True only for `PseudoConsoleWindow` (Windows Terminal), which emits bracketed paste.
    /// Measured 2026-11-07: conhost (`ConsoleWindowClass`) accepts the VT flag but lacks
    /// bracketed paste; raw mode (`!ENABLE_PROCESSED_INPUT`) disables conhost pasting entirely.
    fn pseudoconsole() -> bool {
        let window = unsafe { GetConsoleWindow() };
        if window.is_null() {
            return false;
        }
        let mut buffer = [0u16; 64];
        let count = unsafe { GetClassNameW(window, buffer.as_mut_ptr(), buffer.len() as i32) };
        if count <= 0 {
            return false;
        }
        let class = String::from_utf16_lossy(&buffer[..count as usize]);
        is_pseudoconsole_class(&class)
    }

    const PSEUDOCONSOLE_WINDOW_CLASS: &str = "PseudoConsoleWindow";

    /// Legacy conhost window class (uses key-record fallback; measured 2026-11-07).
    #[cfg(test)]
    const CONHOST_WINDOW_CLASS: &str = "ConsoleWindowClass";

    fn is_pseudoconsole_class(class: &str) -> bool {
        class == PSEUDOCONSOLE_WINDOW_CLASS
    }

    pub fn enable_raw_mode() -> io::Result<()> {
        let input = input_handle()?;
        let output = output_handle()?;
        let input_mode = console_mode(input)?;
        let output_mode = console_mode(output).ok();

        let mut saved = ORIGINAL_MODES.lock().unwrap_or_else(|e| e.into_inner());
        if saved.is_some() {
            return Ok(());
        }

        // Enable VT output only if off; restored verbatim on disable.
        if let Some(mode) = output_mode
            && mode & ENABLE_VIRTUAL_TERMINAL_PROCESSING == 0
            && unsafe { SetConsoleMode(output, mode | ENABLE_VIRTUAL_TERMINAL_PROCESSING) } == 0
        {
            return Err(io::Error::last_os_error());
        }

        // Take VT byte path only on pseudoconsole (implements bracketed paste).
        let vt_accepted = pseudoconsole()
            && unsafe { SetConsoleMode(input, raw_input_mode(input_mode, true)) } != 0;
        let raw_accepted = if vt_accepted {
            true
        } else {
            let fell_back = unsafe { SetConsoleMode(input, raw_input_mode(input_mode, false)) };
            fell_back != 0
        };
        let Some(path) = input_path(vt_accepted, raw_accepted) else {
            let err = io::Error::last_os_error();
            // Roll back output mode if enabling input failed.
            if let Some(mode) = output_mode {
                let _ = unsafe { SetConsoleMode(output, mode) };
            }
            return Err(err);
        };
        VT_INPUT.store(path == InputPath::VtBytes, Ordering::Relaxed);

        *saved = Some(ConsoleModes {
            input: input_mode,
            output: output_mode,
        });
        Ok(())
    }

    pub fn disable_raw_mode() -> io::Result<()> {
        reset_vt_state();
        let input = input_handle()?;
        let output = output_handle()?;
        let mut saved = ORIGINAL_MODES.lock().unwrap_or_else(|e| e.into_inner());
        let Some(modes) = saved.take() else {
            return Ok(());
        };

        let mut first_error = None;
        if unsafe { SetConsoleMode(input, modes.input) } == 0 {
            first_error = Some(io::Error::last_os_error());
        }
        if let Some(mode) = modes.output
            && unsafe { SetConsoleMode(output, mode) } == 0
            && first_error.is_none()
        {
            first_error = Some(io::Error::last_os_error());
        }
        match first_error {
            Some(err) => Err(err),
            None => Ok(()),
        }
    }

    /// Nothing to ask for: a Windows process that is ended (`TerminateProcess`)
    /// runs no handler at all, so there is no rescue to arm. The modes the
    /// guard restores are the guard's.
    pub fn arm_the_rescue() {}

    pub fn disarm_the_rescue() {}

    pub fn size() -> io::Result<(u16, u16)> {
        let handle = output_handle()?;
        let mut info = ScreenBufferInfo {
            size: Coord { x: 0, y: 0 },
            cursor_position: Coord { x: 0, y: 0 },
            attributes: 0,
            window: SmallRect {
                left: 0,
                top: 0,
                right: 0,
                bottom: 0,
            },
            maximum_window_size: Coord { x: 0, y: 0 },
        };
        if unsafe { GetConsoleScreenBufferInfo(handle, &mut info) } == 0 {
            return Err(io::Error::last_os_error());
        }
        // Visible window rect, not scrollback buffer height.
        let width = info.window.right as i32 - info.window.left as i32 + 1;
        let height = info.window.bottom as i32 - info.window.top as i32 + 1;
        Ok((width as u16, height as u16))
    }

    pub fn poll(timeout: Duration) -> io::Result<bool> {
        // Report buffered decoded events even if the console handle is quiet.
        if super::has_ready() {
            return Ok(true);
        }
        let handle = input_handle()?;
        let millis = timeout.as_millis().min(u32::MAX as u128) as u32;
        let waited = unsafe { WaitForSingleObject(handle, millis) };
        match waited {
            WAIT_OBJECT_0 => Ok(true),
            WAIT_TIMEOUT => Ok(false),
            _ => Err(io::Error::last_os_error()),
        }
    }

    fn next_record() -> io::Result<InputRecord> {
        let handle = input_handle()?;
        let mut record = InputRecord {
            event_type: 0,
            padding: 0,
            event: ConsoleEvent::cleared(),
        };
        let mut read = 0u32;
        if unsafe { ReadConsoleInputW(handle, &mut record, 1, &mut read) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(record)
    }

    static PENDING: Mutex<Vec<u8>> = Mutex::new(Vec::new());

    /// Carries bracketed-paste state across `ReadFile` chunks.
    static DECODER: Mutex<Decoder> = Mutex::new(Decoder::new());

    /// Clears VT flag, pending bytes, paste state, and ready queue between sessions.
    fn reset_vt_state() {
        VT_INPUT.store(false, Ordering::Relaxed);
        PENDING.lock().unwrap_or_else(|e| e.into_inner()).clear();
        *DECODER.lock().unwrap_or_else(|e| e.into_inner()) = Decoder::new();
        super::clear_ready();
    }

    /// Non-blocking check for pending console input (mirrors unix `ready(fd)`).
    fn ready(handle: Handle) -> io::Result<bool> {
        let waited = unsafe { WaitForSingleObject(handle, 0) };
        match waited {
            WAIT_OBJECT_0 => Ok(true),
            WAIT_TIMEOUT => Ok(false),
            _ => Err(io::Error::last_os_error()),
        }
    }

    /// VT byte read loop (`ReadFile` + `Decoder`); `ReadFile` filters resize records,
    /// so resizes come solely from comparing `size()` on each `TICK`.
    fn read_vt_bytes() -> io::Result<Event> {
        let handle = input_handle()?;
        let drawn = size()?;
        let mut pending = PENDING.lock().unwrap_or_else(|e| e.into_inner());
        let mut decoder = DECODER.lock().unwrap_or_else(|e| e.into_inner());
        let mut chunk = [0u8; 64];
        loop {
            if let Some(event) = super::take_ready() {
                return Ok(event);
            }
            if !pending.is_empty()
                && let Some(event) =
                    super::flush_pending(&mut pending, &mut decoder, || ready(handle), poll)?
            {
                return Ok(event);
            }
            if !poll(super::TICK)? {
                let now = size()?;
                if let Some(event) = super::resize_event(drawn, now) {
                    return Ok(event);
                }
                continue;
            }
            let mut count = 0u32;
            if unsafe {
                ReadFile(
                    handle,
                    chunk.as_mut_ptr(),
                    chunk.len() as u32,
                    &mut count,
                    std::ptr::null_mut(),
                )
            } == 0
            {
                return Err(io::Error::last_os_error());
            }
            if count == 0 {
                // `ReadFile` returns 0 bytes when filtering a window-input record; not EOF.
                continue;
            }
            pending.extend_from_slice(&chunk[..count as usize]);
        }
    }

    pub fn read() -> io::Result<Event> {
        if VT_INPUT.load(Ordering::Relaxed) {
            return read_vt_bytes();
        }
        let drawn = size()?;
        // Surrogate pairs span two `KEY_EVENT` records.
        let mut surrogate: Option<u16> = None;
        loop {
            // Timeout checks idle resize; `ENABLE_WINDOW_INPUT` also wakes immediately.
            if !poll(super::TICK)? {
                let now = size()?;
                if let Some(event) = super::resize_event(drawn, now) {
                    return Ok(event);
                }
                continue;
            }
            let record = next_record()?;
            if record.event_type == KEY_EVENT {
                let key = unsafe { record.event.key };
                if let Some(event) = key_event(&key, &mut surrogate) {
                    return Ok(Event::Key(event));
                }
                continue;
            }
            if record.event_type == WINDOW_BUFFER_SIZE_EVENT {
                let (width, height) = size()?;
                return Ok(Event::Resize(width, height));
            }
            if record.event_type == MOUSE_EVENT {
                let mouse = unsafe { record.event.mouse };
                if let Some(event) = mouse_event(&mouse, window_origin()?) {
                    return Ok(event);
                }
                continue;
            }
        }
    }

    /// Visible window top-left in buffer coords (mouse records are buffer-relative).
    fn window_origin() -> io::Result<Coord> {
        let handle = output_handle()?;
        let mut info = ScreenBufferInfo {
            size: Coord { x: 0, y: 0 },
            cursor_position: Coord { x: 0, y: 0 },
            attributes: 0,
            window: SmallRect {
                left: 0,
                top: 0,
                right: 0,
                bottom: 0,
            },
            maximum_window_size: Coord { x: 0, y: 0 },
        };
        if unsafe { GetConsoleScreenBufferInfo(handle, &mut info) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Coord {
            x: info.window.left,
            y: info.window.top,
        })
    }

    /// Maps wheel (signed high word of `button_state`) and button presses to `Event::Mouse`;
    /// ignores moves, h-wheel, and releases (so clicks do not double-trigger).
    fn mouse_event(record: &MouseEventRecord, origin: Coord) -> Option<Event> {
        let modifiers = modifiers_of(record.control_key_state);
        let column = record.position.x.saturating_sub(origin.x).max(0) as u16;
        let row = record.position.y.saturating_sub(origin.y).max(0) as u16;
        if record.event_flags & MOUSE_WHEELED != 0 {
            let delta = (record.button_state >> 16) as i16;
            let kind = if delta > 0 {
                MouseKind::ScrollUp
            } else if delta < 0 {
                MouseKind::ScrollDown
            } else {
                return None;
            };
            return Some(Event::Mouse(MouseEvent {
                kind,
                column,
                row,
                modifiers,
            }));
        }
        if record.event_flags & (MOUSE_MOVED | MOUSE_HWHEELED) != 0 {
            return None;
        }
        let button = if record.button_state & FROM_LEFT_1ST_BUTTON_PRESSED != 0 {
            MouseButton::Left
        } else if record.button_state & RIGHTMOST_BUTTON_PRESSED != 0 {
            MouseButton::Right
        } else if record.button_state & FROM_LEFT_2ND_BUTTON_PRESSED != 0 {
            MouseButton::Middle
        } else {
            return None;
        };
        Some(Event::Mouse(MouseEvent {
            kind: MouseKind::Press(button),
            column,
            row,
            modifiers,
        }))
    }

    fn key_event(record: &KeyEventRecord, surrogate: &mut Option<u16>) -> Option<KeyEvent> {
        let modifiers = modifiers_of(record.control_key_state);
        let code = match record.virtual_key_code {
            VK_BACK => KeyCode::Backspace,
            VK_TAB => KeyCode::Tab,
            VK_RETURN => KeyCode::Enter,
            VK_ESCAPE => KeyCode::Esc,
            VK_LEFT => KeyCode::Left,
            VK_RIGHT => KeyCode::Right,
            VK_UP => KeyCode::Up,
            VK_DOWN => KeyCode::Down,
            VK_HOME => KeyCode::Home,
            VK_END => KeyCode::End,
            VK_PRIOR => KeyCode::PageUp,
            VK_NEXT => KeyCode::PageDown,
            VK_DELETE => KeyCode::Delete,
            vk @ 0x70..=0x7B => KeyCode::F((vk - 0x70 + 1) as u8),
            VK_SHIFT | VK_CONTROL | VK_MENU => {
                return None;
            }
            _ => {
                let character = unsafe { record.character.character };
                match character {
                    0x00..=0x1f => {
                        // Ctrl produces a control code; recover the base key from the layout.
                        let c = layout_character(record)?;
                        KeyCode::Char(ensure_case(c, record.control_key_state))
                    }
                    0xd800..=0xdfff => {
                        if record.key_down == 0 {
                            return None;
                        }
                        let c = handle_surrogate(surrogate, character)?;
                        KeyCode::Char(c)
                    }
                    _ => {
                        let c = char::from_u32(character as u32)?;
                        KeyCode::Char(c)
                    }
                }
            }
        };
        let kind = if record.key_down != 0 {
            KeyEventKind::Press
        } else {
            KeyEventKind::Release
        };
        Some(KeyEvent {
            code,
            modifiers,
            kind,
        })
    }

    /// Translates a key using the foreground window's keyboard layout.
    fn layout_character(record: &KeyEventRecord) -> Option<char> {
        let key_state = [0u8; 256];
        let mut buffer = [0u16; 16];
        let foreground = unsafe { GetForegroundWindow() };
        let thread = unsafe { GetWindowThreadProcessId(foreground, std::ptr::null_mut()) };
        let layout = unsafe { GetKeyboardLayout(thread) };
        let written = unsafe {
            ToUnicodeEx(
                record.virtual_key_code as u32,
                record.virtual_scan_code as u32,
                key_state.as_ptr(),
                buffer.as_mut_ptr(),
                buffer.len() as i32,
                DONT_CHANGE_KERNEL_KEYBOARD_STATE,
                layout,
            )
        };
        // -1 = dead key, 0 = no mapping.
        if written < 1 {
            return None;
        }
        let mut chars = std::char::decode_utf16(buffer.into_iter().take(written as usize));
        let c = chars.next()?.ok()?;
        if chars.next().is_some() {
            return None;
        }
        Some(c)
    }

    fn handle_surrogate(buffer: &mut Option<u16>, new_surrogate: u16) -> Option<char> {
        match *buffer {
            Some(high) => {
                *buffer = None;
                // Discard invalid pairs instead of panicking.
                std::char::decode_utf16([high, new_surrogate])
                    .next()
                    .and_then(Result::ok)
            }
            None => {
                *buffer = Some(new_surrogate);
                None
            }
        }
    }

    fn ensure_case(c: char, state: u32) -> char {
        if shift_xor_capslock(state) {
            let mut chars = c.to_uppercase();
            let upper = chars.next().unwrap_or(c);
            if chars.next().is_none() { upper } else { c }
        } else {
            let mut chars = c.to_lowercase();
            let lower = chars.next().unwrap_or(c);
            if chars.next().is_none() { lower } else { c }
        }
    }

    fn shift_xor_capslock(state: u32) -> bool {
        let shift = state & SHIFT_PRESSED != 0;
        let capslock = state & CAPSLOCK_ON != 0;
        shift ^ capslock
    }

    fn modifiers_of(state: u32) -> KeyModifiers {
        let mut modifiers = KeyModifiers::NONE;
        if state & SHIFT_PRESSED != 0 {
            modifiers = modifiers.union(KeyModifiers::SHIFT);
        }
        if state & (LEFT_CTRL_PRESSED | RIGHT_CTRL_PRESSED) != 0 {
            modifiers = modifiers.union(KeyModifiers::CONTROL);
        }
        if state & (LEFT_ALT_PRESSED | RIGHT_ALT_PRESSED) != 0 {
            modifiers = modifiers.union(KeyModifiers::ALT);
        }
        modifiers
    }

    /// Key-record parity tests against `crossterm` (excludes Ctrl layout lookups).
    #[cfg(test)]
    mod tests {
        use crossterm::event::{
            KeyCode as OracleKeyCode, KeyEvent as OracleKeyEvent,
            KeyEventKind as OracleKeyEventKind, KeyModifiers as OracleKeyModifiers,
        };

        use super::{
            DECODER, Decoded, Decoder, ENABLE_ECHO_INPUT, ENABLE_EXTENDED_FLAGS, ENABLE_LINE_INPUT,
            ENABLE_MOUSE_INPUT, ENABLE_PROCESSED_INPUT, ENABLE_QUICK_EDIT_MODE,
            ENABLE_VIRTUAL_TERMINAL_INPUT, ENABLE_WINDOW_INPUT, Event, InputPath, KeyChar, KeyCode,
            KeyEvent, KeyEventRecord, KeyModifiers, MouseButton, MouseEvent, MouseKind, Ordering,
            PENDING, VT_INPUT, handle_surrogate, input_path, is_pseudoconsole_class,
            raw_input_mode, reset_vt_state,
        };

        #[test]
        fn a_surrogate_pair_is_a_character_and_a_stranger_is_nothing() {
            let mut buffer: Option<u16> = None;
            assert_eq!(handle_surrogate(&mut buffer, 0xD83D), None);
            assert_eq!(buffer, Some(0xD83D), "the half is kept");
            assert_eq!(handle_surrogate(&mut buffer, 0xDE00), Some('\u{1F600}'));
            assert_eq!(buffer, None, "and the buffer is free again");
            assert_eq!(handle_surrogate(&mut buffer, 0xD83D), None);
            assert_eq!(handle_surrogate(&mut buffer, 0x0041), None);
            assert_eq!(buffer, None, "and the half is gone");
        }

        fn oracle_key(
            key: &super::KeyEvent,
        ) -> (OracleKeyCode, OracleKeyModifiers, OracleKeyEventKind) {
            let code = match key.code {
                super::KeyCode::Backspace => OracleKeyCode::Backspace,
                super::KeyCode::Enter => OracleKeyCode::Enter,
                super::KeyCode::Left => OracleKeyCode::Left,
                super::KeyCode::Right => OracleKeyCode::Right,
                super::KeyCode::Up => OracleKeyCode::Up,
                super::KeyCode::Down => OracleKeyCode::Down,
                super::KeyCode::Home => OracleKeyCode::Home,
                super::KeyCode::End => OracleKeyCode::End,
                super::KeyCode::PageUp => OracleKeyCode::PageUp,
                super::KeyCode::PageDown => OracleKeyCode::PageDown,
                super::KeyCode::Delete => OracleKeyCode::Delete,
                super::KeyCode::Esc => OracleKeyCode::Esc,
                super::KeyCode::Tab => OracleKeyCode::Tab,
                super::KeyCode::F(n) => OracleKeyCode::F(n),
                super::KeyCode::Char(c) => OracleKeyCode::Char(c),
            };
            let mut modifiers = OracleKeyModifiers::NONE;
            if key.modifiers.contains(super::KeyModifiers::SHIFT) {
                modifiers |= OracleKeyModifiers::SHIFT;
            }
            if key.modifiers.contains(super::KeyModifiers::CONTROL) {
                modifiers |= OracleKeyModifiers::CONTROL;
            }
            if key.modifiers.contains(super::KeyModifiers::ALT) {
                modifiers |= OracleKeyModifiers::ALT;
            }
            let kind = match key.kind {
                super::KeyEventKind::Press => OracleKeyEventKind::Press,
                super::KeyEventKind::Repeat => OracleKeyEventKind::Repeat,
                super::KeyEventKind::Release => OracleKeyEventKind::Release,
            };
            (code, modifiers, kind)
        }

        struct Case {
            virtual_key_code: u16,
            character: u16,
            control_key_state: u32,
            key: Option<OracleKeyEvent>,
        }

        fn corpus() -> Vec<Case> {
            let plain = |code| Some(OracleKeyEvent::new(code, OracleKeyModifiers::NONE));
            let held = |code, modifiers| Some(OracleKeyEvent::new(code, modifiers));
            vec![
                Case {
                    virtual_key_code: super::VK_RETURN,
                    character: b'\r' as u16,
                    control_key_state: 0,
                    key: plain(OracleKeyCode::Enter),
                },
                Case {
                    virtual_key_code: super::VK_TAB,
                    character: b'\t' as u16,
                    control_key_state: 0,
                    key: plain(OracleKeyCode::Tab),
                },
                Case {
                    virtual_key_code: super::VK_ESCAPE,
                    character: 0x1b,
                    control_key_state: 0,
                    key: plain(OracleKeyCode::Esc),
                },
                Case {
                    virtual_key_code: super::VK_BACK,
                    character: 0x08,
                    control_key_state: 0,
                    key: plain(OracleKeyCode::Backspace),
                },
                Case {
                    virtual_key_code: super::VK_LEFT,
                    character: 0,
                    control_key_state: 0,
                    key: plain(OracleKeyCode::Left),
                },
                Case {
                    virtual_key_code: super::VK_RIGHT,
                    character: 0,
                    control_key_state: 0,
                    key: plain(OracleKeyCode::Right),
                },
                Case {
                    virtual_key_code: super::VK_UP,
                    character: 0,
                    control_key_state: 0,
                    key: plain(OracleKeyCode::Up),
                },
                Case {
                    virtual_key_code: super::VK_DOWN,
                    character: 0,
                    control_key_state: 0,
                    key: plain(OracleKeyCode::Down),
                },
                Case {
                    virtual_key_code: super::VK_HOME,
                    character: 0,
                    control_key_state: 0,
                    key: plain(OracleKeyCode::Home),
                },
                Case {
                    virtual_key_code: super::VK_END,
                    character: 0,
                    control_key_state: 0,
                    key: plain(OracleKeyCode::End),
                },
                Case {
                    virtual_key_code: super::VK_PRIOR,
                    character: 0,
                    control_key_state: 0,
                    key: plain(OracleKeyCode::PageUp),
                },
                Case {
                    virtual_key_code: super::VK_NEXT,
                    character: 0,
                    control_key_state: 0,
                    key: plain(OracleKeyCode::PageDown),
                },
                Case {
                    virtual_key_code: super::VK_DELETE,
                    character: 0,
                    control_key_state: 0,
                    key: plain(OracleKeyCode::Delete),
                },
                Case {
                    virtual_key_code: super::VK_LEFT,
                    character: 0,
                    control_key_state: super::SHIFT_PRESSED,
                    key: held(OracleKeyCode::Left, OracleKeyModifiers::SHIFT),
                },
                Case {
                    virtual_key_code: super::VK_RETURN,
                    character: b'\r' as u16,
                    control_key_state: super::LEFT_CTRL_PRESSED,
                    key: held(OracleKeyCode::Enter, OracleKeyModifiers::CONTROL),
                },
                Case {
                    virtual_key_code: super::VK_RETURN,
                    character: b'\r' as u16,
                    control_key_state: super::LEFT_CTRL_PRESSED | super::LEFT_ALT_PRESSED,
                    key: held(
                        OracleKeyCode::Enter,
                        OracleKeyModifiers::CONTROL | OracleKeyModifiers::ALT,
                    ),
                },
                Case {
                    virtual_key_code: super::VK_SHIFT,
                    character: 0,
                    control_key_state: super::SHIFT_PRESSED,
                    key: None,
                },
                Case {
                    virtual_key_code: super::VK_CONTROL,
                    character: 0,
                    control_key_state: super::LEFT_CTRL_PRESSED,
                    key: None,
                },
                Case {
                    virtual_key_code: super::VK_MENU,
                    character: 0,
                    control_key_state: super::LEFT_ALT_PRESSED,
                    key: None,
                },
                Case {
                    virtual_key_code: 0x41,
                    character: 'a' as u16,
                    control_key_state: 0,
                    key: plain(OracleKeyCode::Char('a')),
                },
                Case {
                    virtual_key_code: 0x41,
                    character: 'A' as u16,
                    control_key_state: super::SHIFT_PRESSED,
                    key: held(OracleKeyCode::Char('A'), OracleKeyModifiers::SHIFT),
                },
                Case {
                    virtual_key_code: 0x41,
                    character: 'ç' as u16,
                    control_key_state: 0,
                    key: plain(OracleKeyCode::Char('ç')),
                },
            ]
        }

        #[test]
        fn the_records_are_the_oracles_keys() {
            for case in corpus() {
                let record = KeyEventRecord {
                    key_down: 1,
                    repeat_count: 1,
                    virtual_key_code: case.virtual_key_code,
                    virtual_scan_code: 0,
                    character: KeyChar {
                        character: case.character,
                    },
                    control_key_state: case.control_key_state,
                };
                let mut surrogate = None;
                let key = super::key_event(&record, &mut surrogate);
                match (&case.key, &key) {
                    (None, None) => {}
                    (Some(wanted), Some(got)) => {
                        let (code, modifiers, kind) = oracle_key(got);
                        assert_eq!(
                            (code, modifiers, kind),
                            (wanted.code, wanted.modifiers, wanted.kind),
                            "the record of {:?} is not the key the oracle calls it",
                            case.virtual_key_code
                        );
                    }
                    _ => panic!(
                        "the record of {:?} is {:?}, and the oracle calls it {:?}",
                        case.virtual_key_code, key, case.key
                    ),
                }
            }
        }

        // -- Windows VT byte path (simulated bytes, no live console) --

        fn drain_vt(
            decoder: &mut Decoder,
            pending: &mut Vec<u8>,
            chunk: &[u8],
            more_may_come: bool,
        ) -> Vec<Event> {
            pending.extend_from_slice(chunk);
            let mut queue = std::collections::VecDeque::new();
            super::super::drain_ready(pending, decoder, more_may_come, &mut queue);
            queue.into_iter().collect()
        }

        #[test]
        fn a_pseudoconsole_is_what_earns_the_byte_path() {
            assert!(
                is_pseudoconsole_class(super::PSEUDOCONSOLE_WINDOW_CLASS),
                "the pseudoconsole's class is the one that takes the byte path"
            );
            assert!(
                !is_pseudoconsole_class(super::CONHOST_WINDOW_CLASS),
                "a legacy conhost keeps the key-record path"
            );
            assert!(
                !is_pseudoconsole_class(""),
                "a console this cannot classify keeps the old behaviour"
            );
        }

        fn key_codes(events: &[Event]) -> Vec<KeyCode> {
            events
                .iter()
                .map(|event| match event {
                    Event::Key(key) => key.code,
                    Event::Resize(_, _) => panic!("a paste is not a resize"),
                    Event::Mouse(mouse) => panic!("a paste is not {mouse:?}"),
                })
                .collect()
        }

        #[test]
        fn a_vt_paste_burst_is_characters_not_enter() {
            let mut decoder = Decoder::new();
            let mut pending = Vec::new();
            let events = drain_vt(&mut decoder, &mut pending, b"\x1b[200~a\rb\x1b[201~", false);
            let codes = key_codes(&events);
            assert_eq!(
                codes,
                vec![KeyCode::Char('a'), KeyCode::Char('\r'), KeyCode::Char('b')],
                "a paste is literal text, not keys"
            );
            assert!(
                !codes.contains(&KeyCode::Enter),
                "a carriage return inside a paste must not be the enter key"
            );
            assert!(pending.is_empty(), "the whole burst was consumed");
        }

        #[test]
        fn a_carriage_return_outside_a_vt_paste_is_enter() {
            let mut decoder = Decoder::new();
            let mut pending = Vec::new();
            let events = drain_vt(&mut decoder, &mut pending, b"\r", false);
            assert_eq!(
                events,
                vec![Event::Key(KeyEvent::new(
                    KeyCode::Enter,
                    KeyModifiers::NONE
                ))],
                "a \\r outside a paste ends the session"
            );

            let events = drain_vt(&mut decoder, &mut pending, b"\x1b[200~a\x1b[201~\r", false);
            assert_eq!(key_codes(&events)[0], KeyCode::Char('a'));
            assert_eq!(
                events.last().copied(),
                Some(Event::Key(KeyEvent::new(
                    KeyCode::Enter,
                    KeyModifiers::NONE
                ))),
                "the \\r after the burst is the enter key"
            );
        }

        #[test]
        fn a_vt_paste_split_across_reads_keeps_the_burst_whole() {
            let mut decoder = Decoder::new();
            let mut pending = Vec::new();
            let first = drain_vt(&mut decoder, &mut pending, b"\x1b[200~a\rb\x1b[20", true);
            assert_eq!(
                key_codes(&first),
                vec![KeyCode::Char('a'), KeyCode::Char('\r'), KeyCode::Char('b')]
            );
            assert_eq!(
                pending.as_slice(),
                &b"\x1b[20"[..],
                "the unfinished marker waits for the next read"
            );

            let second = drain_vt(&mut decoder, &mut pending, b"1~", false);
            assert!(second.is_empty(), "the closing marker carries no key");
            assert!(pending.is_empty(), "the whole marker was consumed");

            let after = drain_vt(&mut decoder, &mut pending, b"\r", false);
            assert_eq!(
                after,
                vec![Event::Key(KeyEvent::new(
                    KeyCode::Enter,
                    KeyModifiers::NONE
                ))]
            );
        }

        #[test]
        fn the_raw_input_mode_keeps_line_input_off() {
            let all = !ENABLE_VIRTUAL_TERMINAL_INPUT;
            let raw = raw_input_mode(all, false);
            assert_eq!(raw & ENABLE_LINE_INPUT, 0, "line input must stay off");
            assert_eq!(raw & ENABLE_ECHO_INPUT, 0, "echo must stay off");
            assert_eq!(
                raw & ENABLE_PROCESSED_INPUT,
                0,
                "processed input must stay off"
            );
            assert_ne!(
                raw & ENABLE_WINDOW_INPUT,
                0,
                "window input is kept for key records"
            );
            assert_eq!(
                raw & ENABLE_VIRTUAL_TERMINAL_INPUT,
                0,
                "the fallback omits the VT flag"
            );

            let vt = raw_input_mode(all, true);
            assert_eq!(vt, raw | 0x0200, "the first attempt adds the VT flag");
            assert_eq!(ENABLE_VIRTUAL_TERMINAL_INPUT, 0x0200);

            assert_eq!(
                raw_input_mode(u32::MAX, false) & ENABLE_VIRTUAL_TERMINAL_INPUT,
                0,
                "the fallback clears the VT flag too"
            );
        }

        #[test]
        fn the_raw_input_mode_asks_for_the_mouse_and_takes_quick_edit_off() {
            let found = ENABLE_QUICK_EDIT_MODE | ENABLE_LINE_INPUT | ENABLE_ECHO_INPUT;
            for vt in [true, false] {
                let mode = raw_input_mode(found, vt);
                assert_ne!(
                    mode & ENABLE_MOUSE_INPUT,
                    0,
                    "the mouse has to be asked for (vt: {vt})"
                );
                assert_eq!(
                    mode & ENABLE_QUICK_EDIT_MODE,
                    0,
                    "Quick Edit eats the click before the console writes a record (vt: {vt})"
                );
                assert_ne!(
                    mode & ENABLE_EXTENDED_FLAGS,
                    0,
                    "the console ignores a call that clears Quick Edit without it (vt: {vt})"
                );
            }
            assert_eq!(ENABLE_MOUSE_INPUT, 0x0010);
            assert_eq!(ENABLE_QUICK_EDIT_MODE, 0x0040);
            assert_eq!(ENABLE_EXTENDED_FLAGS, 0x0080);
        }

        #[test]
        fn the_console_mouse_records_are_mouse_events() {
            let origin = super::Coord { x: 0, y: 0 };
            let record =
                |button_state: u32, event_flags: u32, state: u32| super::MouseEventRecord {
                    position: super::Coord { x: 3, y: 7 },
                    button_state,
                    control_key_state: state,
                    event_flags,
                };

            let up = super::mouse_event(&record(0x0001_2000, super::MOUSE_WHEELED, 0), origin);
            assert_eq!(
                up,
                Some(Event::Mouse(MouseEvent {
                    kind: MouseKind::ScrollUp,
                    column: 3,
                    row: 7,
                    modifiers: KeyModifiers::NONE,
                })),
                "a positive wheel delta is the notch away from the user"
            );
            let down = super::mouse_event(&record(0xFFFF_E000, super::MOUSE_WHEELED, 0), origin);
            assert_eq!(
                down.map(|event| match event {
                    Event::Mouse(mouse) => mouse.kind,
                    other => panic!("a wheel record is not {other:?}"),
                }),
                Some(MouseKind::ScrollDown),
                "a negative wheel delta is the notch toward the user"
            );

            let held = super::mouse_event(
                &record(
                    0x0001_2000,
                    super::MOUSE_WHEELED,
                    super::LEFT_CTRL_PRESSED | super::LEFT_ALT_PRESSED,
                ),
                origin,
            );
            assert_eq!(
                held.map(|event| match event {
                    Event::Mouse(mouse) => mouse.modifiers,
                    other => panic!("a wheel record is not {other:?}"),
                }),
                Some(KeyModifiers::CONTROL.union(KeyModifiers::ALT)),
                "the console's control and alt are the sequence's control and alt"
            );

            let press =
                super::mouse_event(&record(super::FROM_LEFT_1ST_BUTTON_PRESSED, 0, 0), origin);
            assert_eq!(
                press.map(|event| match event {
                    Event::Mouse(mouse) => mouse.kind,
                    other => panic!("a press record is not {other:?}"),
                }),
                Some(MouseKind::Press(MouseButton::Left))
            );
            assert_eq!(
                super::mouse_event(&record(0, 0, 0), origin),
                None,
                "a release must not act again: one click is one toggle"
            );
            assert_eq!(
                super::mouse_event(
                    &record(super::FROM_LEFT_1ST_BUTTON_PRESSED, super::MOUSE_MOVED, 0),
                    origin
                ),
                None,
                "a move is not a press"
            );
            assert_eq!(
                super::mouse_event(&record(0x0001_2000, super::MOUSE_HWHEELED, 0), origin),
                None,
                "the horizontal wheel is not the vertical one"
            );
            let scrolled = super::mouse_event(
                &record(super::FROM_LEFT_1ST_BUTTON_PRESSED, 0, 0),
                super::Coord { x: 1, y: 5 },
            );
            assert_eq!(
                scrolled.map(|event| match event {
                    Event::Mouse(mouse) => (mouse.column, mouse.row),
                    other => panic!("a press record is not {other:?}"),
                }),
                Some((2, 2)),
                "the cell is what the user sees, not the buffer's own row"
            );
        }

        #[test]
        fn a_refused_vt_flag_falls_back_to_key_records() {
            assert_eq!(input_path(true, true), Some(InputPath::VtBytes));
            assert_eq!(input_path(false, true), Some(InputPath::KeyRecords));
            assert_eq!(input_path(false, false), None);
            assert_eq!(input_path(true, false), Some(InputPath::VtBytes));
        }

        #[test]
        fn the_vt_path_is_reset_when_raw_mode_is_disabled() {
            assert!(!VT_INPUT.load(Ordering::Relaxed), "VT input starts off");
            VT_INPUT.store(true, Ordering::Relaxed);
            PENDING
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .extend_from_slice(b"\x1b[20");
            let mut inside = Decoder::new();
            assert_eq!(inside.decode(b"\x1b[200~", false), Decoded::Unknown(6));
            *DECODER.lock().unwrap_or_else(|e| e.into_inner()) = inside;

            reset_vt_state();

            assert!(!VT_INPUT.load(Ordering::Relaxed), "disable resets the flag");
            assert!(
                PENDING.lock().unwrap_or_else(|e| e.into_inner()).is_empty(),
                "disable drops the half-read marker"
            );
            let mut decoder = DECODER.lock().unwrap_or_else(|e| e.into_inner());
            assert_eq!(
                decoder.decode(b"\r", false),
                Decoded::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 1),
                "a fresh decoder is not inside a paste"
            );
        }
    }
}
