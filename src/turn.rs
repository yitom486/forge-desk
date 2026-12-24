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

pub(crate) fn launch_status(label: &str, warm: bool) -> String {
    if warm {
        format!("正在发送给 {label}")
    } else {
        format!("正在连接 {label}")
    }
}

impl Desk {
    pub(crate) fn cancel_turn(&mut self, cx: &mut Context<Self>) {
        if let Some(job) = &self.job {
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
            || !self.data.queued.is_empty()
            || self.attachment.is_some()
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
        let Some(program) = profile.program.clone() else {
            self.notice = Some("未找到智能体程序。".into());
            cx.notify();
            return;
        };
        if let Err(e) = cx.global::<view::Tasks>().check(
            &ws.root,
            &self.selected,
            self.agent_write || !self.native(),
        ) {
            self.notice = Some(e.into());
            cx.notify();
            return;
        }
        let text = self.input.read(cx).value().to_string();
        if text.trim().is_empty() {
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
        if let Err(e) = request
            .apply_project(crate::project_env::for_session(cx, &ws.root, &self.selected).as_ref())
        {
            self.notice = Some(e.to_string());
            cx.notify();
            return;
        }
        if let Some(launch) = &mut request.acp {
            launch.auto = self.auto_once(cx);
            launch.selection = self.agents.choices.clone();
        }
        request.plan = self.agents.plan;
        request.ask = self.native() && self.agents.ask;
        request.write = self.agent_write;
        request.selection = self.model_selection(cx);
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
                        if s.input.read(cx).value().as_ref() == text.as_str() {
                            s.input.update(cx, |i, cx| i.set_value("", w, cx));
                            s.save_text(String::new(), cx);
                        }
                        s.notice = None;
                        s.data.pending = true;
                        s.data.background = Some(active.clone());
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
            loop {
                // Off-screen sessions need only the lease. Resuming the UI pulls
                // exactly the missing UTF-8 suffix from the original worker.
                let Ok(cursor) = this.update(cx, |s, _| {
                    (s.is_current_session(&key) && s.data.background.as_ref() == Some(&active))
                        .then(|| {
                            let initial =
                                s.report_id != active.request_id() || s.question.is_empty();
                            (
                                if initial { 0 } else { s.partial.len() },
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
                        let update = cursor.and_then(|(offset, initial, shown)| {
                            task.read(offset, initial, shown).ok()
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
                let delay = if let (Some(update), Some((offset, initial, shown))) = (update, cursor)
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
                            s.partial.clear();
                            s.report_id = active.request_id();
                            s.set_reply(cx.new(|cx| TextViewState::markdown("", cx)), cx);
                            s.turn_bar = view::TurnBar::start(false);
                            s.status = "后台执行中".into();
                            s.start_reply(true);
                            cx.notify();
                        }
                        if !update.text.is_empty() {
                            s.turn_bar.last_delta = Some(Instant::now());
                            if s.append_reply(&update.text, cx) {
                                s.notify_stream_progress(false, cx);
                            }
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
        if self.job.is_some() || !self.data.queued.is_empty() {
            if self.attachment.is_some() {
                self.notice = Some("带附件的任务请在队列清空后发送。".into());
                cx.notify();
                return;
            }
            self.edit_queue(Some(input), window, cx);
            return;
        }
        self.launch(input, None, cx);
        if self.job.is_some() {
            self.input.update(cx, |i, cx| i.set_value("", window, cx));
            self.save_text(String::new(), cx);
        }
    }
    pub(crate) fn launch(&mut self, input: String, queued: Option<String>, cx: &mut Context<Self>) {
        let Some(ws) = self.workspace.as_ref() else {
            return;
        };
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
            self.agent_write || self.agents.ask || !self.native(),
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
            .apply_project(crate::project_env::for_session(cx, &ws.root, &self.selected).as_ref())
        {
            self.notice = Some(e.to_string());
            cx.notify();
            return;
        }
        if let Some(launch) = &mut request.acp {
            launch.auto = self.auto_once(cx);
            launch.selection = self.agents.choices.clone();
        }
        if queued.is_none() {
            request.attachment = self.attachment.clone();
        }
        request.plan = self.agents.plan;
        request.write = self.agent_write;
        request.ask = self.native() && self.agents.ask;
        request.selection = self.model_selection(cx);
        let id = request.id.clone();
        let direct_text = queued.is_none() && request.attachment.is_none();
        let question = request
            .attachment
            .as_ref()
            .map(|a| a.receipt(&input))
            .unwrap_or(input);
        let pool = cx.try_global::<AgentPool>().map(|p| p.0.clone());
        let warm = pool.as_ref().is_some_and(|p| p.has_warm(&request.key));
        let Ok(locks) = worker::reserve(&request) else {
            self.notice = Some("无法锁定会话或写入目录，请检查其他窗口和后台任务。".into());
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
        let session_key = (ws.root.clone(), self.selected.clone());
        self.queue.steering = false;
        self.job = Some(job);
        self.reading.live_summary.clear();
        self.report_id = id;

        self.set_reply(cx.new(|cx| TextViewState::markdown("", cx)), cx);
        self.notice = None;
        if queued.is_none() {
            self.attachment = None;
        }
        self.turn_bar = view::TurnBar::start(direct_text);
        self.question = question;
        let task_serial = self.track(cx);
        self.task_serial = task_serial;
        self.report = report::Report::default();
        self.tool_view = Default::default();
        self.partial = String::new();
        self.cancelling = false;
        self.agents.stop_note = None;
        self.status = launch_status(&label, warm);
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
            while events.recv().await.is_some() {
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
                    if let Some(serial) = task_serial {
                        view::Tasks::stop_tracking_task(serial, cx);
                    } else {
                        view::Tasks::stop_tracking(owner, cx);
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
        let Some(parked) = self.sessions.get_mut(key) else {
            return false;
        };
        drain_parked_progress(parked, &key.1, bounded, cx)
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
        let non_text_changed = !update.summary.is_empty()
            || update.title.is_some()
            || update.form.is_some()
            || update.approval.is_some()
            || controls_changed
            || update.stop_note.is_some()
            || update.report.is_some()
            || !update.status.is_empty();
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
            view::Tasks::alert(self.task_serial, agent::Phase::WaitingForApproval, cx);
            self.agents.approval = Some(a);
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
        let mut reveal_needs_timeline = false;
        if !update.text.is_empty() {
            self.turn_bar.last_delta = Some(Instant::now());
            reveal_needs_timeline = self.append_reply(&update.text, cx);
        }
        if claimed_changed {
            cx.notify();
        } else if non_text_changed || reveal_needs_timeline || update.text.is_empty() {
            self.notify_stream_progress(controls_changed, cx);
        }
        more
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
        let Some(parked) = self.sessions.get_mut(key) else {
            if let Some(serial) = serial {
                view::Tasks::stop_tracking_task(serial, cx);
            }
            return;
        };
        let _ = drain_parked_progress(parked, &key.1, false, cx);
        let Some(job) = parked.job.take() else {
            return;
        };
        let serial = parked.task_serial.take().or(serial);
        parked.cancelling = false;
        parked.report.finish();
        parked.status.clear();
        parked.turn_bar.phase = Some(job.observer().snapshot());
        let result = job.finish();
        if let Some(serial) = serial {
            view::Tasks::stop_tracking_task(serial, cx);
        } else {
            view::Tasks::stop_tracking(self.window, cx);
        }
        let completed = result.is_ok();
        parked.form = None;
        parked.agent.approval = None;
        parked.notice = result.err().or_else(|| parked.agent.stop_note.take());
        parked.queue.paused = true;
        parked.dirty_db = true;
        if completed {
            parked.pending_completed_reload = true;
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
        self.form = None;
        self.agents.approval = None;
        self.notice = result.err().or_else(|| self.agents.stop_note.take());
        if !completed || self.notice.is_some() {
            self.queue.paused = true;
        }
        self.finish_or_drain_reply(completed, cx);
        cx.notify();
    }
}

fn drain_parked_progress(
    parked: &mut view::ParkedSession,
    topic: &str,
    bounded: bool,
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
    parked.reading.live_summary.push_str(&update.summary);
    if let Some(input) = update.claimed {
        parked.question = input;
    }
    if let Some(title) = update.title {
        parked.data.set_title(topic, &title, &parked.question);
    }
    if let Some(form) = update.form {
        view::Tasks::alert(parked.task_serial, agent::Phase::WaitingForInput, cx);
        parked.form = Some(view::FormView::new(form));
    }
    if let Some(a) = update.approval {
        view::Tasks::alert(parked.task_serial, agent::Phase::WaitingForApproval, cx);
        parked.agent.approval = Some(a);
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
    if !update.text.is_empty() {
        parked.turn_bar.last_delta = Some(Instant::now());
        parked.partial.push_str(&update.text);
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
