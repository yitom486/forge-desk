//! Semantic colors shared by GPUI components, editor syntax, and custom painting.
use super::*;
use crate::preferences::Appearance;
use std::cell::Cell;

pub(super) struct ThemePalette {
    pub background: u32,
    pub sidebar: u32,
    pub surface: u32,
    pub border: u32,
    pub text: u32,
    pub muted: u32,
    pub accent: u32,
    pub success: u32,
    pub danger: u32,
    pub line_number: u32,
    pub active_line: u32,
    pub keyword: u32,
    pub function: u32,
    pub type_name: u32,
    pub string: u32,
    pub escape: u32,
    pub comment: u32,
    pub operator: u32,
    pub property: u32,
    pub tag: u32,
    pub ansi: [u32; 16],
}

static DARK: ThemePalette = ThemePalette {
    background: 0x18191d,
    sidebar: 0x131418,
    surface: 0x212329,
    border: 0x383b44,
    text: 0xedece9,
    muted: 0xa4a8b4,
    accent: 0xffb783,
    success: 0x75d6b4,
    danger: 0xff9890,
    line_number: 0x929baa,
    active_line: 0x24272f,
    keyword: 0xc5a6ff,
    function: 0x85c4ff,
    type_name: 0x74d8cf,
    string: 0x9ad9a0,
    escape: 0xffcd88,
    comment: 0x96a3b9,
    operator: 0xc1cbda,
    property: 0xa6d6ff,
    tag: 0xff94ab,
    ansi: [
        0x101114, 0xe06c75, 0x98c379, 0xe5c07b, 0x61afef, 0xc678dd, 0x56b6c2, 0xabb2bf, 0x737b8c,
        0xff858e, 0xb8e695, 0xffdc94, 0x88c6ff, 0xe29df6, 0x80dde2, 0xffffff,
    ],
};

static LIGHT: ThemePalette = ThemePalette {
    background: 0xfdfdfc,
    sidebar: 0xf5f5f3,
    surface: 0xeceef0,
    border: 0xd2d5d9,
    text: 0x202328,
    muted: 0x575f6b,
    accent: 0x964610,
    success: 0x08694f,
    danger: 0xb52c37,
    line_number: 0x606978,
    active_line: 0xf0f2f6,
    keyword: 0x7942ac,
    function: 0x135ea4,
    type_name: 0x07676b,
    string: 0x266934,
    escape: 0x944006,
    comment: 0x58677d,
    operator: 0x39465c,
    property: 0x295383,
    tag: 0xa12a4d,
    ansi: [
        0x202328, 0xb52c37, 0x217343, 0x805600, 0x185da5, 0x92499f, 0x08656b, 0x78808b, 0x596170,
        0xc33144, 0x167641, 0x955c00, 0x156bc1, 0x8f39b1, 0x037580, 0xffffff,
    ],
};

// GPUI renders all windows on one UI thread. Helpers without an App borrow
// read the same snapshot. Background tasks receive an explicit palette instead.
thread_local! { static ACTIVE: Cell<&'static ThemePalette> = const {Cell::new(&DARK)}; }
pub(super) fn palette() -> &'static ThemePalette {
    ACTIVE.get()
}

pub(super) fn for_mode(dark: bool) -> &'static ThemePalette {
    if dark { &DARK } else { &LIGHT }
}
pub(super) fn dark() -> bool {
    std::ptr::eq(palette(), &DARK)
}

fn resolve(choice: Appearance, system: WindowAppearance) -> ThemeMode {
    match choice {
        Appearance::Dark => ThemeMode::Dark,
        Appearance::Light => ThemeMode::Light,
        Appearance::System => system.into(),
    }
}
pub(crate) fn apply(choice: Appearance, system: WindowAppearance, cx: &mut App) {
    let mode = resolve(choice, system);
    let p = for_mode(mode.is_dark());
    ACTIVE.set(p);
    Theme::change(mode, None, cx);
    Theme::update(cx, |theme| {
        theme.colors.background = rgb(p.background).into();
        theme.colors.foreground = rgb(p.text).into();
        theme.colors.border = rgb(p.border).into();
        theme.colors.muted_foreground = rgb(p.muted).into();
        theme.colors.link = rgb(p.function).into();
        theme.colors.ring = rgb(p.accent).into();
    });
    syntax::install_palette(cx);
    cx.refresh_windows();
}

pub(crate) fn install(cx: &mut App) {
    apply(
        cx.global::<Preferences>().appearance,
        cx.window_appearance(),
        cx,
    );
}

pub(crate) fn watch(window: &Window) {
    window
        .observe_window_appearance(|w, cx| {
            let choice = cx.global::<Preferences>().appearance;
            if choice == Appearance::System
                && resolve(choice, w.appearance()) != Theme::global(cx).mode
            {
                apply(choice, w.appearance(), cx);
            }
        })
        .detach();
}

#[cfg(test)]
mod tests {
    use super::{Appearance, DARK, LIGHT, ThemeMode, WindowAppearance, resolve};
    #[test]
    fn appearance_override_and_system_contrast() {
        assert_eq!(
            resolve(Appearance::System, WindowAppearance::VibrantLight),
            ThemeMode::Light
        );
        assert_eq!(
            resolve(Appearance::System, WindowAppearance::Dark),
            ThemeMode::Dark
        );
        assert_eq!(
            resolve(Appearance::Dark, WindowAppearance::Light),
            ThemeMode::Dark
        );
        assert_eq!(
            resolve(Appearance::Light, WindowAppearance::Dark),
            ThemeMode::Light
        );
        fn luminance(color: u32) -> f64 {
            let channel = |v: u8| {
                let x = v as f64 / 255.;
                if x <= 0.04045 {
                    x / 12.92
                } else {
                    ((x + 0.055) / 1.055).powf(2.4)
                }
            };
            let [_, r, g, b] = color.to_be_bytes();
            0.2126 * channel(r) + 0.7152 * channel(g) + 0.0722 * channel(b)
        }
        for p in [&DARK, &LIGHT] {
            for bg in [p.background, p.sidebar, p.surface] {
                for fg in [p.text, p.muted, p.success, p.danger, p.accent, p.function] {
                    let a = luminance(bg) + 0.05;
                    let b = luminance(fg) + 0.05;
                    assert!(a.max(b) / a.min(b) >= 4.5, "{fg:x} on {bg:x}");
                }
            }
        }
    }
}
