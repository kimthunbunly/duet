//! Terminal colours: the 16 ANSI colours tuned to Claude's palette, the 6×6×6 cube and the grey
//! ramp, and how a cell's colour resolves (copane's `ai/terminalColors.ts`).

use alacritty_terminal::term::color::Colors;
use alacritty_terminal::vte::ansi::{Color, NamedColor};

pub type Rgb = (u8, u8, u8);

/// Default foreground / background of the pane (OSC 10 / 11 answer these).
pub const FG: Rgb = (0xe8, 0xe6, 0xe3);
pub const BG: Rgb = (0x12, 0x12, 0x12);

const ANSI: [Rgb; 16] = [
    (0x1d, 0x1d, 0x1d), // black
    (0xff, 0x6b, 0x80), // red (rose)
    (0x4e, 0xba, 0x65), // green
    (0xff, 0xc1, 0x07), // yellow (amber)
    (0x6a, 0xa5, 0xd6), // blue
    (0xaf, 0x87, 0xff), // magenta (purple)
    (0x7f, 0xcf, 0xc4), // cyan (teal)
    (0xd4, 0xd4, 0xd4), // white
    (0x66, 0x66, 0x66), // bright black
    (0xff, 0x8f, 0x9f),
    (0x8c, 0xc7, 0x9a),
    (0xff, 0xd5, 0x4f),
    (0xb1, 0xb9, 0xf9), // bright blue (periwinkle)
    (0xc8, 0xaa, 0xff),
    (0xa0, 0xe0, 0xd6),
    (0xff, 0xff, 0xff),
];

/// The colour at an xterm-256 index (also 256 = foreground, 257 = background, 258 = cursor).
pub fn default_rgb(i: usize) -> Rgb {
    match i {
        0..=15 => ANSI[i],
        16..=231 => {
            let i = i - 16;
            let level = |v: usize| if v == 0 { 0 } else { (55 + v * 40) as u8 };
            (level(i / 36), level((i / 6) % 6), level(i % 6))
        }
        232..=255 => {
            let v = (8 + (i - 232) * 10) as u8;
            (v, v, v)
        }
        256 => FG,
        257 => BG,
        258 => (0xd7, 0x77, 0x57),
        _ => FG,
    }
}

/// A cell colour as RGB, honouring colours the program changed (OSC 4/10/11).
pub fn resolve(color: Color, colors: &Colors, bold: bool) -> Rgb {
    let at = |i: usize| colors[i].map(|c| (c.r, c.g, c.b)).unwrap_or_else(|| default_rgb(i));
    match color {
        Color::Spec(c) => (c.r, c.g, c.b),
        Color::Indexed(i) => {
            // Bold text in a dark ANSI colour shows its bright variant (xterm's boldColors).
            let i = if bold && i < 8 { i + 8 } else { i };
            at(i as usize)
        }
        Color::Named(n) => match n {
            NamedColor::Foreground | NamedColor::BrightForeground => at(256),
            NamedColor::Background => at(257),
            NamedColor::Cursor => at(258),
            NamedColor::DimForeground => {
                let (r, g, b) = at(256);
                (r / 3 * 2, g / 3 * 2, b / 3 * 2)
            }
            n if (n as usize) < 16 => {
                let i = n as usize;
                at(if bold && i < 8 { i + 8 } else { i })
            }
            n if (n as usize) >= NamedColor::DimBlack as usize && (n as usize) <= NamedColor::DimWhite as usize => {
                let (r, g, b) = at(n as usize - NamedColor::DimBlack as usize);
                (r / 3 * 2, g / 3 * 2, b / 3 * 2)
            }
            _ => at(256),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cube_and_greys() {
        assert_eq!(default_rgb(16), (0, 0, 0));
        assert_eq!(default_rgb(231), (255, 255, 255));
        assert_eq!(default_rgb(196), (255, 0, 0));
        assert_eq!(default_rgb(232), (8, 8, 8));
    }
}
