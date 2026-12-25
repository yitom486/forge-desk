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

#[derive(Clone, Copy)]
enum SessionAction {
    Copy,
    Find,
    Start,
    PauseFollow,
    ToggleUnread,
    Pin,
    Rename,
    Archive,
}

impl Desk {
    fn copy_conversation(&mut self, cx: &mut Context<Self>) {
        if self.data.oldest_cursor.is_none() {
            let text = transcript_text(
                &self.data.turns,
                Some((&self.report_id, &self.question, &self.partial)),
                &self.agent_name(),
            );
            cx.write_to_clipboard(ClipboardItem::new_string(text));
            if self.notice.is_none() {
                self.notice = Some("已复制完整会话。".into());
                cx.notify();
            }
            return;
        }
        if self.loading {
            return;
        }
        let Some(ws) = self.workspace.clone() else {
            return;
        };
        let db = self.db.clone();
        let topic = self.selected.clone();
        let request = self.report_id.clone();
        let question = self.question.clone();
        let answer = self.partial.clone();
        let agent = self.agent_name();
        self.reading.copy_token = Default::default();
        let token = std::sync::Arc::downgrade(&self.reading.copy_token);
        let task = cx.background_spawn(async move {
            ws.load_all_turns(&db, &topic)
                .map(|turns| transcript_text(&turns, Some((&request, &question, &answer)), &agent))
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
    }

    // Only selected, settled sessions of enabled built-ins may trigger a listing.
    // Opening a workspace never runs user-defined programs to populate the tree.
    pub(crate) fn refresh_acp_title(&self, cx: &mut Context<Self>) {
        if self.data.total_turns == 0
            || self.job.is_some()
            || self.data.pending
            || self.data.background.is_some()
            || self.has_queued()
            || self.session_note(cx).is_some_and(|n| !n.title.is_empty())
        {
            return;
        }
        let (Some(ws), Some(profile)) = (&self.workspace, self.profile()) else {
            return;
        };
        if profile.native() || profile.builtin.is_none() || !profile.enabled {
            return;
        }
        let Some(program) = profile.program.clone() else {
            return;
        };
        let grant = crate::project_env::for_session(cx, &ws.root, &self.selected);
        let mut request = crate::agent::Request::for_profile(
            profile,
            program,
            self.db.clone(),
            ws,
            &self.selected,
            String::new(),
            String::new(),
        );
        let key = (ws.root.clone(), self.selected.clone());
        let token = std::sync::Arc::downgrade(&self.reading.load_token);
        let task = cx.background_spawn(async move {
            request.apply_project(grant.as_ref()).ok()?;
            let agent = request.agent().ok()?;
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .ok()?;
            runtime
                .block_on(agent.lookup_title(&request.db, &request.key))
                .ok()
                .flatten()
        });
        cx.spawn(async move |this, cx| {
            if let Some(title) = task.await {
                let _ = this.update(cx, |s, cx| {
                    if token.strong_count() != 0 && s.is_current_session(&key) && s.job.is_none() {
                        s.data.set_title(&key.1, &title, &s.question);
                        s.sync_active_workspace_summary();
                        s.notify_header(cx);
                        s.notify_sidebar(cx);
                    }
                });
            }
        })
        .detach();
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
    fn archive_blocked(&self, cx: &App) -> bool {
        self.job.is_some()
            || self.loading
            || self.data.pending
            || self.has_queued()
            || self.workspace.as_ref().is_some_and(|ws| {
                cx.global::<Tasks>()
                    .active(&ws.root, &self.selected)
                    .is_some()
            })
    }

    fn can_pause_follow(&self) -> bool {
        (self.job.is_some() || self.data.background.is_some())
            && self.follows_reply()
            && !self.cancelling
            && self.agents.approval.is_none()
            && self.form.is_none()
    }

    pub(super) fn session_tools(
        &self,
        title: String,
        saved: bool,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let owner = cx.weak_entity();
        let key = self.current_session_key();
        Button::new("session-actions")
            .ghost()
            .small()
            .icon(I::Ellipsis)
            .accessibility_label("会话与面板")
            .tooltip("会话与面板")
            .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _, cx| {
                let mut menu = menu
                    .min_w(px(222.))
                    .check_side(gpui_kit::component::Side::Right);
                let Some(desk) = owner.upgrade() else {
                    return menu;
                };
                let s = desk.read(cx);
                if s.current_session_key() != key {
                    return menu;
                }
                if !s.transcript_visible() {
                    return s.panel_menu(menu, &desk, cx);
                }
                let item = |label: &'static str, action: SessionAction| {
                    let owner = owner.clone();
                    let key = key.clone();
                    let title = title.clone();
                    let glyph = match action {
                        SessionAction::Copy => I::Copy,
                        SessionAction::Find => I::Search,
                        SessionAction::Start => I::ArrowUp,
                        SessionAction::PauseFollow => I::Pause,
                        SessionAction::ToggleUnread => I::Eye,
                        SessionAction::Pin => I::Star,
                        SessionAction::Rename => I::CaseSensitive,
                        SessionAction::Archive => I::Inbox,
                    };
                    PopupMenuItem::new(label)
                        .icon(glyph)
                        .on_click(move |_, w, cx| {
                            let _ = owner.update(cx, |s, cx| {
                                if s.current_session_key() == key && s.transcript_visible() {
                                    s.run_session_action(action, &title, w, cx);
                                }
                            });
                        })
                };
                let has_content = !s.data.turns.is_empty() || !s.question.is_empty();
                if has_content {
                    menu = menu.item(
                        item("复制整个会话", SessionAction::Copy)
                            .disabled(s.loading && s.data.oldest_cursor.is_some()),
                    );
                }
                if s.can_find() {
                    menu = menu.item(item("查找对话", SessionAction::Find));
                }
                if s.show_last_turn_start() {
                    menu = menu.item(item("本轮开头", SessionAction::Start));
                }
                if s.can_pause_follow() {
                    menu = menu.item(item("暂停跟随", SessionAction::PauseFollow));
                }
                if has_content || s.can_pause_follow() {
                    menu = menu.separator();
                }
                menu = s.panel_menu(menu, &desk, cx);
                if !saved {
                    return menu;
                }
                let note = s.session_note(cx);
                let pinned = note.is_some_and(|n| n.pinned);
                let unread = note.and_then(|n| n.unread).is_some();
                let archived = note.is_some_and(|n| n.archived);
                let blocked = !archived && s.archive_blocked(cx);
                menu.separator()
                    .item(
                        item(
                            if unread {
                                "标为已读"
                            } else {
                                "标为未读"
                            },
                            SessionAction::ToggleUnread,
                        )
                        .checked(unread),
                    )
                    .item(
                        item(if pinned { "取消置顶" } else { "置顶" }, SessionAction::Pin)
                            .checked(pinned),
                    )
                    .item(item("重命名", SessionAction::Rename))
                    .item(
                        item(
                            if archived {
                                "移出归档"
                            } else if blocked {
                                "归档 · 需先处理任务"
                            } else {
                                "归档"
                            },
                            SessionAction::Archive,
                        )
                        .disabled(blocked),
                    )
            })
    }

    fn run_session_action(
        &mut self,
        action: SessionAction,
        title: &str,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action {
            SessionAction::Copy => self.copy_conversation(cx),
            SessionAction::Find => self.open_find(w, cx),
            SessionAction::PauseFollow => {
                if self.can_pause_follow() {
                    self.pause_reply_follow();
                    self.notify_timeline(cx);
                }
            }
            SessionAction::Start => {
                if !self.show_last_turn_start() {
                    return;
                }
                if self.find.is_some() {
                    self.close_find(w, cx);
                }
                let ix = self
                    .data
                    .turns
                    .len()
                    .saturating_sub(usize::from(self.question.is_empty()));
                self.show_row(self.reading.rows.first(ix));
                self.notify_timeline(cx);
            }
            SessionAction::ToggleUnread => {
                let unread = self.session_note(cx).and_then(|n| n.unread).is_some();
                self.update_note(cx, |n| {
                    n.unread = (!unread).then_some(crate::library::Unread::Reply);
                });
                self.notify_sidebar(cx);
            }
            SessionAction::Pin => self.update_note(cx, |n| n.pinned = !n.pinned),
            SessionAction::Rename => self.start_rename(title, w, cx),
            SessionAction::Archive => {
                let archived = self.session_note(cx).is_some_and(|n| n.archived);
                if !archived && self.archive_blocked(cx) {
                    return;
                }
                self.update_note(cx, |n| n.archived = !archived);
                self.history.archived = !archived;
                self.history.collapsed = false;
                cx.notify();
            }
        }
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
