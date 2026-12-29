use super::*;
use std::{cell::Cell, rc::Rc, time::Instant};

// One ticket per turn, shared only by the GPUI foreground task and its callback.
// The worker keeps the actual deltas until apply_progress drains them.
#[derive(Clone, Default)]
struct ProgressFrame(Rc<Cell<bool>>);

impl ProgressFrame {
    fn request(&self) -> bool {
        !self.0.replace(true)
    }

    fn take(&self) -> bool {
        self.0.replace(false)
    }
}

// One queue per window. One outstanding ticket per job, including parked jobs.
// A busy producer goes to the back after each slice, so a slow frame rotates fairly.
#[derive(Default)]
pub(crate) struct ProgressFrames(std::collections::VecDeque<(ProgressFrame, view::SessionKey)>);

impl ProgressFrames {
    pub(crate) fn relinquish(&mut self, key: &view::SessionKey) {
        self.0.retain(|(frame, current)| {
            if current == key {
                frame.take();
                return false;
            }
            true
        });
    }

    fn drain(
        &mut self,
        mut budget: view::state::FrameBudget,
        mut consume: impl FnMut(&view::SessionKey) -> bool,
    ) {
        let count = self.0.len();
        for _ in 0..count {
            if budget.exhausted() {
                break;
            }
            let Some((frame, key)) = self.0.pop_front() else {
                break;
            };
            if !frame.take() {
                continue;
            }
            let more = consume(&key);
            budget.note_item();
            if more && frame.request() {
                self.0.push_back((frame, key));
            }
        }
    }
}

fn schedule_progress_frame(target: WeakEntity<Desk>, window: &mut Window) {
    window.on_next_frame(move |window, cx| {
        let _ = target.update(cx, |desk, cx| {
            let mut frames = std::mem::take(&mut desk.frames);
            frames.drain(view::state::FrameBudget::start(), |key| {
                desk.apply_progress_slice_for(key, true, cx)
            });
            desk.frames = frames;
            if !desk.frames.0.is_empty() {
                schedule_progress_frame(cx.weak_entity(), window);
            }
        });
    });
}

pub(crate) fn launch_status(label: &str, activity: crate::agent::Activity) -> String {
    use crate::agent::Activity;
    match activity {
        Activity::Sending => format!("正在发送给 {label}"),
        Activity::Preparing => format!("等待 {label} 连接就绪"),
        Activity::Reconnecting => format!("正在重新连接 {label}"),
        Activity::Waiting => format!("正在连接 {label}"),
        _ => "正在处理".into(),
    }
}

impl Desk {
    // Keep the prepared session's runtime fingerprint identical to the submission.
    pub(crate) fn configure_turn(&self, request: &mut Request, cx: &App) {
        request.plan = self.agents.plan;
        request.access = self.native_access(cx);
        request.selection = self.model_selection(cx);
    }

    pub(crate) fn cancel_turn(&mut self, cx: &mut Context<Self>) {
        if let Some(job) = &self.job
            && !self.finalizing()
        {
            self.cancelling = true;
            self.queue.paused = true;
            job.cancel();
            self.flush_revealed(cx);
            cx.notify();
        }
    }

    pub(crate) fn send_background(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.agents.draft_options.loading() {
            return;
        }
        if self.loading
            || self.picking
            || self.queue.editing
            || self.queue.steering
            || self.cancelling
            || self.data.pending
            || self.job.is_some()
            || self.has_queued()
            || self.agents.approval.is_some()
            || self.rename.is_some()
            || self.reading.finish_after_drain.is_some()
            || !matches!(self.handoff, Handoff::Idle)
            || self.agents.setup_hint(&self.selected).is_some()
            || !self.active_surface().is_transcript()
        {
            return;
        }
        let (Some(ws), Some(profile)) = (&self.workspace, self.profile()) else {
            return;
        };
        let ws_root = ws.root.clone();
        let Some(program) = profile.program.clone() else {
            self.notice = Some("未找到智能体程序。".into());
            cx.notify();
            return;
        };
        if let Err(e) = cx.global::<view::Tasks>().check(
            &ws.root,
            &self.selected,
            self.native_access(cx) != agent::NativeAccess::ReadOnly || !self.native(),
        ) {
            self.notice = Some(e.into());
            cx.notify();
            return;
        }
        let text = self.input.read(cx).value().to_string();
        let attachment = self.attachment.clone();
        if text.trim().is_empty() && attachment.is_none() {
            self.input.update(cx, |i, cx| i.focus(w, cx));
            return;
        }
        if text.len() > 1024 * 1024 {
            self.notice = Some("单次输入最多 1 MiB。".into());
            cx.notify();
            return;
        }
        let id = Uuid::new_v4();
        let mut request = Request::for_profile(
            profile,
            program,
            self.db.clone(),
            ws,
            &self.selected,
            id.to_string(),
            text.clone(),
        );
        if let Some(media) = &attachment {
            cx.update_default_global::<crate::media_cache::Thumbnails, _>(|thumbs, _| {
                for item in &media.0 {
                    if let Some(preview) = item.preview.clone() {
                        thumbs.put(item.snapshot.info().sha256.clone(), preview);
                    }
                }
            });
        }
        request.attachment = attachment;
        if let Err(e) = request
            .apply_project(crate::project_env::for_session(cx, &ws_root, &self.selected).as_ref())
        {
            self.notice = Some(e.to_string());
            cx.notify();
            return;
        }
        self.freeze_inherited_settings(cx);
        if let Some(launch) = &mut request.acp {
            launch.auto = self.auto_once(cx);
            launch.selection = self.agents.choices.clone();
        }
        self.configure_turn(&mut request, cx);
        let meta = worker::Summary::new(&request, id);
        self.queue.editing = true;
        self.notice = Some("正在启动独立后台进程…".into());
        cx.notify();
        let task = cx.background_spawn(async move { worker::launch(request) });
        cx.spawn_in(w, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |s, w, cx| {
                s.queue.editing = false;
                match result {
                    Ok(active) => {
                        let topic = s.selected.clone();
                        if s.input.read(cx).value().as_ref() == text.as_str() {
                            s.input.update(cx, |i, cx| i.set_value("", w, cx));
                            s.save_text(String::new(), cx);
                        }
                        s.attachment = None;
                        s.notice = None;
                        s.data.pending = true;
                        s.data.background = Some(active.clone());
                        s.record_session_sent(&ws_root, &topic, &text, cx);
                        s.start_send_flight(active.request_id(), cx);
                        cx.update_global::<view::Tasks, _>(|tasks, cx| tasks.register(meta, cx));
                        s.save_position(false, cx);
                        s.watch_background(active, cx);
                    }
                    Err(e) => {
                        s.notice = Some(e.to_string());
                        s.reload_silent(false, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn stop_background(&mut self, cx: &mut Context<Self>) {
        if self.finalizing() {
            return;
        }
        let Some(task) = &self.data.background else {
            return;
        };
        self.notice = Some(
            if task.stop().is_ok() {
                "已请求停止，正在等待回执。"
            } else {
                "无法发出停止请求，请核对任务状态。"
            }
            .into(),
        );
        cx.notify();
    }

    pub(crate) fn watch_background(&mut self, active: worker::Active, cx: &mut Context<Self>) {
        let Some(key) = self.current_session_key() else {
            return;
        };
        let executor = cx.background_executor().clone();
        cx.spawn(async move |this, cx| {
            let mut revision = 0;
            let mut commentary_revision = 0;
            let mut thought_offset = 0usize;
            loop {
                // Off-screen sessions need only the lease. Resuming the UI pulls
                // exactly the missing UTF-8 suffix from the original worker.
                let Ok(cursor) = this.update(cx, |s, _| {
                    (s.is_current_session(&key) && s.data.background.as_ref() == Some(&active))
                        .then(|| {
                            let initial =
                                s.report_id != active.request_id() || s.question.is_empty();
                            if initial {
                                thought_offset = 0;
                            }
                            (
                                if initial { 0 } else { s.partial.len() },
                                thought_offset,
                                initial,
                                s.remote_card(),
                            )
                        })
                }) else {
                    return;
                };
                let task = active.clone();
                let (alive, update, outcome) = executor
                    .spawn(async move {
                        if !task.running() {
                            return (false, None, task.outcome());
                        }
                        let update = cursor.and_then(|(offset, t_off, initial, shown)| {
                            task.read_with_thought(
                                offset,
                                revision,
                                t_off,
                                commentary_revision,
                                initial,
                                shown,
                            )
                            .ok()
                        });
                        (true, update, None)
                    })
                    .await;
                if !alive {
                    let _ = this.update(cx, |s, cx| {
                        s.background_finished(&key, &active, outcome, cx)
                    });
                    return;
                }
                let delay = if let (Some(update), Some((offset, _, initial, shown))) =
                    (update, cursor)
                {
                    let more = update.text.len() >= 65533;
                    let _ = this.update(cx, |s, cx| {
                        if !s.is_current_session(&key)
                            || s.data.background.as_ref() != Some(&active)
                            || (!initial && s.partial.len() != offset)
                        {
                            return;
                        }
                        if let Some(question) = update.question {
                            s.question = question;
                            s.reading.live_summary.clear();
                            s.reading.live_commentary.clear();
                            s.partial.clear();
                            s.report = report::Report::default();
                            s.report_id = active.request_id();
                            s.set_reply(cx.new(|cx| TextViewState::markdown("", cx)), cx);
                            s.turn_bar = view::TurnBar::start(false);
                            s.status = "后台执行中".into();
                            s.start_reply(true);
                            cx.notify();
                        }
                        thought_offset += update.thought.len();
                        let mut changed = revision != update.revision;
                        if changed && !initial {
                            s.reset_retry_answer(cx);
                        }
                        revision = update.revision;
                        commentary_revision = update.commentary_revision;
                        if let Some(text) = update.commentary {
                            s.reading.live_commentary = text;
                            changed = true;
                        }
                        changed |= s.turn_bar.remote_activity != update.activity;
                        s.turn_bar.remote_activity = update.activity;
                        if !update.thought.is_empty() {
                            s.reading.live_summary.push_str(&update.thought);
                            changed = true;
                        }
                        if let Some(title) = update.title {
                            s.data.set_title(&key.1, &title, &s.question);
                            s.sync_active_workspace_summary();
                            s.notify_header(cx);
                            s.notify_sidebar(cx);
                        }
                        for tool in update.tools {
                            let state = match tool.state {
                                1 => report::State::Done,
                                2 => report::State::Failed,
                                3 => report::State::Unconfirmed,
                                _ => report::State::Running,
                            };
                            s.report.merge_details(
                                tool.id,
                                (report::Tool::Other, tool.label),
                                state,
                                tool.files,
                                tool.details,
                            );
                            s.views.note_report_changed();
                            changed = true;
                        }
                        if !update.text.is_empty() {
                            s.turn_bar.last_delta = Some(Instant::now());
                            if s.append_reply(&update.text, cx) {
                                changed = true;
                            }
                        }
                        if s.finalizing() && s.reading.has_uncommitted(s.partial.len()) {
                            s.flush_revealed(cx);
                            changed = true;
                        }
                        if changed {
                            s.notify_stream_progress(false, cx);
                        }
                        // Never resurrect a prompt dispatched while this read was in flight.
                        if shown == s.remote_card() && shown != update.current {
                            s.agents.approval = None;
                            s.form = None;
                            match update.card {
                                Some(agent::Card::Approval(a)) => s.agents.approval = Some(a),
                                Some(agent::Card::Form(f)) => s.form = Some(view::FormView::new(f)),
                                None => {}
                            }
                            cx.notify();
                        }
                    });
                    if more { 10 } else { 75 }
                } else {
                    350
                };
                executor.timer(Duration::from_millis(delay)).await;
            }
        })
        .detach();
    }

    fn remote_card(&self) -> Option<Uuid> {
        self.agents
            .approval
            .as_ref()
            .map(|a| a.id)
            .or_else(|| self.form.as_ref().map(view::FormView::id))
    }

    pub(crate) fn answer_background(
        &mut self,
        task: worker::Active,
        id: Uuid,
        answer: worker::Answer,
        cx: &mut Context<Self>,
    ) {
        let target = task.clone();
        let send = cx.background_spawn(async move { target.respond(id, answer) });
        cx.spawn(async move |this, cx| {
            let result = send.await;
            let _ = this.update(cx, |s, cx| {
                if s.data.background.as_ref() != Some(&task) {
                    return;
                }
                s.notice = match result {
                    Ok(true) => None,
                    Ok(false) => Some("请求已处理或已失效。".into()),
                    Err(_) => Some("未收到后台确认。请核对当前请求。".into()),
                };
                cx.notify();
            });
        })
        .detach();
    }

    fn background_finished(
        &mut self,
        key: &view::SessionKey,
        active: &worker::Active,
        outcome: Option<&'static str>,
        cx: &mut Context<Self>,
    ) {
        if self.is_current_session(key) && self.data.background.as_ref() == Some(active) {
            self.notice = outcome.map(String::from);
            self.agents.approval = None;
            self.form = None;
            self.reload_silent(false, cx);
            cx.notify();
        } else if let Some(parked) = self.sessions.get_mut(key)
            && parked.data.background.as_ref() == Some(active)
        {
            parked.notice = outcome.map(String::from);
            parked.agent.approval = None;
            parked.form = None;
            parked.data.background = None;
            parked.dirty_db = true;
            if parked.report_id == active.request_id() {
                parked.question.clear();
                parked.partial.clear();
                parked.reading.reset_drip_after_reload();
                parked.reply = cx.new(|cx| TextViewState::markdown("", cx));
            }
            self.sessions.evict_idle_overflow();
            self.notify_sidebar(cx);
            if self.workspace.as_ref().is_some_and(|ws| ws.root == key.0)
                && self.job.is_none()
                && !self.loading
                && !self.queue.editing
            {
                if self.is_scroll_active() {
                    self.reading.deferred_reload = true;
                } else {
                    self.reload_silent(false, cx);
                }
            }
        }
    }

    pub(crate) fn send(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.queue.in_editor() {
            self.save_queue_edit(window, cx);
            return;
        }
        if self.agents.draft_options.loading() {
            return;
        }
        if self.reading.finish_after_drain.is_some() {
            self.complete_drained_turn(cx);
        }
        if self.rename.is_some()
            || !self.active_surface().is_transcript()
            || self.agents.approval.is_some()
            || self.queue.editing
            || self.queue.steering
            || self.cancelling
            || self.data.pending
            || self.picking
        {
            return;
        }
        if !matches!(self.handoff, Handoff::Idle) {
            let text = self.input.read(cx).value().to_string();
            if !text.trim().is_empty() {
                self.handoff = Handoff::Submit {
                    text,
                    media: self.attachment.as_ref().map(|a| a.receipt("")),
                };
                self.notice =
                    Some("正在核对上一轮记录，完成后发送。修改草稿或切换会话可取消。".into());
                cx.notify();
            }
            return;
        }
        if self.loading {
            return;
        }
        if self.workspace.is_none() {
            self.choose(window, cx);
            return;
        };
        if self.job.is_none() && self.agents.setup_hint(&self.selected).is_some() {
            if !self.loading_changes {
                self.agents.panel = Some(view::Panel::Agents);
                cx.notify();
            }
            return;
        }
        let input = self.input.read(cx).value().to_string();
        if input.trim().is_empty() {
            self.input.update(cx, |i, cx| i.focus(window, cx));
            return;
        }
        if self.attachment.is_some()
            && serde_json::to_string(&input).is_ok_and(|json| json.len() > 2 * 1024 * 1024)
        {
            self.notice = Some("附件消息转义后过长，请缩短文字。".into());
            cx.notify();
            return;
        }
        if input.len() > 1024 * 1024 {
            self.notice = Some("单次输入最多 1 MiB，请改用工作区内的文件路径。".into());
            cx.notify();
            return;
        }
        if self.job.is_some() || self.has_queued() {
            let attachment = self.attachment.clone();
            self.enqueue_draft(input, attachment, window, cx);
            return;
        }
        let attachment = self.attachment.clone();
        self.launch_with_attachments(input, None, attachment, cx);
        if self.job.is_some() {
            self.input.update(cx, |i, cx| i.set_value("", window, cx));
            self.save_text(String::new(), cx);
        }
    }
    pub(crate) fn launch(&mut self, input: String, queued: Option<String>, cx: &mut Context<Self>) {
        let attachment = queued.is_none().then(|| self.attachment.clone()).flatten();
        self.launch_with_attachments(input, queued, attachment, cx);
    }

    pub(crate) fn launch_with_attachments(
        &mut self,
        input: String,
        queued: Option<String>,
        attachment: Option<crate::attachment::Attachments>,
        cx: &mut Context<Self>,
    ) {
        let Some(ws) = self.workspace.as_ref() else {
            return;
        };
        let ws_root = ws.root.clone();
        let Some(profile) = self.profile() else {
            self.notice = Some("找不到此会话的智能体，请检查智能体配置。".into());
            cx.notify();
            return;
        };
        let Some(program) = profile.program.clone() else {
            self.notice = Some(format!("未找到 {}，请安装后重新检测。", profile.label));
            cx.notify();
            return;
        };
        if let Err(message) = cx.global::<view::Tasks>().check(
            &ws.root,
            &self.selected,
            self.native_access(cx) != agent::NativeAccess::ReadOnly || !self.native(),
        ) {
            self.notice = Some(message.to_owned());
            cx.notify();
            return;
        }
        let id = queued.clone().unwrap_or_else(|| Uuid::new_v4().to_string());
        let label = profile.label.clone();
        let mut request = Request::for_profile(
            profile,
            program,
            self.db.clone(),
            ws,
            &self.selected,
            id,
            input.clone(),
        );
        if let Err(e) = request
            .apply_project(crate::project_env::for_session(cx, &ws_root, &self.selected).as_ref())
        {
            self.notice = Some(e.to_string());
            cx.notify();
            return;
        }
        self.freeze_inherited_settings(cx);
        if let Some(launch) = &mut request.acp {
            launch.auto = self.auto_once(cx);
            launch.selection = self.agents.choices.clone();
        }
        if queued.is_none() || attachment.is_some() {
            request.attachment = attachment;
            if let Some(media) = &request.attachment {
                cx.update_default_global::<crate::media_cache::Thumbnails, _>(|thumbs, _| {
                    for item in &media.0 {
                        if let Some(preview) = item.preview.clone() {
                            thumbs.put(item.snapshot.info().sha256.clone(), preview);
                        }
                    }
                });
                let cache_db = self.db.clone();
                let batch = media.clone();
                let pinned = self.queue.pinned_hashes();
                cx.background_spawn(async move {
                    crate::media_cache::store_batch(&cache_db, &batch, &pinned);
                })
                .detach();
            }
        }
        self.configure_turn(&mut request, cx);
        let id = request.id.clone();
        let direct_text = queued.is_none() && request.attachment.is_none();
        let question = request
            .attachment
            .as_ref()
            .map(|a| a.receipt(&input))
            .unwrap_or(input);
        let pool = cx.try_global::<AgentPool>().map(|p| p.0.clone());
        let Ok(locks) = worker::reserve(&request) else {
            self.notice = Some("当前会话已在其他窗口或后台运行，请稍后核对。".into());
            self.reload_silent(false, cx);
            cx.notify();
            return;
        };
        let (job, events) =
            match Job::submit_pooled(request, queued.is_some(), pool.as_ref(), |future| {
                cx.background_spawn(async move {
                    let _locks = locks;
                    future.await
                })
                .detach()
            }) {
                Err(e) => {
                    self.notice = Some(e.to_string());
                    cx.notify();
                    return;
                }
                Ok(pair) => pair,
            };
        let session_key = (ws_root, self.selected.clone());
        self.queue.steering = false;
        self.status = launch_status(&label, *job.activity.borrow());
        self.job = Some(job);
        self.reading.live_summary.clear();
        self.reading.live_commentary.clear();
        self.report_id = id;

        self.set_reply(cx.new(|cx| TextViewState::markdown("", cx)), cx);
        self.notice = None;
        if queued.is_none() {
            self.attachment = None;
        }
        self.turn_bar = view::TurnBar::start(direct_text);
        self.question = question;
        self.record_session_sent(&session_key.0, &session_key.1, &self.question.clone(), cx);
        let task_serial = self.track(cx);
        self.task_serial = task_serial;
        self.report = report::Report::default();
        self.tool_view = Default::default();
        self.partial = String::new();
        self.cancelling = false;
        self.agents.stop_note = None;
        self.start_reply(queued.is_some());
        if queued.is_none() {
            self.start_send_flight(self.report_id.clone(), cx);
        }
        self.watch_turn(session_key, task_serial, events, cx);
    }

    pub(crate) fn watch_turn(
        &self,
        session_key: view::SessionKey,
        task_serial: Option<usize>,
        mut events: tokio::sync::mpsc::Receiver<()>,
        cx: &mut Context<Self>,
    ) {
        let owner = self.window;
        cx.spawn(async move |this, cx| {
            // A window handoff changes only the recipient. The original worker
            // and its event stream keep running and are never submitted again.
            let route = |cx: &mut App| {
                task_serial
                    .and_then(|serial| cx.global::<view::Tasks>().route(serial))
                    .unwrap_or_else(|| (owner, this.clone()))
            };
            #[cfg(feature = "frame-profiler")]
            let baseline = owner.update(cx, |_, window, _| {
                window.reset_debug_frame_overlay_stats();
                window.frame_duration_snapshot()
            });
            let frame = ProgressFrame::default();
            // A single low-frequency timer per live turn, never per text delta.
            let executor = cx.background_executor().clone();
            let tick = || executor.timer(Duration::from_secs(5));
            let mut timer = tick();
            loop {
                tokio::select! {
                    biased;
                    event = events.recv() => if event.is_none() { break; },
                    _ = &mut timer => {
                        timer = tick();
                        let (window, target) = cx.update(route);
                        let _ = window.update(cx, |_, window, cx| {
                            if window.is_visible() && window.is_window_active() {
                                let _ = target.update(cx, |desk, cx| {
                                    if desk.is_current_session(&session_key) {
                                        desk.refresh_wait_clock(cx);
                                    }
                                });
                            }
                        });
                        continue;
                    }
                }
                if !frame.request() {
                    continue;
                }
                let pending = frame.clone();
                let (window, target) = cx.update(route);
                let key = session_key.clone();
                if window
                    .update(cx, |_, window, cx| {
                        let _ = target.update(cx, |desk, cx| {
                            if desk.frames.0.is_empty() {
                                schedule_progress_frame(cx.weak_entity(), window);
                            }
                            desk.frames.0.push_back((pending, key));
                        });
                    })
                    .is_err()
                {
                    let handled = cx.update(|cx| {
                        if crate::background_host::BackgroundHost::pump(&session_key, cx) {
                            frame.take();
                            true
                        } else {
                            false
                        }
                    });
                    if handled {
                        continue;
                    }
                    // Keep the workspace reserved until the cancelled worker has drained.
                    while events.recv().await.is_some() {}
                    break;
                }
            }
            // A hidden window can suspend frames. Finish drains the last batch
            // immediately and a late callback must not touch the next turn.
            frame.take();
            #[cfg(feature = "frame-profiler")]
            if let Ok(before) = baseline {
                let _ = owner.update(cx, |_, window, _| {
                    report_frames(before, window.frame_duration_snapshot());
                });
            }
            // The worker owns every sender. Closure also covers replay, setup
            // failures and tasks which produced no text at all.
            let (_, target) = cx.update(route);
            if target
                .update(cx, |desk, cx| {
                    desk.finish_turn_for(&session_key, task_serial, cx);
                    desk.finish_close(cx);
                })
                .is_err()
            {
                cx.update(|cx| {
                    if !crate::background_host::BackgroundHost::finish(
                        &session_key,
                        task_serial,
                        cx,
                    ) {
                        if let Some(serial) = task_serial {
                            view::Tasks::stop_tracking_task(serial, cx);
                        } else {
                            view::Tasks::stop_tracking(owner, cx);
                        }
                    }
                });
            }
        })
        .detach();
        cx.notify();
    }

    pub(crate) fn apply_progress(&mut self, cx: &mut Context<Self>) {
        let _ = self.apply_progress_slice(true, cx);
    }

    pub(crate) fn apply_progress_slice_for(
        &mut self,
        key: &view::SessionKey,
        bounded: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.is_current_session(key) {
            return self.apply_progress_slice(bounded, cx);
        }
        let auto_approve = self
            .sessions
            .get(key)
            .is_some_and(|parked| self.auto_once_for_parked(key, parked, cx));
        let Some(parked) = self.sessions.get_mut(key) else {
            return false;
        };
        drain_parked_progress(parked, &self.db, key, bounded, auto_approve, cx)
    }

    pub(crate) fn apply_progress_slice(&mut self, bounded: bool, cx: &mut Context<Self>) -> bool {
        if self.job.is_none() {
            return false;
        }
        let max_bytes = bounded.then_some(view::state::MAX_FRAME_TEXT_BYTES);
        if self.form.as_ref().is_some_and(view::FormView::closed) {
            self.form = None;
        }
        if self
            .agents
            .approval
            .as_ref()
            .is_some_and(|a| a.respond.is_closed())
        {
            self.agents.approval = None;
        }
        let Some(job) = &self.job else {
            return false;
        };
        let (update, more) = job.take_progress_bounded(
            self.form.is_none() && self.agents.approval.is_none(),
            max_bytes,
        );
        // Once a reply spans several rows, ordinary text no longer changes
        // the height of the question, status and tool summary at the top.
        if update.text.is_empty()
            || update.commentary.is_some()
            || !update.summary.is_empty()
            || update.report.is_some()
            || update.claimed.is_some()
            || !update.status.is_empty()
            || update.form.is_some()
            || update.approval.is_some()
        {
            let ix = self.data.turns.len();
            self.remeasure_header(ix);
            // A late usage snapshot or approval can update the footer
            // without producing another text delta.
            if update.text.is_empty()
                && let Some(last) = self.transcript_list.item_count().checked_sub(1)
                && last > self.reading.rows.first(ix)
            {
                self.transcript_list.remeasure_items(last..last + 1);
            }
        }
        self.reading.live_summary.push_str(&update.summary);
        let claimed_changed = update.claimed.is_some();
        let controls_changed = update.controls.is_some();
        let non_text_changed = update.commentary.is_some()
            || !update.summary.is_empty()
            || update.title.is_some()
            || update.form.is_some()
            || update.approval.is_some()
            || controls_changed
            || update.stop_note.is_some()
            || update.report.is_some()
            || !update.status.is_empty();
        if let Some(text) = update.commentary {
            self.reading.live_commentary = text;
        }
        if let Some(input) = update.claimed {
            self.question = input;
        }
        if let Some(title) = update.title {
            self.data.set_title(&self.selected, &title, &self.question);
            self.notify_header(cx);
            self.notify_sidebar(cx);
        }
        if let Some(form) = update.form {
            view::Tasks::alert(self.task_serial, agent::Phase::WaitingForInput, cx);
            self.form = Some(view::FormView::new(form));
        }
        if let Some(a) = update.approval {
            if !self.native()
                && self.auto_once(cx)
                && let Some(action) = view::client_auto_approve_action(&a)
            {
                let _ = a.respond.send(a.allow);
                self.status = format!("已自动同意本次 · {action}");
            } else {
                view::Tasks::alert(self.task_serial, agent::Phase::WaitingForApproval, cx);
                self.agents.approval = Some(a);
            }
        }
        if let Some(c) = update.controls {
            self.agents.draft_options = Default::default();
            self.agents.controls = c;
        }
        if let Some(n) = update.stop_note {
            self.agents.stop_note = Some(n);
        }
        if let Some(report) = update.report {
            self.report = report;
            self.views.note_report_changed();
        }
        if !update.status.is_empty() {
            self.status = update.status;
        }
        if update.replace_text {
            self.reset_retry_answer(cx);
        }
        let mut reveal_needs_timeline = update.replace_text;
        if !update.text.is_empty() {
            self.turn_bar.last_delta = Some(Instant::now());
            reveal_needs_timeline |= self.append_reply(&update.text, cx);
        }
        if self.finalizing() && self.reading.has_uncommitted(self.partial.len()) {
            self.flush_revealed(cx);
            reveal_needs_timeline = true;
        }
        self.maybe_save_live_checkpoint(update.replace_text, cx);
        if claimed_changed {
            cx.notify();
        } else if non_text_changed || reveal_needs_timeline || update.text.is_empty() {
            self.notify_stream_progress(controls_changed, cx);
        }
        more
    }

    fn maybe_save_live_checkpoint(&mut self, replaced: bool, cx: &mut Context<Self>) {
        let Some(ws) = &self.workspace else { return };
        if self.report_id.is_empty() {
            return;
        }
        let completed_tools = self
            .report
            .steps
            .iter()
            .filter(|s| s.state == report::State::Done)
            .count()
            + self.report.omitted;
        let cur_len = self.partial.len() + self.reading.live_summary.len() + completed_tools;
        if !replaced && (cur_len == 0 || cur_len == self.last_checkpoint_len) {
            return;
        }
        if self
            .last_checkpoint
            .is_some_and(|t| t.elapsed() < Duration::from_millis(400))
        {
            return;
        }
        self.last_checkpoint = Some(Instant::now());
        self.last_checkpoint_len = cur_len;
        let db = self.db.clone();
        let root = ws.root.clone();
        let topic = self.selected.clone();
        let cp = crate::checkpoint::LiveCheckpoint {
            request_id: self.report_id.clone(),
            question: self.question.clone(),
            partial: self.partial.clone(),
            thought: self.reading.live_summary.clone(),
            completed_tools,
            updated_ms: store::now_ms(),
        };
        cx.background_spawn(async move {
            crate::checkpoint::save(&db, &root, &topic, cp);
        })
        .detach();
    }

    pub(crate) fn finish_turn_for(
        &mut self,
        key: &view::SessionKey,
        serial: Option<usize>,
        cx: &mut Context<Self>,
    ) {
        if self.is_current_session(key) {
            self.finish_turn(serial, cx);
            return;
        }
        let auto_approve = self
            .sessions
            .get(key)
            .is_some_and(|parked| self.auto_once_for_parked(key, parked, cx));
        let Some(parked) = self.sessions.get_mut(key) else {
            if let Some(serial) = serial {
                view::Tasks::stop_tracking_task(serial, cx);
            }
            return;
        };
        let _ = drain_parked_progress(parked, &self.db, key, false, auto_approve, cx);
        let Some(job) = parked.job.take() else {
            return;
        };
        let serial = parked.task_serial.take().or(serial);
        parked.cancelling = false;
        parked.report.finish();
        parked.status.clear();
        let phase = job.observer().snapshot();
        parked.turn_bar.phase = Some(phase);
        let result = job.finish();
        if let Some(serial) = serial {
            view::Tasks::stop_tracking_task(serial, cx);
        } else {
            view::Tasks::stop_tracking(self.window, cx);
        }
        let completed = result.is_ok();
        let failed = result.is_err();
        parked.form = None;
        parked.agent.approval = None;
        parked.notice = result.err().or_else(|| parked.agent.stop_note.take());
        parked.queue.paused = true;
        parked.dirty_db = true;
        if completed {
            let db = self.db.clone();
            let k = key.clone();
            let req = parked.report_id.clone();
            if !req.is_empty() {
                cx.background_spawn(async move {
                    crate::checkpoint::clear(&db, &k.0, &k.1, Some(&req));
                })
                .detach();
            }
            parked.pending_completed_reload = true;
        }
        if !self.is_viewed_in_other_window(&key.0, &key.1, cx)
            && let Some(kind) = crate::unread_kind_for_phase(phase, failed)
        {
            cx.update_global::<Library, _>(|lib, _| {
                lib.mark_unread(&key.0, &key.1, kind, &self.db);
            });
        }
        if completed {
            self.reload_parked_after_finish(key.clone(), cx);
        }
        self.sessions.evict_idle_overflow();
        self.sessions.compact_cold_tier(cx);
        self.notify_sidebar(cx);
    }

    fn finish_turn(&mut self, serial: Option<usize>, cx: &mut Context<Self>) {
        let _ = self.apply_progress_slice(false, cx);
        let Some(job) = self.job.take() else {
            return;
        };
        let serial = self.task_serial.take().or(serial);
        self.cancelling = false;
        self.report.finish();
        self.status.clear();
        self.turn_bar.phase = Some(job.observer().snapshot());
        let result = job.finish();
        if let Some(serial) = serial {
            view::Tasks::stop_tracking_task(serial, cx);
        } else {
            view::Tasks::stop_tracking(self.window, cx);
        }
        let completed = result.is_ok();
        if completed
            && let Some(ws) = &self.workspace
            && !self.report_id.is_empty()
        {
            let db = self.db.clone();
            let root = ws.root.clone();
            let topic = self.selected.clone();
            let req = self.report_id.clone();
            cx.background_spawn(async move {
                crate::checkpoint::clear(&db, &root, &topic, Some(&req));
            })
            .detach();
        }
        self.last_checkpoint = None;
        self.last_checkpoint_len = 0;
        self.form = None;
        self.agents.approval = None;
        self.notice = result.err().or_else(|| self.agents.stop_note.take());
        if !completed || self.notice.is_some() {
            self.queue.pause_all();
        }
        self.finish_or_drain_reply(completed, cx);
        cx.notify();
    }
}

pub(crate) fn drain_parked_progress(
    parked: &mut view::ParkedSession,
    db: &std::path::Path,
    key: &view::SessionKey,
    bounded: bool,
    auto_approve: bool,
    cx: &mut App,
) -> bool {
    if parked.job.is_none() {
        return false;
    }
    let max_bytes = bounded.then_some(view::state::MAX_FRAME_TEXT_BYTES);
    if parked.form.as_ref().is_some_and(view::FormView::closed) {
        parked.form = None;
    }
    if parked
        .agent
        .approval
        .as_ref()
        .is_some_and(|a| a.respond.is_closed())
    {
        parked.agent.approval = None;
    }
    let Some(job) = &parked.job else {
        return false;
    };
    let (update, more) = job.take_progress_bounded(
        parked.form.is_none() && parked.agent.approval.is_none(),
        max_bytes,
    );
    if let Some(text) = update.commentary {
        parked.reading.live_commentary = text;
    }
    parked.reading.live_summary.push_str(&update.summary);
    if let Some(input) = update.claimed {
        parked.question = input;
    }
    if let Some(title) = update.title {
        parked.data.set_title(&key.1, &title, &parked.question);
    }
    if let Some(form) = update.form {
        view::Tasks::alert(parked.task_serial, agent::Phase::WaitingForInput, cx);
        parked.form = Some(view::FormView::new(form));
    }
    if let Some(a) = update.approval {
        if auto_approve && let Some(action) = view::client_auto_approve_action(&a) {
            let _ = a.respond.send(a.allow);
            parked.status = format!("已自动同意本次 · {action}");
        } else {
            view::Tasks::alert(parked.task_serial, agent::Phase::WaitingForApproval, cx);
            parked.agent.approval = Some(a);
        }
    }
    if let Some(c) = update.controls {
        parked.agent.draft_options = Default::default();
        parked.agent.controls = c;
    }
    if let Some(n) = update.stop_note {
        parked.agent.stop_note = Some(n);
    }
    if let Some(report) = update.report {
        parked.report = report;
    }
    if !update.status.is_empty() {
        parked.status = update.status;
    }
    if update.replace_text {
        parked.partial.clear();
        parked.reading.reset_live_answer();
        parked.reply = cx.new(|cx| TextViewState::markdown("", cx));
        parked.turn_bar.last_delta = None;
    }
    if !update.text.is_empty() {
        parked.turn_bar.last_delta = Some(Instant::now());
        parked.partial.push_str(&update.text);
    }
    if update.replace_text && !parked.report_id.is_empty() {
        let (db, key) = (db.to_owned(), key.clone());
        let cp = crate::checkpoint::LiveCheckpoint {
            request_id: parked.report_id.clone(),
            question: parked.question.clone(),
            partial: parked.partial.clone(),
            thought: parked.reading.live_summary.clone(),
            completed_tools: parked
                .report
                .steps
                .iter()
                .filter(|s| s.state == report::State::Done)
                .count()
                + parked.report.omitted,
            updated_ms: store::now_ms(),
        };
        cx.background_spawn(async move {
            crate::checkpoint::save(&db, &key.0, &key.1, cp);
        })
        .detach();
    }
    more
}

// GPUI's histograms are cumulative per window. Exclude startup and previous
// turns without measuring every delta or recording any conversation content.
#[cfg(feature = "frame-profiler")]
fn report_frames(before: FrameDurationSnapshot, after: FrameDurationSnapshot) {
    for frames in &after.by_refresh_interval {
        let delta = before
            .by_refresh_interval
            .iter()
            .find(|old| old.refresh_interval == frames.refresh_interval)
            .map(|old| frames.since(old));
        let frames = delta.as_ref().unwrap_or(frames);
        if frames.frames_drawn > 0 {
            eprintln!(
                "[ForgeDesk] refresh={:?} on_time={} late={} missed={} unmeasured={}",
                frames.refresh_interval,
                frames.frames_on_time,
                frames.frames_late,
                frames.missed_refreshes,
                frames.frames_unmeasured
            );
            if !frames.work.is_empty() {
                let ms = |q| frames.work.value_at_quantile(q) as f64 / 1_000_000.0;
                eprintln!(
                    "[ForgeDesk] work_to_submit n={} p50={:.2}ms p95={:.2}ms p99={:.2}ms",
                    frames.work.len(),
                    ms(0.50),
                    ms(0.95),
                    ms(0.99)
                );
            }
        }
    }
    for (metric, start, mut samples) in [
        (
            "dirty_to_present",
            before.dirty_to_present_histogram,
            after.dirty_to_present_histogram,
        ),
        (
            "draw",
            before.draw_duration_histogram,
            after.draw_duration_histogram,
        ),
        (
            "present_interval",
            before.present_interval_histogram,
            after.present_interval_histogram,
        ),
    ] {
        if samples.subtract(start).is_err() || samples.is_empty() {
            eprintln!("[ForgeDesk] {metric} no samples");
            continue;
        }
        let ms = |q| samples.value_at_quantile(q) as f64 / 1_000_000.0;
        eprintln!(
            "[ForgeDesk] {metric} n={} p50={:.2}ms p95={:.2}ms p99={:.2}ms",
            samples.len(),
            ms(0.50),
            ms(0.95),
            ms(0.99)
        );
    }
}

#[cfg(test)]
mod frame_tests {
    use super::{ProgressFrame, ProgressFrames};
    use crate::view::state::FrameBudget;
    use std::time::Duration;

    #[test]
    fn one_window_budget_rotates_busy_sessions_and_skips_finished_jobs() {
        let mut frames = ProgressFrames::default();
        for name in ["a", "done", "b", "c"] {
            let ticket = ProgressFrame::default();
            if name != "done" {
                assert!(ticket.request());
            }
            frames.0.push_back((ticket, ("root".into(), name.into())));
        }
        let mut visits = Vec::new();
        for _ in 0..4 {
            frames.drain(FrameBudget::with_limit(Duration::ZERO), |key| {
                visits.push(key.1.clone());
                true
            });
        }
        assert_eq!(visits, ["a", "b", "c", "a"]);
        frames.drain(FrameBudget::with_limit(Duration::from_secs(1)), |_| false);
        assert!(frames.0.is_empty());
    }

    #[test]
    fn a_burst_schedules_one_drain_until_the_next_frame() {
        let frame = ProgressFrame::default();
        for _ in 0..120 {
            assert!(frame.request());
            let callback = frame.clone();
            for _ in 0..100 {
                assert!(!frame.request());
            }
            assert!(callback.take());
        }
    }

    #[test]
    fn finishing_before_a_frame_invalidates_only_that_turn() {
        let first = ProgressFrame::default();
        assert!(first.request());
        let late = first.clone();
        assert!(first.take());
        let next = ProgressFrame::default();
        assert!(next.request());
        assert!(!late.take());
        assert!(next.take());
    }
}
