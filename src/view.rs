mod agents;
mod dock;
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
mod project;
pub(crate) use project::Project;
mod references;
mod review;
pub(crate) use references::Reference;
mod history;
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
mod composer;
mod turn_bar;
pub(crate) use turn_bar::TurnBar;
mod controls;
mod new_session;
pub(crate) use controls::{Catalog, Models};
mod conversation;
mod media;
mod navigation;
mod session;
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

const INK: u32 = 0x18191d;
const SIDE: u32 = 0x131418;
const CARD: u32 = 0x212329;
const LINE: u32 = 0x33353d;
const FG: u32 = 0xedece9;
const DIM: u32 = 0x9fa1ae;
const PEACH: u32 = 0xffb783;
const GREEN: u32 = 0x75d6b4;

fn icon(name: I, color: u32, sz: f32) -> Icon {
    Icon::new(name).with_size(px(sz)).text_color(rgb(color))
}
fn logo() -> Div {
    h_flex()
        .size(px(30.))
        .justify_center()
        .rounded_lg()
        .bg(rgb(PEACH))
        .child(icon(I::SquareTerminal, SIDE, 20.))
}

impl Render for Desk {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.align_review(window, cx);
        self.update_navigation(window, cx);
        let panel = self.active_pane();
        let narrow = window.viewport_size().width < px(1110.);
        let compact = window.viewport_size().width < px(1080.);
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
        h_flex()
            .size_full()
            .bg(rgb(INK))
            .text_color(rgb(FG))
            .text_size(px(14.))
            .capture_key_down(cx.listener(|s, e: &KeyDownEvent, w, cx| {
                use gpui_kit::component::WindowExt as _;
                if w.has_active_dialog(cx) || s.panel_focused(w, cx) {
                    return;
                }
                let key = &e.keystroke;
                let command = key.modifiers.control || key.modifiers.platform;
                let filtering = s.session_filter.read(cx).focus_handle(cx).is_focused(w);
                if key.key == "n" && command {
                    cx.stop_propagation();
                    w.prevent_default();
                    s.start_session(key.modifiers.shift, w, cx);
                } else if key.key == "escape" && s.rename.is_some() {
                    s.rename = None;
                    cx.stop_propagation();
                    w.prevent_default();
                    cx.notify();
                } else if key.key == "escape" && filtering {
                    s.close_history_search(w, cx);
                    cx.stop_propagation();
                    w.prevent_default();
                } else if key.key == "p" && command && !key.modifiers.shift && s.workspace.is_some()
                {
                    cx.stop_propagation();
                    w.prevent_default();
                    s.open_project(None, cx);
                } else if key.key == "k" && command && s.workspace.is_some() {
                    cx.stop_propagation();
                    w.prevent_default();
                    if w.viewport_size().width < px(1110.) {
                        s.dock.hide();
                    }
                    s.history_mode(true, w, cx);
                } else if key.key == "f" && command && key.modifiers.shift && s.workspace.is_some()
                {
                    cx.stop_propagation();
                    w.prevent_default();
                    s.show_project(None, true, cx);
                } else if key.key == "f" && command && s.can_find() {
                    cx.stop_propagation();
                    w.prevent_default();
                    s.open_find(w, cx);
                } else if key.key == "escape" && s.can_find() && s.find.is_some() {
                    cx.stop_propagation();
                    w.prevent_default();
                    s.close_find(w, cx);
                } else if key.key == "escape" && s.workspace_panel {
                    s.workspace_panel = false;
                    cx.stop_propagation();
                    w.prevent_default();
                    cx.notify();
                }
            }))
            .when(!narrow || panel.is_none(), |row| {
                row.child(self.sidebar(cx))
            })
            .child(
                v_flex()
                    .h_full()
                    .min_w_0()
                    .flex_1()
                    .items_center()
                    .child(
                        h_flex()
                            .w_full()
                            .h(px(52.))
                            .flex_shrink_0()
                            .px_4()
                            .gap_1()
                            .border_b_1()
                            .border_color(rgb(LINE))
                            .child(self.agent_button(
                                self.job.is_some()
                                    || self.picking
                                    || self.loading
                                    || self.queue.editing
                                    || self.queue.steering,
                                cx,
                            ))
                            .child(div().min_w_0().pl_2().truncate().child(title.clone()))
                            .when(
                                self.transcript_visible()
                                    && (!self.data.turns.is_empty() || !self.question.is_empty()),
                                |el| el.child(self.copy_conversation(cx)),
                            )
                            .when(saved && self.transcript_visible(), |el| {
                                el.child(self.session_tools(title, cx))
                            })
                            .child(div().flex_1())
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
                            .when(
                                self.transcript_visible()
                                    && if self.question.is_empty() {
                                        self.data
                                            .turns
                                            .last()
                                            .is_some_and(|t| conversation::long_answer(&t.output))
                                    } else {
                                        self.job.is_some()
                                            && self.transcript_list.is_following_tail()
                                            && conversation::long_answer(&self.partial)
                                    },
                                |el| {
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
                                                let ix = s.data.turns.len().saturating_sub(
                                                    usize::from(s.question.is_empty()),
                                                );
                                                s.show_row(s.reading.rows.first(ix));
                                                cx.notify();
                                            })),
                                    )
                                },
                            )
                            .when(
                                self.transcript_visible() && self.transcript_list.item_count() > 0,
                                |el| {
                                    el.child(
                                        Button::new("latest")
                                            .small()
                                            .w(px(78.))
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
                            }),
                    )
                    .when(self.workspace_panel, |el| {
                        el.child(self.workspace_panel(cx))
                    })
                    .when_some(self.changes.as_ref(), |el, diff| {
                        el.child(self.diff_view(diff, cx))
                    })
                    .when(self.agents.panel.is_some(), |el| {
                        el.child(self.agent_panel(cx))
                    })
                    .when(self.form.is_some(), |el| {
                        el.child(self.form_view(window, cx))
                    })
                    .when(self.transcript_visible(), |el| {
                        el.child(
                            h_flex()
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
                                            .when_some(
                                                cx.global::<Library>().error.clone(),
                                                |el, e| {
                                                    el.child(div().text_color(rgb(PEACH)).child(e))
                                                },
                                            )
                                            .when_some(self.rename.as_ref(), |el, input| {
                                                el.child(self.rename_row(input, cx))
                                            })
                                            .when_some(self.find.as_ref(), |el, find| {
                                                el.child(self.find_bar(find, cx))
                                            })
                                            .map(|el| {
                                                if self.data.turns.is_empty()
                                                    && self.question.is_empty()
                                                {
                                                    el.child(self.welcome(cx))
                                                } else {
                                                    el.child(self.transcript(cx))
                                                }
                                            })
                                            .child(self.composer(window, cx)),
                                    ),
                                )
                                .when_some(panel, |row, pane| {
                                    row.child(self.side_panel(pane, window, cx))
                                }),
                        )
                    }),
            )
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
