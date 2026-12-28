use alacritty_terminal::vte::ansi::{Color, NamedColor};
use gpui::{Hsla, Rgba, black};

pub fn is_default_background_color(color: Color) -> bool {
    matches!(color, Color::Named(NamedColor::Background))
}

pub fn is_app_chosen_exact_color(color: Color) -> bool {
    matches!(color, Color::Spec(_) | Color::Indexed(16..=255))
}

/// Converts an 8 bit ANSI color to its GPUI equivalent.
/// Accepts `usize` for compatibility with the `alacritty::Colors` interface,
/// Other than that use case, should only be called with values in the `[0,255]` range.
pub fn get_color_at_index(index: usize, colors: &TerminalColors) -> Hsla {
    match index {
        0 => colors.terminal_ansi_black,
        1 => colors.terminal_ansi_red,
        2 => colors.terminal_ansi_green,
        3 => colors.terminal_ansi_yellow,
        4 => colors.terminal_ansi_blue,
        5 => colors.terminal_ansi_magenta,
        6 => colors.terminal_ansi_cyan,
        7 => colors.terminal_ansi_white,
        8 => colors.terminal_ansi_bright_black,
        9 => colors.terminal_ansi_bright_red,
        10 => colors.terminal_ansi_bright_green,
        11 => colors.terminal_ansi_bright_yellow,
        12 => colors.terminal_ansi_bright_blue,
        13 => colors.terminal_ansi_bright_magenta,
        14 => colors.terminal_ansi_bright_cyan,
        15 => colors.terminal_ansi_bright_white,
        16..=231 => {
            let (r, g, b) = rgb_for_index(index as u8);
            rgba_color(
                if r == 0 { 0 } else { r * 40 + 55 },
                if g == 0 { 0 } else { g * 40 + 55 },
                if b == 0 { 0 } else { b * 40 + 55 },
            )
        }
        232..=255 => {
            let i = index as u8 - 232;
            let value = i * 10 + 8;
            rgba_color(value, value, value)
        }
        256 => colors.terminal_foreground,
        257 => colors.terminal_background,
        258 => colors.terminal_ansi_blue,
        259 => colors.terminal_ansi_dim_black,
        260 => colors.terminal_ansi_dim_red,
        261 => colors.terminal_ansi_dim_green,
        262 => colors.terminal_ansi_dim_yellow,
        263 => colors.terminal_ansi_dim_blue,
        264 => colors.terminal_ansi_dim_magenta,
        265 => colors.terminal_ansi_dim_cyan,
        266 => colors.terminal_ansi_dim_white,
        267 => colors.terminal_bright_foreground,
        268 => colors.terminal_ansi_black,
        _ => black(),
    }
}

/// Generates the RGB channels in `[0, 5]` for a given index into the 6x6x6 ANSI color cube.
fn rgb_for_index(i: u8) -> (u8, u8, u8) {
    debug_assert!((16..=231).contains(&i));
    let i = i - 16;
    let r = (i - (i % 36)) / 36;
    let g = ((i % 36) - (i % 6)) / 6;
    let b = (i % 36) % 6;
    (r, g, b)
}

pub fn rgba_color(r: u8, g: u8, b: u8) -> Hsla {
    Rgba {
        r: (r as f32 / 255.),
        g: (g as f32 / 255.),
        b: (b as f32 / 255.),
        a: 1.,
    }
    .into()
}

/// The set of terminal colors used to map 8-bit ANSI color indexes to GPUI colors.
#[derive(Clone, Debug)]
pub struct TerminalColors {
    pub terminal_background: Hsla,
    pub terminal_foreground: Hsla,
    pub terminal_bright_foreground: Hsla,
    pub terminal_ansi_black: Hsla,
    pub terminal_ansi_red: Hsla,
    pub terminal_ansi_green: Hsla,
    pub terminal_ansi_yellow: Hsla,
    pub terminal_ansi_blue: Hsla,
    pub terminal_ansi_magenta: Hsla,
    pub terminal_ansi_cyan: Hsla,
    pub terminal_ansi_white: Hsla,
    pub terminal_ansi_bright_black: Hsla,
    pub terminal_ansi_bright_red: Hsla,
    pub terminal_ansi_bright_green: Hsla,
    pub terminal_ansi_bright_yellow: Hsla,
    pub terminal_ansi_bright_blue: Hsla,
    pub terminal_ansi_bright_magenta: Hsla,
    pub terminal_ansi_bright_cyan: Hsla,
    pub terminal_ansi_bright_white: Hsla,
    pub terminal_ansi_dim_black: Hsla,
    pub terminal_ansi_dim_red: Hsla,
    pub terminal_ansi_dim_green: Hsla,
    pub terminal_ansi_dim_yellow: Hsla,
    pub terminal_ansi_dim_blue: Hsla,
    pub terminal_ansi_dim_magenta: Hsla,
    pub terminal_ansi_dim_cyan: Hsla,
    pub terminal_ansi_dim_white: Hsla,
}

impl TerminalColors {
    /// The default dark color scheme, based on the XTerm defaults.
    pub fn dark() -> Self {
        Self {
            terminal_background: rgba_color(0x00, 0x00, 0x00),
            terminal_foreground: rgba_color(0xe5, 0xe5, 0xe5),
            terminal_bright_foreground: rgba_color(0xff, 0xff, 0xff),
            terminal_ansi_black: rgba_color(0x00, 0x00, 0x00),
            terminal_ansi_red: rgba_color(0xcd, 0x00, 0x00),
            terminal_ansi_green: rgba_color(0x00, 0xcd, 0x00),
            terminal_ansi_yellow: rgba_color(0xcd, 0xcd, 0x00),
            terminal_ansi_blue: rgba_color(0x00, 0x00, 0xee),
            terminal_ansi_magenta: rgba_color(0xcd, 0x00, 0xcd),
            terminal_ansi_cyan: rgba_color(0x00, 0xcd, 0xcd),
            terminal_ansi_white: rgba_color(0xe5, 0xe5, 0xe5),
            terminal_ansi_bright_black: rgba_color(0x7f, 0x7f, 0x7f),
            terminal_ansi_bright_red: rgba_color(0xff, 0x00, 0x00),
            terminal_ansi_bright_green: rgba_color(0x00, 0xff, 0x00),
            terminal_ansi_bright_yellow: rgba_color(0xff, 0xff, 0x00),
            terminal_ansi_bright_blue: rgba_color(0x5c, 0x5c, 0xff),
            terminal_ansi_bright_magenta: rgba_color(0xff, 0x00, 0xff),
            terminal_ansi_bright_cyan: rgba_color(0x00, 0xff, 0xff),
            terminal_ansi_bright_white: rgba_color(0xff, 0xff, 0xff),
            terminal_ansi_dim_black: rgba_color(0x00, 0x00, 0x00),
            terminal_ansi_dim_red: rgba_color(0x8b, 0x00, 0x00),
            terminal_ansi_dim_green: rgba_color(0x00, 0x8b, 0x00),
            terminal_ansi_dim_yellow: rgba_color(0x8b, 0x8b, 0x00),
            terminal_ansi_dim_blue: rgba_color(0x00, 0x00, 0x8b),
            terminal_ansi_dim_magenta: rgba_color(0x8b, 0x00, 0x8b),
            terminal_ansi_dim_cyan: rgba_color(0x00, 0x8b, 0x8b),
            terminal_ansi_dim_white: rgba_color(0x8b, 0x8b, 0x8b),
        }
    }
}
