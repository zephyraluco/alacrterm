use alacritty_terminal::vte::ansi::Rgb as VteRgb;
use gpui::Rgba;

pub(in crate::terminal) fn to_vte_rgb(color: impl Into<Rgba>) -> VteRgb {
    let color = color.into();
    let r = ((color.r * color.a) * 255.) as u8;
    let g = ((color.g * color.a) * 255.) as u8;
    let b = ((color.b * color.a) * 255.) as u8;
    VteRgb { r, g, b }
}
