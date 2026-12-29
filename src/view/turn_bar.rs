use super::{tasks::PhaseDisplay, *};
use crate::agent::Phase;

// The transcript keeps the last unsaved row until the next launch or topic change.
#[derive(Default)]
pub(crate) struct TurnBar {
    pub(crate) last_delta: Option<std::time::Instant>,
    pub(crate) phase: Option<Phase>,
    pub(crate) remote_activity: crate::agent::Activity,
    direct_text: bool,
    receipt: Option<&'static str>,
    lookup: Option<Task<()>>,
}

impl TurnBar {
    pub(crate) fn start(direct_text: bool) -> Self {
        Self {
            direct_text,
            ..Self::default()
        }
    }

    pub(crate) fn clear_receipt(&mut self) {
        self.receipt = None;
        self.lookup = None;
    }

    fn can_restore(&self, data: &Snapshot) -> bool {
        self.direct_text
            && matches!(self.phase, Some(Phase::Cancelled | Phase::SetupFailed))
            && !data.pending
            && data.queued.is_empty()
    }
}

fn waiting_label(seconds: u64, retry: Option<u32>) -> String {
    match retry {
        Some(n) => format!("智能体正在重试 · 第 {n} 次 · 本轮 {seconds} 秒"),
        None if seconds >= 30 => {
            format!("等待首条回复 · 本轮 {seconds} 秒 · 尚未收到内容，可检查网络或代理")
        }
        None if seconds >= 5 => format!("等待首条回复 · 本轮 {seconds} 秒"),
        None => "等待回复".into(),
    }
}

impl Desk {
    /// A completed native turn cannot accept more edits or an interrupt.
    /// Keep its workspace claim until the durable receipt has settled.
    pub(crate) fn finalizing(&self) -> bool {
        let activity = self.job.as_ref().map(|j| *j.activity.borrow()).or_else(|| {
            self.data
                .background
                .as_ref()
                .map(|_| self.turn_bar.remote_activity)
        });
        activity == Some(crate::agent::Activity::Finalizing)
    }

    fn check_current_receipt(&mut self, cx: &mut Context<Self>) {
        let Some(ws) = &self.workspace else { return };
        let root = ws.root.clone();
        let db = self.db.clone();
        let topic = self.selected.clone();
        let request = self.report_id.clone();
        let lookup = cx.background_spawn(async move {
            store::receipt(&db, &root, &topic, &request)
                .unwrap_or("读取失败，请检查本地会话数据库。")
        });
        // Dropping this task on a topic change or a new launch discards late results.
        self.turn_bar.lookup = Some(cx.spawn(async move |this, cx| {
            let receipt = lookup.await;
            let _ = this.update(cx, |s, cx| {
                s.turn_bar.receipt = Some(receipt);
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn restore_cancelled(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.turn_bar.can_restore(&self.data)
            || self.composer_blocked()
            || self.job.is_some()
            || self.attachment.is_some()
            || !self.input.read(cx).value().is_empty()
        {
            return;
        }
        self.input.update(cx, |input, cx| {
            input.set_value(self.question.clone(), window, cx);
            input.focus(window, cx);
        });
        self.turn_bar.direct_text = false;
        cx.notify();
    }

    fn before_first_content(&self) -> bool {
        self.partial.is_empty()
            && self.report.steps.is_empty()
            && self.reading.live_summary.is_empty()
            && self.reading.live_commentary.is_empty()
    }

    pub(crate) fn refresh_wait_clock(&mut self, cx: &mut Context<Self>) {
        let Some(job) = &self.job else { return };
        if self.cancelling
            || self.agents.approval.is_some()
            || self.form.is_some()
            || job.phase() != Phase::Executing
        {
            return;
        }
        if !self.before_first_content()
            && !matches!(*job.activity.borrow(), crate::agent::Activity::Retrying(_))
        {
            return;
        }
        if self.follows_reply() {
            self.notify_timeline(cx);
        } else {
            self.notify_composer(cx);
        }
    }

    pub(crate) fn progress_label(&self) -> String {
        let live = self.job.is_some() || self.data.background.is_some();
        if !live {
            self.turn_bar
                .phase
                .map_or("未完成", PhaseDisplay::label)
                .to_owned()
        } else if self.cancelling {
            "正在等待停止确认…".into()
        } else if self.agents.approval.is_some() {
            "等待审批".into()
        } else if self.form.is_some() {
            "等待回答".into()
        } else if self.finalizing() {
            "正在收尾".into()
        } else if let Some(job) = &self.job
            && job.phase() == Phase::Executing
            && let crate::agent::Activity::Retrying(n) = *job.activity.borrow()
        {
            waiting_label(job.started.elapsed().as_secs(), Some(n))
        } else if let Some((count, name)) = self.report.running_tools() {
            if !self.report.incomplete {
                format!("{count} 个工具进行中 · {name}")
            } else {
                format!("工具进行中 · {name}")
            }
        } else if let Some(job) = &self.job
            && job.phase() == Phase::Executing
        {
            match *job.activity.borrow() {
                crate::agent::Activity::Thinking => "正在思考".into(),
                crate::agent::Activity::Replying => "正在回复".into(),
                crate::agent::Activity::Waiting if self.before_first_content() => {
                    waiting_label(job.started.elapsed().as_secs(), None)
                }
                activity => activity
                    .label(Phase::Executing)
                    .unwrap_or("等待回复")
                    .into(),
            }
        } else if self.data.background.is_some()
            && self.turn_bar.remote_activity != crate::agent::Activity::Waiting
        {
            self.turn_bar
                .remote_activity
                .label(Phase::Executing)
                .unwrap_or("后台执行中")
                .into()
        } else if self.partial.is_empty() {
            if self.status.is_empty() {
                "等待回复".into()
            } else {
                self.status.clone()
            }
        } else {
            "正在回复".into()
        }
    }

    pub(super) fn turn_status(&self, cx: &Context<Self>) -> impl IntoElement {
        let live = self.job.is_some() || self.data.background.is_some();
        let checking = self.turn_bar.lookup.is_some() && self.turn_bar.receipt.is_none();
        let status = self.progress_label();
        v_flex()
            .gap_1()
            .text_size(px(12.))
            .text_color(rgb(palette().muted))
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        div()
                            .size(px(6.))
                            .rounded_full()
                            .bg(rgb(if live && !self.cancelling {
                                palette().success
                            } else {
                                palette().accent
                            })),
                    )
                    .child(div().flex_1().min_w_0().truncate().child(status))
                    .child(
                        Button::new("turn-start")
                            .small()
                            .ghost()
                            .label("本轮开头")
                            .tooltip("定位当前提问和工具记录")
                            .on_click(cx.listener(|s, _, _, cx| {
                                s.show_row(s.reading.rows.first(s.data.turns.len()));
                                s.notify_timeline(cx);
                            })),
                    )
                    .when(
                        !live && self.turn_bar.phase != Some(Phase::SetupFailed),
                        |el| {
                            el.child(
                                Button::new("turn-receipt")
                                    .small()
                                    .ghost()
                                    .disabled(checking)
                                    .label(if checking {
                                        "正在读取…"
                                    } else if self.turn_bar.receipt.is_some() {
                                        "收起回执"
                                    } else {
                                        "查看回执"
                                    })
                                    .on_click(cx.listener(|s, _, _, cx| {
                                        if s.turn_bar.receipt.take().is_some() {
                                            s.turn_bar.lookup = None;
                                            cx.notify();
                                        } else {
                                            s.check_current_receipt(cx);
                                        }
                                    })),
                            )
                        },
                    )
                    .when(!live && self.turn_bar.can_restore(&self.data), |el| {
                        el.child(
                            Button::new("restore-cancelled")
                                .small()
                                .outline()
                                .label("放回草稿")
                                .disabled(
                                    self.composer_blocked()
                                        || self.attachment.is_some()
                                        || !self.input.read(cx).value().is_empty(),
                                )
                                .tooltip("仅将原提问放入空输入框，不会发送。请先核对已产生的变更。")
                                .on_click(cx.listener(|s, _, w, cx| s.restore_cancelled(w, cx))),
                        )
                    }),
            )
            .when_some(self.turn_bar.receipt, |el, text| {
                el.child(format!("本地回执 · {text}"))
            })
    }
}

#[cfg(test)]
mod tests {
    use super::{Phase, Snapshot, TurnBar};

    #[test]
    fn silence_does_not_imply_a_retry() {
        assert_eq!(super::waiting_label(1, None), "等待回复");
        assert!(super::waiting_label(30, None).contains("尚未收到"));
        assert!(!super::waiting_label(60, None).contains("重试"));
        assert!(super::waiting_label(45, Some(3)).contains("第 3 次"));
    }

    #[test]
    fn restore_requires_confirmed_cancellation_without_other_deliveries() {
        let mut data = Snapshot::default();
        let mut bar = TurnBar::start(true);
        assert!(!bar.can_restore(&data));
        for phase in [
            Phase::Stopping,
            Phase::CheckReceipt,
            Phase::Completed,
            Phase::Replayed,
        ] {
            bar.phase = Some(phase);
            assert!(!bar.can_restore(&data));
        }
        bar.phase = Some(Phase::SetupFailed);
        assert!(bar.can_restore(&data));
        bar.phase = Some(Phase::Cancelled);
        assert!(bar.can_restore(&data));
        data.pending = true;
        assert!(!bar.can_restore(&data));
        data.pending = false;
        data.queued.push("next".into());
        assert!(!bar.can_restore(&data));
        data.queued.clear();
        bar.direct_text = false;
        assert!(!bar.can_restore(&data));
    }
}
