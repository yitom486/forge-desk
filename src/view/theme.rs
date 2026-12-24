//! Semantic colors shared by GPUI components, editor syntax, and custom painting,
//! with a unified, zero-snap linear-light transition across every GPUI theme token.
use super::*;
use crate::preferences::Appearance;
use gpui_kit::{Hsla, Rgba, component::ThemeColor};
use std::{
    cell::{Cell, RefCell},
    time::{Duration, Instant},
};

const TRANSITION_DURATION: Duration = Duration::from_millis(180);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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

impl ThemePalette {
    fn lerp(from: Self, to: Self, t: f32) -> Self {
        if t <= 0. {
            return from;
        }
        if t >= 1. {
            return to;
        }
        let mut ansi = [0u32; 16];
        for i in 0..16 {
            ansi[i] = lerp_rgb(from.ansi[i], to.ansi[i], t);
        }
        Self {
            background: lerp_rgb(from.background, to.background, t),
            sidebar: lerp_rgb(from.sidebar, to.sidebar, t),
            surface: lerp_rgb(from.surface, to.surface, t),
            border: lerp_rgb(from.border, to.border, t),
            text: lerp_rgb(from.text, to.text, t),
            muted: lerp_rgb(from.muted, to.muted, t),
            accent: lerp_rgb(from.accent, to.accent, t),
            success: lerp_rgb(from.success, to.success, t),
            danger: lerp_rgb(from.danger, to.danger, t),
            line_number: lerp_rgb(from.line_number, to.line_number, t),
            active_line: lerp_rgb(from.active_line, to.active_line, t),
            keyword: lerp_rgb(from.keyword, to.keyword, t),
            function: lerp_rgb(from.function, to.function, t),
            type_name: lerp_rgb(from.type_name, to.type_name, t),
            string: lerp_rgb(from.string, to.string, t),
            escape: lerp_rgb(from.escape, to.escape, t),
            comment: lerp_rgb(from.comment, to.comment, t),
            operator: lerp_rgb(from.operator, to.operator, t),
            property: lerp_rgb(from.property, to.property, t),
            tag: lerp_rgb(from.tag, to.tag, t),
            ansi,
        }
    }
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

#[derive(Clone, Copy)]
struct ActiveTransition {
    id: u64,
    mode: ThemeMode,
    from: ThemePalette,
    to: ThemePalette,
    from_colors: ThemeColor,
    to_colors: ThemeColor,
    started: Instant,
    syntax_committed: bool,
}

#[derive(Clone, Default)]
enum TransitionState {
    #[default]
    Idle,
    Running(Box<ActiveTransition>),
}

struct TransitionStep {
    mode: ThemeMode,
    palette: ThemePalette,
    colors: ThemeColor,
    commit_syntax: Option<ThemePalette>,
    finished: bool,
}

// GPUI renders all windows on one UI thread. Helpers without an App borrow
// read the same snapshot. Background tasks receive an explicit palette instead.
thread_local! {
    static ACTIVE: Cell<ThemePalette> = const { Cell::new(DARK) };
    // Kept stable across intermediate transition frames so `TextViewStyle` and
    // syntax highlighting rebuild only once at the luminance midpoint instead
    // of re-parsing every visible Markdown turn on each animation tick.
    static MARKDOWN: Cell<ThemePalette> = const { Cell::new(DARK) };
    static TARGET_DARK: Cell<bool> = const { Cell::new(true) };
    static TRANSITION: RefCell<TransitionState> = const { RefCell::new(TransitionState::Idle) };
    static NEXT_ID: Cell<u64> = const { Cell::new(1) };
}

pub(super) fn palette() -> ThemePalette {
    ACTIVE.get()
}

pub(super) fn markdown_palette() -> ThemePalette {
    MARKDOWN.get()
}

pub(super) fn for_mode(dark: bool) -> &'static ThemePalette {
    if dark { &DARK } else { &LIGHT }
}

pub(super) fn dark() -> bool {
    TARGET_DARK.get()
}

fn lerp_linear_channel(a: f32, b: f32, t: f32) -> f32 {
    let la = a.clamp(0., 1.).powf(2.2);
    let lb = b.clamp(0., 1.).powf(2.2);
    (la + (lb - la) * t).clamp(0., 1.).powf(1. / 2.2)
}

/// Interpolates two 24-bit sRGB colors in linear light so dark-to-light transitions
/// avoid muddy mid-tones and harsh luminance jumps.
fn lerp_rgb(a: u32, b: u32, t: f32) -> u32 {
    let channel = |from: u32, to: u32, shift: u32| -> u32 {
        let ca = ((from >> shift) & 0xff) as f32 / 255.;
        let cb = ((to >> shift) & 0xff) as f32 / 255.;
        (lerp_linear_channel(ca, cb, t) * 255.)
            .round()
            .clamp(0., 255.) as u32
    };
    (channel(a, b, 16) << 16) | (channel(a, b, 8) << 8) | channel(a, b, 0)
}

fn lerp_hsla(a: Hsla, b: Hsla, t: f32) -> Hsla {
    if a == b || t <= 0. {
        return a;
    }
    if t >= 1. {
        return b;
    }
    let ra = a.to_rgb();
    let rb = b.to_rgb();
    Hsla::from(Rgba {
        r: lerp_linear_channel(ra.r, rb.r, t),
        g: lerp_linear_channel(ra.g, rb.g, t),
        b: lerp_linear_channel(ra.b, rb.b, t),
        a: (ra.a + (rb.a - ra.a) * t).clamp(0., 1.),
    })
}

fn lerp_theme_color(from: &ThemeColor, to: &ThemeColor, t: f32) -> ThemeColor {
    if t <= 0. {
        return *from;
    }
    if t >= 1. {
        return *to;
    }
    let mut out = *to;
    macro_rules! blend {
        ($($field:ident),+ $(,)?) => {
            $(out.$field = lerp_hsla(from.$field, to.$field, t);)+
        };
    }
    blend!(
        accent,
        accent_foreground,
        accordion,
        background,
        border,
        button,
        button_active,
        button_foreground,
        button_hover,
        button_danger,
        button_danger_active,
        button_danger_foreground,
        button_danger_hover,
        button_info,
        button_info_active,
        button_info_foreground,
        button_info_hover,
        button_primary,
        button_primary_active,
        button_primary_foreground,
        button_primary_hover,
        button_secondary,
        button_secondary_active,
        button_secondary_foreground,
        button_secondary_hover,
        button_success,
        button_success_active,
        button_success_foreground,
        button_success_hover,
        button_warning,
        button_warning_active,
        button_warning_foreground,
        button_warning_hover,
        group_box,
        group_box_foreground,
        caret,
        chart_1,
        chart_2,
        chart_3,
        chart_4,
        chart_5,
        chart_bullish,
        chart_bearish,
        chart_grid,
        danger,
        danger_active,
        danger_foreground,
        danger_hover,
        description_list_label,
        description_list_label_foreground,
        drag_border,
        drop_target,
        foreground,
        info,
        info_active,
        info_foreground,
        info_hover,
        input,
        link,
        link_active,
        link_hover,
        list,
        list_active,
        list_active_border,
        list_even,
        list_head,
        list_hover,
        list_highlight_foreground,
        muted,
        muted_foreground,
        popover,
        popover_foreground,
        primary,
        primary_active,
        primary_foreground,
        primary_hover,
        progress_bar,
        ring,
        scrollbar,
        scrollbar_thumb,
        scrollbar_thumb_hover,
        secondary,
        secondary_active,
        secondary_foreground,
        secondary_hover,
        selection,
        sidebar,
        sidebar_accent,
        sidebar_accent_foreground,
        sidebar_border,
        sidebar_foreground,
        sidebar_primary,
        sidebar_primary_foreground,
        skeleton,
        slider_bar,
        slider_thumb,
        success,
        success_foreground,
        success_hover,
        success_active,
        switch,
        switch_thumb,
        tab,
        tab_active,
        tab_active_foreground,
        tab_bar,
        tab_bar_segmented,
        tab_foreground,
        table,
        table_active,
        table_active_border,
        table_even,
        table_head,
        table_head_foreground,
        table_foot,
        table_foot_foreground,
        table_hover,
        table_row_border,
        title_bar,
        title_bar_border,
        status_bar,
        status_bar_border,
        warning,
        warning_active,
        warning_hover,
        warning_foreground,
        overlay,
        window_border,
        red,
        red_light,
        green,
        green_light,
        blue,
        blue_light,
        yellow,
        yellow_light,
        magenta,
        magenta_light,
        cyan,
        cyan_light,
    );
    out
}

fn ease_out_cubic(t: f32) -> f32 {
    let inv = (1. - t.clamp(0., 1.)).max(0.);
    1. - inv * inv * inv
}

fn step_transition(state: &mut TransitionState, now: Instant) -> Option<TransitionStep> {
    let TransitionState::Running(active) = state else {
        return None;
    };
    let raw = (now.saturating_duration_since(active.started).as_secs_f32()
        / TRANSITION_DURATION.as_secs_f32())
    .clamp(0., 1.);
    let finished = raw >= 1.;
    let eased = ease_out_cubic(raw);
    let mode = active.mode;
    let commit_syntax = if !active.syntax_committed && raw >= 0.5 {
        active.syntax_committed = true;
        Some(active.to)
    } else {
        None
    };
    let palette = if finished {
        active.to
    } else {
        ThemePalette::lerp(active.from, active.to, eased)
    };
    let colors = if finished {
        active.to_colors
    } else {
        lerp_theme_color(&active.from_colors, &active.to_colors, eased)
    };
    if finished {
        *state = TransitionState::Idle;
    }
    Some(TransitionStep {
        mode,
        palette,
        colors,
        commit_syntax,
        finished,
    })
}

fn default_colors(mode: ThemeMode, p: ThemePalette) -> ThemeColor {
    let mut colors = if mode.is_dark() {
        *ThemeColor::dark()
    } else {
        *ThemeColor::light()
    };
    apply_palette_overrides(&mut colors, p);
    colors
}

/// Updates interpolated UI colors in place without calling `Theme::sync_base`,
/// avoiding per-frame `TextViewDefaults` highlighter recreation and Markdown
/// re-parsing during the 180 ms transition.
fn apply_interpolated_frame(colors: ThemeColor, cx: &mut App) {
    let tokens = {
        let theme = Theme::global_mut(cx);
        theme.colors = colors;
        theme.semantic_tokens()
    };
    if cx.has_global::<gpui_kit::base::Theme>() {
        cx.global_mut::<gpui_kit::base::Theme>().tokens = tokens;
    }
}

fn resolve(choice: Appearance, system: WindowAppearance) -> ThemeMode {
    match choice {
        Appearance::Dark => ThemeMode::Dark,
        Appearance::Light => ThemeMode::Light,
        Appearance::System => system.into(),
    }
}

fn apply_palette_overrides(colors: &mut ThemeColor, p: ThemePalette) {
    colors.background = rgb(p.background).into();
    colors.foreground = rgb(p.text).into();
    colors.border = rgb(p.border).into();
    colors.muted_foreground = rgb(p.muted).into();
    colors.link = rgb(p.function).into();
    colors.ring = rgb(p.accent).into();
}

/// Immediately applies the resolved palette with no animation (used on startup,
/// `reduce_motion`, and tests).
pub(crate) fn apply(choice: Appearance, system: WindowAppearance, cx: &mut App) {
    let mode = resolve(choice, system);
    let p = *for_mode(mode.is_dark());
    TRANSITION.with(|slot| *slot.borrow_mut() = TransitionState::Idle);
    ACTIVE.set(p);
    MARKDOWN.set(p);
    TARGET_DARK.set(mode.is_dark());
    Theme::change(mode, None, cx);
    Theme::update(cx, |theme| apply_palette_overrides(&mut theme.colors, p));
    syntax::install_palette(cx);
    cx.refresh_windows();
}

/// Smoothly cross-dissolves every `ThemePalette`, `ThemeColor`, and `gpui-base`
/// semantic token in linear light over 180 ms, while committing syntax
/// highlighting and `TextViewStyle` tokens only once at the luminance midpoint
/// so visible Markdown turns never re-parse on intermediate frames.
pub(crate) fn transition(choice: Appearance, window: &mut Window, cx: &mut App) {
    let mode = resolve(choice, window.appearance());
    let target = *for_mode(mode.is_dark());
    let current = ACTIVE.get();
    if cx.reduce_motion() || current == target {
        apply(choice, window.appearance(), cx);
        return;
    }
    let from_colors = Theme::global(cx).colors;
    let to_colors = default_colors(mode, target);

    let id = NEXT_ID.get().wrapping_add(1).max(1);
    NEXT_ID.set(id);
    TARGET_DARK.set(mode.is_dark());
    TRANSITION.with(|slot| {
        *slot.borrow_mut() = TransitionState::Running(Box::new(ActiveTransition {
            id,
            mode,
            from: current,
            to: target,
            from_colors,
            to_colors,
            started: Instant::now(),
            syntax_committed: false,
        }));
    });
    schedule_transition_frame(id, window);
    cx.refresh_windows();
}

fn schedule_transition_frame(id: u64, window: &Window) {
    window.on_next_frame(move |window, cx| {
        let step = TRANSITION.with(|slot| {
            let mut state = slot.borrow_mut();
            let TransitionState::Running(active) = &*state else {
                return None;
            };
            if active.id != id {
                return None;
            }
            step_transition(&mut state, Instant::now())
        });
        let Some(step) = step else {
            return;
        };
        ACTIVE.set(step.palette);
        if let Some(target_markdown) = step.commit_syntax {
            MARKDOWN.set(target_markdown);
            Theme::change(step.mode, None, cx);
            syntax::install_palette(cx);
        }
        apply_interpolated_frame(step.colors, cx);
        if !step.finished {
            schedule_transition_frame(id, window);
        }
        cx.refresh_windows();
    });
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
                transition(choice, w, cx);
            }
        })
        .detach();
}

#[cfg(test)]
mod tests {
    use super::{
        ActiveTransition, Appearance, DARK, LIGHT, TRANSITION_DURATION, ThemeColor, ThemeMode,
        TransitionState, WindowAppearance, lerp_rgb, resolve, step_transition,
    };
    use std::time::{Duration, Instant};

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

    #[test]
    fn unified_linear_light_transition_interpolates_all_tokens_without_snap() {
        assert_eq!(
            lerp_rgb(DARK.background, LIGHT.background, 0.),
            DARK.background
        );
        assert_eq!(
            lerp_rgb(DARK.background, LIGHT.background, 1.),
            LIGHT.background
        );
        let from_colors = *ThemeColor::dark();
        let to_colors = *ThemeColor::light();
        let start = Instant::now();
        let mut state = TransitionState::Running(Box::new(ActiveTransition {
            id: 1,
            mode: ThemeMode::Light,
            from: DARK,
            to: LIGHT,
            from_colors,
            to_colors,
            started: start,
            syntax_committed: false,
        }));
        let early = step_transition(&mut state, start + Duration::from_millis(45)).unwrap();
        assert!(!early.finished);
        assert!(early.commit_syntax.is_none());
        assert_ne!(early.colors.button, from_colors.button);
        assert_ne!(early.colors.button, to_colors.button);
        assert_ne!(early.palette.background, DARK.background);

        let mid = step_transition(&mut state, start + Duration::from_millis(90)).unwrap();
        assert!(!mid.finished);
        assert_eq!(mid.commit_syntax, Some(LIGHT));
        assert_ne!(mid.colors.primary, early.colors.primary);

        let late = step_transition(&mut state, start + Duration::from_millis(135)).unwrap();
        assert!(!late.finished);
        assert!(late.commit_syntax.is_none());

        let done = step_transition(&mut state, start + TRANSITION_DURATION).unwrap();
        assert!(done.finished);
        assert!(done.commit_syntax.is_none());
        assert_eq!(done.palette.background, LIGHT.background);
        assert_eq!(done.colors.background, to_colors.background);
        assert!(matches!(state, TransitionState::Idle));
    }
}
