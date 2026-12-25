//! Explicit state machine and UI controls for reconciling unsettled TurnForge receipts.
//!
//! Never auto-resends an uncertain dispatch. Every transition requires explicit two-step
//! user confirmation and re-verifies session ownership and OS lock availability before
//! mutating the local ledger.

use super::*;
use crate::store::{PendingInfo, ResolveReceipt};

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub(crate) enum PendingAction {
    #[default]
    Idle,
    ConfirmCancelOpen(String),
    ConfirmAbandon(String),
    ConfirmComplete(String),
    ConfirmContinue(String),
    Resolving,
}

impl PendingAction {
    pub(crate) fn is_resolving(&self) -> bool {
        matches!(self, Self::Resolving)
    }
}

impl Desk {
    fn pending_recovered_text(&self, info: &PendingInfo) -> Option<String> {
        if !info.dispatched {
            return None;
        }
        if self.report_id == info.request && !self.partial.trim().is_empty() {
            return Some(self.partial.clone());
        }
        self.recovered_checkpoint
            .as_ref()
            .filter(|cp| cp.request_id == info.request && !cp.partial.trim().is_empty())
            .map(|cp| cp.partial.clone())
    }

    fn can_complete_pending(&self, info: &PendingInfo) -> bool {
        self.pending_recovered_text(info).is_some()
    }

    pub(super) fn pending_banner(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let busy = self.job.is_some();
        let resolving = self.pending_action.is_resolving();
        let disabled = self.loading || busy || resolving;
        let active_elsewhere = self.workspace.as_ref().is_some_and(|ws| {
            cx.global::<Tasks>()
                .active(&ws.root, &self.selected)
                .is_some()
        });
        let info = self.data.pending_info.clone();
        let dispatched = info.as_ref().is_none_or(|i| i.dispatched);
        let can_complete = info.as_ref().is_some_and(|i| self.can_complete_pending(i));
        let checkpoint_preview = info
            .as_ref()
            .filter(|i| i.dispatched)
            .and_then(|i| {
                self.recovered_checkpoint
                    .as_ref()
                    .filter(|cp| cp.request_id == i.request)
            })
            .map(|cp| {
                let chars = cp.partial.chars().count();
                let excerpt: String = cp
                    .partial
                    .trim()
                    .lines()
                    .take(2)
                    .collect::<Vec<_>>()
                    .join(" ");
                let snippet: String = excerpt.chars().take(120).collect();
                (chars, cp.completed_tools, snippet)
            });
        let confirm = match (&self.pending_action, info.as_ref()) {
            (PendingAction::ConfirmCancelOpen(req), Some(i))
                if i.request == *req && !i.dispatched =>
            {
                Some((
                    "确认原连接已停止并清理这条未发送记录？",
                    "确认清理",
                    "confirm-pending-cancel-open",
                ))
            }
            (PendingAction::ConfirmAbandon(req), Some(i)) if i.request == *req && i.dispatched => {
                Some((
                    "确认已核对工作区变更？放弃后此轮不会重发，会话将恢复输入。",
                    "确认放弃并解锁",
                    "confirm-pending-abandon",
                ))
            }
            (PendingAction::ConfirmComplete(req), Some(i))
                if i.request == *req && self.can_complete_pending(i) =>
            {
                Some((
                    "确认已收到的回复完整可用？保存后将写入历史并恢复输入。",
                    "确认保存并解锁",
                    "confirm-pending-complete",
                ))
            }
            (PendingAction::ConfirmContinue(req), Some(i)) if i.request == *req && i.dispatched => {
                Some((
                    "将保留中断前已生成的进度并解锁，再发出一条新的续做请求让智能体核对现状后继续完成。",
                    "确认接着继续",
                    "confirm-pending-continue",
                ))
            }
            _ => None,
        };
        v_flex()
            .w_full()
            .gap_2()
            .rounded_lg()
            .bg(rgb(palette().surface))
            .border_1()
            .border_color(rgb(palette().border))
            .px_3()
            .py_2()
            .child(
                h_flex()
                    .w_full()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(220.))
                            .text_size(px(13.))
                            .text_color(rgb(palette().accent))
                            .child(if resolving {
                                "正在核对并更新本地回执…"
                            } else if dispatched {
                                "上次执行结果未确认，已暂停发送。请核对记录和文件变更。"
                            } else {
                                "上次连接在投递前中断，已暂停发送。确认无残留任务后可清理。"
                            }),
                    )
                    .child(
                        Button::new("refresh-receipt")
                            .small()
                            .outline()
                            .icon(I::RefreshCw)
                            .label("刷新回执")
                            .tooltip("重新读取本地会话状态，不向智能体发送请求")
                            .disabled(disabled)
                            .on_click(cx.listener(|s, _, _, cx| {
                                if s.data.pending
                                    && !s.loading
                                    && s.job.is_none()
                                    && !s.pending_action.is_resolving()
                                {
                                    s.pending_action = PendingAction::Idle;
                                    s.queue.paused = true;
                                    s.reload(false, cx);
                                    cx.notify();
                                }
                            })),
                    )
                    .when_some(
                        info.filter(|_| !active_elsewhere && confirm.is_none()),
                        |row, info| {
                            let req = info.request.clone();
                            if !info.dispatched {
                                row.child(
                                    Button::new("pending-cancel-open")
                                        .small()
                                        .outline()
                                        .label("清理未发送")
                                        .tooltip("移除尚未投递的占位回执并恢复输入")
                                        .disabled(disabled)
                                        .on_click(cx.listener(move |s, _, _, cx| {
                                            s.pending_action =
                                                PendingAction::ConfirmCancelOpen(req.clone());
                                            s.notify_composer(cx);
                                        })),
                                )
                            } else {
                                let req_complete = req.clone();
                                let req_continue = req.clone();
                                row.when(can_complete, |el| {
                                    el.child(
                                        Button::new("pending-complete")
                                            .small()
                                            .primary()
                                            .label("保存已收到回复")
                                            .tooltip("将中断前已收到的流式回复记为完成并解锁会话")
                                            .disabled(disabled)
                                            .on_click(cx.listener(move |s, _, _, cx| {
                                                s.pending_action = PendingAction::ConfirmComplete(
                                                    req_complete.clone(),
                                                );
                                                s.notify_composer(cx);
                                            })),
                                    )
                                })
                                .child(
                                    Button::new("pending-continue")
                                        .small()
                                        .outline()
                                        .label("接着继续")
                                        .tooltip("解锁后发送一条新指令，让智能体核对现状接着完成未竟任务")
                                        .disabled(disabled)
                                        .on_click(cx.listener(move |s, _, _, cx| {
                                            s.pending_action = PendingAction::ConfirmContinue(
                                                req_continue.clone(),
                                            );
                                            s.notify_composer(cx);
                                        })),
                                )
                                .child(
                                    Button::new("pending-abandon")
                                        .small()
                                        .outline()
                                        .label("放弃并解锁")
                                        .tooltip("标记该未决回执为已放弃（绝不重发）并恢复输入")
                                        .disabled(disabled)
                                        .on_click(cx.listener(move |s, _, _, cx| {
                                            s.pending_action =
                                                PendingAction::ConfirmAbandon(req.clone());
                                            s.notify_composer(cx);
                                        })),
                                )
                            }
                        },
                    ),
            )
            .when_some(checkpoint_preview, |el, (chars, tools, snippet)| {
                el.child(
                    v_flex()
                        .w_full()
                        .gap_1()
                        .rounded_md()
                        .bg(rgb(palette().background))
                        .px_2p5()
                        .py_1p5()
                        .child(
                            div()
                                .text_size(px(11.))
                                .text_color(rgb(palette().muted))
                                .child(format!(
                                    "已从崩溃检查点恢复中断前进度 · 已输出 {chars} 字 · 已完成 {tools} 次工具调用"
                                )),
                        )
                        .when(!snippet.is_empty(), |box_el| {
                            box_el.child(
                                div()
                                    .text_size(px(12.))
                                    .text_color(rgb(palette().text))
                                    .truncate()
                                    .child(snippet),
                            )
                        }),
                )
            })
            .when_some(confirm, |el, (prompt, action_label, confirm_id)| {
                el.child(
                    h_flex()
                        .w_full()
                        .flex_wrap()
                        .gap_2()
                        .pt_1()
                        .border_t_1()
                        .border_color(rgb(palette().border))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(200.))
                                .text_size(px(12.))
                                .text_color(rgb(palette().muted))
                                .child(prompt),
                        )
                        .child(
                            Button::new("cancel-pending-action")
                                .small()
                                .ghost()
                                .label("取消")
                                .disabled(disabled)
                                .on_click(cx.listener(|s, _, _, cx| {
                                    s.pending_action = PendingAction::Idle;
                                    s.notify_composer(cx);
                                })),
                        )
                        .child(
                            Button::new(confirm_id)
                                .small()
                                .primary()
                                .label(action_label)
                                .disabled(disabled)
                                .on_click(cx.listener(|s, _, _, cx| {
                                    s.execute_pending_action(cx);
                                })),
                        ),
                )
            })
    }

    pub(crate) fn execute_pending_action(&mut self, cx: &mut Context<Self>) {
        if self.loading
            || self.job.is_some()
            || self.data.background.is_some()
            || self.cancelling
            || self.pending_action.is_resolving()
        {
            return;
        }
        let Some(ws) = &self.workspace else {
            self.pending_action = PendingAction::Idle;
            return;
        };
        if cx
            .global::<Tasks>()
            .active(&ws.root, &self.selected)
            .is_some()
        {
            self.pending_action = PendingAction::Idle;
            self.notice = Some("当前会话仍有运行中的任务，请先等待其结束。".into());
            cx.notify();
            return;
        }
        let Some(info) = self.data.pending_info.clone() else {
            self.pending_action = PendingAction::Idle;
            cx.notify();
            return;
        };
        let (request, action, is_complete, continue_prompt) = match std::mem::take(
            &mut self.pending_action,
        ) {
            PendingAction::ConfirmCancelOpen(req) if req == info.request && !info.dispatched => {
                (req, ResolveReceipt::CancelOpen, false, None)
            }
            PendingAction::ConfirmAbandon(req) if req == info.request && info.dispatched => {
                (req, ResolveReceipt::Abandon, false, None)
            }
            PendingAction::ConfirmComplete(req)
                if req == info.request
                    && let Some(text) = self.pending_recovered_text(&info) =>
            {
                (req, ResolveReceipt::Complete(text), true, None)
            }
            PendingAction::ConfirmContinue(req) if req == info.request && info.dispatched => {
                let recovered = self.pending_recovered_text(&info);
                let (resolve, saved) = match recovered {
                    Some(text) => (ResolveReceipt::Complete(text), true),
                    None => (ResolveReceipt::Abandon, false),
                };
                let prompt = if saved {
                    "上一轮在执行中途因宿主进程退出而中断，已保存中断前的输出。请先核对当前工作区文件与进度，接着完成尚未完成的剩余部分。"
                } else {
                    "上一轮在执行中途因宿主进程退出而中断。请先核对当前工作区实际变更与进度，避免重复已完成操作，并继续完成剩余任务。"
                };
                (req, resolve, saved, Some(prompt.to_owned()))
            }
            _ => {
                cx.notify();
                return;
            }
        };
        let db = self.db.clone();
        let root = ws.root.clone();
        let topic = self.selected.clone();
        let key = (root.clone(), topic.clone());
        self.pending_action = PendingAction::Resolving;
        self.queue.paused = true;
        cx.notify();
        let task = cx.background_spawn(async move {
            let res = crate::store::resolve_pending(&db, &root, &topic, &request, action);
            if res.is_ok() {
                crate::checkpoint::clear(&db, &root, &topic, Some(&request));
            }
            res
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |s, cx| {
                if !s.is_current_session(&key) {
                    return;
                }
                s.pending_action = PendingAction::Idle;
                s.queue.paused = true;
                match result {
                    Ok(message) => {
                        s.notice = Some(message.into());
                        s.recovered_checkpoint = None;
                        s.turn_bar.clear_receipt();
                        if is_complete {
                            s.reload(true, cx);
                        } else {
                            s.question.clear();
                            s.partial.clear();
                            s.reading.reset_drip_after_reload();
                            s.set_reply(cx.new(|cx| TextViewState::markdown("", cx)), cx);
                            s.reload(false, cx);
                        }
                        if let Some(prompt) = continue_prompt {
                            s.launch_with_attachments(prompt, None, None, cx);
                        }
                    }
                    Err(err) => {
                        s.notice = Some(format!("回执处理失败 · {err}"));
                        s.reload(false, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use crate::store::{ResolveReceipt, Workspace, resolve_pending};
    use turnforge::{Harness, Start, State};

    #[test]
    fn resolve_pending_enforces_state_guards_and_never_replays() {
        let dir = tempfile::tempdir().unwrap();
        let ws = Workspace::open(dir.path()).unwrap();
        let db = dir.path().join("sessions.sqlite");
        let key = ws.key("topic-open");
        let mut ledger = Harness::open(&db).unwrap();
        let Start::Ready { .. } = ledger
            .begin(&key, "codex-app-server", "req-open", "hello")
            .unwrap()
        else {
            panic!()
        };
        drop(ledger);
        // Opening receipt rejects Abandon and Complete, accepts CancelOpen.
        assert!(
            resolve_pending(
                &db,
                &ws.root,
                "topic-open",
                "req-open",
                ResolveReceipt::Abandon
            )
            .is_err()
        );
        assert!(
            resolve_pending(
                &db,
                &ws.root,
                "topic-open",
                "wrong-id",
                ResolveReceipt::CancelOpen
            )
            .is_err()
        );
        resolve_pending(
            &db,
            &ws.root,
            "topic-open",
            "req-open",
            ResolveReceipt::CancelOpen,
        )
        .unwrap();
        assert!(!ws.load(&db, "topic-open").unwrap().pending);

        // Sent receipt rejects CancelOpen; Abandon marks tombstone and unlocks.
        let sent_key = ws.key("topic-sent");
        let mut ledger = Harness::open(&db).unwrap();
        let Start::Ready { ticket, .. } = ledger
            .begin(&sent_key, "codex-app-server", "req-sent", "work")
            .unwrap()
        else {
            panic!()
        };
        ledger.bind(&ticket, "thread-1").unwrap();
        drop(ledger);
        assert!(
            resolve_pending(
                &db,
                &ws.root,
                "topic-sent",
                "req-sent",
                ResolveReceipt::CancelOpen
            )
            .is_err()
        );
        resolve_pending(
            &db,
            &ws.root,
            "topic-sent",
            "req-sent",
            ResolveReceipt::Abandon,
        )
        .unwrap();
        assert!(!ws.load(&db, "topic-sent").unwrap().pending);
        assert_eq!(
            Harness::open(&db)
                .unwrap()
                .status(&sent_key, "req-sent")
                .unwrap(),
            Some(State::Abandoned)
        );

        // Sent receipt with Complete persists streamed reply and unlocks.
        let complete_key = ws.key("topic-complete");
        let mut ledger = Harness::open(&db).unwrap();
        let Start::Ready { ticket, .. } = ledger
            .begin(&complete_key, "codex-app-server", "req-done", "question")
            .unwrap()
        else {
            panic!()
        };
        ledger.bind(&ticket, "thread-2").unwrap();
        drop(ledger);
        resolve_pending(
            &db,
            &ws.root,
            "topic-complete",
            "req-done",
            ResolveReceipt::Complete("streamed answer".into()),
        )
        .unwrap();
        let snap = ws.load(&db, "topic-complete").unwrap();
        assert!(!snap.pending);
        assert_eq!(snap.turns.len(), 1);
        assert_eq!(snap.turns[0].output, "streamed answer");
    }

    #[cfg(feature = "ui-tests")]
    #[gpui_kit::test]
    fn ui_reconciles_sent_receipt_via_save_or_abandon_without_resending(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        use crate::{Desk, Library, Preferences, view::Tasks};
        use gpui_kit::{AppContext, base::Root, px, size, test::TestWindowExt};
        let tmp = tempfile::tempdir().unwrap();
        let ws = Workspace::open(tmp.path()).unwrap();
        let db = tmp.path().join("sessions.sqlite");
        let mut ledger = Harness::open(&db).unwrap();
        let Start::Ready { ticket, .. } = ledger
            .begin(&ws.key("stuck"), "codex-app-server", "req-1", "analyze")
            .unwrap()
        else {
            panic!()
        };
        ledger.bind(&ticket, "thread-stuck").unwrap();
        ledger
            .enqueue(&ws.key("stuck"), "codex-app-server", "req-queued", "later")
            .unwrap();
        drop(ledger);

        cx.update(|cx| {
            gpui_kit::init(cx);
            cx.set_global(Library::load(&db));
            cx.set_global(Preferences::load(&db));
            cx.set_global(Tasks::default());
        });
        let mut desk = None;
        let handle = cx.open_window(size(px(1100.), px(720.)), |w, cx| {
            let view = cx.new(|cx| Desk::new(db.clone(), Some(ws.root.clone()), w, cx));
            desk = Some(view.clone());
            Root::new(view, w, cx)
        });
        let desk = desk.unwrap();
        cx.run_until_parked();
        cx.update_window(handle.into(), |_, w, cx| {
            desk.update(cx, |s, cx| s.select("stuck".into(), w, cx));
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(handle.into(), |_, w, cx| {
            desk.update(cx, |s, cx| {
                // Simulate in-memory streamed partial from the timed-out turn.
                s.report_id = "req-1".into();
                s.question = "analyze".into();
                s.partial = "完整流式回复正文".into();
                cx.notify();
            });
            w.render_frame(cx);
            assert!(desk.read(cx).data.pending);
            w.click("pending-complete", cx);
            w.render_frame(cx);
            w.click("confirm-pending-complete", cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update(|cx| {
            let s = desk.read(cx);
            assert!(!s.data.pending);
            assert_eq!(s.data.turns.len(), 1);
            assert_eq!(s.data.turns[0].output, "完整流式回复正文");
            // Queued follow-up remains paused and is never auto-dispatched.
            assert!(s.queue.paused);
            assert_eq!(s.data.queued, ["req-queued"]);
            assert!(s.job.is_none());
        });
    }

    #[cfg(feature = "ui-tests")]
    #[gpui_kit::test]
    fn ui_recovers_crash_checkpoint_after_cold_restart(cx: &mut gpui_kit::TestAppContext) {
        use crate::{Desk, Library, Preferences, checkpoint, view::Tasks};
        use gpui_kit::{AppContext, base::Root, px, size, test::TestWindowExt};

        let dir = tempfile::tempdir().unwrap();
        let ws = Workspace::open(dir.path()).unwrap();
        let db = dir.path().join("sessions.sqlite");
        let mut ledger = Harness::open(&db).unwrap();
        let Start::Ready { ticket, .. } = ledger
            .begin(&ws.key("crashed"), "codex-app-server", "req-crash", "build")
            .unwrap()
        else {
            panic!()
        };
        ledger.bind(&ticket, "thread-crashed").unwrap();
        drop(ledger);
        checkpoint::save(
            &db,
            &ws.root,
            "crashed",
            checkpoint::LiveCheckpoint {
                request_id: "req-crash".into(),
                question: "build".into(),
                partial: "崩溃前落盘的已生成内容".into(),
                thought: "思考中".into(),
                completed_tools: 2,
                updated_ms: 99,
            },
        );

        cx.update(|cx| {
            gpui_kit::init(cx);
            cx.set_global(Library::load(&db));
            cx.set_global(Preferences::load(&db));
            cx.set_global(Tasks::default());
        });
        let mut desk = None;
        let handle = cx.open_window(size(px(1100.), px(720.)), |w, cx| {
            let view = cx.new(|cx| Desk::new(db.clone(), Some(ws.root.clone()), w, cx));
            desk = Some(view.clone());
            Root::new(view, w, cx)
        });
        let desk = desk.unwrap();
        cx.run_until_parked();
        cx.update_window(handle.into(), |_, w, cx| {
            desk.update(cx, |s, cx| s.select("crashed".into(), w, cx));
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(handle.into(), |_, w, cx| {
            w.render_frame(cx);
            // Even with empty in-memory partial, checkpoint unlocks "保存已收到回复" and "接着继续".
            assert!(desk.read(cx).partial.is_empty());
            assert!(w.find("pending-complete").visible());
            assert!(w.find("pending-continue").visible());
            w.click("pending-complete", cx);
            w.render_frame(cx);
            w.click("confirm-pending-complete", cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update(|cx| {
            let s = desk.read(cx);
            assert!(!s.data.pending);
            assert_eq!(s.data.turns.len(), 1);
            assert_eq!(s.data.turns[0].output, "崩溃前落盘的已生成内容");
            assert!(checkpoint::load(&db, &ws.root, "crashed", "req-crash").is_none());
        });
    }
}
