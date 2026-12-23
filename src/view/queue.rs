use super::*;
use std::collections::{HashMap, HashSet};

/// The durable queue lives in TurnForge. Only explicit permission to keep
/// running and the previews of locally composed drafts are window-local.
#[derive(Default)]
pub(crate) struct Queue {
    pub editing: bool,
    pub reload_after: Option<bool>,
    pub paused: bool,
    pub steering: bool,
    authorized: HashSet<String>,
    titles: HashMap<String, String>,
}

impl Desk {
    pub(crate) fn edit_queue(
        &mut self,
        add: Option<String>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.queue.editing || self.loading || self.cancelling {
            return;
        }
        let Some(ws) = &self.workspace else {
            return;
        };
        let key = ws.key(&self.selected);
        let db = self.db.clone();
        let profile = self.profile().cloned();
        let workspace = ws.clone();
        let grant = crate::project_env::for_session(cx, &ws.root, &self.selected);
        let adding = add.is_some();
        if adding
            && (self.data.queued.len() >= 32
                || (self.job.is_some() && self.report.model.is_empty()))
        {
            self.notice = Some(
                if self.data.queued.len() >= 32 {
                    "队列已满，最多排队 32 条。"
                } else {
                    "请等待会话连接完成后再加入队列。 "
                }
                .into(),
            );
            cx.notify();
            return;
        }
        let id = if adding {
            Uuid::new_v4().to_string()
        } else if let Some(id) = self.data.queued.first() {
            id.clone()
        } else {
            return;
        };
        let request = id.clone();
        self.queue.editing = true;
        let task = cx.background_spawn(async move {
            if let Some(input) = add {
                let p = profile.ok_or_else(|| anyhow::anyhow!("无法找到原智能体"))?;
                let program = p
                    .program
                    .clone()
                    .ok_or_else(|| anyhow::anyhow!("未检测到原智能体"))?;
                let mut queued = agent::Request::for_profile(
                    &p,
                    program,
                    db,
                    &workspace,
                    key.parts()[3],
                    request,
                    input.clone(),
                );
                queued.apply_project(grant.as_ref())?;
                queued.enqueue()?;
                Ok::<_, anyhow::Error>(Some(input))
            } else {
                turnforge::Harness::open(db)?.cancel_queued(&key, &request)?;
                Ok(None)
            }
        });
        cx.spawn_in(w, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |s, w, cx| {
                s.queue.editing = false;
                match result {
                    Ok(Some(input)) => {
                        let title = input
                            .lines()
                            .next()
                            .unwrap_or("")
                            .chars()
                            .take(40)
                            .collect();
                        s.queue.titles.insert(id.clone(), title);
                        s.queue.authorized.insert(id.clone());
                        s.data.queued.push(id);
                        if s.input.read(cx).value().as_ref() == input.as_str() {
                            s.input.update(cx, |i, cx| i.set_value("", w, cx));
                            s.save_text(String::new(), cx);
                        }
                    }
                    Ok(None) => {
                        s.data.queued.retain(|v| v != &id);
                        s.queue.titles.remove(&id);
                        s.queue.authorized.remove(&id);
                    }
                    Err(e) => {
                        s.queue.paused = true;
                        s.notice = Some(format!("队列操作失败 · {e}"));
                    }
                }
                if let Some(completed) = s.queue.reload_after.take() {
                    s.reload(completed, cx);
                } else if s.job.is_none() {
                    s.reload(false, cx);
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
    pub(crate) fn next(&mut self, cx: &mut Context<Self>) {
        if self.agents.draft_options.loading()
            || self.job.is_some()
            || self.cancelling
            || self.queue.paused
            || self.queue.editing
            || self.loading
            || self.data.pending
        {
            return;
        }
        let Some(id) = self.data.queued.first().cloned() else {
            return;
        };
        if !self.queue.authorized.remove(&id) {
            self.queue.paused = true;
            return;
        }
        let title = self
            .queue
            .titles
            .remove(&id)
            .unwrap_or_else(|| "正在读取排队任务…".into());
        self.launch(title, Some(id.clone()), cx);
        if self.job.is_some() {
            self.data.queued.retain(|key| key != &id);
        } else {
            self.queue.paused = true;
        }
    }
    pub(super) fn queue_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let first = &self.data.queued[0];
        let title =
            self.queue.titles.get(first).cloned().unwrap_or_else(|| {
                format!("已保存 · {}", first.chars().take(8).collect::<String>())
            });
        let disabled = self.queue.editing || self.loading || self.cancelling;
        h_flex()
            .gap_2()
            .w_full()
            .text_size(px(12.))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .child(format!("待执行 {}  ·  {title}", self.data.queued.len())),
            )
            .child(
                Button::new("resume")
                    .small()
                    .ghost()
                    .disabled(disabled || self.data.pending)
                    .label(if self.queue.paused || self.job.is_none() {
                        "继续队列"
                    } else {
                        "暂停队列"
                    })
                    .tooltip("按当前会话的模型和权限依次执行，失败或切换会话后暂停")
                    .on_click(cx.listener(|s, _, _, cx| {
                        if s.job.is_some() && !s.queue.paused {
                            s.queue.paused = true;
                        } else {
                            s.queue.paused = false;
                            s.queue.authorized.extend(s.data.queued.iter().cloned());
                            s.next(cx);
                        }
                        cx.notify();
                    })),
            )
            .child(
                Button::new("dequeue")
                    .small()
                    .ghost()
                    .disabled(disabled)
                    .label("移除首条")
                    .on_click(cx.listener(|s, _, w, cx| s.edit_queue(None, w, cx))),
            )
    }

    pub(super) fn steer(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(steer) = self.job.as_ref().and_then(|job| job.steering.clone()) else {
            return;
        };
        let draft = self.input.read(cx).value().to_string();
        if draft.trim().is_empty() || self.queue.steering || self.cancelling || self.queue.editing {
            return;
        }
        if draft.len() > 1024 * 1024 {
            self.notice = Some("单次追加最多 1 MiB。".into());
            cx.notify();
            return;
        }
        let turn = self.report_id.clone();
        self.queue.steering = true;
        cx.spawn_in(w, async move |this, cx| {
            let result = steer.steer(&draft).await;
            let _ = this.update_in(cx, |s, w, cx| {
                if s.report_id != turn {
                    return;
                }
                s.queue.steering = false;
                match result {
                    Ok(()) => {
                        if s.input.read(cx).value().as_ref() == draft.as_str() {
                            s.input.update(cx, |i, cx| i.set_value("", w, cx));
                            s.save_text(String::new(), cx);
                        }
                        s.notice = Some("Codex 已确认本轮补充指令。".into());
                    }
                    Err(_) => {
                        s.notice = Some("未确认追加，已保留草稿，请核对当前轮次。".into());
                    }
                }
                cx.notify()
            });
        })
        .detach();
        cx.notify()
    }
}
