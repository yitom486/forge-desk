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
            || self.fetching
    }

    pub(super) fn composer(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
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
            .py_5()
            .when(!self.question.is_empty() && self.agents.approval.is_none()
                && (busy || !self.loading), |el| el.child(self.turn_status(window, cx)))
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
                el.child(div().text_size(px(13.)).text_color(rgb(PEACH)).child(hint))
            })
            .when(setup.is_none() && !self.native() && self.agents.approval.is_none(), |el| {
                el.child(
                    div()
                        .text_size(px(12.))
                        .text_color(rgb(PEACH))
                        .child("外部 ACP 程序使用本机权限，授权选项仅控制它主动发起的请求。"),
                )
            })
            .when_some(self.notice.clone(), |el, msg| {
                el.child(div().text_color(rgb(PEACH)).child(msg))
            })
            .when(self.data.pending, |el| {
                el.child(
                    div()
                        .text_color(rgb(PEACH))
                        .child("会话状态未确认，已暂停发送。请先核对文件，再新建对话。"),
                )
            })
            .child(
                v_flex()
                    .p_3()
                    .gap_2()
                    .rounded_xl()
                    .bg(rgb(CARD))
                    .border_1()
                    .border_color(rgb(if self.write { PEACH } else { LINE }))
                    .child(
                        Textarea::new(&self.input)
                            .appearance(false)
                            .bordered(false)
                            .h(px(84.))
                            .aria_label("编程任务")
                            .disabled(blocked),
                    )
                    .child(
                        h_flex()
                            .flex_wrap()
                            .gap_2()
                            .when(!busy && self.data.queued.is_empty() && self.attachment.is_none(), |el| {
                                el.child(Button::new("attach")
                                    .small()
                                    .ghost()
                                    .label("附件")
                                    .tooltip("发送一张图片或一段音频，最大 4 MiB")
                                    .disabled(blocked)
                                    .on_click(cx.listener(|s, _, _, cx| s.pick_attachment(cx))))
                            })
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
                                .child(
                                    Button::new("acp-policy")
                                        .small()
                                        .ghost()
                                        .disabled(busy || blocked)
                                        .label(if self.agents.auto {
                                            "自动允许单次请求"
                                        } else {
                                            "逐次询问"
                                        })
                                        .tooltip(
                                            "自动模式仅允许明确的普通单次授权，特殊请求仍需核对",
                                        )
                                        .on_click(cx.listener(|s, _, _, cx| {
                                            s.agents.auto = !s.agents.auto;
                                            cx.notify()
                                        })),
                                )
                            })
                            .when(!self.native(), |el| {
                                el.child(
                                    Button::new("editor-write")
                                        .small()
                                        .ghost()
                                        .disabled(busy || blocked)
                                        .label(if self.write {
                                            "文件与 Git 可写"
                                        } else {
                                            "文件与 Git 只读"
                                        })
                                        .on_click(cx.listener(|s, _, _, cx| {
                                            s.write = !s.write;
                                            cx.notify()
                                        })),
                                )
                            })
                            .when(self.native(), |el| {
                                el.child(self.model_trigger(busy || blocked || setup.is_some(), cx))
                                .child(
                                    Button::new("plan")
                                        .small()
                                        .ghost()
                                        .disabled(busy || blocked)
                                        .label(if self.agents.plan { "计划模式" } else { "常规模式" })
                                        .tooltip("切换 Codex 实验性计划模式，允许模型提问。文件权限单独控制。")
                                        .on_click(cx.listener(|s, _, _, cx| {
                                            s.agents.plan = !s.agents.plan;
                                            cx.notify()
                                        })),
                                )
                                .child(
                                    Button::new("permission")
                                        .small()
                                        .ghost()
                                        .disabled(busy || blocked)
                                        .icon(if self.write { I::FileText } else { I::Eye })
                                        .label(if self.write {
                                            "工作区可写"
                                        } else {
                                            "只读"
                                        })
                                        .tooltip(if self.write {
                                            "切回只读模式"
                                        } else {
                                            "允许 Codex 修改工作区文件并执行命令，同时启用编辑器和 Git 写操作"
                                        })
                                        .on_click(cx.listener(|s, _, _, cx| {
                                            s.write = !s.write;
                                            cx.notify();
                                        })),
                                )
                            })
                            .child(div().flex_1())
                            .when(!busy, |el| {
                                el.child(div().text_size(px(12.)).text_color(rgb(DIM)).child(
                                    if cfg!(target_os = "macos") {
                                        "⌘ Enter"
                                    } else {
                                        "Ctrl + Enter"
                                    },
                                ))
                                .child(
                                    Button::new("send")
                                        .disabled(blocked || (setup.is_some() && self.loading_changes))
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
                            .when(self.profile().is_some_and(|p|p.steer) && self.job.as_ref().is_some_and(|j| j.steering.is_some()), |el| {
                                el.child(
                                    Button::new("steer")
                                        .outline()
                                        .small()
                                        .label("追加本轮")
                                        .disabled(blocked || self.report.model.is_empty())
                                        .tooltip("发送到当前 Codex 轮次，等待服务端确认")
                                        .on_click(cx.listener(|s, _, w, cx| s.steer(w, cx))),
                                )
                            })
                            .when(busy, |el| {
                                el.child(
                                    Button::new("enqueue")
                                        .small()
                                        .outline()
                                        .label("排队")
                                        .disabled(blocked || self.report.model.is_empty())
                                        .tooltip("保存为下一轮 · Ctrl / ⌘ + Enter")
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
