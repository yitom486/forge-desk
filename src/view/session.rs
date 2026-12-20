use super::*;
use gpui_kit::component::input::Input;

impl Desk {
    pub(super) fn session_note<'a>(&self, cx: &'a App) -> Option<&'a library::Label> {
        cx.global::<Library>()
            .labels(&self.workspace.as_ref()?.root)?
            .get(&self.selected)
    }
    fn update_note(&self, cx: &mut Context<Self>, edit: impl FnOnce(&mut library::Label)) {
        let Some(ws) = &self.workspace else { return };
        cx.update_global::<Library, _>(|lib, _| {
            lib.edit(&ws.root, &self.selected, edit);
            lib.save(&self.db);
        });
    }
    pub(super) fn session_tools(&self, title: String, cx: &mut Context<Self>) -> impl IntoElement {
        let pinned = self.session_note(cx).is_some_and(|n| n.pinned);
        let archived = self.session_note(cx).is_some_and(|n| n.archived);
        let blocked = self.job.is_some()
            || self.loading
            || self.data.pending
            || !self.data.queued.is_empty()
            || self.workspace.as_ref().is_some_and(|ws| {
                cx.global::<Tasks>()
                    .active(&ws.root, &self.selected)
                    .is_some()
            });
        h_flex()
            .gap_1()
            .child(
                Button::new("pin")
                    .small()
                    .ghost()
                    .label(if pinned { "取消置顶" } else { "置顶" })
                    .on_click(
                        cx.listener(|s, _, _, cx| s.update_note(cx, |n| n.pinned = !n.pinned)),
                    ),
            )
            .child(
                Button::new("archive-session")
                    .small()
                    .ghost()
                    .label(if archived { "移出归档" } else { "归档" })
                    .disabled(!archived && blocked)
                    .tooltip(if !archived && blocked {
                        "有任务待处理，请先确认执行状态和队列"
                    } else {
                        "仅调整本机列表，保留历史、草稿与原生会话"
                    })
                    .on_click(cx.listener(move |s, _, _, cx| {
                        s.update_note(cx, |n| n.archived = !archived);
                        s.history.archived = !archived;
                        cx.notify();
                    })),
            )
            .child(
                Button::new("rename")
                    .small()
                    .ghost()
                    .label("改名")
                    .on_click(cx.listener(move |s, _, w, cx| {
                        let input = cx.new(|cx| {
                            InputState::new(w, cx)
                                .placeholder("留空恢复原始标题")
                                .default_value(title.clone())
                        });
                        input.update(cx, |i, cx| {
                            i.focus(w, cx);
                            i.select_all(w, cx);
                        });
                        cx.subscribe(&input, |s, _, event: &InputEvent, cx| {
                            if matches!(event, InputEvent::PressEnter { .. }) {
                                s.finish_rename(cx);
                            }
                        })
                        .detach();
                        s.rename = Some(input);
                        cx.notify();
                    })),
            )
    }
    fn finish_rename(&mut self, cx: &mut Context<Self>) {
        let Some(input) = self.rename.take() else {
            return;
        };
        let title = input.read(cx).value().trim().to_owned();
        self.update_note(cx, |n| n.title = title);
        cx.notify();
    }
    pub(super) fn rename_row(
        &self,
        input: &Entity<InputState>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        h_flex()
            .w_full()
            .gap_2()
            .py_2()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(Input::new(input).cleanable(true).aria_label("本地会话标题")),
            )
            .child(
                Button::new("apply-title")
                    .small()
                    .outline()
                    .label("保存标题")
                    .on_click(cx.listener(|s, _, _, cx| s.finish_rename(cx))),
            )
            .child(
                Button::new("cancel-title")
                    .small()
                    .ghost()
                    .label("取消")
                    .on_click(cx.listener(|s, _, _, cx| {
                        s.rename = None;
                        cx.notify();
                    })),
            )
    }
}
