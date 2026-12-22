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
        let busy = self.job.is_some() || self.data.background.is_some();
        !self.question.is_empty()
            && self.agents.approval.is_none()
            && (busy || !self.loading)
            && (!busy || !self.follows_reply())
    }

    pub(super) fn composer(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let composer_bounds = self.reading.composer_bounds.clone();
        let left = if self.sessions_visible(window) {
            PanelSize::Sessions.extent(window, cx, 242., px(0.))
        } else {
            px(0.)
        };
        let compact =
            self.active_pane().is_some() || window.viewport_size().width - left < px(838.);
        let busy = self.job.is_some();
        let blocked = self.composer_blocked();
        let owner = cx.weak_entity();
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
            .when_some(self.notice.clone(), |el, msg| {
                el.child(div().text_color(rgb(palette().accent)).child(msg))
            })
            .when(self.data.background.is_some(),|el|{
                el.child(h_flex().w_full().gap_2()
                    .child(div().flex_1().min_w_0().text_color(rgb(palette().accent))
                        .child("后台执行中"))
                    .child(Button::new("stop-background").small().outline().label("停止后台任务")
                        .on_click(cx.listener(|s,_,_,cx|s.stop_background(cx)))))
            })
            .when(self.data.pending && self.data.background.is_none(), |el| {
                el.child(
                    h_flex().w_full().gap_2()
                        .child(div().flex_1().min_w_0().text_color(rgb(palette().accent))
                        .child("上次执行结果未确认，已暂停发送。请核对记录和文件变更。"))
                        .child(Button::new("refresh-receipt").small().outline().icon(I::RefreshCw)
                            .label("刷新回执").tooltip("重新读取本地会话状态，不向智能体发送请求")
                            .disabled(self.loading || busy)
                            .on_click(cx.listener(|s,_,_,cx|{
                                if s.data.pending && !s.loading && s.job.is_none(){
                                    s.queue.paused=true;
                                    s.reload(false,cx);
                                    cx.notify();
                                }
                            }))),
                )
            })
            .child(
                v_flex()
                    .id("composer-box")
                    .relative()
                    .child(canvas(move |bounds, _, _| composer_bounds.set(Some(bounds)), |_, _, _, _| {}).absolute().inset_0().size_full())
                    .on_drop::<ExternalPaths>(cx.listener(|s,files:&ExternalPaths,w,cx|s.import(media::Import::Paths(files.paths().to_vec()),w,cx)))
                    .drag_over::<ExternalPaths>(|style,_,_,_|style.border_color(rgb(palette().accent)).border_2())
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
                            .on_paste(move |item,w,cx|{
                                let source=item.entries().iter().find_map(|item|match item {
                                    ClipboardEntry::ExternalPaths(paths)=>Some(media::Import::Paths(paths.paths().to_vec())),
                                    ClipboardEntry::Image(image)=>Some(media::Import::Picture(image.bytes.clone())),
                                    _=>None,
                                });
                                let Some(source)=source else{return false};
                                let _=owner.update(cx,|s,cx|s.import(source,w,cx));
                                true
                            })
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
                                !busy && self.data.queued.is_empty(),
                                |el| {
                                    el.child(
                                        Button::new("attach")
                                            .small()
                                            .ghost()
                                            .icon(I::Plus)
                                            .tooltip("粘贴或拖入图片、音频及工作区路径 · 最多 8 个媒体，共 4 MiB")
                                            .disabled(blocked)
                                            .on_click(
                                                cx.listener(|s, _, w, cx| s.import(media::Import::Picker,w,cx)),
                                            ),
                                    )
                                },
                            )
                            .when(!self.native() && setup.is_none(), |el| {
                                el.children(self.acp_menus(busy || blocked, compact, cx)).child(
                                    Button::new("acp-settings")
                                        .small()
                                        .ghost()
                                        .icon(I::Cpu)
                                        .when(self.agents.controls.groups.is_empty(), |b| b.label("设置与命令"))
                                        .tooltip("设置与命令")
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
                            .child(self.permission_menu(busy || blocked || self.agents.draft_options.loading(), compact, cx))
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
                            .when(!busy && self.data.queued.is_empty() && self.attachment.is_none() && setup.is_none() && !self.data.pending,|el|{
                                el.child(Button::new("send-background").small().ghost()
                                    .when(compact, |b|b.icon(I::Play)).when(!compact,|b|b.label("后台发送"))
                                    .tooltip("后台发送 · 关闭后仍继续，可重开会话查看输出、审批或回答问题。")
                                    .disabled(blocked || self.agents.draft_options.loading() || self.reading.finish_after_drain.is_some())
                                    .on_click(cx.listener(|s,_,w,cx|s.send_background(w,cx))))
                            })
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
                                            blocked || self.agents.draft_options.loading() || (setup.is_some() && self.loading_changes),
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
