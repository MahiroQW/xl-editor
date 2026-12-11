//! Color themes. The app follows the Windows light/dark setting unless the user picks one.

use std::sync::atomic::{AtomicUsize, Ordering};

use eframe::egui::{self, Color32, Stroke};

use crate::syntax::Kind;

pub struct Theme {
    pub name: &'static str,
    /// Name in settings.ini.
    pub key: &'static str,
    pub dark: bool,
    pub bg: Color32,
    /// Tab bar, menus and status bar.
    pub bg_dark: Color32,
    pub fg: Color32,
    pub dim: Color32,
    pub sel: Color32,
    /// Caret, numbers and highlights.
    pub caret: Color32,
    comment: Color32,
    string: Color32,
    keyword: Color32,
    function: Color32,
    key_name: Color32,
    operator: Color32,
}

const fn rgb(c: u32) -> Color32 {
    Color32::from_rgb((c >> 16) as u8, (c >> 8) as u8, c as u8)
}

pub const DARK: usize = 0;
pub const LIGHT: usize = 2;

#[rustfmt::skip]
pub static THEMES: [Theme; 4] = [
    Theme { name: "Dark", key: "dark", dark: true,
        bg: rgb(0x303841), bg_dark: rgb(0x232930), fg: rgb(0xd8dee9), dim: rgb(0x65737e), sel: rgb(0x4f5b66), caret: rgb(0xf9ae58),
        comment: rgb(0x8a96a3), string: rgb(0x99c794), keyword: rgb(0xc695c6), function: rgb(0x6699cc), key_name: rgb(0x5fb4b4), operator: rgb(0xf97b58) },
    Theme { name: "Midnight", key: "midnight", dark: true,
        bg: rgb(0x1b1d23), bg_dark: rgb(0x121317), fg: rgb(0xc9d1d9), dim: rgb(0x5c6370), sel: rgb(0x333a48), caret: rgb(0xf0b86e),
        comment: rgb(0x6f7884), string: rgb(0x9cc87e), keyword: rgb(0xc084e0), function: rgb(0x6cb0f0), key_name: rgb(0x5cbfc0), operator: rgb(0xea766c) },
    Theme { name: "Light", key: "light", dark: false,
        bg: rgb(0xfafafa), bg_dark: rgb(0xe9ebee), fg: rgb(0x2b303b), dim: rgb(0x8a929c), sel: rgb(0xc8d8ee), caret: rgb(0xc85a00),
        comment: rgb(0x7d8790), string: rgb(0x3a8a2e), keyword: rgb(0x9b3daa), function: rgb(0x2263c4), key_name: rgb(0x0f7f86), operator: rgb(0xc83d2a) },
    Theme { name: "Sepia", key: "sepia", dark: false,
        bg: rgb(0xf4ecd8), bg_dark: rgb(0xe6dbc2), fg: rgb(0x433a2e), dim: rgb(0x9a8b73), sel: rgb(0xdccba6), caret: rgb(0xb84f0d),
        comment: rgb(0x93856d), string: rgb(0x5b7f1f), keyword: rgb(0x8f3f71), function: rgb(0x2c5f8f), key_name: rgb(0x1f7a6e), operator: rgb(0xb33c1e) },
];

impl Theme {
    pub fn color(&self, k: Kind) -> Color32 {
        match k {
            Kind::Text => self.fg,
            Kind::Comment => self.comment,
            Kind::String => self.string,
            Kind::Number => self.caret,
            Kind::Keyword => self.keyword,
            Kind::Function => self.function,
            Kind::Key => self.key_name,
            Kind::Operator => self.operator,
        }
    }

    /// Fill behind search matches.
    pub fn hit(&self) -> Color32 {
        self.caret.gamma_multiply(0.25)
    }
}

/// Index into [`THEMES`] of the theme in use; MAX until the first frame applies one.
static CUR: AtomicUsize = AtomicUsize::new(usize::MAX);

/// The theme in use.
pub fn colors() -> &'static Theme {
    THEMES.get(CUR.load(Ordering::Relaxed)).unwrap_or(&THEMES[DARK])
}

/// The user's choice, or Dark/Light to match Windows when there is none.
pub fn pick(choice: Option<usize>, system: Option<egui::Theme>) -> usize {
    choice.filter(|&i| i < THEMES.len()).unwrap_or(if system == Some(egui::Theme::Light) { LIGHT } else { DARK })
}

/// Switches egui's colors to theme `i`; cheap when it is already in use.
pub fn apply(ctx: &egui::Context, i: usize) {
    if CUR.swap(i, Ordering::Relaxed) == i {
        return;
    }
    let th = &THEMES[i];
    // An explicit preference stops egui from swapping in its own visuals when Windows changes theme.
    ctx.set_theme(if th.dark { egui::Theme::Dark } else { egui::Theme::Light });
    let mut v = if th.dark { egui::Visuals::dark() } else { egui::Visuals::light() };
    v.panel_fill = th.bg_dark;
    v.window_fill = th.bg_dark;
    v.extreme_bg_color = th.bg;
    v.text_cursor.stroke = Stroke::new(2.0, th.caret);
    v.selection.bg_fill = th.sel;
    v.selection.stroke = Stroke::new(1.0, th.fg);
    ctx.set_visuals(v);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn follows_windows_unless_a_theme_is_chosen() {
        assert_eq!(pick(None, Some(egui::Theme::Light)), LIGHT);
        assert_eq!(pick(None, Some(egui::Theme::Dark)), DARK);
        assert_eq!(pick(None, None), DARK);
        assert_eq!(pick(Some(3), Some(egui::Theme::Dark)), 3);
        assert_eq!(pick(Some(99), Some(egui::Theme::Light)), LIGHT);
        assert!(THEMES[DARK].dark && !THEMES[LIGHT].dark);
    }
}
