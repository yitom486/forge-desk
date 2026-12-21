use super::*;
impl Desk {
    pub(super) fn append_to_draft(
        &self,
        addition: String,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), &'static str> {
        let end = self.input.read(cx).value().len();
        if end + addition.len() > 1024 * 1024 {
            return Err("追加后草稿会超过 1 MiB。请先缩短草稿。");
        }
        self.input.update(cx, |input, cx| {
            input.set_selected_range(end..end, cx);
            input.insert(addition, w, cx);
            input.focus(w, cx);
        });
        Ok(())
    }

    pub(super) fn composer_blocked(&self) -> bool {
        self.agents.approval.is_some()
            || self.queue.steering
            || self.queue.editing
            || self.cancelling
            || self.workspace.is_none()
            || self.picking
            || self.data.pending
            || self.loading
    }

    pub(super) fn show_turn_status(&self) -> bool {
        let busy = self.job.is_some();
        !self.question.is_empty()
            && self.agents.approval.is_none()
            && (busy || !self.loading)
            && (!busy || !self.transcript_list.is_following_tail())
    }

    pub(super) fn composer(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let compact = self.active_pane().is_some() || window.viewport_size().width < px(1080.);
        let busy = self.job.is_some();
        let blocked = self.composer_blocked();
        let setup = if busy || self.workspace.is_none() || self.data.pending {
            None
        } else {
            self.agents.setup_hint(&self.selected)
        };
        v_flex()
            .w_full()
            .flex_shrink_0()
            .gap_2()
            .py_3()
            .when(self.show_turn_status(), |el| el.child(self.turn_status(cx)))
            .when(!blocked, |el| el.child(self.suggestions(cx)))
            .when_some(self.attachment.as_ref(), |el, m| {
                el.child(self.attachment_row(m, cx))
            })
            .when(!self.data.queued.is_empty(), |el| {
                el.child(self.queue_bar(cx))
            })
            .when(self.agents.approval.is_some(), |el| {
                el.child(self.permission_card(cx))
            })
            .when_some(setup, |el, hint| {
                el.child(
                    div()
                        .text_size(px(13.))
                        .text_color(rgb(palette().accent))
                        .child(hint),
                )
            })
            .when(
                setup.is_none() && !self.native() && self.agents.approval.is_none(),
                |el| {
                    el.child(
                        div()
                            .text_size(px(12.))
                            .text_color(rgb(palette().accent))
                            .child("外部 ACP 程序使用本机权限，授权选项仅控制它主动发起的请求。"),
                    )
                },
            )
            .when_some(self.notice.clone(), |el, msg| {
                el.child(div().text_color(rgb(palette().accent)).child(msg))
            })
            .when(self.data.pending, |el| {
                el.child(
                    div()
                        .text_color(rgb(palette().accent))
                        .child("会话状态未确认，已暂停发送。请先核对文件，再新建对话。"),
                )
            })
            .child(
                v_flex()
                    .id("composer-box")
                    .test_support()
                    .p_3()
                    .gap_2()
                    .rounded_xl()
                    .bg(rgb(palette().surface))
                    .border_1()
                    .border_color(rgb(if self.agent_write {
                        palette().accent
                    } else {
                        palette().border
                    }))
                    .child(
                        Textarea::new(&self.input)
                            .appearance(false)
                            .bordered(false)
                            .aria_label("编程任务")
                            .disabled(blocked),
                    )
                    .child(
                        h_flex()
                            .flex_wrap()
                            .gap_1()
                            .when(
                                !busy && self.data.queued.is_empty() && self.attachment.is_none(),
                                |el| {
                                    el.child(
                                        Button::new("attach")
                                            .small()
                                            .ghost()
                                            .icon(I::Plus)
                                            .tooltip("添加附件 · 图片或音频，最大 4 MiB")
                                            .disabled(blocked)
                                            .on_click(
                                                cx.listener(|s, _, _, cx| s.pick_attachment(cx)),
                                            ),
                                    )
                                },
                            )
                            .when(!self.native() && setup.is_none(), |el| {
                                el.child(
                                    Button::new("acp-settings")
                                        .small()
                                        .ghost()
                                        .icon(I::Cpu)
                                        .label("设置与命令")
                                        .disabled(busy || blocked)
                                        .on_click(cx.listener(|s, _, _, cx| {
                                            s.agents.panel = Some(Panel::Settings);
                                            cx.notify()
                                        })),
                                )
                            })
                            .when(self.native(), |el| {
                                el.when_some(self.models.as_ref(), |el, m| {
                                    if busy || blocked {
                                        el.child(
                                            div()
                                                .max_w(px(180.))
                                                .truncate()
                                                .text_color(rgb(palette().muted))
                                                .child(self.model_selection(cx).map_or_else(
                                                    || "默认模型".into(),
                                                    |m| m.model,
                                                )),
                                        )
                                    } else {
                                        el.child(m.clone())
                                    }
                                })
                            })
                            .child(self.permission_menu(busy || blocked, compact, cx))
                            .when(self.native(), |el| {
                                el.child(
                                    Button::new("plan")
                                        .small()
                                        .ghost()
                                        .disabled(busy || blocked)
                                        .label(if self.agents.plan { "计划" } else { "常规" })
                                        .tooltip("计划模式允许智能体提问，不改变权限")
                                        .on_click(cx.listener(|s, _, _, cx| {
                                            s.agents.plan = !s.agents.plan;
                                            cx.notify()
                                        })),
                                )
                            })
                            .child(div().flex_1())
                            .when(!busy, |el| {
                                el.child(
                                    Button::new("send")
                                        .tooltip(if setup.is_some() {
                                            "选择会话智能体"
                                        } else if self.data.queued.is_empty() {
                                            "Enter 发送 · Shift+Enter 换行"
                                        } else {
                                            "Enter 排队 · Shift+Enter 换行"
                                        })
                                        .small()
                                        .primary()
                                        .disabled(
                                            blocked || (setup.is_some() && self.loading_changes),
                                        )
                                        .icon(if setup.is_some() { I::Cpu } else { I::ArrowUp })
                                        .label(if setup.is_some() {
                                            "选择智能体"
                                        } else if self.data.queued.is_empty() {
                                            "发送"
                                        } else {
                                            "排队"
                                        })
                                        .on_click(cx.listener(|s, _, w, cx| s.send(w, cx))),
                                )
                            })
                            .when(
                                self.profile().is_some_and(|p| p.steer)
                                    && self.job.as_ref().is_some_and(|j| j.steering.is_some()),
                                |el| {
                                    el.child(
                                        Button::new("steer")
                                            .outline()
                                            .small()
                                            .label("追加本轮")
                                            .disabled(blocked || self.report.model.is_empty())
                                            .tooltip("发送到当前 Codex 轮次，等待服务端确认")
                                            .on_click(cx.listener(|s, _, w, cx| s.steer(w, cx))),
                                    )
                                },
                            )
                            .when(busy, |el| {
                                el.child(
                                    Button::new("enqueue")
                                        .small()
                                        .outline()
                                        .label("排队")
                                        .disabled(blocked || self.report.model.is_empty())
                                        .tooltip("Enter 排队 · Shift+Enter 换行")
                                        .on_click(cx.listener(|s, _, w, cx| s.send(w, cx))),
                                )
                            })
                            .when(busy, |el| {
                                el.child(
                                    Button::new("stop")
                                        .danger()
                                        .disabled(self.cancelling)
                                        .icon(I::Square)
                                        .label("停止")
                                        .on_click(cx.listener(|s, _, _, cx| {
                                            s.cancel_turn(cx);
                                        })),
                                )
                            }),
                    ),
            )
    }
}
