use super::*;
use gpui_kit::component::{
    input::Input,
    menu::{DropdownMenu, PopupMenuItem},
};

fn transcript_text(
    turns: &[turnforge::Turn],
    pending: Option<(&str, &str, &str)>,
    agent: &str,
) -> String {
    let mut text = String::new();
    let pending = pending.filter(|(id, question, _)| {
        !question.is_empty() && !turns.iter().any(|t| t.request == *id)
    });
    for (question, answer) in turns
        .iter()
        .map(|t| (t.input.as_str(), t.output.as_str()))
        .chain(pending.map(|(_, q, a)| (q, a)))
    {
        if !text.is_empty() {
            text.push_str("\n\n---\n\n");
        }
        text.push_str("## 我\n\n");
        text.push_str(question);
        if !answer.is_empty() {
            text.push_str("\n\n## ");
            text.push_str(agent);
            text.push_str("\n\n");
            text.push_str(answer);
        }
    }
    text
}

impl Desk {
    pub(super) fn copy_conversation(&self, cx: &Context<Self>) -> impl IntoElement {
        if self.data.oldest_cursor.is_some() {
            return Button::new("copy-conversation")
                .small()
                .ghost()
                .icon(I::Copy)
                .tooltip("复制整个会话 · 包含全部历史记录")
                .accessibility_label("复制整个会话")
                .disabled(self.loading)
                .on_click(cx.listener(|s, _, _, cx| {
                    let Some(ws) = s.workspace.clone() else {
                        return;
                    };
                    let db = s.db.clone();
                    let topic = s.selected.clone();
                    let request = s.report_id.clone();
                    let question = s.question.clone();
                    let answer = s.partial.clone();
                    let agent = s.agent_name();
                    s.reading.copy_token = Default::default();
                    let token = std::sync::Arc::downgrade(&s.reading.copy_token);
                    let task = cx.background_spawn(async move {
                        ws.load_all_turns(&db, &topic).map(|turns| {
                            transcript_text(&turns, Some((&request, &question, &answer)), &agent)
                        })
                    });
                    cx.spawn(async move |this, cx| {
                        let result = task.await;
                        let _ = this.update(cx, |s, cx| {
                            if token.strong_count() == 0 {
                                return;
                            }
                            match result {
                                Ok(text) => {
                                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                                    s.notice = Some("已复制完整会话。".into());
                                }
                                Err(e) => s.notice = Some(format!("无法复制完整会话 · {e}")),
                            }
                            cx.notify();
                        });
                    })
                    .detach();
                }))
                .into_any_element();
        }
        let desk = cx.entity();
        gpui_kit::component::clipboard::Clipboard::new("copy-conversation")
            .small()
            .tooltip("复制整个会话 · 已发送的提问和已收到的回复（Markdown）")
            .accessibility_label("复制整个会话")
            .value_fn(move |_, cx| {
                let s = desk.read(cx);
                transcript_text(
                    &s.data.turns,
                    Some((&s.report_id, &s.question, &s.partial)),
                    &s.agent_name(),
                )
                .into()
            })
            .into_any_element()
    }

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
        let blocked = self.archive_blocked(cx);
        self.actions_menu(title, pinned, archived, blocked, cx)
    }

    fn archive_blocked(&self, cx: &App) -> bool {
        self.job.is_some()
            || self.loading
            || self.data.pending
            || !self.data.queued.is_empty()
            || self.workspace.as_ref().is_some_and(|ws| {
                cx.global::<Tasks>()
                    .active(&ws.root, &self.selected)
                    .is_some()
            })
    }
    fn actions_menu(
        &self,
        title: String,
        pinned: bool,
        archived: bool,
        blocked: bool,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let owner = cx.weak_entity();
        let session = self.selected.clone();
        Button::new("session-actions")
            .ghost()
            .small()
            .icon(I::Ellipsis)
            .tooltip("会话操作 · 置顶、重命名、归档")
            .dropdown_menu(move |menu, _, _| {
                let pin_owner = owner.clone();
                let rename_owner = owner.clone();
                let archive_owner = owner.clone();
                let pin_id = session.clone();
                let rename_id = session.clone();
                let archive_id = session.clone();
                let title = title.clone();
                menu.item(
                    PopupMenuItem::new(if pinned { "取消置顶" } else { "置顶" }).on_click(
                        move |_, _, cx| {
                            let _ = pin_owner.update(cx, |s, cx| {
                                if s.selected == pin_id {
                                    s.update_note(cx, |n| n.pinned = !n.pinned);
                                }
                            });
                        },
                    ),
                )
                .item(PopupMenuItem::new("重命名").on_click(move |_, w, cx| {
                    let _ = rename_owner.update(cx, |s, cx| {
                        if s.selected == rename_id {
                            s.start_rename(&title, w, cx);
                        }
                    });
                }))
                .separator()
                .item(
                    PopupMenuItem::new(if archived {
                        "移出归档"
                    } else if blocked {
                        "归档 · 需先处理任务"
                    } else {
                        "归档"
                    })
                    .disabled(!archived && blocked)
                    .on_click(move |_, _, cx| {
                        let _ = archive_owner.update(cx, |s, cx| {
                            if s.selected != archive_id || (!archived && s.archive_blocked(cx)) {
                                return;
                            }
                            s.update_note(cx, |n| n.archived = !archived);
                            s.history.archived = !archived;
                            s.history.collapsed = false;
                            cx.notify();
                        });
                    }),
                )
            })
    }
    fn start_rename(&mut self, title: &str, w: &mut Window, cx: &mut Context<Self>) {
        let input = cx.new(|cx| {
            InputState::new(w, cx)
                .placeholder("留空恢复原始标题")
                .default_value(title.to_owned())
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
        self.rename = Some(input);
        cx.notify();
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

#[cfg(test)]
mod tests {
    use super::transcript_text;
    #[test]
    fn copy_uses_complete_markdown_and_never_duplicates_the_streaming_turn() {
        let saved = [turnforge::Turn {
            request: "one".into(),
            input: "问".into(),
            output: "**答**".into(),
            audio: vec![],
            images: vec![],
        }];
        let text = transcript_text(&saved, Some(("one", "问", "重复")), "Codex");
        assert_eq!(text, "## 我\n\n问\n\n## Codex\n\n**答**");
        let text = transcript_text(&saved, Some(("two", "追问", "部分回复")), "Codex");
        assert!(text.ends_with("---\n\n## 我\n\n追问\n\n## Codex\n\n部分回复"));
    }
}
