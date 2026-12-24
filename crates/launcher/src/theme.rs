// SPDX-License-Identifier: AGPL-3.0-only

//! The colours the launcher is drawn in.
//!
//! One vocabulary of **roles**, three faces that speak it: the window
//! paints its eight colours from it, the terminal interface its six, and
//! the picker's flags are built from it. A theme is the same answer to
//! the same question everywhere — what a name is written in, what the
//! matched characters are, what says "this one is fine" — so a palette
//! a user chose once follows the search from the overlay to the
//! terminal to the picker.
//!
//! The roles are a **superset**: the window has `selected` and `border`
//! that the terminal's reverse video stands in for, and the terminal has
//! nothing the window lacks. A face that does not use a role ignores it.
//!
//! A colour is RGB, because that is what both worlds take: the window's
//! `COLORREF` is RGB byte-swapped, and the terminal's SGR takes
//! `2;r;g;b`. Hex without the `#` is the file's spelling, because a
//! line a user edits by hand has no room for decoration.

use alloc::string::{String, ToString as _};
use alloc::vec::Vec;

/// One colour, in the order every spelling of it starts from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rgb {
    /// Red.
    pub r: u8,
    /// Green.
    pub g: u8,
    /// Blue.
    pub b: u8,
}

impl Rgb {
    /// The colour as six hex digits, `rrggbb`, without the `#`.
    ///
    /// This is the file's spelling and the picker's: one form a user can
    /// type in a line editor and read back in the settings file.
    pub fn hex(self) -> String {
        alloc::format!("#{:02x}{:02x}{:02x}", self.r, self.g, self.b)
    }

    /// The colour as the window's own 0x00BBGGRR.
    ///
    /// The platform's colour is blue-first and the theme's is red-first,
    /// and a conversion written twice is a conversion that drifts.
    pub fn bgr(self) -> u32 {
        (self.b as u32) << 16 | (self.g as u32) << 8 | self.r as u32
    }

    /// The colour a hex spelling names, with or without the `#`.
    pub fn parse(text: &str) -> Option<Rgb> {
        let text = text.trim().trim_start_matches('#');
        if text.len() != 6 || !text.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let channel = |from: usize| u8::from_str_radix(&text[from..from + 2], 16).ok();
        Some(Rgb {
            r: channel(0)?,
            g: channel(2)?,
            b: channel(4)?,
        })
    }
}

/// The roles a face is drawn in.
///
/// Every role has a job, and the jobs are the same whichever face asks:
/// `text` is what the user reads first, `dim` is what they read around
/// it, `matched` is what the query earned, `accent` is the machine's own
/// mark (the selection's bar, the prompt), `good` is the number that
/// says the machine is fine, and `background`, `selected` and `border`
/// are the surfaces those sit on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Theme {
    /// What the window is made of: the panel, the screen behind
    /// everything.
    pub background: Rgb,
    /// Names, the query, everything the user is looking for.
    pub text: Rgb,
    /// Folders, the status line, the words around the answer.
    pub dim: Rgb,
    /// The machine's own mark: the selection's bar, the prompt, the
    /// caret.
    pub accent: Rgb,
    /// The characters the query matched: the span that earned the score.
    pub matched: Rgb,
    /// The figure that says the machine is fine: the latency, the meter.
    pub good: Rgb,
    /// The band a selected row sits on.
    pub selected: Rgb,
    /// The band a hovered row sits on: a surface between `background`
    /// and `selected`, and a role of its own so a user can move it (A8).
    pub hover: Rgb,
    /// The hairline at the edge of things.
    pub border: Rgb,
}

impl Default for Theme {
    fn default() -> Theme {
        // The window's own: the theme a view carries before anyone chose
        // one is the one the window was drawn in before themes existed.
        Theme::WARM
    }
}

impl Theme {
    /// The window's own palette, the one it was drawn in before themes
    /// existed: warm near-whites on a warm near-black, the blue of the
    /// matches and the green of the meter.
    pub const WARM: Theme = Theme {
        background: Rgb {
            r: 0x14,
            g: 0x15,
            b: 0x18,
        },
        text: Rgb {
            r: 0xF0,
            g: 0xF2,
            b: 0xF5,
        },
        dim: Rgb {
            r: 0x9B,
            g: 0x9F,
            b: 0xA7,
        },
        accent: Rgb {
            r: 0x5A,
            g: 0x96,
            b: 0xFF,
        },
        matched: Rgb {
            r: 0x78,
            g: 0xB4,
            b: 0xFF,
        },
        good: Rgb {
            r: 0x77,
            g: 0xD9,
            b: 0x8B,
        },
        selected: Rgb {
            r: 0x33,
            g: 0x35,
            b: 0x3B,
        },
        border: Rgb {
            r: 0x3A,
            g: 0x3C,
            b: 0x42,
        },
        hover: Rgb {
            r: 0x22,
            g: 0x23,
            b: 0x28,
        },
    };

    /// The terminal's own palette, from before themes existed: the
    /// charcoal background, the white ink, the periwinkle prompt and the
    /// amber matches of the recording the interface was drawn after.
    pub const MIDNIGHT: Theme = Theme {
        background: Rgb {
            r: 19,
            g: 18,
            b: 21,
        },
        text: Rgb {
            r: 255,
            g: 255,
            b: 255,
        },
        dim: Rgb {
            r: 157,
            g: 156,
            b: 160,
        },
        accent: Rgb {
            r: 114,
            g: 170,
            b: 255,
        },
        matched: Rgb {
            r: 233,
            g: 184,
            b: 92,
        },
        good: Rgb {
            r: 119,
            g: 217,
            b: 139,
        },
        selected: Rgb {
            r: 51,
            g: 50,
            b: 55,
        },
        border: Rgb {
            r: 58,
            g: 56,
            b: 62,
        },
        hover: Rgb {
            r: 0x21,
            g: 0x20,
            b: 0x24,
        },
    };

    /// A cool dark: blue-leaning blacks, cyan marks.
    pub const DARK_COOL: Theme = Theme {
        background: Rgb {
            r: 13,
            g: 16,
            b: 22,
        },
        text: Rgb {
            r: 0xE8,
            g: 0xEE,
            b: 0xF8,
        },
        dim: Rgb {
            r: 0x94,
            g: 0x9D,
            b: 0xAE,
        },
        accent: Rgb {
            r: 86,
            g: 182,
            b: 224,
        },
        matched: Rgb {
            r: 0x9A,
            g: 0xE6,
            b: 0xFF,
        },
        good: Rgb {
            r: 0x6E,
            g: 0xE8,
            b: 0xB0,
        },
        selected: Rgb {
            r: 45,
            g: 51,
            b: 60,
        },
        border: Rgb {
            r: 36,
            g: 44,
            b: 58,
        },
        hover: Rgb {
            r: 0x1B,
            g: 0x20,
            b: 0x27,
        },
    };

    /// A light: paper for a panel, dark ink for the words.
    pub const LIGHT: Theme = Theme {
        background: Rgb {
            r: 0xF2,
            g: 0xF0,
            b: 0xEB,
        },
        text: Rgb {
            r: 0x28,
            g: 0x28,
            b: 0x2A,
        },
        dim: Rgb {
            r: 0x54,
            g: 0x51,
            b: 0x4D,
        },
        accent: Rgb {
            r: 0x2E,
            g: 0x62,
            b: 0xD4,
        },
        matched: Rgb {
            r: 0x78,
            g: 0x47,
            b: 0x00,
        },
        good: Rgb {
            r: 0x1F,
            g: 0x5D,
            b: 0x3A,
        },
        selected: Rgb {
            r: 0xCA,
            g: 0xC7,
            b: 0xBF,
        },
        border: Rgb {
            r: 0xB8,
            g: 0xB2,
            b: 0xA8,
        },
        hover: Rgb {
            r: 0xE0,
            g: 0xDE,
            b: 0xD7,
        },
    };

    /// Black on white with the marks at full saturation: for the screen
    /// the sun is on.
    pub const HIGH_CONTRAST: Theme = Theme {
        background: Rgb {
            r: 0x00,
            g: 0x00,
            b: 0x00,
        },
        text: Rgb {
            r: 0xFF,
            g: 0xFF,
            b: 0xFF,
        },
        dim: Rgb {
            r: 0xB4,
            g: 0xB4,
            b: 0xB4,
        },
        accent: Rgb {
            r: 0x00,
            g: 0xFF,
            b: 0xFF,
        },
        matched: Rgb {
            r: 0xFF,
            g: 0xFF,
            b: 0x00,
        },
        good: Rgb {
            r: 0x00,
            g: 0xFF,
            b: 0x00,
        },
        selected: Rgb {
            r: 0x40,
            g: 0x40,
            b: 0x40,
        },
        border: Rgb {
            r: 0x80,
            g: 0x80,
            b: 0x80,
        },
        hover: Rgb {
            r: 0x1D,
            g: 0x1D,
            b: 0x1D,
        },
    };

    /// The Nord palette, for the desktop that wears it.
    pub const NORD: Theme = Theme {
        background: Rgb {
            r: 46,
            g: 52,
            b: 64,
        },
        text: Rgb {
            r: 236,
            g: 239,
            b: 244,
        },
        dim: Rgb {
            r: 184,
            g: 192,
            b: 205,
        },
        accent: Rgb {
            r: 136,
            g: 192,
            b: 208,
        },
        matched: Rgb {
            r: 235,
            g: 203,
            b: 139,
        },
        good: Rgb {
            r: 176,
            g: 199,
            b: 156,
        },
        selected: Rgb {
            r: 71,
            g: 77,
            b: 92,
        },
        border: Rgb {
            r: 76,
            g: 86,
            b: 106,
        },
        hover: Rgb {
            r: 0x39,
            g: 0x3F,
            b: 0x4D,
        },
    };

    /// Dracula: the purple mark and the yellow matches on its violet
    /// black. The values are the palette's published ones, lifted where
    /// the contrast gate asks (2026-12-15): the published `dim` — its
    /// comment colour — sat below the word-on-band floor, and the band
    /// itself below the surface floor. The hue is the palette's; the
    /// lightness is the gate's.
    pub const DRACULA: Theme = Theme {
        background: Rgb {
            r: 0x28,
            g: 0x2A,
            b: 0x36,
        },
        text: Rgb {
            r: 0xF8,
            g: 0xF8,
            b: 0xF2,
        },
        dim: Rgb {
            r: 0xB0,
            g: 0xB8,
            b: 0xD2,
        },
        accent: Rgb {
            r: 0xBD,
            g: 0x93,
            b: 0xF9,
        },
        matched: Rgb {
            r: 0xF1,
            g: 0xFA,
            b: 0x8C,
        },
        good: Rgb {
            r: 0x50,
            g: 0xFA,
            b: 0x7B,
        },
        selected: Rgb {
            r: 0x44,
            g: 0x47,
            b: 0x5A,
        },
        border: Rgb {
            r: 0x62,
            g: 0x72,
            b: 0xA4,
        },
        hover: Rgb {
            r: 0x35,
            g: 0x37,
            b: 0x46,
        },
    };

    /// Gruvbox, the dark one: warm paper ink on a warm dark, the blue
    /// mark, the yellow matches and the olive green that says the machine
    /// is fine.
    pub const GRUVBOX: Theme = Theme {
        background: Rgb {
            r: 0x28,
            g: 0x28,
            b: 0x28,
        },
        text: Rgb {
            r: 0xEB,
            g: 0xDB,
            b: 0xB2,
        },
        dim: Rgb {
            r: 0xBB,
            g: 0xAF,
            b: 0x9F,
        },
        accent: Rgb {
            r: 0x83,
            g: 0xA5,
            b: 0x98,
        },
        matched: Rgb {
            r: 0xFA,
            g: 0xBD,
            b: 0x2F,
        },
        good: Rgb {
            r: 0xB8,
            g: 0xBB,
            b: 0x26,
        },
        selected: Rgb {
            r: 0x46,
            g: 0x42,
            b: 0x40,
        },
        border: Rgb {
            r: 0x50,
            g: 0x49,
            b: 0x45,
        },
        hover: Rgb {
            r: 0x36,
            g: 0x34,
            b: 0x33,
        },
    };

    /// Solarized, the dark one: the teal-black background, the base tones
    /// for the words, and its blue, yellow and green for the marks.
    pub const SOLARIZED: Theme = Theme {
        background: Rgb {
            r: 0x00,
            g: 0x2B,
            b: 0x36,
        },
        text: Rgb {
            r: 0xA4,
            g: 0xB0,
            b: 0xB0,
        },
        dim: Rgb {
            r: 0xA3,
            g: 0xB0,
            b: 0xB5,
        },
        accent: Rgb {
            r: 0x37,
            g: 0x94,
            b: 0xD6,
        },
        matched: Rgb {
            r: 0xCA,
            g: 0xAB,
            b: 0x4A,
        },
        good: Rgb {
            r: 0xA7,
            g: 0xB6,
            b: 0x47,
        },
        selected: Rgb {
            r: 0x1B,
            g: 0x46,
            b: 0x51,
        },
        border: Rgb {
            r: 0x58,
            g: 0x6E,
            b: 0x75,
        },
        hover: Rgb {
            r: 0x0C,
            g: 0x37,
            b: 0x42,
        },
    };

    /// Tokyo Night: the deep blue-black, the pale blue ink and its blue
    /// mark. `dim` is a step above the palette's comment colour, which is
    /// too close to the background for a status line to wear.
    pub const TOKYO_NIGHT: Theme = Theme {
        background: Rgb {
            r: 0x1A,
            g: 0x1B,
            b: 0x26,
        },
        text: Rgb {
            r: 0xC0,
            g: 0xCA,
            b: 0xF5,
        },
        dim: Rgb {
            r: 0x9D,
            g: 0xA2,
            b: 0xBF,
        },
        accent: Rgb {
            r: 0x7A,
            g: 0xA2,
            b: 0xF7,
        },
        matched: Rgb {
            r: 0xE0,
            g: 0xAF,
            b: 0x68,
        },
        good: Rgb {
            r: 0x9E,
            g: 0xCE,
            b: 0x6A,
        },
        selected: Rgb {
            r: 0x34,
            g: 0x38,
            b: 0x4B,
        },
        border: Rgb {
            r: 0x3B,
            g: 0x42,
            b: 0x61,
        },
        hover: Rgb {
            r: 0x26,
            g: 0x28,
            b: 0x37,
        },
    };

    /// Everforest, the dark one: soft green-greys, the aqua mark and its
    /// warm yellow matches.
    pub const EVERFOREST: Theme = Theme {
        background: Rgb {
            r: 0x2D,
            g: 0x35,
            b: 0x3B,
        },
        text: Rgb {
            r: 0xD3,
            g: 0xC6,
            b: 0xAA,
        },
        dim: Rgb {
            r: 0xBB,
            g: 0xC2,
            b: 0xBD,
        },
        accent: Rgb {
            r: 0x7F,
            g: 0xBB,
            b: 0xB3,
        },
        matched: Rgb {
            r: 0xDB,
            g: 0xBC,
            b: 0x7F,
        },
        good: Rgb {
            r: 0xB2,
            g: 0xC8,
            b: 0x8F,
        },
        selected: Rgb {
            r: 0x45,
            g: 0x4F,
            b: 0x54,
        },
        border: Rgb {
            r: 0x4F,
            g: 0x58,
            b: 0x5E,
        },
        hover: Rgb {
            r: 0x38,
            g: 0x41,
            b: 0x46,
        },
    };

    /// Catppuccin Mocha: the mauve-black, the lavender ink, the blue mark
    /// and its pastel yellow and green.
    pub const CATPPUCCIN: Theme = Theme {
        background: Rgb {
            r: 0x1E,
            g: 0x1E,
            b: 0x2E,
        },
        text: Rgb {
            r: 0xCD,
            g: 0xD6,
            b: 0xF4,
        },
        dim: Rgb {
            r: 0xA3,
            g: 0xA6,
            b: 0xB8,
        },
        accent: Rgb {
            r: 0x89,
            g: 0xB4,
            b: 0xFA,
        },
        matched: Rgb {
            r: 0xF9,
            g: 0xE2,
            b: 0xAF,
        },
        good: Rgb {
            r: 0xA6,
            g: 0xE3,
            b: 0xA1,
        },
        selected: Rgb {
            r: 0x39,
            g: 0x3A,
            b: 0x4B,
        },
        border: Rgb {
            r: 0x45,
            g: 0x47,
            b: 0x5A,
        },
        hover: Rgb {
            r: 0x2A,
            g: 0x2B,
            b: 0x3B,
        },
    };

    /// Solarized, the light one: the cream background and the base tones
    /// for the words. The ink is a step under the palette's body text and
    /// the two marks a step under its own, because the legibility floor
    /// asks for more than the palette's light side gives.
    pub const SOLARIZED_LIGHT: Theme = Theme {
        background: Rgb {
            r: 0xFD,
            g: 0xF6,
            b: 0xE3,
        },
        text: Rgb {
            r: 0x49,
            g: 0x59,
            b: 0x60,
        },
        dim: Rgb {
            r: 0x49,
            g: 0x59,
            b: 0x5E,
        },
        accent: Rgb {
            r: 0x20,
            g: 0x76,
            b: 0xB2,
        },
        matched: Rgb {
            r: 0x6D,
            g: 0x52,
            b: 0x00,
        },
        good: Rgb {
            r: 0x50,
            g: 0x5B,
            b: 0x00,
        },
        selected: Rgb {
            r: 0xD4,
            g: 0xCE,
            b: 0xBE,
        },
        border: Rgb {
            r: 0x93,
            g: 0xA1,
            b: 0xA1,
        },
        hover: Rgb {
            r: 0xEB,
            g: 0xE4,
            b: 0xD2,
        },
    };

    /// Catppuccin Macchiato: deeper slate-indigo than Frappe, softer than Mocha.
    pub const CATPPUCCIN_MACCHIATO: Theme = Theme {
        background: Rgb {
            r: 0x24,
            g: 0x27,
            b: 0x3A,
        },
        text: Rgb {
            r: 0xCA,
            g: 0xD3,
            b: 0xF5,
        },
        dim: Rgb {
            r: 0xAC,
            g: 0xB1,
            b: 0xC3,
        },
        accent: Rgb {
            r: 0x8A,
            g: 0xAD,
            b: 0xF4,
        },
        matched: Rgb {
            r: 0xEE,
            g: 0xD4,
            b: 0x9F,
        },
        good: Rgb {
            r: 0xA6,
            g: 0xDA,
            b: 0x95,
        },
        selected: Rgb {
            r: 0x3E,
            g: 0x42,
            b: 0x56,
        },
        border: Rgb {
            r: 0x49,
            g: 0x4D,
            b: 0x64,
        },
        hover: Rgb {
            r: 0x30,
            g: 0x33,
            b: 0x47,
        },
    };

    /// Catppuccin Frappe: muted slate-blue dark theme.
    pub const CATPPUCCIN_FRAPPE: Theme = Theme {
        background: Rgb {
            r: 0x30,
            g: 0x34,
            b: 0x46,
        },
        text: Rgb {
            r: 0xC6,
            g: 0xD0,
            b: 0xF5,
        },
        dim: Rgb {
            r: 0xBB,
            g: 0xBF,
            b: 0xCF,
        },
        accent: Rgb {
            r: 0x8C,
            g: 0xAA,
            b: 0xEE,
        },
        matched: Rgb {
            r: 0xE5,
            g: 0xC8,
            b: 0x90,
        },
        good: Rgb {
            r: 0xA6,
            g: 0xD1,
            b: 0x89,
        },
        selected: Rgb {
            r: 0x49,
            g: 0x4C,
            b: 0x60,
        },
        border: Rgb {
            r: 0x51,
            g: 0x57,
            b: 0x6D,
        },
        hover: Rgb {
            r: 0x3B,
            g: 0x3F,
            b: 0x52,
        },
    };

    /// Catppuccin Latte: cool paper light theme. `matched` and `good` are
    /// darkened a step from the stock yellow/green so they clear 3.0 on `#eff1f5`.
    pub const CATPPUCCIN_LATTE: Theme = Theme {
        background: Rgb {
            r: 0xEF,
            g: 0xF1,
            b: 0xF5,
        },
        text: Rgb {
            r: 0x4C,
            g: 0x4F,
            b: 0x69,
        },
        dim: Rgb {
            r: 0x51,
            g: 0x53,
            b: 0x64,
        },
        accent: Rgb {
            r: 0x1D,
            g: 0x63,
            b: 0xEE,
        },
        matched: Rgb {
            r: 0x76,
            g: 0x4B,
            b: 0x00,
        },
        good: Rgb {
            r: 0x20,
            g: 0x5F,
            b: 0x1A,
        },
        selected: Rgb {
            r: 0xC6,
            g: 0xCA,
            b: 0xD3,
        },
        border: Rgb {
            r: 0x9C,
            g: 0xA0,
            b: 0xB0,
        },
        hover: Rgb {
            r: 0xDD,
            g: 0xDF,
            b: 0xE6,
        },
    };

    /// Tokyo Night Storm: slightly lighter indigo surface than Tokyo Night.
    /// `dim` is raised a step above the stock comment shade for status legibility.
    pub const TOKYO_NIGHT_STORM: Theme = Theme {
        background: Rgb {
            r: 0x24,
            g: 0x28,
            b: 0x3B,
        },
        text: Rgb {
            r: 0xC0,
            g: 0xCA,
            b: 0xF5,
        },
        dim: Rgb {
            r: 0xA8,
            g: 0xAF,
            b: 0xCB,
        },
        accent: Rgb {
            r: 0x7A,
            g: 0xA2,
            b: 0xF7,
        },
        matched: Rgb {
            r: 0xE0,
            g: 0xAF,
            b: 0x68,
        },
        good: Rgb {
            r: 0x9E,
            g: 0xCE,
            b: 0x6A,
        },
        selected: Rgb {
            r: 0x3A,
            g: 0x41,
            b: 0x5D,
        },
        border: Rgb {
            r: 0x41,
            g: 0x48,
            b: 0x68,
        },
        hover: Rgb {
            r: 0x2E,
            g: 0x33,
            b: 0x4A,
        },
    };

    /// Tokyo Night Day: cool silver-grey light variant. `text` uses the
    /// darker navy shade (`#2c3758`) so selected rows clear the 4.5 floor.
    pub const TOKYO_NIGHT_DAY: Theme = Theme {
        background: Rgb {
            r: 0xE1,
            g: 0xE2,
            b: 0xE7,
        },
        text: Rgb {
            r: 0x2C,
            g: 0x37,
            b: 0x58,
        },
        dim: Rgb {
            r: 0x46,
            g: 0x4A,
            b: 0x5C,
        },
        accent: Rgb {
            r: 0x24,
            g: 0x63,
            b: 0xB8,
        },
        matched: Rgb {
            r: 0x5C,
            g: 0x47,
            b: 0x29,
        },
        good: Rgb {
            r: 0x2E,
            g: 0x54,
            b: 0x12,
        },
        selected: Rgb {
            r: 0xB8,
            g: 0xBB,
            b: 0xCE,
        },
        border: Rgb {
            r: 0x9A,
            g: 0xA0,
            b: 0xB8,
        },
        hover: Rgb {
            r: 0xCF,
            g: 0xD0,
            b: 0xDC,
        },
    };

    /// Gruvbox Light: warm parchment surface with burnt ochre and olive accents.
    /// `good` is darkened slightly so it clears 3.0 on `#fbf1c7`.
    pub const GRUVBOX_LIGHT: Theme = Theme {
        background: Rgb {
            r: 0xFB,
            g: 0xF1,
            b: 0xC7,
        },
        text: Rgb {
            r: 0x3C,
            g: 0x38,
            b: 0x36,
        },
        dim: Rgb {
            r: 0x5B,
            g: 0x51,
            b: 0x49,
        },
        accent: Rgb {
            r: 0x07,
            g: 0x66,
            b: 0x78,
        },
        matched: Rgb {
            r: 0x72,
            g: 0x4A,
            b: 0x0D,
        },
        good: Rgb {
            r: 0x4F,
            g: 0x57,
            b: 0x08,
        },
        selected: Rgb {
            r: 0xD6,
            g: 0xC7,
            b: 0xA2,
        },
        border: Rgb {
            r: 0xBD,
            g: 0xAE,
            b: 0x93,
        },
        hover: Rgb {
            r: 0xEA,
            g: 0xDE,
            b: 0xB6,
        },
    };

    /// Everforest Light: soft warm cream with forest sage and amber accents.
    /// `matched` and `good` are darkened a step to hold 3.0 contrast on cream.
    pub const EVERFOREST_LIGHT: Theme = Theme {
        background: Rgb {
            r: 0xFD,
            g: 0xF6,
            b: 0xE3,
        },
        text: Rgb {
            r: 0x4B,
            g: 0x56,
            b: 0x5C,
        },
        dim: Rgb {
            r: 0x51,
            g: 0x57,
            b: 0x4F,
        },
        accent: Rgb {
            r: 0x2E,
            g: 0x76,
            b: 0x9E,
        },
        matched: Rgb {
            r: 0x71,
            g: 0x4F,
            b: 0x00,
        },
        good: Rgb {
            r: 0x4A,
            g: 0x5D,
            b: 0x00,
        },
        selected: Rgb {
            r: 0xD3,
            g: 0xCD,
            b: 0xB6,
        },
        border: Rgb {
            r: 0xA6,
            g: 0xB0,
            b: 0xA0,
        },
        hover: Rgb {
            r: 0xEA,
            g: 0xE4,
            b: 0xCF,
        },
    };

    /// Rose Pine: deep plum-black with iris accent, gold matches, and foam good.
    pub const ROSE_PINE: Theme = Theme {
        background: Rgb {
            r: 0x19,
            g: 0x17,
            b: 0x24,
        },
        text: Rgb {
            r: 0xE0,
            g: 0xDE,
            b: 0xF4,
        },
        dim: Rgb {
            r: 0xA3,
            g: 0xA0,
            b: 0xB8,
        },
        accent: Rgb {
            r: 0xC4,
            g: 0xA7,
            b: 0xE7,
        },
        matched: Rgb {
            r: 0xF6,
            g: 0xC1,
            b: 0x77,
        },
        good: Rgb {
            r: 0x9C,
            g: 0xCF,
            b: 0xD8,
        },
        selected: Rgb {
            r: 0x37,
            g: 0x35,
            b: 0x4A,
        },
        border: Rgb {
            r: 0x40,
            g: 0x3D,
            b: 0x52,
        },
        hover: Rgb {
            r: 0x27,
            g: 0x25,
            b: 0x35,
        },
    };

    /// Rose Pine Moon: softer twilight purple variant of Rose Pine.
    pub const ROSE_PINE_MOON: Theme = Theme {
        background: Rgb {
            r: 0x23,
            g: 0x21,
            b: 0x36,
        },
        text: Rgb {
            r: 0xE0,
            g: 0xDE,
            b: 0xF4,
        },
        dim: Rgb {
            r: 0xAC,
            g: 0xA9,
            b: 0xBF,
        },
        accent: Rgb {
            r: 0xC4,
            g: 0xA7,
            b: 0xE7,
        },
        matched: Rgb {
            r: 0xF6,
            g: 0xC1,
            b: 0x77,
        },
        good: Rgb {
            r: 0x9C,
            g: 0xCF,
            b: 0xD8,
        },
        selected: Rgb {
            r: 0x3F,
            g: 0x3B,
            b: 0x57,
        },
        border: Rgb {
            r: 0x44,
            g: 0x41,
            b: 0x5A,
        },
        hover: Rgb {
            r: 0x30,
            g: 0x2D,
            b: 0x45,
        },
    };

    /// Rose Pine Dawn: warm rose-cream light theme with pine/gold/foam marks.
    /// `matched` and `good` are darkened a step to clear 3.0 on `#faf4ed`.
    pub const ROSE_PINE_DAWN: Theme = Theme {
        background: Rgb {
            r: 0xFA,
            g: 0xF4,
            b: 0xED,
        },
        text: Rgb {
            r: 0x55,
            g: 0x50,
            b: 0x77,
        },
        dim: Rgb {
            r: 0x56,
            g: 0x53,
            b: 0x68,
        },
        accent: Rgb {
            r: 0x28,
            g: 0x69,
            b: 0x83,
        },
        matched: Rgb {
            r: 0x79,
            g: 0x4B,
            b: 0x0D,
        },
        good: Rgb {
            r: 0x36,
            g: 0x5B,
            b: 0x5E,
        },
        selected: Rgb {
            r: 0xCF,
            g: 0xCB,
            b: 0xCA,
        },
        border: Rgb {
            r: 0x98,
            g: 0x93,
            b: 0xA5,
        },
        hover: Rgb {
            r: 0xE7,
            g: 0xE2,
            b: 0xDD,
        },
    };

    /// Kanagawa Wave: ink-wash sumi charcoal with old paper text and crystal blue.
    /// `dim` is slightly brightened from stock `#727169` to keep 3.9:1 on sumiInk.
    pub const KANAGAWA: Theme = Theme {
        background: Rgb {
            r: 0x1F,
            g: 0x1F,
            b: 0x28,
        },
        text: Rgb {
            r: 0xDC,
            g: 0xD7,
            b: 0xBA,
        },
        dim: Rgb {
            r: 0xAA,
            g: 0xA9,
            b: 0xA1,
        },
        accent: Rgb {
            r: 0x7E,
            g: 0x9C,
            b: 0xD8,
        },
        matched: Rgb {
            r: 0xE6,
            g: 0xC3,
            b: 0x84,
        },
        good: Rgb {
            r: 0x98,
            g: 0xBB,
            b: 0x6C,
        },
        selected: Rgb {
            r: 0x3B,
            g: 0x3B,
            b: 0x47,
        },
        border: Rgb {
            r: 0x54,
            g: 0x54,
            b: 0x6D,
        },
        hover: Rgb {
            r: 0x2C,
            g: 0x2C,
            b: 0x36,
        },
    };

    /// Atom One Dark: balanced slate dark background with blue/chalk-yellow/green marks.
    /// `dim` is lifted from `#5c6370` so folders and status hold 3.7:1 contrast.
    pub const ONE_DARK: Theme = Theme {
        background: Rgb {
            r: 0x28,
            g: 0x2C,
            b: 0x34,
        },
        text: Rgb {
            r: 0xAF,
            g: 0xB6,
            b: 0xC2,
        },
        dim: Rgb {
            r: 0xB2,
            g: 0xB5,
            b: 0xBB,
        },
        accent: Rgb {
            r: 0x61,
            g: 0xAF,
            b: 0xEF,
        },
        matched: Rgb {
            r: 0xE5,
            g: 0xC0,
            b: 0x7B,
        },
        good: Rgb {
            r: 0x98,
            g: 0xC3,
            b: 0x79,
        },
        selected: Rgb {
            r: 0x40,
            g: 0x46,
            b: 0x53,
        },
        border: Rgb {
            r: 0x4B,
            g: 0x52,
            b: 0x63,
        },
        hover: Rgb {
            r: 0x33,
            g: 0x38,
            b: 0x42,
        },
    };

    /// Atom One Light: clean off-white canvas with crisp blue, amber, and forest green.
    /// `good` is darkened slightly from `#50a14f` to clear 3.0 on `#fafafa`.
    pub const ONE_LIGHT: Theme = Theme {
        background: Rgb {
            r: 0xFA,
            g: 0xFA,
            b: 0xFA,
        },
        text: Rgb {
            r: 0x38,
            g: 0x3A,
            b: 0x42,
        },
        dim: Rgb {
            r: 0x55,
            g: 0x57,
            b: 0x60,
        },
        accent: Rgb {
            r: 0x3A,
            g: 0x6C,
            b: 0xDA,
        },
        matched: Rgb {
            r: 0x77,
            g: 0x51,
            b: 0x01,
        },
        good: Rgb {
            r: 0x2E,
            g: 0x62,
            b: 0x2E,
        },
        selected: Rgb {
            r: 0xD0,
            g: 0xD0,
            b: 0xD1,
        },
        border: Rgb {
            r: 0xA0,
            g: 0xA1,
            b: 0xA7,
        },
        hover: Rgb {
            r: 0xE7,
            g: 0xE7,
            b: 0xE8,
        },
    };

    /// Monokai: classic warm olive-charcoal with cyan mark, soft yellow, and lime.
    /// `dim` is slightly brighter than stock `#75715e` to hold above 4.5 on dark olive.
    pub const MONOKAI: Theme = Theme {
        background: Rgb {
            r: 0x27,
            g: 0x28,
            b: 0x22,
        },
        text: Rgb {
            r: 0xF8,
            g: 0xF8,
            b: 0xF2,
        },
        dim: Rgb {
            r: 0xB1,
            g: 0xB1,
            b: 0xAD,
        },
        accent: Rgb {
            r: 0x66,
            g: 0xD9,
            b: 0xEF,
        },
        matched: Rgb {
            r: 0xE6,
            g: 0xDB,
            b: 0x74,
        },
        good: Rgb {
            r: 0xA6,
            g: 0xE2,
            b: 0x2E,
        },
        selected: Rgb {
            r: 0x44,
            g: 0x43,
            b: 0x38,
        },
        border: Rgb {
            r: 0x75,
            g: 0x71,
            b: 0x5E,
        },
        hover: Rgb {
            r: 0x34,
            g: 0x34,
            b: 0x2C,
        },
    };

    /// GitHub Dark Default: deep graphite with GitHub's blue, amber, and green.
    pub const GITHUB_DARK: Theme = Theme {
        background: Rgb {
            r: 0x0D,
            g: 0x11,
            b: 0x17,
        },
        text: Rgb {
            r: 0xE6,
            g: 0xED,
            b: 0xF3,
        },
        dim: Rgb {
            r: 0x94,
            g: 0x9D,
            b: 0xA6,
        },
        accent: Rgb {
            r: 0x58,
            g: 0xA6,
            b: 0xFF,
        },
        matched: Rgb {
            r: 0xD2,
            g: 0x99,
            b: 0x22,
        },
        good: Rgb {
            r: 0x3F,
            g: 0xB9,
            b: 0x50,
        },
        selected: Rgb {
            r: 0x2F,
            g: 0x33,
            b: 0x3B,
        },
        border: Rgb {
            r: 0x30,
            g: 0x36,
            b: 0x3D,
        },
        hover: Rgb {
            r: 0x1C,
            g: 0x20,
            b: 0x27,
        },
    };

    /// GitHub Light Default: pure white sheet with slate ink and crisp marks.
    pub const GITHUB_LIGHT: Theme = Theme {
        background: Rgb {
            r: 0xFF,
            g: 0xFF,
            b: 0xFF,
        },
        text: Rgb {
            r: 0x1F,
            g: 0x23,
            b: 0x28,
        },
        dim: Rgb {
            r: 0x55,
            g: 0x5C,
            b: 0x63,
        },
        accent: Rgb {
            r: 0x09,
            g: 0x69,
            b: 0xDA,
        },
        matched: Rgb {
            r: 0x7D,
            g: 0x53,
            b: 0x00,
        },
        good: Rgb {
            r: 0x16,
            g: 0x69,
            b: 0x2E,
        },
        selected: Rgb {
            r: 0xD3,
            g: 0xD6,
            b: 0xDA,
        },
        border: Rgb {
            r: 0xAF,
            g: 0xB8,
            b: 0xC1,
        },
        hover: Rgb {
            r: 0xEB,
            g: 0xED,
            b: 0xEE,
        },
    };

    /// Ayu Dark: obsidian void with ice-blue accent and warm tangerine matches.
    /// `dim` is brightened slightly from stock comment grey to clear 4.0 on obsidian.
    pub const AYU_DARK: Theme = Theme {
        background: Rgb {
            r: 0x0B,
            g: 0x0E,
            b: 0x14,
        },
        text: Rgb {
            r: 0xBF,
            g: 0xBD,
            b: 0xB6,
        },
        dim: Rgb {
            r: 0x95,
            g: 0x9A,
            b: 0xA4,
        },
        accent: Rgb {
            r: 0x59,
            g: 0xC2,
            b: 0xFF,
        },
        matched: Rgb {
            r: 0xFF,
            g: 0xB4,
            b: 0x54,
        },
        good: Rgb {
            r: 0xAA,
            g: 0xD9,
            b: 0x4C,
        },
        selected: Rgb {
            r: 0x2B,
            g: 0x31,
            b: 0x3C,
        },
        border: Rgb {
            r: 0x2D,
            g: 0x36,
            b: 0x44,
        },
        hover: Rgb {
            r: 0x19,
            g: 0x1E,
            b: 0x26,
        },
    };

    /// Ayu Mirage: mid-dark blue-slate with bright sky, gold, and lime marks.
    /// `dim` is raised slightly above stock `#707a8c` for readability.
    pub const AYU_MIRAGE: Theme = Theme {
        background: Rgb {
            r: 0x1F,
            g: 0x24,
            b: 0x30,
        },
        text: Rgb {
            r: 0xCC,
            g: 0xCA,
            b: 0xC2,
        },
        dim: Rgb {
            r: 0xA7,
            g: 0xAE,
            b: 0xB8,
        },
        accent: Rgb {
            r: 0x73,
            g: 0xD0,
            b: 0xFF,
        },
        matched: Rgb {
            r: 0xFF,
            g: 0xCC,
            b: 0x66,
        },
        good: Rgb {
            r: 0xBA,
            g: 0xE6,
            b: 0x7E,
        },
        selected: Rgb {
            r: 0x39,
            g: 0x40,
            b: 0x50,
        },
        border: Rgb {
            r: 0x41,
            g: 0x4B,
            b: 0x60,
        },
        hover: Rgb {
            r: 0x2B,
            g: 0x31,
            b: 0x3E,
        },
    };

    /// Synthwave '84: retro dusk plum with electric cyan, laser yellow, and mint.
    pub const SYNTHWAVE: Theme = Theme {
        background: Rgb {
            r: 0x26,
            g: 0x23,
            b: 0x35,
        },
        text: Rgb {
            r: 0xF0,
            g: 0xEF,
            b: 0xF1,
        },
        dim: Rgb {
            r: 0xB1,
            g: 0xAA,
            b: 0xC9,
        },
        accent: Rgb {
            r: 0x36,
            g: 0xF9,
            b: 0xF6,
        },
        matched: Rgb {
            r: 0xFE,
            g: 0xDE,
            b: 0x5D,
        },
        good: Rgb {
            r: 0x72,
            g: 0xF1,
            b: 0xB8,
        },
        selected: Rgb {
            r: 0x42,
            g: 0x3D,
            b: 0x59,
        },
        border: Rgb {
            r: 0x5A,
            g: 0x50,
            b: 0x7C,
        },
        hover: Rgb {
            r: 0x33,
            g: 0x2F,
            b: 0x45,
        },
    };

    /// Pure-black OLED theme: off-pixel `#000000` canvas with gentle pastel marks.
    pub const OLED: Theme = Theme {
        background: Rgb {
            r: 0x00,
            g: 0x00,
            b: 0x00,
        },
        text: Rgb {
            r: 0xE8,
            g: 0xEA,
            b: 0xED,
        },
        dim: Rgb {
            r: 0x8D,
            g: 0x93,
            b: 0x9D,
        },
        accent: Rgb {
            r: 0x6C,
            g: 0xB6,
            b: 0xFF,
        },
        matched: Rgb {
            r: 0xF0,
            g: 0xC6,
            b: 0x74,
        },
        good: Rgb {
            r: 0x7E,
            g: 0xE7,
            b: 0x87,
        },
        selected: Rgb {
            r: 0x28,
            g: 0x2A,
            b: 0x2F,
        },
        border: Rgb {
            r: 0x30,
            g: 0x34,
            b: 0x3D,
        },
        hover: Rgb {
            r: 0x12,
            g: 0x13,
            b: 0x15,
        },
    };

    /// High-contrast light: pure `#ffffff` canvas, `#000000` ink, saturated dark marks.
    pub const HIGH_CONTRAST_LIGHT: Theme = Theme {
        background: Rgb {
            r: 0xFF,
            g: 0xFF,
            b: 0xFF,
        },
        text: Rgb {
            r: 0x00,
            g: 0x00,
            b: 0x00,
        },
        dim: Rgb {
            r: 0x52,
            g: 0x52,
            b: 0x52,
        },
        accent: Rgb {
            r: 0x00,
            g: 0x38,
            b: 0xB8,
        },
        matched: Rgb {
            r: 0x7A,
            g: 0x44,
            b: 0x00,
        },
        good: Rgb {
            r: 0x00,
            g: 0x66,
            b: 0x1B,
        },
        selected: Rgb {
            r: 0xD6,
            g: 0xD6,
            b: 0xD6,
        },
        border: Rgb {
            r: 0x46,
            g: 0x46,
            b: 0x46,
        },
        hover: Rgb {
            r: 0xED,
            g: 0xED,
            b: 0xED,
        },
    };

    /// Evangelion (Original — `ff.bio/ui/evangelion`): 1995 NERV/MAGI CRT look
    /// with phosphor amber marks, vermilion match highlights, and cel-mint
    /// telemetry readouts on obsidian charcoal (`#060405`).
    pub const EVANGELION: Theme = Theme {
        background: Rgb {
            r: 0x06,
            g: 0x04,
            b: 0x05,
        },
        text: Rgb {
            r: 0xF4,
            g: 0xE8,
            b: 0xDC,
        },
        dim: Rgb {
            r: 0x9C,
            g: 0x93,
            b: 0x8C,
        },
        accent: Rgb {
            r: 0xF0,
            g: 0x87,
            b: 0x24,
        },
        matched: Rgb {
            r: 0xFF,
            g: 0x5C,
            b: 0x4E,
        },
        good: Rgb {
            r: 0x5E,
            g: 0xE3,
            b: 0x9B,
        },
        selected: Rgb {
            r: 0x35,
            g: 0x29,
            b: 0x25,
        },
        border: Rgb {
            r: 0x8C,
            g: 0x4D,
            b: 0x16,
        },
        hover: Rgb {
            r: 0x1B,
            g: 0x15,
            b: 0x13,
        },
    };

    /// Evangelion Modern (`ff.bio/ui/evangelion`): sleek near-black zinc FUI
    /// with live yellow-gold accents, alarm vermilion highlights, and mint readouts.
    pub const EVANGELION_MODERN: Theme = Theme {
        background: Rgb {
            r: 0x09,
            g: 0x09,
            b: 0x0B,
        },
        text: Rgb {
            r: 0xFA,
            g: 0xFA,
            b: 0xFA,
        },
        dim: Rgb {
            r: 0x9F,
            g: 0x9F,
            b: 0xA9,
        },
        accent: Rgb {
            r: 0xD5,
            g: 0xB4,
            b: 0x65,
        },
        matched: Rgb {
            r: 0xEE,
            g: 0x75,
            b: 0x59,
        },
        good: Rgb {
            r: 0x6F,
            g: 0xCF,
            b: 0x97,
        },
        selected: Rgb {
            r: 0x2F,
            g: 0x2F,
            b: 0x32,
        },
        border: Rgb {
            r: 0x32,
            g: 0x32,
            b: 0x38,
        },
        hover: Rgb {
            r: 0x1A,
            g: 0x1A,
            b: 0x1D,
        },
    };

    /// Evangelion Mono (`ff.bio/ui/evangelion`): zero-hue monochrome obsidian
    /// HUD using layered neutral greys and crisp white bloom highlights.
    pub const EVANGELION_MONO: Theme = Theme {
        background: Rgb {
            r: 0x0A,
            g: 0x0A,
            b: 0x0A,
        },
        text: Rgb {
            r: 0xD4,
            g: 0xD4,
            b: 0xD4,
        },
        dim: Rgb {
            r: 0x98,
            g: 0x98,
            b: 0x98,
        },
        accent: Rgb {
            r: 0xE9,
            g: 0xE9,
            b: 0xE9,
        },
        matched: Rgb {
            r: 0xFF,
            g: 0xFF,
            b: 0xFF,
        },
        good: Rgb {
            r: 0xB4,
            g: 0xB4,
            b: 0xB4,
        },
        selected: Rgb {
            r: 0x2F,
            g: 0x2F,
            b: 0x2F,
        },
        border: Rgb {
            r: 0x33,
            g: 0x33,
            b: 0x33,
        },
        hover: Rgb {
            r: 0x1B,
            g: 0x1B,
            b: 0x1B,
        },
    };

    /// Classic dark slate math-sheet palette inspired by OpalCalc: deep indigo
    /// expression canvas, cool slate results column, cyan variables, warm amber
    /// operators, and mint units.
    pub const OPAL: Theme = Theme {
        background: Rgb {
            r: 0x1E,
            g: 0x20,
            b: 0x30,
        },
        text: Rgb {
            r: 0xF4,
            g: 0xF6,
            b: 0xFB,
        },
        dim: Rgb {
            r: 0xB0,
            g: 0xB8,
            b: 0xCF,
        },
        accent: Rgb {
            r: 0x5E,
            g: 0xEA,
            b: 0xD4,
        },
        matched: Rgb {
            r: 0xFD,
            g: 0xBA,
            b: 0x74,
        },
        good: Rgb {
            r: 0x86,
            g: 0xEF,
            b: 0xAC,
        },
        selected: Rgb {
            r: 0x34,
            g: 0x3A,
            b: 0x52,
        },
        border: Rgb {
            r: 0x4C,
            g: 0x55,
            b: 0x74,
        },
        hover: Rgb {
            r: 0x28,
            g: 0x2C,
            b: 0x3F,
        },
    };

    /// Light scientific paper palette: warm ivory sheet, soft parchment results
    /// column, deep ink numerals, cobalt variables, burnt-sienna operators, and
    /// forest-green units.
    pub const NOTEBOOK: Theme = Theme {
        background: Rgb {
            r: 0xFA,
            g: 0xF8,
            b: 0xF2,
        },
        text: Rgb {
            r: 0x1B,
            g: 0x20,
            b: 0x30,
        },
        dim: Rgb {
            r: 0x40,
            g: 0x46,
            b: 0x58,
        },
        accent: Rgb {
            r: 0x0B,
            g: 0x4D,
            b: 0x78,
        },
        matched: Rgb {
            r: 0x8B,
            g: 0x2D,
            b: 0x0E,
        },
        good: Rgb {
            r: 0x12,
            g: 0x58,
            b: 0x2B,
        },
        selected: Rgb {
            r: 0xD2,
            g: 0xCC,
            b: 0xB9,
        },
        border: Rgb {
            r: 0xB0,
            g: 0xA9,
            b: 0x96,
        },
        hover: Rgb {
            r: 0xE8,
            g: 0xE4,
            b: 0xD8,
        },
    };

    /// The named themes, in the order the settings panel offers them.
    ///
    /// The first two are the faces' own: `warm` is what the window was
    /// drawn in before themes existed, `midnight` what the terminal was.
    /// Every name is available to every face — a theme is an answer, not
    /// a face.
    pub const TEMPLATES: &[(&str, Theme)] = &[
        ("warm", Theme::WARM),
        ("midnight", Theme::MIDNIGHT),
        ("dark-cool", Theme::DARK_COOL),
        ("light", Theme::LIGHT),
        ("high-contrast", Theme::HIGH_CONTRAST),
        ("nord", Theme::NORD),
        ("dracula", Theme::DRACULA),
        ("gruvbox", Theme::GRUVBOX),
        ("solarized", Theme::SOLARIZED),
        ("tokyo-night", Theme::TOKYO_NIGHT),
        ("everforest", Theme::EVERFOREST),
        ("catppuccin", Theme::CATPPUCCIN),
        ("solarized-light", Theme::SOLARIZED_LIGHT),
        ("catppuccin-macchiato", Theme::CATPPUCCIN_MACCHIATO),
        ("catppuccin-frappe", Theme::CATPPUCCIN_FRAPPE),
        ("catppuccin-latte", Theme::CATPPUCCIN_LATTE),
        ("tokyo-night-storm", Theme::TOKYO_NIGHT_STORM),
        ("tokyo-night-day", Theme::TOKYO_NIGHT_DAY),
        ("gruvbox-light", Theme::GRUVBOX_LIGHT),
        ("everforest-light", Theme::EVERFOREST_LIGHT),
        ("rose-pine", Theme::ROSE_PINE),
        ("rose-pine-moon", Theme::ROSE_PINE_MOON),
        ("rose-pine-dawn", Theme::ROSE_PINE_DAWN),
        ("kanagawa", Theme::KANAGAWA),
        ("one-dark", Theme::ONE_DARK),
        ("one-light", Theme::ONE_LIGHT),
        ("monokai", Theme::MONOKAI),
        ("github-dark", Theme::GITHUB_DARK),
        ("github-light", Theme::GITHUB_LIGHT),
        ("ayu-dark", Theme::AYU_DARK),
        ("ayu-mirage", Theme::AYU_MIRAGE),
        ("synthwave", Theme::SYNTHWAVE),
        ("oled", Theme::OLED),
        ("high-contrast-light", Theme::HIGH_CONTRAST_LIGHT),
        ("evangelion", Theme::EVANGELION),
        ("evangelion-modern", Theme::EVANGELION_MODERN),
        ("evangelion-mono", Theme::EVANGELION_MONO),
        ("opal", Theme::OPAL),
        ("notebook", Theme::NOTEBOOK),
    ];

    /// Whether this theme uses a light background (Rec.601 luma >= 50%).
    ///
    /// Used to choose dark vs light ANSI-16 fallback ink in terminals without
    /// 24-bit colour and to tint panels/highlights appropriately on desktop surfaces.
    pub const fn is_light(self) -> bool {
        let luma = 299 * (self.background.r as u32)
            + 587 * (self.background.g as u32)
            + 114 * (self.background.b as u32);
        luma >= 128_000
    }

    /// The hovered-row surface between `background` and `selected`: the
    /// blend the faces drew before `hover` was a role (A8).
    pub const fn hover_from(background: Rgb, selected: Rgb) -> Rgb {
        const fn ch(a: u8, b: u8) -> u8 {
            ((a as u32 * 55 + b as u32 * 45 + 50) / 100) as u8
        }
        Rgb {
            r: ch(background.r, selected.r),
            g: ch(background.g, selected.g),
            b: ch(background.b, selected.b),
        }
    }

    /// Look up one colour role by its canonical settings name.
    pub fn role(self, name: &str) -> Option<Rgb> {
        Some(match name {
            "background" => self.background,
            "text" => self.text,
            "dim" => self.dim,
            "accent" => self.accent,
            "matched" => self.matched,
            "good" => self.good,
            "selected" => self.selected,
            "hover" => self.hover,
            "border" => self.border,
            _ => return None,
        })
    }

    /// Filter theme template names by a case-insensitive query, ordering prefix
    /// matches ahead of substring matches while keeping template order within each tier.
    pub fn matching_names(query: &str) -> Vec<&'static str> {
        let needle = query.trim().to_ascii_lowercase();
        if needle.is_empty() {
            return Self::names();
        }
        let mut out: Vec<&'static str> = Self::TEMPLATES
            .iter()
            .filter_map(|(name, _)| name.starts_with(&needle).then_some(*name))
            .collect();
        for (name, _) in Self::TEMPLATES {
            if !name.starts_with(&needle) && name.contains(&needle) {
                out.push(*name);
            }
        }
        out
    }

    /// The theme a name names, if it names one.
    pub fn named(name: &str) -> Option<Theme> {
        Self::TEMPLATES
            .iter()
            .find(|(known, _)| *known == name)
            .map(|(_, theme)| *theme)
    }

    /// The names the settings panel offers, in order.
    pub fn names() -> Vec<&'static str> {
        Self::TEMPLATES.iter().map(|(name, _)| *name).collect()
    }

    /// The names of the roles, in the order the struct declares them.
    ///
    /// The names are the file's vocabulary: `overlay.colour.text` is the
    /// `text` role of the overlay's theme, and a role a file cannot name
    /// is a role a file cannot override.
    pub fn role_names() -> &'static [&'static str] {
        &[
            "background",
            "text",
            "dim",
            "accent",
            "matched",
            "good",
            "selected",
            "hover",
            "border",
        ]
    }

    /// Sentinel template name selecting OS light/dark theme automatically.
    pub const AUTO: &'static str = "auto";

    /// Sentinel template name instructing a sub-surface (such as CAS) to inherit
    /// RGXY's active resolved theme.
    pub const INHERIT: &'static str = "inherit";

    /// Returns `true` when `name` requests automatic OS dark/light selection.
    pub fn is_auto(name: &str) -> bool {
        name.trim().eq_ignore_ascii_case(Self::AUTO)
    }

    /// Returns `true` when `name` is empty or requests inheriting RGXY's active theme.
    pub fn is_inherit(name: &str) -> bool {
        let t = name.trim();
        t.is_empty() || t.eq_ignore_ascii_case(Self::INHERIT)
    }

    /// Exact WCAG 2.1 sRGB linearisation table scaled to `0..=1_000_000` (`no_std`).
    const SRGB_LINEAR: [u32; 256] = [
        0, 304, 607, 911, 1214, 1518, 1821, 2125, 2428, 2732, 3035, 3347, 3677, 4025, 4391, 4777,
        5182, 5605, 6049, 6512, 6995, 7499, 8023, 8568, 9134, 9721, 10330, 10960, 11612, 12286,
        12983, 13702, 14444, 15209, 15996, 16807, 17642, 18500, 19382, 20289, 21219, 22174, 23153,
        24158, 25187, 26241, 27321, 28426, 29557, 30713, 31896, 33105, 34340, 35601, 36889, 38204,
        39546, 40915, 42311, 43735, 45186, 46665, 48172, 49707, 51269, 52861, 54480, 56128, 57805,
        59511, 61246, 63010, 64803, 66626, 68478, 70360, 72272, 74214, 76185, 78187, 80220, 82283,
        84376, 86500, 88656, 90842, 93059, 95307, 97587, 99899, 102242, 104616, 107023, 109462,
        111932, 114435, 116971, 119538, 122139, 124772, 127438, 130136, 132868, 135633, 138432,
        141263, 144128, 147027, 149960, 152926, 155926, 158961, 162029, 165132, 168269, 171441,
        174647, 177888, 181164, 184475, 187821, 191202, 194618, 198069, 201556, 205079, 208637,
        212231, 215861, 219526, 223228, 226966, 230740, 234551, 238398, 242281, 246201, 250158,
        254152, 258183, 262251, 266356, 270498, 274677, 278894, 283149, 287441, 291771, 296138,
        300544, 304987, 309469, 313989, 318547, 323143, 327778, 332452, 337164, 341914, 346704,
        351533, 356400, 361307, 366253, 371238, 376262, 381326, 386429, 391572, 396755, 401978,
        407240, 412543, 417885, 423268, 428690, 434154, 439657, 445201, 450786, 456411, 462077,
        467784, 473531, 479320, 485150, 491021, 496933, 502886, 508881, 514918, 520996, 527115,
        533276, 539479, 545724, 552011, 558340, 564712, 571125, 577580, 584078, 590619, 597202,
        603827, 610496, 617207, 623960, 630757, 637597, 644480, 651406, 658375, 665387, 672443,
        679542, 686685, 693872, 701102, 708376, 715694, 723055, 730461, 737910, 745404, 752942,
        760525, 768151, 775822, 783538, 791298, 799103, 806952, 814847, 822786, 830770, 838799,
        846873, 854993, 863157, 871367, 879622, 887923, 896269, 904661, 913099, 921582, 930111,
        938686, 947307, 955973, 964686, 973445, 982251, 991102, 1000000,
    ];

    /// Linearized sRGB channel scaled to `0..=1_000_000` (`no_std`).
    pub const fn srgb_linear_micros(channel: u8) -> u32 {
        Self::SRGB_LINEAR[channel as usize]
    }

    /// Relative luminance scaled to `0..=1_000_000` (`no_std`).
    pub const fn wcag_luminance(c: Rgb) -> u64 {
        (2126 * (Self::SRGB_LINEAR[c.r as usize] as u64)
            + 7152 * (Self::SRGB_LINEAR[c.g as usize] as u64)
            + 722 * (Self::SRGB_LINEAR[c.b as usize] as u64))
            / 10_000
    }

    /// True when `a` and `b` meet at least `(min_tenths / 10.0)` contrast ratio.
    pub const fn meets_contrast_tenths(a: Rgb, b: Rgb, min_tenths: u64) -> bool {
        let la = Self::wcag_luminance(a);
        let lb = Self::wcag_luminance(b);
        let (hi, lo) = if la >= lb { (la, lb) } else { (lb, la) };
        (hi + 50_000) * 10 >= min_tenths * (lo + 50_000)
    }

    /// Verify WCAG-AA legibility and distinct surfaces.
    ///
    /// The floor follows the role's job, not its name: `text`, `dim`,
    /// `matched` and `good` are all words the user reads — folders, the
    /// status line, the matched characters, the meter's figure — so each
    /// meets 4.5:1 on **every** surface it is read on: the background, the
    /// selected band and the hovered band. `accent` is the machine's mark (a bar, the
    /// prompt, the caret) and meets the non-text 3.0:1 on all three. The
    /// selected band is a surface the eye must find: at least 1.4:1
    /// against the background, not merely a different colour. The hairline
    /// is not the background, the dim words are not the hairline, and the
    /// marks are not the words.
    pub fn wcag_legible(self) -> bool {
        Self::meets_contrast_tenths(self.text, self.background, 45)
            && Self::meets_contrast_tenths(self.text, self.selected, 45)
            && Self::meets_contrast_tenths(self.text, self.hover, 45)
            && Self::meets_contrast_tenths(self.dim, self.background, 45)
            && Self::meets_contrast_tenths(self.dim, self.selected, 45)
            && Self::meets_contrast_tenths(self.dim, self.hover, 45)
            && Self::meets_contrast_tenths(self.matched, self.background, 45)
            && Self::meets_contrast_tenths(self.matched, self.selected, 45)
            && Self::meets_contrast_tenths(self.matched, self.hover, 45)
            && Self::meets_contrast_tenths(self.good, self.background, 45)
            && Self::meets_contrast_tenths(self.good, self.selected, 45)
            && Self::meets_contrast_tenths(self.good, self.hover, 45)
            && Self::meets_contrast_tenths(self.accent, self.background, 30)
            && Self::meets_contrast_tenths(self.accent, self.selected, 30)
            && Self::meets_contrast_tenths(self.accent, self.hover, 30)
            && Self::meets_contrast_tenths(self.selected, self.background, 14)
            && self.border != self.background
            && self.dim != self.border
            && self.matched != self.text
            && self.accent != self.text
    }

    /// The first reason this theme is not legible, with the pair and the
    /// ratio — the sentence a rejected custom theme is told with.
    ///
    /// `None` when [`Self::wcag_legible`] is true: the report and the gate
    /// are the one rule, asked in the one order.
    pub fn wcag_report(self) -> Option<String> {
        let ratio_tenths = |a: Rgb, b: Rgb| -> u64 {
            let la = Self::wcag_luminance(a);
            let lb = Self::wcag_luminance(b);
            let (hi, lo) = if la >= lb { (la, lb) } else { (lb, la) };
            (hi + 50_000) * 10 / (lo + 50_000)
        };
        let check = |a: Rgb, b: Rgb, floor: u64, what: &str| -> Option<String> {
            if Self::meets_contrast_tenths(a, b, floor) {
                return None;
            }
            let t = ratio_tenths(a, b);
            Some(alloc::format!(
                "{what} contrast {}.{t_frac}:1, need {floor_int}.{floor_frac}:1",
                t / 10,
                t_frac = t % 10,
                floor_int = floor / 10,
                floor_frac = floor % 10,
            ))
        };
        check(self.text, self.background, 45, "text/background")
            .or_else(|| check(self.text, self.selected, 45, "text/selected"))
            .or_else(|| check(self.text, self.hover, 45, "text/hover"))
            .or_else(|| check(self.dim, self.background, 45, "dim/background"))
            .or_else(|| check(self.dim, self.selected, 45, "dim/selected"))
            .or_else(|| check(self.dim, self.hover, 45, "dim/hover"))
            .or_else(|| check(self.matched, self.background, 45, "matched/background"))
            .or_else(|| check(self.matched, self.selected, 45, "matched/selected"))
            .or_else(|| check(self.matched, self.hover, 45, "matched/hover"))
            .or_else(|| check(self.good, self.background, 45, "good/background"))
            .or_else(|| check(self.good, self.selected, 45, "good/selected"))
            .or_else(|| check(self.good, self.hover, 45, "good/hover"))
            .or_else(|| check(self.accent, self.background, 30, "accent/background"))
            .or_else(|| check(self.accent, self.selected, 30, "accent/selected"))
            .or_else(|| check(self.accent, self.hover, 30, "accent/hover"))
            .or_else(|| check(self.selected, self.background, 14, "selected/background"))
            .or_else(|| {
                (self.border == self.background).then(|| String::from("border is the background"))
            })
            .or_else(|| (self.dim == self.border).then(|| String::from("dim is the border")))
            .or_else(|| (self.matched == self.text).then(|| String::from("matched is the text")))
            .or_else(|| (self.accent == self.text).then(|| String::from("accent is the text")))
    }
}

/// The note a colour override that breaks legibility is told with: the
/// localized `frame` (with a `{reason}` hole) filled by the gate's own
/// sentence. `None` when the resolved theme is legible — an override that
/// keeps the theme readable is the user's word and says nothing (V10).
///
/// The decision is the model's and pure, so a test holds it on every host;
/// the frame is the caller's language (`Text::theme_override_hard_to_read`).
pub fn override_legibility_note(theme: Theme, frame: &str) -> Option<String> {
    theme
        .wcag_report()
        .map(|reason| frame.replace("{reason}", &reason))
}

/// A face's theme: the template it is built from, and the roles the user
/// moved on top of it.
///
/// The template is the starting point and the overrides are the point
/// the user made: a palette that is one name plus a handful of colours
/// is a palette a settings file can carry in a few lines, and a settings
/// panel can adjust one role at a time.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Palette {
    /// The template's name. A name that names no template is the
    /// default's: a file that names a theme nobody has is a file that
    /// still has to draw.
    pub template: String,
    /// The roles the user moved, by role name.
    pub overrides: Vec<(&'static str, Rgb)>,
}

impl Palette {
    /// A palette on the named template, with nothing moved.
    pub fn on(template: &str) -> Palette {
        Palette {
            template: template.to_string(),
            overrides: Vec::new(),
        }
    }

    /// Move one role, by the role's name.
    ///
    /// The names are [`Theme::role_names`]: a role the vocabulary does
    /// not have is not moved, and the caller is told so. Setting a role
    /// twice keeps the last move, the way a file's last line wins.
    pub fn set_by_name(&mut self, role: &str, colour: Rgb) -> Option<()> {
        if !Theme::role_names().contains(&role) {
            return None;
        }
        let role = Theme::role_names()
            .iter()
            .find(|known| **known == role)
            .copied()?;
        self.overrides.retain(|(known, _)| *known != role);
        self.overrides.push((role, colour));
        Some(())
    }

    /// The theme this palette is: the template with the overrides
    /// applied on top.
    ///
    /// A name that names nothing answers the default: the question is
    /// "what does this face look like", and a face always looks like
    /// something.
    pub fn theme(&self, default: Theme) -> Theme {
        self.theme_with_custom(default, &[])
    }

    /// Resolve this palette, consulting `custom` templates before built-in ones.
    pub fn theme_with_custom(&self, default: Theme, custom: &[(&str, Theme)]) -> Theme {
        let mut theme = custom
            .iter()
            .find(|(name, _)| *name == self.template)
            .map(|(_, theme)| *theme)
            .or_else(|| Theme::named(&self.template))
            .unwrap_or(default);
        for (role, colour) in &self.overrides {
            let colour = *colour;
            match *role {
                "background" => theme.background = colour,
                "text" => theme.text = colour,
                "dim" => theme.dim = colour,
                "accent" => theme.accent = colour,
                "matched" => theme.matched = colour,
                "good" => theme.good = colour,
                "selected" => theme.selected = colour,
                "hover" => theme.hover = colour,
                "border" => theme.border = colour,
                _ => {}
            }
        }
        theme
    }
}

/// Resolved RGB colors for every syntax token category in the CAS pane
/// (both the left expression column and the right results column).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CasSyntaxColors {
    /// Numeric literals (`42`, `3.14`, `0xFF`, `2/3`).
    pub number: Rgb,
    /// CAS commands & functions (`diff`, `integrate`, `solve`, `factor`, `det`, `sin`).
    pub command: Rgb,
    /// Mathematical operators & keywords (`+`, `-`, `*`, `/`, `^`, `=`, `if`, `return`).
    pub operator: Rgb,
    /// Variables & mathematical constants (`x`, `y`, `ans`, `pi`, `e`, `i`, `inf`).
    pub variable: Rgb,
    /// Units & numeric bases (`km`, `MB`, `deg`, `hex`, `bin`).
    pub unit: Rgb,
    /// Inline comments (`// ...`, `# ...`).
    pub comment: Rgb,
}

impl CasSyntaxColors {
    /// Map a [`crate::calc::CalcSpanKind`] to its concrete RGB color (using `plain` for `Plain`).
    pub const fn color_for(self, kind: crate::calc::CalcSpanKind, plain: Rgb) -> Rgb {
        match kind {
            crate::calc::CalcSpanKind::Number => self.number,
            crate::calc::CalcSpanKind::Function => self.command,
            crate::calc::CalcSpanKind::Operator => self.operator,
            crate::calc::CalcSpanKind::Variable => self.variable,
            crate::calc::CalcSpanKind::Unit => self.unit,
            crate::calc::CalcSpanKind::Comment => self.comment,
            crate::calc::CalcSpanKind::Plain => plain,
        }
    }

    /// Overlay optional per-token colour overrides (e.g. from `cas.syntax.*` or a `.cas-theme` skin).
    pub const fn with_overrides(self, o: &CasSyntaxOverrides) -> CasSyntaxColors {
        CasSyntaxColors {
            number: match o.number {
                Some(c) => c,
                None => self.number,
            },
            command: match o.command {
                Some(c) => c,
                None => self.command,
            },
            operator: match o.operator {
                Some(c) => c,
                None => self.operator,
            },
            variable: match o.variable {
                Some(c) => c,
                None => self.variable,
            },
            unit: match o.unit {
                Some(c) => c,
                None => self.unit,
            },
            comment: match o.comment {
                Some(c) => c,
                None => self.comment,
            },
        }
    }
}

/// Optional per-token RGB overrides layered on top of a [`CasSyntax`] preset
/// (`cas.syntax.number`, `cas.syntax.command`, `cas.syntax.operator`,
/// `cas.syntax.variable`, `cas.syntax.unit`, `cas.syntax.comment`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CasSyntaxOverrides {
    pub number: Option<Rgb>,
    pub command: Option<Rgb>,
    pub operator: Option<Rgb>,
    pub variable: Option<Rgb>,
    pub unit: Option<Rgb>,
    pub comment: Option<Rgb>,
}

impl CasSyntaxOverrides {
    /// True when no token override is active.
    pub const fn is_empty(&self) -> bool {
        self.number.is_none()
            && self.command.is_none()
            && self.operator.is_none()
            && self.variable.is_none()
            && self.unit.is_none()
            && self.comment.is_none()
    }

    /// Set or clear a single syntax role by canonical name (`"number"`, `"command"`, ...).
    pub fn set_role(&mut self, role: &str, color: Option<Rgb>) -> bool {
        match role {
            "number" | "numbers" => self.number = color,
            "command" | "commands" | "function" | "fn" => self.command = color,
            "operator" | "operators" | "op" => self.operator = color,
            "variable" | "variables" | "var" => self.variable = color,
            "unit" | "units" => self.unit = color,
            "comment" | "comments" => self.comment = color,
            _ => return false,
        }
        true
    }

    /// Look up a single syntax role by canonical name.
    pub fn get_role(&self, role: &str) -> Option<Rgb> {
        match role {
            "number" => self.number,
            "command" => self.command,
            "operator" => self.operator,
            "variable" => self.variable,
            "unit" => self.unit,
            "comment" => self.comment,
            _ => None,
        }
    }

    /// Canonical role names in deterministic export/serialization order.
    pub const ROLES: &'static [&'static str] = &[
        "number", "command", "operator", "variable", "unit", "comment",
    ];
}

/// Code-editor-inspired syntax color palette for numbers, CAS commands, operators,
/// variables, units, and results (`cas.syntax`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CasSyntax {
    /// Atom / VS Code One Dark Pro (default).
    #[default]
    OneDark,
    /// VS Code / Neovim Tokyo Night.
    TokyoNight,
    /// VS Code / JetBrains Dracula.
    Dracula,
    /// Catppuccin Mocha / Latte.
    Catppuccin,
    /// Sublime Text / VS Code Monokai Pro.
    Monokai,
    /// Vim / Neovim Gruvbox.
    Gruvbox,
    /// Arctic Nord.
    Nord,
    /// Solarized.
    Solarized,
    /// GitHub Dark / Light.
    GitHub,
    /// Rosé Pine / Dawn.
    RosePine,
    /// Neovim Kanagawa Wave.
    Kanagawa,
    /// Follow the active CAS theme's own accent/matched/good roles.
    Theme,
}

const fn rgb(hex: u32) -> Rgb {
    Rgb {
        r: ((hex >> 16) & 0xFF) as u8,
        g: ((hex >> 8) & 0xFF) as u8,
        b: (hex & 0xFF) as u8,
    }
}

impl CasSyntax {
    /// Ordered list of all available CAS syntax palettes.
    pub const ALL: &'static [CasSyntax] = &[
        CasSyntax::OneDark,
        CasSyntax::TokyoNight,
        CasSyntax::Dracula,
        CasSyntax::Catppuccin,
        CasSyntax::Monokai,
        CasSyntax::Gruvbox,
        CasSyntax::Nord,
        CasSyntax::Solarized,
        CasSyntax::GitHub,
        CasSyntax::RosePine,
        CasSyntax::Kanagawa,
        CasSyntax::Theme,
    ];

    /// Canonical settings name written to `settings.tsv` / `settings.json`.
    pub const fn name(self) -> &'static str {
        match self {
            CasSyntax::OneDark => "one-dark",
            CasSyntax::TokyoNight => "tokyo-night",
            CasSyntax::Dracula => "dracula",
            CasSyntax::Catppuccin => "catppuccin",
            CasSyntax::Monokai => "monokai",
            CasSyntax::Gruvbox => "gruvbox",
            CasSyntax::Nord => "nord",
            CasSyntax::Solarized => "solarized",
            CasSyntax::GitHub => "github",
            CasSyntax::RosePine => "rose-pine",
            CasSyntax::Kanagawa => "kanagawa",
            CasSyntax::Theme => "theme",
        }
    }

    /// Parse a canonical name or common alias (case-insensitive) into a [`CasSyntax`] preset.
    pub fn named(raw: &str) -> Option<CasSyntax> {
        let lower = raw.trim().to_ascii_lowercase();
        match lower.as_str() {
            "one-dark" | "onedark" | "atom" => Some(CasSyntax::OneDark),
            "tokyo-night" | "tokyonight" | "tokyo" => Some(CasSyntax::TokyoNight),
            "dracula" => Some(CasSyntax::Dracula),
            "catppuccin" | "mocha" | "latte" => Some(CasSyntax::Catppuccin),
            "monokai" | "sublime" => Some(CasSyntax::Monokai),
            "gruvbox" => Some(CasSyntax::Gruvbox),
            "nord" => Some(CasSyntax::Nord),
            "solarized" => Some(CasSyntax::Solarized),
            "github" | "gh" => Some(CasSyntax::GitHub),
            "rose-pine" | "rosepine" | "rose" => Some(CasSyntax::RosePine),
            "kanagawa" | "wave" => Some(CasSyntax::Kanagawa),
            "theme" | "inherit" | "auto" => Some(CasSyntax::Theme),
            _ => None,
        }
    }

    /// Resolve concrete RGB colors adapted to whether `cas_theme` is dark or light.
    pub const fn colors(self, cas_theme: Theme) -> CasSyntaxColors {
        let light = cas_theme.is_light();
        match (self, light) {
            (CasSyntax::OneDark, false) => CasSyntaxColors {
                number: rgb(0xD19A66),
                command: rgb(0xC678DD),
                operator: rgb(0x56B6C2),
                variable: rgb(0xE06C75),
                unit: rgb(0x98C379),
                comment: rgb(0x7F848E),
            },
            (CasSyntax::OneDark, true) => CasSyntaxColors {
                number: rgb(0x986801),
                command: rgb(0xA626A4),
                operator: rgb(0x0184BC),
                variable: rgb(0xE45649),
                unit: rgb(0x50A14F),
                comment: rgb(0x696C77),
            },
            (CasSyntax::TokyoNight, false) => CasSyntaxColors {
                number: rgb(0xFF9E64),
                command: rgb(0x7AA2F7),
                operator: rgb(0x89DDFF),
                variable: rgb(0xBB9AF7),
                unit: rgb(0x9ECE6A),
                comment: rgb(0x787C99),
            },
            (CasSyntax::TokyoNight, true) => CasSyntaxColors {
                number: rgb(0xB15C00),
                command: rgb(0x2E7DE9),
                operator: rgb(0x006A83),
                variable: rgb(0x7847BD),
                unit: rgb(0x587539),
                comment: rgb(0x6172B0),
            },
            (CasSyntax::Dracula, false) => CasSyntaxColors {
                number: rgb(0xBD93F9),
                command: rgb(0x50FA7B),
                operator: rgb(0xFF79C6),
                variable: rgb(0x8BE9FD),
                unit: rgb(0xF1FA8C),
                comment: rgb(0x8B9AD0),
            },
            (CasSyntax::Dracula, true) => CasSyntaxColors {
                number: rgb(0x6D28D9),
                command: rgb(0x15803D),
                operator: rgb(0xBE185D),
                variable: rgb(0x0E7490),
                unit: rgb(0xA16207),
                comment: rgb(0x64748B),
            },
            (CasSyntax::Catppuccin, false) => CasSyntaxColors {
                number: rgb(0xFAB387),
                command: rgb(0xCBA6F7),
                operator: rgb(0x89DCEB),
                variable: rgb(0x89B4FA),
                unit: rgb(0xA6E3A1),
                comment: rgb(0x9399B2),
            },
            (CasSyntax::Catppuccin, true) => CasSyntaxColors {
                number: rgb(0xC2410C),
                command: rgb(0x8839EF),
                operator: rgb(0x047B9E),
                variable: rgb(0x1E66F5),
                unit: rgb(0x2D7A1F),
                comment: rgb(0x6C6F85),
            },
            (CasSyntax::Monokai, false) => CasSyntaxColors {
                number: rgb(0xAE81FF),
                command: rgb(0xA6E22E),
                operator: rgb(0xF92672),
                variable: rgb(0x66D9EF),
                unit: rgb(0xE6DB74),
                comment: rgb(0x90908A),
            },
            (CasSyntax::Monokai, true) => CasSyntaxColors {
                number: rgb(0x6D28D9),
                command: rgb(0x3F7F00),
                operator: rgb(0xC81054),
                variable: rgb(0x007799),
                unit: rgb(0x946C00),
                comment: rgb(0x75715E),
            },
            (CasSyntax::Gruvbox, false) => CasSyntaxColors {
                number: rgb(0xD3869B),
                command: rgb(0xFABD2F),
                operator: rgb(0xFE8019),
                variable: rgb(0x8EC07C),
                unit: rgb(0xB8BB26),
                comment: rgb(0xA89984),
            },
            (CasSyntax::Gruvbox, true) => CasSyntaxColors {
                number: rgb(0x8F3F71),
                command: rgb(0xB57614),
                operator: rgb(0xAF3A03),
                variable: rgb(0x427B58),
                unit: rgb(0x79740E),
                comment: rgb(0x7C6F64),
            },
            (CasSyntax::Nord, false) => CasSyntaxColors {
                number: rgb(0xB48EAD),
                command: rgb(0x88C0D0),
                operator: rgb(0x81A1C1),
                variable: rgb(0xEBCB8B),
                unit: rgb(0xA3BE8C),
                comment: rgb(0x8E9BB0),
            },
            (CasSyntax::Nord, true) => CasSyntaxColors {
                number: rgb(0x7C4D79),
                command: rgb(0x0E7490),
                operator: rgb(0x2B5B84),
                variable: rgb(0x9A6700),
                unit: rgb(0x3D6B35),
                comment: rgb(0x616E88),
            },
            (CasSyntax::Solarized, false) => CasSyntaxColors {
                number: rgb(0x2AA198),
                command: rgb(0x268BD2),
                operator: rgb(0xCB4B16),
                variable: rgb(0xB58900),
                unit: rgb(0x859900),
                comment: rgb(0x839496),
            },
            (CasSyntax::Solarized, true) => CasSyntaxColors {
                number: rgb(0x0E7C73),
                command: rgb(0x1D6FA5),
                operator: rgb(0xB83B0A),
                variable: rgb(0x946C00),
                unit: rgb(0x5F6E00),
                comment: rgb(0x586E75),
            },
            (CasSyntax::GitHub, false) => CasSyntaxColors {
                number: rgb(0x79C0FF),
                command: rgb(0xD2A8FF),
                operator: rgb(0xFF7B72),
                variable: rgb(0xFFA657),
                unit: rgb(0x7EE787),
                comment: rgb(0x8B949E),
            },
            (CasSyntax::GitHub, true) => CasSyntaxColors {
                number: rgb(0x0550AE),
                command: rgb(0x8250DF),
                operator: rgb(0xCF222E),
                variable: rgb(0x953800),
                unit: rgb(0x116329),
                comment: rgb(0x6E7781),
            },
            (CasSyntax::RosePine, false) => CasSyntaxColors {
                number: rgb(0xF6C177),
                command: rgb(0xC4A7E7),
                operator: rgb(0xEB6F92),
                variable: rgb(0x9CCFD8),
                unit: rgb(0x569FBA),
                comment: rgb(0x908CAA),
            },
            (CasSyntax::RosePine, true) => CasSyntaxColors {
                number: rgb(0xB4637A),
                command: rgb(0x794BC4),
                operator: rgb(0xB42350),
                variable: rgb(0x286983),
                unit: rgb(0x3E8FB0),
                comment: rgb(0x797593),
            },
            (CasSyntax::Kanagawa, false) => CasSyntaxColors {
                number: rgb(0xD27E99),
                command: rgb(0x7E9CD8),
                operator: rgb(0xFF5D62),
                variable: rgb(0xE6C384),
                unit: rgb(0x98BB6C),
                comment: rgb(0x938AA9),
            },
            (CasSyntax::Kanagawa, true) => CasSyntaxColors {
                number: rgb(0xA34769),
                command: rgb(0x2B5B84),
                operator: rgb(0xC34043),
                variable: rgb(0x9A6700),
                unit: rgb(0x4F7328),
                comment: rgb(0x716E88),
            },
            (CasSyntax::Theme, _) => CasSyntaxColors {
                number: cas_theme.text,
                command: cas_theme.matched,
                operator: cas_theme.matched,
                variable: cas_theme.accent,
                unit: cas_theme.good,
                comment: cas_theme.dim,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    extern crate std;

    use super::*;

    /// The relative luminance of a colour, the way WCAG defines it.
    fn luminance(c: Rgb) -> f64 {
        let channel = |v: u8| {
            let v = f64::from(v) / 255.0;
            if v <= 0.04045 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * channel(c.r) + 0.7152 * channel(c.g) + 0.0722 * channel(c.b)
    }

    /// The contrast ratio of two colours, the way WCAG defines it.
    fn contrast(a: Rgb, b: Rgb) -> f64 {
        let (la, lb) = (luminance(a), luminance(b));
        let (hi, lo) = if la >= lb { (la, lb) } else { (lb, la) };
        (hi + 0.05) / (lo + 0.05)
    }

    /// Every template is legible.
    ///
    /// A theme is a set of colours somebody has to read, and a template
    /// whose words cannot be read on its own background is not a theme:
    /// it is a way of hiding the launcher. The floor follows the role's
    /// job: `text`, `dim`, `matched` and `good` are words, and each meets
    /// WCAG's 4.5 on **both** surfaces it is read on — the background and
    /// the selected band; `accent` is the machine's mark and meets the
    /// non-text 3.0 on both. The selected band is a surface the eye must
    /// find (1.4 against the background), the hairline is neither the
    /// background nor the dim words, and the marks are not the words.
    #[test]
    fn every_template_is_legible() {
        for (name, theme) in Theme::TEMPLATES {
            let t = *theme;
            for (role, colour) in [
                ("text", t.text),
                ("dim", t.dim),
                ("matched", t.matched),
                ("good", t.good),
            ] {
                for (surface, surface_name) in
                    [(t.background, "background"), (t.selected, "selected band")]
                {
                    let ratio = contrast(colour, surface);
                    assert!(
                        ratio >= 4.5,
                        "{name}: the {role} on the {surface_name} is {ratio:.2}, and 4.5 is the floor"
                    );
                }
            }
            for (surface, surface_name) in
                [(t.background, "background"), (t.selected, "selected band")]
            {
                let ratio = contrast(t.accent, surface);
                assert!(
                    ratio >= 3.0,
                    "{name}: the accent on the {surface_name} is {ratio:.2}, and 3.0 is the floor"
                );
            }
            let band = contrast(t.selected, t.background);
            assert!(
                band >= 1.4,
                "{name}: the selected band against the background is {band:.2}, and 1.4 is the floor"
            );
            assert_ne!(
                t.border, t.background,
                "{name}: the border is the background"
            );
            assert_ne!(t.dim, t.border, "{name}: the dim words are the hairline");
            assert_ne!(
                t.matched, t.text,
                "{name}: the matched characters are the text"
            );
            assert_ne!(t.accent, t.text, "{name}: the mark is the text");
            assert!(t.wcag_legible(), "{name}: the gate and the test disagree");
        }
    }

    /// The report and the gate are the one rule: a legible theme has no
    /// report, and a broken one is told the pair and the ratio.
    #[test]
    fn the_report_names_the_failing_pair() {
        assert!(Theme::WARM.wcag_report().is_none());
        let mut dim_dead = Theme::WARM;
        dim_dead.dim = dim_dead.background;
        let r = dim_dead.wcag_report().expect("a reason");
        assert!(r.contains("dim/background"), "{r}");
        assert!(r.contains("need 4.5:1"), "{r}");
        let mut band_flat = Theme::WARM;
        band_flat.selected = band_flat.background;
        let r = band_flat.wcag_report().expect("a reason");
        assert!(r.contains("selected/background"), "{r}");
        let mut hairline = Theme::WARM;
        hairline.border = hairline.dim;
        let r = hairline.wcag_report().expect("a reason");
        assert!(r.contains("dim is the border"), "{r}");
    }

    /// The window's palette is the one it was drawn in.
    ///
    /// The constants of the window's picture are the theme's first duty:
    /// a theme that changed the colours nobody asked about is a theme
    /// that redraws the launcher under its users.
    #[test]
    fn the_window_s_palette_is_the_one_it_was_drawn_in() {
        assert_eq!(Theme::WARM.text.bgr(), 0x00F5_F2F0);
        // dim and selected lifted to the contrast gate (2026-12-15):
        // the dim words are read on the band too, and the band is a
        // surface the eye must find.
        assert_eq!(Theme::WARM.dim.bgr(), 0x00A7_9F9B);
        assert_eq!(Theme::WARM.matched.bgr(), 0x00FF_B478);
        assert_eq!(Theme::WARM.selected.bgr(), 0x003B_3533);
        assert_eq!(Theme::WARM.accent.bgr(), 0x00FF_965A);
        assert_eq!(Theme::WARM.good.bgr(), 0x008B_D977);
        assert_eq!(Theme::WARM.background.bgr(), 0x0018_1514);
        assert_eq!(Theme::WARM.border.bgr(), 0x0042_3C3A);
    }

    /// The terminal's palette is the one it was drawn in.
    #[test]
    fn the_terminal_s_palette_is_the_one_it_was_drawn_in() {
        assert_eq!(
            Theme::MIDNIGHT.background,
            Rgb {
                r: 19,
                g: 18,
                b: 21
            }
        );
        assert_eq!(
            Theme::MIDNIGHT.accent,
            Rgb {
                r: 114,
                g: 170,
                b: 255
            }
        );
        assert_eq!(
            Theme::MIDNIGHT.matched,
            Rgb {
                r: 233,
                g: 184,
                b: 92
            }
        );
    }

    /// Every template's name names it, and no two share a name.
    #[test]
    fn every_template_s_name_names_it() {
        for (name, theme) in Theme::TEMPLATES {
            assert_eq!(
                Theme::named(name),
                Some(*theme),
                "the name {name} names its own template"
            );
        }
        let names = Theme::names();
        for name in &names {
            assert_eq!(
                names.iter().filter(|other| other == &name).count(),
                1,
                "the name {name} is the only one: {names:?}"
            );
        }
    }

    /// A hex colour round-trips.
    #[test]
    fn a_hex_colour_round_trips() {
        let colour = Rgb {
            r: 0xF0,
            g: 0xB4,
            b: 0x2A,
        };
        let said = colour.hex();
        assert_eq!(said, "#f0b42a", "the hex is six digits, lower case");
        assert_eq!(Rgb::parse(&said), Some(colour));
        assert_eq!(Rgb::parse("f0b42a"), Some(colour), "the # is optional");
        assert_eq!(Rgb::parse("#F0B42A"), Some(colour), "the case is free");
    }

    /// A colour that is not six hex digits is not a colour.
    #[test]
    fn a_colour_that_is_not_six_hex_digits_is_not_a_colour() {
        assert_eq!(Rgb::parse(""), None);
        assert_eq!(Rgb::parse("#fff"), None);
        assert_eq!(Rgb::parse("toomanydigits"), None);
        assert_eq!(Rgb::parse("zzzzzz"), None);
    }

    /// The overrides sit on the template, by role.
    #[test]
    fn the_overrides_sit_on_the_template() {
        let mut palette = Palette::on("midnight");
        assert_eq!(
            palette.theme(Theme::WARM),
            Theme::MIDNIGHT,
            "a palette with nothing moved is its template"
        );
        palette.overrides.push(("text", Rgb { r: 1, g: 2, b: 3 }));
        let theme = palette.theme(Theme::WARM);
        assert_eq!(theme.text, Rgb { r: 1, g: 2, b: 3 });
        assert_eq!(theme.background, Theme::MIDNIGHT.background);
    }

    /// A template nobody has answers the default.
    #[test]
    fn a_template_nobody_has_answers_the_default() {
        let palette = Palette::on("a theme that does not exist");
        assert_eq!(palette.theme(Theme::WARM), Theme::WARM);
    }

    /// Every role a file can name is a role the theme carries.
    #[test]
    fn every_role_a_file_can_name_is_a_role_the_theme_carries() {
        for role in Theme::role_names() {
            assert!(
                Palette::set_by_name(&mut Palette::on("warm"), role, Rgb { r: 0, g: 0, b: 0 })
                    .is_some(),
                "the role {role} is a role a file can name"
            );
        }
        assert!(
            Palette::set_by_name(
                &mut Palette::on("warm"),
                "not-a-role",
                Rgb { r: 0, g: 0, b: 0 }
            )
            .is_none()
        );
    }

    /// Every light template is classified as light and dark/OLED templates as dark.
    #[test]
    fn is_light_classifies_light_and_dark_templates() {
        let light_names = [
            "light",
            "solarized-light",
            "catppuccin-latte",
            "tokyo-night-day",
            "gruvbox-light",
            "everforest-light",
            "rose-pine-dawn",
            "one-light",
            "github-light",
            "high-contrast-light",
            "notebook",
        ];
        for (name, theme) in Theme::TEMPLATES {
            let expected = light_names.contains(name);
            assert_eq!(
                theme.is_light(),
                expected,
                "{name}: expected is_light={expected}"
            );
        }
        assert_eq!(Theme::TEMPLATES.len(), 39);
    }

    /// `Theme::role` answers every canonical role name and rejects unknowns.
    #[test]
    fn role_returns_every_named_role() {
        for role in Theme::role_names() {
            assert!(Theme::WARM.role(role).is_some(), "missing role {role}");
        }
        assert_eq!(Theme::WARM.role("background"), Some(Theme::WARM.background));
        assert_eq!(Theme::WARM.role("border"), Some(Theme::WARM.border));
        assert_eq!(Theme::WARM.role("unknown"), None);
    }

    /// `Theme::matching_names` puts prefix matches ahead of substring matches.
    #[test]
    fn matching_names_prefers_prefix_over_substring() {
        assert_eq!(Theme::matching_names("").len(), Theme::TEMPLATES.len());
        let light = Theme::matching_names("light");
        assert_eq!(light.first().copied(), Some("light"));
        assert!(light.contains(&"solarized-light"));
        assert!(light.contains(&"high-contrast-light"));
        assert!(Theme::matching_names("CAT").starts_with(&[
            "catppuccin",
            "catppuccin-macchiato",
            "catppuccin-frappe",
            "catppuccin-latte",
        ]));
        assert!(Theme::matching_names("does-not-exist").is_empty());
    }

    #[test]
    fn wcag_legible_matches_all_templates_and_custom_theme_lookup_works() {
        for (name, theme) in Theme::TEMPLATES {
            assert!(
                theme.wcag_legible(),
                "{name} should pass no_std wcag_legible"
            );
        }
        let mut broken = Theme::WARM;
        broken.text = broken.background;
        assert!(!broken.wcag_legible());

        assert!(Theme::is_auto("auto"));
        assert!(Theme::is_auto(" AUTO "));
        assert!(!Theme::is_auto("warm"));

        let custom = [("my-nord", Theme::NORD)];
        let palette = Palette::on("my-nord");
        assert_eq!(palette.theme_with_custom(Theme::WARM, &custom), Theme::NORD);
    }

    #[test]
    fn an_override_that_breaks_legibility_is_seen_by_the_gate() {
        // V10: an override is applied over the template and the resolved
        // theme is what the gate reads — a moved role that makes the words
        // the background is diagnosed, not silently drawn. The override is
        // the user's word and is kept; the report is the way back.
        let mut palette = Palette::on("warm");
        palette.overrides.push(("text", Theme::WARM.background));
        let resolved = palette.theme(Theme::WARM);
        assert_eq!(resolved.text, resolved.background);
        assert!(!resolved.wcag_legible());
        assert!(resolved.wcag_report().is_some());

        // The hovered band is a surface words are read on too.
        let mut hover_broken = Theme::WARM;
        hover_broken.hover = hover_broken.text;
        assert!(!hover_broken.wcag_legible());
        assert!(
            hover_broken
                .wcag_report()
                .is_some_and(|report| report.contains("text/hover")),
            "the hovered surface is named"
        );

        // A clean palette over the same template passes and says nothing.
        let clean = Palette::on("warm").theme(Theme::WARM);
        assert!(clean.wcag_legible());
        assert!(clean.wcag_report().is_none());
    }

    #[test]
    fn the_override_note_is_the_gate_sentence_in_the_frame() {
        let frame = "hard to read: {reason}";
        // A legible theme says nothing, whatever the frame.
        assert!(override_legibility_note(Theme::WARM, frame).is_none());
        // An override that kills the words is told the pair and the ratio,
        // inside the caller's frame.
        let mut dead = Theme::WARM;
        dead.text = dead.background;
        let note = override_legibility_note(dead, frame).expect("a note");
        assert!(note.starts_with("hard to read: "), "{note}");
        assert!(note.contains("text/background"), "{note}");
        assert!(!note.contains("{reason}"), "the hole is filled: {note}");
    }

    #[test]
    fn evangelion_templates_are_dark_legible_and_discoverable() {
        for (name, expected) in [
            ("evangelion", Theme::EVANGELION),
            ("evangelion-modern", Theme::EVANGELION_MODERN),
            ("evangelion-mono", Theme::EVANGELION_MONO),
        ] {
            let resolved = Theme::named(name).expect("evangelion theme should exist");
            assert_eq!(resolved, expected);
            assert!(!resolved.is_light(), "{name} should be dark");
            assert!(resolved.wcag_legible(), "{name} should satisfy WCAG-AA");
        }
        assert_eq!(
            Theme::matching_names("evangelion"),
            alloc::vec!["evangelion", "evangelion-modern", "evangelion-mono"]
        );
    }

    #[test]
    fn cas_syntax_palettes_roundtrip_and_adapt_to_light_and_dark_themes() {
        assert_eq!(CasSyntax::ALL.len(), 12);
        assert_eq!(CasSyntax::default(), CasSyntax::OneDark);
        for &preset in CasSyntax::ALL {
            assert_eq!(
                CasSyntax::named(preset.name()),
                Some(preset),
                "round-trip {}",
                preset.name()
            );
            let dark = preset.colors(Theme::OPAL);
            let light = preset.colors(Theme::NOTEBOOK);
            assert_ne!(
                dark.number,
                dark.command,
                "{} dark number/command should be distinct",
                preset.name()
            );
            assert_ne!(
                light.number,
                light.command,
                "{} light number/command should be distinct",
                preset.name()
            );
            if preset != CasSyntax::Theme {
                assert_ne!(
                    dark.number,
                    light.number,
                    "{} should adapt number color between dark and light backgrounds",
                    preset.name()
                );
            }
            assert_eq!(
                dark.color_for(crate::calc::CalcSpanKind::Plain, Theme::OPAL.text),
                Theme::OPAL.text
            );
            assert_eq!(
                dark.color_for(crate::calc::CalcSpanKind::Number, Theme::OPAL.text),
                dark.number
            );
            assert_eq!(
                dark.color_for(crate::calc::CalcSpanKind::Function, Theme::OPAL.text),
                dark.command
            );
        }
        assert_eq!(CasSyntax::named("tokyo"), Some(CasSyntax::TokyoNight));
        assert_eq!(CasSyntax::named("rosepine"), Some(CasSyntax::RosePine));
        assert_eq!(CasSyntax::named("mocha"), Some(CasSyntax::Catppuccin));
        assert_eq!(CasSyntax::named("unknown-xyz"), None);
    }
}
