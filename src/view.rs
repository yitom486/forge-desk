mod agents;
mod dock;
mod layout;
mod wheel;
use layout::PanelSize;
mod reader;
pub(crate) use dock::Dock;
mod approval;
pub(crate) use approval::client_auto_approve_action;
mod form;
pub(crate) mod syntax;
pub(crate) use agents::{Agents, Panel};
pub(crate) use form::FormView;
mod queue;
pub(crate) use queue::{CachedMediaItem, Queue, persisted_pinned_hashes};
mod mentions;
pub(crate) use mentions::Mentions;
mod panes;
pub(crate) mod placement;
pub(crate) use panes::Panes;
mod project;
pub(crate) use project::Project;
mod references;
mod review;
pub(crate) use references::Reference;
mod history;
mod switcher;
mod tasks;
mod terminal;
mod transfer;
#[cfg(all(test, feature = "ui-tests"))]
pub(crate) use transfer::CloseAction;
pub(crate) use transfer::Closing;
pub(crate) mod environment;
mod windows;
mod workspace;
pub(crate) use conversation::{AnswerParts, Find, Reading};
pub(crate) use history::History;
pub(crate) use review::Review;
pub(crate) use tasks::{Finished, TaskFilter, Tasks};
mod activity;
pub(crate) use activity::ToolView;
mod cold_pack;
mod composer;
mod receipt;
pub(crate) use receipt::PendingAction;
mod turn_bar;
pub(crate) use turn_bar::TurnBar;
mod controls;
mod new_session;
pub(crate) mod state;
pub(crate) use controls::{Catalog, Models};
pub(crate) use state::ActiveSurface;
mod conversation;
mod media;
mod navigation;
mod session;
mod session_cache;
use super::*;
use gpui::prelude::FluentBuilder as _;
use gpui_kit::component::{
    Disableable, Icon, IconName as I, Sizable,
    button::{Button, ButtonVariants},
    h_flex,
    input::Textarea,
    text::TextView,
    v_flex,
};
pub(crate) use session_cache::{ParkedSession, Positions, SessionCache, SessionKey};

pub(crate) mod theme;
use theme::palette;

fn icon(name: I, color: u32, sz: f32) -> Icon {
    Icon::new(name).with_size(px(sz)).text_color(rgb(color))
}
fn mark(size: f32, color: u32) -> Icon {
    Icon::default()
        .data(include_bytes!("../assets/forge.svg"))
        .with_size(px(size))
        .text_color(rgb(color))
}

fn logo() -> Div {
    h_flex()
        .size(px(30.))
        .justify_center()
        .rounded_lg()
        .bg(rgb(palette().accent))
        .child(mark(30., palette().sidebar))
}

#[cfg(windows)]
const CAPTION_WIDTH: f32 = 46.;

#[cfg(target_os = "linux")]
fn linux_caption_widths(window: &Window, cx: &App) -> (Pixels, Pixels) {
    if !matches!(window.window_decorations(), Decorations::Client { .. }) {
        return (px(0.), px(0.));
    }
    let controls = window.window_controls();
    let layout = cx
        .button_layout()
        .unwrap_or_else(WindowButtonLayout::linux_default);
    let count = |buttons: [Option<WindowButton>; gpui::MAX_BUTTONS_PER_SIDE]| {
        buttons
            .into_iter()
            .flatten()
            .filter(|b| match b {
                WindowButton::Minimize => controls.minimize,
                WindowButton::Maximize => controls.maximize,
                WindowButton::Close => true,
            })
            .count() as f32
    };
    let unit = f32::from(gpui_kit::component::TITLE_BAR_HEIGHT);
    (
        px(count(layout.left) * unit),
        px(count(layout.right) * unit),
    )
}

pub(crate) type CloseHandler = Box<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>;

#[cfg(target_os = "linux")]
pub(crate) fn client_titlebar(
    title: impl Into<SharedString>,
    window: &Window,
    on_close: Option<CloseHandler>,
) -> Option<gpui_kit::component::TitleBar> {
    if !matches!(window.window_decorations(), Decorations::Client { .. }) {
        return None;
    }
    let mut bar = gpui_kit::component::TitleBar::new()
        .h(px(36.))
        .bg(rgb(palette().sidebar))
        .border_color(rgb(palette().border))
        .text_color(rgb(palette().text))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_size(px(13.))
                .text_color(rgb(palette().muted))
                .truncate()
                .child(title.into()),
        );
    if let Some(on_close) = on_close {
        bar = bar.on_close_window(move |ev, w, cx| on_close(ev, w, cx));
    }
    Some(bar)
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn client_titlebar(
    _title: impl Into<SharedString>,
    _window: &Window,
    _on_close: Option<CloseHandler>,
) -> Option<Div> {
    None
}

// gpui-component's bundled caption has a fixed 34 px width per control.
// Preserve native Snap hit zones. GPUI's Windows backend resolves WM_NCHITTEST
// against the last mouse move, so dispatch clicks by their actual coordinates.
#[cfg(windows)]
fn caption_controls(window: &Window, cx: &Context<Desk>) -> impl IntoElement {
    use gpui_kit::component::{ActiveTheme, button::ButtonCustomVariant};
    let controls = window.window_controls();
    let zoom = if window.is_maximized() {
        ("restore", "还原", I::WindowRestore)
    } else {
        ("maximize", "最大化", I::WindowMaximize)
    };
    let button = |area, (id, label, glyph): (&'static str, &'static str, I)| {
        let button = Button::new(id)
            .small()
            .icon(glyph)
            .accessibility_label(label)
            .tab_stop(false)
            .rounded(px(0.))
            .size_full()
            .on_click(cx.listener(move |desk, _, w, cx| {
                // The backend also sees non-client releases. Handle each press once.
                cx.stop_propagation();
                match area {
                    WindowControlArea::Min => w.minimize_window(),
                    WindowControlArea::Max if w.is_maximized() => restore_caption_window(w),
                    WindowControlArea::Max => w.zoom_window(),
                    WindowControlArea::Close if desk.request_close(w, cx) => w.remove_window(),
                    _ => {}
                }
            }));
        let button = if id == "close" {
            button.custom(
                ButtonCustomVariant::new(cx)
                    .hover(cx.theme().danger)
                    .active(cx.theme().danger_active)
                    .hover_foreground(cx.theme().danger_foreground),
            )
        } else {
            button.ghost()
        };
        div()
            .w(px(CAPTION_WIDTH))
            .h_full()
            .flex_shrink_0()
            .occlude()
            .window_control_area(area)
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(button)
    };
    h_flex()
        .h_full()
        .flex_shrink_0()
        .when(controls.minimize, |el| {
            el.child(button(
                WindowControlArea::Min,
                ("minimize", "最小化", I::WindowMinimize),
            ))
        })
        .when(controls.maximize, |el| {
            el.child(button(WindowControlArea::Max, zoom))
        })
        .child(button(
            WindowControlArea::Close,
            ("close", "关闭", I::WindowClose),
        ))
}

// GPUI 0.3 zoom_window only maximizes on Windows. Obtain a safe handle
// from the UI thread and match this window even when another desk is active.
#[cfg(windows)]
fn restore_caption_window(window: &Window) {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use winsafe::{EnumThreadWindows, GetCurrentThreadId, co::SW};
    let Ok(RawWindowHandle::Win32(handle)) =
        HasWindowHandle::window_handle(window).map(|h| h.as_raw())
    else {
        return;
    };
    let _ = EnumThreadWindows(GetCurrentThreadId(), |hwnd| {
        if hwnd.ptr() as isize == handle.hwnd.get() {
            let _ = hwnd.ShowWindowAsync(SW::RESTORE);
            return false;
        }
        true
    });
}

impl Render for Desk {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.align_review(window, cx);
        self.update_navigation(window, cx);
        let panel = self.active_pane();
        let reserved = if panel.is_some() { px(270.) } else { px(0.) };
        let left = if self.sessions_visible(window) {
            PanelSize::Sessions.extent(window, cx, 242., reserved)
        } else {
            px(0.)
        };
        let right =
            PanelSize::Tools.extent(window, cx, Self::side_panel_width(window).into(), left);
        h_flex()
            .relative()
            .size_full()
            .child(wheel::listener(window, cx))
            .on_drop::<transfer::SessionDrag>(
                cx.listener(|_, drag: &transfer::SessionDrag, _, cx| drag.receive(cx.entity(), cx)),
            )
            .on_mouse_up_out(MouseButton::Left, transfer::release_outside)
            .drag_over::<transfer::SessionDrag>(|style, _, _, _| {
                style.border_1().border_color(rgb(palette().accent))
            })
            .bg(rgb(palette().background))
            .text_color(rgb(palette().text))
            .text_size(px(14.))
            .capture_key_down(cx.listener(|s, e: &KeyDownEvent, w, cx| {
                use gpui_kit::component::WindowExt as _;
                if w.has_active_dialog(cx) || e.keystroke.modifiers.alt {
                    return;
                }
                let key = &e.keystroke;
                let command = key.modifiers.control || key.modifiers.platform;
                let shell = s.terminal_focused(w, cx);
                let panel_shortcut = matches!(key.key.as_str(), "`" | "backtick")
                    || (key.key == "b" && (key.modifiers.shift || !shell))
                    || (key.key == "l" && !key.modifiers.shift && !shell);
                if s.panel_focused(w, cx) && !(command && panel_shortcut) {
                    return;
                }
                let ctx = state::KeyContext {
                    has_workspace: s.workspace.is_some(),
                    can_find: s.can_find(),
                    rename_open: s.rename.is_some(),
                    history_filtering: s.session_filter.read(cx).focus_handle(cx).is_focused(w),
                    find_open: s.find.is_some(),
                    surface: s.active_surface(),
                };
                let Some(action) =
                    state::resolve_shortcut(&key.key, command, key.modifiers.shift, ctx)
                else {
                    return;
                };
                cx.stop_propagation();
                w.prevent_default();
                match action {
                    state::ShortcutAction::ToggleSidebar => s.toggle_sidebar(w, cx),
                    state::ShortcutAction::TogglePane => {
                        s.toggle_pane(s.dock.last.unwrap_or(dock::Pane::Files), w, cx)
                    }
                    state::ShortcutAction::Terminal => s.toggle_terminal(w, cx),
                    state::ShortcutAction::NewTerminal => s.new_terminal(w, cx),
                    state::ShortcutAction::FocusDraft => s.input.update(cx, |i, cx| i.focus(w, cx)),
                    state::ShortcutAction::NewSession { separate_window } => {
                        s.start_session(separate_window, w, cx);
                    }
                    state::ShortcutAction::OpenProject => s.open_project(None, cx),
                    state::ShortcutAction::Switcher => s.open_switcher(w, cx),
                    state::ShortcutAction::HistoryFullSearch => {
                        if w.viewport_size().width < px(1110.) {
                            s.dock.hide();
                        }
                        s.dock.sidebar_hidden = false;
                        s.history_mode(true, w, cx);
                    }
                    state::ShortcutAction::ProjectTextSearch => s.show_project(None, true, cx),
                    state::ShortcutAction::OpenFind => s.open_find(w, cx),
                    state::ShortcutAction::Dismiss(layer) => s.dismiss_escape_layer(layer, w, cx),
                }
            }))
            .when(left > px(0.), |row| {
                row.child(
                    div()
                        .relative()
                        .w(left)
                        .flex_shrink_0()
                        .h_full()
                        .child(
                            self.views
                                .sidebar
                                .clone()
                                .cached(StyleRefinement::default().size_full()),
                        )
                        .child(PanelSize::Sessions.handle(left, reserved, &self.db, cx)),
                )
            })
            .child(
                v_flex()
                    .h_full()
                    .min_w_0()
                    .flex_1()
                    .items_center()
                    .child(
                        self.views.header.clone().cached(
                            StyleRefinement::default()
                                .w_full()
                                .h(px(52.))
                                .flex_shrink_0(),
                        ),
                    )
                    .child(match self.active_surface() {
                        ActiveSurface::Form => self.form_view(window, cx).into_any_element(),
                        ActiveSurface::Review => self
                            .diff_view(self.changes.as_ref().unwrap(), window, left, cx)
                            .into_any_element(),
                        ActiveSurface::Agents(_) => self.agent_panel(cx).into_any_element(),
                        ActiveSurface::Workspace => self.workspace_panel(cx).into_any_element(),
                        ActiveSurface::Transcript => h_flex()
                            .w_full()
                            .flex_1()
                            .min_h_0()
                            .child(
                                v_flex().flex_1().min_w_0().h_full().items_center().child(
                                    v_flex()
                                        .id("chat-pane")
                                        .test_support()
                                        .w_full()
                                        .max_w(px(880.))
                                        .h_full()
                                        .min_h_0()
                                        .when(panel.is_some(), |col| col.px_3())
                                        .when(panel.is_none(), |col| col.px_6())
                                        .when_some(cx.global::<Library>().error.clone(), |el, e| {
                                            el.child(
                                                div().text_color(rgb(palette().accent)).child(e),
                                            )
                                        })
                                        .when_some(self.rename.as_ref(), |el, input| {
                                            el.child(self.rename_row(input, cx))
                                        })
                                        .when_some(self.find.as_ref(), |el, find| {
                                            el.child(self.find_bar(find, cx))
                                        })
                                        .child(self.views.timeline.clone().cached(
                                            StyleRefinement::default().w_full().min_h_0().flex_1(),
                                        ))
                                        .child(self.views.composer.clone()),
                                ),
                            )
                            .when_some(panel, |row, _| {
                                row.child(
                                    div()
                                        .relative()
                                        .w(right)
                                        .flex_shrink_0()
                                        .h_full()
                                        .child(
                                            self.views
                                                .side_panel
                                                .clone()
                                                .cached(StyleRefinement::default().size_full()),
                                        )
                                        .child(PanelSize::Tools.handle(right, left, &self.db, cx)),
                                )
                            })
                            .into_any_element(),
                    })
                    .when_some(
                        self.dock
                            .bottom
                            .as_ref()
                            .filter(|_| self.transcript_visible()),
                        |col, term| {
                            let height = PanelSize::Terminal.extent(
                                window,
                                cx,
                                (f32::from(window.viewport_size().height) * 0.32).clamp(190., 320.),
                                px(0.),
                            );
                            col.child(
                                div()
                                    .id("terminal-dock")
                                    .test_support()
                                    .relative()
                                    .w_full()
                                    .h(height)
                                    .flex_shrink_0()
                                    .min_h_0()
                                    .overflow_hidden()
                                    .border_t_1()
                                    .border_color(rgb(palette().border))
                                    .child(self.terminal_stack(term, cx))
                                    .child(PanelSize::Terminal.handle(
                                        height,
                                        px(0.),
                                        &self.db,
                                        cx,
                                    )),
                            )
                        },
                    ),
            )
    }
}

impl Desk {
    pub(super) fn show_last_turn_start(&self) -> bool {
        self.transcript_visible()
            && if self.question.is_empty() {
                self.data
                    .turns
                    .last()
                    .is_some_and(|t| conversation::long_answer(&t.output))
            } else {
                (self.job.is_some() || self.reading.finish_after_drain.is_some())
                    && self.follows_reply()
                    && conversation::long_answer(self.displayed_partial())
            }
    }

    pub(super) fn header_bar(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let visible = self.sessions_visible(window);
        let title = self
            .data
            .sessions
            .iter()
            .find(|(id, _)| id == &self.selected)
            .map(|(_, t)| t.clone());
        let saved = title.is_some() || self.session_note(cx).is_some_and(|n| n.created);
        let title = self
            .session_note(cx)
            .filter(|n| !n.title.is_empty())
            .map(|n| n.title.clone())
            .or(title)
            .or_else(|| {
                self.question
                    .trim()
                    .lines()
                    .next()
                    .map(|s| s.chars().take(60).collect())
            })
            .unwrap_or_else(|| "新会话".into());
        // Balance both sides of the title, including client-side window controls
        // on Windows and CSD Linux compositors (e.g. GNOME Wayland).
        let side = px(222.);
        #[cfg(windows)]
        let (left_caption, right_caption) = {
            let controls = window.window_controls();
            (
                px(0.),
                px(CAPTION_WIDTH * (1 + controls.minimize as u8 + controls.maximize as u8) as f32),
            )
        };
        #[cfg(target_os = "linux")]
        let (left_caption, right_caption) = linux_caption_widths(window, cx);
        #[cfg(not(any(windows, target_os = "linux")))]
        let (left_caption, right_caption) = (px(0.), px(0.));
        #[cfg(target_os = "linux")]
        let linux_csd = matches!(window.window_decorations(), Decorations::Client { .. });
        let bar = h_flex()
            .size_full()
            .min_w_0()
            .child(
                h_flex()
                    .w((side - left_caption).max(px(120.)))
                    .flex_shrink_0()
                    .pl_2()
                    .gap_1()
                    .child(
                        Button::new("toggle-sidebar")
                            .small()
                            .ghost()
                            .icon(if visible {
                                I::PanelLeftClose
                            } else {
                                I::PanelLeftOpen
                            })
                            .tooltip(if visible {
                                "收起会话栏 (Ctrl+B)"
                            } else {
                                "展开会话栏 (Ctrl+B)"
                            })
                            .on_click(cx.listener(|s, _, w, cx| s.toggle_sidebar(w, cx))),
                    )
                    .child(self.agent_button(
                        self.job.is_some()
                            || self.picking
                            || self.loading
                            || self.queue.editing
                            || self.queue.steering,
                        cx,
                    )),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .id("session-title")
                    .test_support()
                    .text_center()
                    .truncate()
                    .when(cfg!(windows), |el| {
                        el.window_control_area(WindowControlArea::Drag)
                    })
                    .child(title.clone()),
            )
            .child(
                h_flex()
                    .w((side - right_caption).max(px(44.)))
                    .flex_shrink_0()
                    .justify_end()
                    .pr_2()
                    .child(div().flex_1().h_full().when(cfg!(windows), |el| {
                        el.window_control_area(WindowControlArea::Drag)
                    }))
                    .when(self.workspace.is_some(), |el| {
                        el.child(self.session_tools(title, saved, cx))
                    }),
            );
        let frame = div()
            .size_full()
            .border_b_1()
            .border_color(rgb(palette().border));
        #[cfg(windows)]
        return frame.child(
            gpui_kit::component::TitleBar::new()
                .window_controls(false)
                .h(px(51.))
                .pl_0()
                .bg(rgb(palette().background))
                .border_b_0()
                .text_color(rgb(palette().text))
                // Keep the session title's intrinsic width out of the caption's
                // flex measurement so the OS controls always reserve their space.
                .child(
                    div()
                        .relative()
                        .h_full()
                        .min_w_0()
                        .flex_1()
                        // Windows maps TitleBar's drag hitbox to HTCAPTION. Block it
                        // across the controls and leave the title, gap and edges draggable.
                        .child(bar.absolute().top(px(9.)).left_0().h(px(33.)).occlude()),
                )
                .child(caption_controls(window, cx)),
        );
        #[cfg(target_os = "linux")]
        if linux_csd {
            let close_owner = cx.weak_entity();
            return frame.child(
                gpui_kit::component::TitleBar::new()
                    .h(px(51.))
                    .pl_0()
                    .bg(rgb(palette().background))
                    .border_b_0()
                    .text_color(rgb(palette().text))
                    .on_close_window(move |_, w, cx| {
                        let allowed = close_owner
                            .update(cx, |desk, cx| desk.request_close(w, cx))
                            .unwrap_or(true);
                        if allowed {
                            w.remove_window();
                        }
                    })
                    // Keep the session title's intrinsic width out of the caption's
                    // flex measurement so the window controls always reserve their space.
                    .child(
                        div()
                            .relative()
                            .h_full()
                            .min_w_0()
                            .flex_1()
                            .on_mouse_down(MouseButton::Right, move |ev, w, _| {
                                w.show_window_menu(ev.position);
                            })
                            .child(bar.absolute().inset_0()),
                    ),
            );
        }
        #[cfg(not(windows))]
        frame.child(bar)
    }

    pub(crate) fn active_surface(&self) -> ActiveSurface {
        ActiveSurface::resolve(
            self.form.is_some(),
            self.changes.is_some(),
            self.agents.panel,
            self.workspace_panel,
        )
    }

    fn dismiss_escape_layer(
        &mut self,
        layer: state::EscapeLayer,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match layer {
            state::EscapeLayer::Rename => {
                self.rename = None;
                self.input.update(cx, |i, cx| i.focus(w, cx));
                cx.notify();
            }
            state::EscapeLayer::HistoryFilter => self.close_history_search(w, cx),
            state::EscapeLayer::Find => self.close_find(w, cx),
            state::EscapeLayer::WorkspacePanel => {
                self.workspace_panel = false;
                self.input.update(cx, |i, cx| i.focus(w, cx));
                cx.notify();
            }
            state::EscapeLayer::AgentsPanel => {
                self.agents.panel = None;
                self.input.update(cx, |i, cx| i.focus(w, cx));
                cx.notify();
            }
            state::EscapeLayer::ReviewPanel => {
                self.close_review(cx);
                self.input.update(cx, |i, cx| i.focus(w, cx));
                cx.notify();
            }
        }
    }
}

// GPUI Kit wraps each view in a Root. Resolve only live windows at click time.
// No task entry retains a Desk, the active job, or a reply channel.
pub(crate) fn windows<T: 'static>(cx: &App) -> impl Iterator<Item = (AnyWindowHandle, Entity<T>)> {
    windows_except(cx, None)
}

pub(crate) fn windows_except<T: 'static>(
    cx: &App,
    exclude: Option<AnyWindowHandle>,
) -> impl Iterator<Item = (AnyWindowHandle, Entity<T>)> {
    cx.windows().into_iter().filter_map(move |handle| {
        if Some(handle) == exclude {
            return None;
        }
        let view = handle
            .read::<gpui_kit::base::Root, _, _>(cx, |root, cx| root.read(cx).view().clone())
            .ok()?;
        Some((handle, view.downcast::<T>().ok()?))
    })
}
