mod agents;
mod dock;
mod layout;
use layout::PanelSize;
mod reader;
pub(crate) use dock::Dock;
mod approval;
mod form;
pub(crate) mod syntax;
pub(crate) use agents::{Agents, Panel};
pub(crate) use form::FormView;
mod queue;
pub(crate) use queue::Queue;
mod mentions;
pub(crate) use mentions::Mentions;
mod panes;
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
            .size_full()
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
                                    .child(term.clone())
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
        let left = if visible {
            PanelSize::Sessions.extent(window, cx, 242., px(0.))
        } else {
            px(0.)
        };
        let compact = window.viewport_size().width - left < px(868.);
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
        let bar = h_flex()
            .size_full()
            .min_w_0()
            .pl_2()
            .pr_1()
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
            ))
            .child(
                div()
                    .min_w_0()
                    .pl_2()
                    .truncate()
                    .when(cfg!(windows), |el| {
                        el.window_control_area(WindowControlArea::Drag)
                    })
                    .child(title.clone()),
            )
            .when(
                self.transcript_visible()
                    && (!self.data.turns.is_empty() || !self.question.is_empty()),
                |el| el.child(self.copy_conversation(cx)),
            )
            .when(saved && self.transcript_visible(), |el| {
                el.child(self.session_tools(title, cx))
            })
            .child(div().flex_1().h_full().when(cfg!(windows), |el| {
                el.window_control_area(WindowControlArea::Drag)
            }))
            .when(self.can_find(), |el| {
                el.child(
                    Button::new("find-turns")
                        .small()
                        .ghost()
                        .icon(I::Search)
                        .tooltip("查找已完成的对话轮次 (Ctrl/⌘+F)")
                        .on_click(cx.listener(|s, _, w, cx| s.open_find(w, cx))),
                )
            })
            .when(self.show_last_turn_start(), |el| {
                el.child(
                    Button::new("last-turn-start")
                        .small()
                        .ghost()
                        .label("本轮开头")
                        .tooltip("回到最后一轮的提问和回复开头")
                        .on_click(cx.listener(|s, _, w, cx| {
                            if s.find.is_some() {
                                s.close_find(w, cx);
                            }
                            let ix = s
                                .data
                                .turns
                                .len()
                                .saturating_sub(usize::from(s.question.is_empty()));
                            s.show_row(s.reading.rows.first(ix));
                            s.notify_timeline(cx);
                        })),
                )
            })
            .when(
                self.transcript_visible() && self.transcript_list.item_count() > 0,
                |el| {
                    el.child(
                        Button::new("latest")
                            .small()
                            .when(!compact, |b| b.w(px(78.)))
                            .map(|b| {
                                if self.new_content_below(window, cx) {
                                    b.outline().icon(I::ArrowDown).label("新内容")
                                } else {
                                    b.ghost().label("最新")
                                }
                            })
                            .tooltip("回到最新消息并跟随输出")
                            .on_click(cx.listener(|s, _, w, cx| {
                                s.latest(w, cx);
                            })),
                    )
                },
            )
            .when(self.workspace.is_some(), |el| {
                el.child(self.tool_buttons(compact, cx))
            })
            .when(cfg!(windows), |el| {
                el.child(
                    div()
                        .mx_1()
                        .h(px(18.))
                        .w(px(1.))
                        .flex_shrink_0()
                        .bg(rgb(palette().border)),
                )
            });
        let frame = div()
            .size_full()
            .border_b_1()
            .border_color(rgb(palette().border));
        #[cfg(windows)]
        return frame.child(
            gpui_kit::component::TitleBar::new()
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
                ),
        );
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
    cx.windows().into_iter().filter_map(move |handle| {
        let view = handle
            .read::<gpui_kit::base::Root, _, _>(cx, |root, cx| root.read(cx).view().clone())
            .ok()?;
        Some((handle, view.downcast::<T>().ok()?))
    })
}
