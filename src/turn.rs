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

impl Desk {
    pub(crate) fn cancel_turn(&mut self, cx: &mut Context<Self>) {
        if let Some(job) = &self.job {
            self.cancelling = true;
            self.queue.paused = true;
            job.cancel();
            cx.notify();
        }
    }

    pub(crate) fn send(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.rename.is_some()
            || self.workspace_panel
            || self.form.is_some()
            || self.agents.approval.is_some()
            || self.queue.editing
            || self.queue.steering
            || self.cancelling
            || self.loading
            || self.data.pending
            || self.picking
            || self.agents.panel.is_some()
            || self.changes.is_some()
        {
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
        if let Some(launch) = &mut request.acp {
            launch.auto = self.agents.auto;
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
        let (job, mut events) = match Job::submit(request, queued.is_some(), |future| {
            cx.background_spawn(future).detach()
        }) {
            Err(e) => {
                self.notice = Some(e.to_string());
                cx.notify();
                return;
            }
            Ok(pair) => pair,
        };
        self.queue.steering = false;
        self.job = Some(job);
        self.report_id = id;
        let owner = self.window;
        self.reply = cx.new(|cx| TextViewState::markdown("", cx));
        self.notice = None;
        if queued.is_none() {
            self.attachment = None;
        }
        self.turn_bar = view::TurnBar::start(direct_text);
        self.question = question;
        self.track(cx);
        self.report = report::Report::default();
        self.tool_view = Default::default();
        self.partial = String::new();
        self.cancelling = false;
        self.agents.stop_note = None;
        self.status = format!("正在连接 {label}");
        self.start_reply(queued.is_some());
        cx.spawn(async move |this, cx| {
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
                let target = this.clone();
                if owner
                    .update(cx, |_, window, _| {
                        window.on_next_frame(move |_, cx| {
                            if pending.take() {
                                let _ = target.update(cx, |desk, cx| desk.apply_progress(cx));
                            }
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
            if this.update(cx, |desk, cx| desk.finish_turn(cx)).is_err() {
                cx.update(|cx| view::Tasks::stop_tracking(owner, cx));
            }
        })
        .detach();
        cx.notify();
    }

    pub(crate) fn apply_progress(&mut self, cx: &mut Context<Self>) {
        let Some(job) = &self.job else { return };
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
        let update = job.take_progress(self.form.is_none() && self.agents.approval.is_none());
        // Once a reply spans several rows, ordinary text no longer changes
        // the height of the question, status and tool summary at the top.
        if update.text.is_empty()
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
        if let Some(input) = update.claimed {
            self.question = input;
        }
        if let Some(form) = update.form {
            self.form = Some(view::FormView::new(form));
        }
        if let Some(a) = update.approval {
            self.agents.approval = Some(a);
        }
        if let Some(c) = update.controls {
            self.agents.controls = c;
        }
        if let Some(n) = update.stop_note {
            self.agents.stop_note = Some(n);
        }
        if let Some(report) = update.report {
            self.report = report;
        }
        if !update.status.is_empty() {
            self.status = update.status;
        }
        if !update.text.is_empty() {
            self.turn_bar.last_delta = Some(Instant::now());
            self.append_reply(&update.text, cx);
        }
        cx.notify();
    }

    fn finish_turn(&mut self, cx: &mut Context<Self>) {
        self.apply_progress(cx);
        let Some(job) = self.job.take() else {
            return;
        };
        self.cancelling = false;
        self.report.finish();
        self.status.clear();
        self.turn_bar.phase = Some(job.observer().snapshot());
        let result = job.finish();
        view::Tasks::stop_tracking(self.window, cx);
        let completed = result.is_ok();
        self.form = None;
        self.agents.approval = None;
        self.notice = result.err().or_else(|| self.agents.stop_note.take());
        if !completed || self.notice.is_some() {
            self.queue.paused = true;
        }
        if self.queue.editing {
            self.queue.reload_after = Some(completed);
        } else {
            self.reload(completed, cx);
        }
        cx.notify();
    }
}

// GPUI's histograms are cumulative per window. Exclude startup and previous
// turns without measuring every delta or recording any conversation content.
#[cfg(feature = "frame-profiler")]
fn report_frames(before: FrameDurationSnapshot, after: FrameDurationSnapshot) {
    for (metric, start, mut samples) in [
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
    use super::ProgressFrame;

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
