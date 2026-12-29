//! TurnForge owns delivery and receipts. GPUI gets coalesced updates and a single result.
pub mod acp;
mod activity;
pub mod dispatch;
mod events;
pub(crate) use activity::Activity;
mod forms;
mod native;
use crate::interaction::{Approval, Controls, Form};
use crate::report::{Report, Selection};
pub(crate) use forms::{AnswerPort, Card, DecisionPort};
pub(crate) use native::discover;
use std::{
    collections::VecDeque,
    path::PathBuf,
    sync::{Arc, Mutex},
};
use tokio::sync::mpsc;
#[cfg(test)]
pub(crate) use turnforge::native::PoolConfig;
pub(crate) use turnforge::native::{Phase, SessionPool, TurnObserver};
use turnforge::{
    Harness, Key,
    native::{
        Agent, CancelHandle, ClientError, Error, Scope, Stop, Submission, codex, mcp::McpServer,
    },
};

#[derive(Default)]
pub struct Progress {
    pub form: Option<Form>,
    pub claimed: Option<String>,
    pub title: Option<String>,
    pub status: String,
    pub text: String,
    /// First slice of a replacement after a native retry, even if empty.
    pub replace_text: bool,
    pub summary: String,
    pub commentary: Option<String>,
    consumed: usize,
    report_dirty: bool,
    pub report: Option<Report>,
    pub approval: Option<Approval>,
    pub controls: Option<Controls>,
    pub stop_note: Option<String>,
}
// Coalesce wakeups, never text. A synchronous Codex callback must not
// block waiting for the UI, including when the window is closing.
#[derive(Clone)]
struct Feed {
    pending: Arc<Mutex<Progress>>,
    wake: mpsc::Sender<()>,
    cards: Arc<Mutex<VecDeque<forms::Card>>>,
}

impl Feed {
    fn card(&self, card: forms::Card) {
        let mut cards = self.cards.lock().unwrap();
        cards.retain(|c| !c.closed());
        cards.push_back(card);
        let _ = self.wake.try_send(());
    }
    fn observe(&self, change: impl FnOnce(&mut Report)) {
        // Fold bursts in place. Snapshot once per UI drain, not per tool event.
        self.update(|p| {
            change(p.report.get_or_insert_with(Report::default));
            p.report_dirty = true;
        });
    }
    fn update(&self, write: impl FnOnce(&mut Progress)) {
        write(&mut self.pending.lock().unwrap());
        let _ = self.wake.try_send(());
    }
}

/// The permission requested for one Codex session. ACP negotiates independently.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) enum NativeAccess {
    #[default]
    ReadOnly,
    ReadAsk,
    Workspace,
    WorkspaceAsk,
    Full,
}
impl NativeAccess {
    pub(crate) fn restricted(write: bool, ask: bool) -> Self {
        match (write, ask) {
            (false, false) => Self::ReadOnly,
            (false, true) => Self::ReadAsk,
            (true, false) => Self::Workspace,
            (true, true) => Self::WorkspaceAsk,
        }
    }
    pub(crate) fn writes(self) -> bool {
        matches!(self, Self::Workspace | Self::WorkspaceAsk | Self::Full)
    }
    pub(crate) fn asks(self) -> bool {
        matches!(self, Self::ReadAsk | Self::WorkspaceAsk)
    }
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::ReadOnly => "只读",
            Self::ReadAsk => "只读 · 询问",
            Self::Workspace => "工作区可写",
            Self::WorkspaceAsk => "可写 · 询问",
            Self::Full => "完全访问",
        }
    }
}

pub struct Request {
    pub attachment: Option<crate::attachment::Attachments>,
    pub db: PathBuf,
    pub account: Option<String>,
    pub cwd: PathBuf,
    pub key: Key,
    pub program: PathBuf,
    pub acp: Option<acp::Launch>,
    pub servers: Vec<McpServer>,
    pub environment: crate::project_env::Env,
    pub(crate) access: NativeAccess,
    pub plan: bool,
    pub selection: Option<Selection>,
    pub input: String,
    pub id: String,
}
impl Request {
    pub fn for_profile(
        profile: &crate::profiles::Profile,
        program: PathBuf,
        db: PathBuf,
        ws: &crate::store::Workspace,
        topic: &str,
        id: String,
        input: String,
    ) -> Self {
        Self {
            account: profile.account_for(topic),
            acp: (!profile.native()).then(|| acp::Launch {
                agent: profile.id.clone(),
                builtin: profile.builtin.map(str::to_owned),
                args: profile.args.clone(),
                ..Default::default()
            }),
            cwd: ws.root.clone(),
            key: ws.key(topic),
            servers: profile.servers.clone(),
            environment: Default::default(),
            program,
            db,
            id,
            input,
            attachment: None,
            plan: false,
            access: NativeAccess::ReadOnly,
            selection: None,
        }
    }

    pub fn apply_project(
        &mut self,
        grant: Option<&crate::project_env::Grant>,
    ) -> anyhow::Result<()> {
        if grant.is_some() {
            let config = crate::project_env::active(&self.cwd, grant)?;
            config.merge(
                self.acp.as_ref().map_or("codex", |a| a.agent.as_str()),
                &mut self.servers,
            );
            self.environment = config.env;
        }
        Ok(())
    }

    fn scope(&self) -> Scope<'_> {
        self.account
            .as_deref()
            .map_or(Scope::LegacyForgeDesk, Scope::Account)
    }
    pub fn enqueue(&self) -> Result<(), Error> {
        if self.attachment.is_some() {
            return Err(Error::QueueChanged);
        }
        let agent = self.agent()?;
        dispatch::enqueue(&self.db, &self.key, agent.profile(), &self.id, &self.input)
    }
    pub(crate) fn agent(&self) -> Result<Agent, Error> {
        match &self.acp {
            Some(launch) => launch.agent(self),
            None => native::agent(self),
        }?
        .with_environment(&self.environment)
    }
}

fn note(stop: Stop) -> String {
    match stop {
        Stop::EndTurn | Stop::Replay => "",
        Stop::NoText => "智能体已结束本轮，未返回文本。",
        Stop::Refusal => "智能体拒绝继续，本轮未进入其上下文。",
        Stop::MaxTokens => "达到输出令牌上限，回复可能不完整。",
        Stop::MaxTurnRequests => "达到本轮调用上限，任务可能未完成。",
    }
    .into()
}
fn explain(e: Error) -> String {
    match e {
        Error::Client(ClientError::Cancelled) | Error::Ledger(turnforge::Error::Cancelled) => {
            "已停止。已经写入的文件会保留。".into()
        }
        Error::Client(ClientError::CancelUnconfirmed) => {
            "无法确认停止，请检查工作区和原智能体会话。".into()
        }
        Error::Client(ClientError::UnsupportedBlock(_) | ClientError::UnconfirmedBlock(_)) => {
            "当前智能体或模型未确认支持该附件，已停止发送。".into()
        }
        Error::Client(ClientError::SessionMismatch) => {
            "智能体返回的工作区或会话与请求不符，已停止连接。".into()
        }
        Error::Client(ClientError::Configuration) => {
            "智能体未接受配置，请检查模型、会话设置与权限。".into()
        }
        Error::Client(ClientError::Disconnected) => "智能体连接失败或中断，请核对本轮回执。".into(),
        Error::Client(ClientError::IdleTimedOut) => {
            "智能体长时间无响应（空闲超时），请核对回执和工作区变更。".into()
        }
        Error::Client(ClientError::TimedOut) => {
            "单轮执行超过总时限，请核对回执和工作区变更。".into()
        }
        Error::Client(ClientError::TurnFailed) => "智能体报告本轮失败，请检查已产生的变更。".into(),
        Error::Client(ClientError::SessionClosed) => "原会话连接已关闭，请先核对本轮回执。".into(),
        Error::Client(ClientError::AuthenticationRequired) => "请先在终端登录当前智能体。".into(),
        Error::QueueChanged => "待执行任务已变化，请重新检查队列。".into(),
        Error::WorkerStopped => "任务线程异常退出，请检查会话状态。".into(),
        e => e.to_string(),
    }
}

#[derive(Clone)]
pub struct Steering(codex::Steering);
impl Steering {
    pub async fn steer(&self, draft: &str) -> Result<(), ClientError> {
        self.0.steer(draft).await
    }
}

type Completion = Result<String, String>;
pub struct Job {
    pub steering: Option<Steering>,
    phases: TurnObserver,
    pub(crate) started: std::time::Instant,
    pub(crate) activity: tokio::sync::watch::Receiver<Activity>,
    stop: CancelHandle,
    pending: Arc<Mutex<Progress>>,
    cards: Arc<Mutex<VecDeque<forms::Card>>>,
    result: Arc<Mutex<Option<Completion>>>,
    #[cfg(test)]
    waiter: Option<std::thread::JoinHandle<()>>,
}
impl Job {
    pub fn submit_pooled(
        request: Request,
        next: bool,
        pool: Option<&SessionPool>,
        spawn: impl FnOnce(std::pin::Pin<Box<dyn Future<Output = ()> + Send>>),
    ) -> Result<(Self, mpsc::Receiver<()>), Error> {
        if request.cwd.as_os_str() != std::path::Path::new(request.key.parts()[0]).as_os_str() {
            return Err(turnforge::Error::RuntimeMismatch.into());
        }
        if next && request.attachment.is_some() != request.id.starts_with("media-") {
            return Err(Error::QueueChanged);
        }
        let (wake, events) = mpsc::channel(1);
        let feed = Feed {
            pending: Default::default(),
            cards: Default::default(),
            wake,
        };
        let (activity_tx, activity) = tokio::sync::watch::channel(Activity::opening(
            pool.map(|p| p.connection_state(&request.key)),
        ));
        let started = std::time::Instant::now();
        let retry_activity = activity_tx.clone();
        let delivery = feed.clone();
        let reset = feed.clone();
        let retries = std::sync::atomic::AtomicU32::new(0);
        let routing_failed = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let routing = routing_failed.clone();
        let tool_activity = activity_tx.clone();
        let summary_activity = activity_tx.clone();
        let claim = feed.clone();
        let context = feed.clone();
        let tools = feed.clone();
        let commentary = feed.clone();
        let progress_activity = activity_tx.clone();
        let summary = feed.clone();
        let interactions = feed.clone();
        let text = feed.clone();
        let titles = feed.clone();
        let metadata = Arc::new(Mutex::new(None));
        let latest = metadata.clone();
        let label = request
            .acp
            .as_ref()
            .map_or_else(|| "Codex".into(), |a| format!("ACP · {}", a.agent));
        let agent = request
            .agent()?
            .with_stop_note(note)
            .with_reply_reset(move |kept| {
                reset.update(|p| {
                    p.consumed = 0;
                    p.replace_text = true;
                    p.text.clear();
                    p.text.push_str(kept);
                });
            })
            .with_message_history(move |text| {
                commentary.update(|p| {
                    p.commentary = Some(text.to_owned());
                    Activity::publish(&progress_activity, Activity::Progress);
                });
            })
            .with_delivery_notice(move |notice| {
                use std::sync::atomic::Ordering;
                use turnforge::native::DeliveryNotice as N;
                match notice {
                    turnforge::native::DeliveryNotice::Retrying => {
                        let n = retries.fetch_add(1, Ordering::Relaxed) + 1;
                        Activity::publish(&retry_activity, Activity::Retrying(n));
                        delivery.update(|p| p.status = format!("智能体正在重试 · 第 {n} 次"));
                    }
                    turnforge::native::DeliveryNotice::Finalizing => {
                        Activity::publish(&retry_activity, Activity::Finalizing);
                        delivery.update(|p| p.status = "正在收尾".into());
                    }
                    N::Compacting
                    | N::Compacted
                    | N::CompactionFailed
                    | N::Quota
                    | N::Authentication => {
                        let activity = match notice {
                            N::Compacting => Activity::Compacting,
                            N::CompactionFailed => Activity::CompactionFailed,
                            N::Quota => Activity::Quota,
                            N::Authentication => Activity::Authentication,
                            _ => Activity::Waiting,
                        };
                        Activity::publish(&retry_activity, activity);
                        delivery.update(|p| {
                            p.status = activity.label(Phase::Executing).unwrap_or_default().into()
                        });
                    }
                    turnforge::native::DeliveryNotice::RoutingFailed => {
                        routing.store(true, Ordering::Relaxed)
                    }
                }
            })
            .with_session_title(move |id, value| {
                *latest.lock().unwrap() = Some((id.to_owned(), value.to_owned()));
                titles.update(|p| p.title = Some(value.to_owned()));
            })
            .with_summary(move |delta| {
                summary.update(|p| {
                    p.summary.push_str(delta);
                    Activity::publish(&summary_activity, Activity::Thinking);
                })
            })
            .with_queue_claim(move |input| claim.update(|p| p.claimed = Some(input.into())))
            .with_context(move |used, cap| context.observe(|r| r.context = Some((used, cap))))
            .with_tool_events(move |event| {
                tools.observe(|r| {
                    r.record(event);
                    Activity::publish(&tool_activity, Activity::from_report(r));
                })
            });
        let present = move |card| forms::present(&interactions, card);
        let agent = if request.access.asks() && request.acp.is_none() {
            agent.with_reviewed_interactions(present)
        } else {
            agent.with_interactions(present)
        };
        let submission = if let Some(media) = request.attachment {
            let text = request.input;
            let attachments = media.0.into_iter().map(|item| item.snapshot).collect();
            if next {
                Submission::QueuedAttachments { text, attachments }
            } else {
                Submission::Attachments { text, attachments }
            }
        } else if next {
            Submission::QueueHead
        } else {
            Submission::Text(request.input)
        };
        let identity = (
            request.db.clone(),
            request.key.clone(),
            agent.profile().to_owned(),
        );
        let db = request.db;
        let open_store = move || Harness::open(db);
        let emit = move |chunk: &str| {
            text.update(|p| {
                p.text.push_str(chunk);
                if !chunk.is_empty() {
                    Activity::publish(&activity_tx, Activity::Replying);
                }
            })
        };
        let worker = match pool {
            Some(pool) => {
                agent.start_pooled(pool, open_store, request.key, request.id, submission, emit)?
            }
            None => agent.start(open_store, request.key, request.id, submission, emit)?,
        };
        let mut phases = worker.observer();
        let job = Self {
            steering: worker.steering.clone().map(Steering),
            phases: phases.clone(),
            started,
            activity,
            stop: worker.cancellation(),
            pending: feed.pending.clone(),
            cards: feed.cards.clone(),
            result: Default::default(),
            #[cfg(test)]
            waiter: None,
        };
        let result = job.result.clone();
        // The observer is read-only. Only finish() settles the desktop result.
        // Keep draining after a window closes, without joining on the GPUI thread.
        spawn(Box::pin(async move {
            let observe = async {
                while let Ok(phase) = phases.changed().await {
                    if matches!(
                        phase,
                        Phase::Executing | Phase::WaitingForApproval | Phase::WaitingForInput
                    ) {
                        feed.observe(|r| r.model = label.clone());
                        feed.update(|p| p.status = "正在处理".into());
                    }
                }
            };
            let (reply, ()) = tokio::join!(worker.finish(), observe);
            // Persist only after the session binding has settled. Metadata is
            // best-effort and cannot change the outcome of the submission.
            if let Some((thread, title)) = metadata.lock().unwrap().take() {
                let (db, key, profile) = identity;
                let _ = Harness::open(db).and_then(|mut ledger| {
                    ledger.cache_title(&key, &profile, &thread, &title, true)
                });
            }
            *result.lock().unwrap() = Some(
                reply
                    .map(|reply| {
                        if reply.stop != Stop::Replay {
                            feed.observe(|r| {
                                r.model = reply.model.unwrap_or(label);
                                r.verification_failed = reply.verification_failed;
                                r.usage = reply.usage;
                                r.finish();
                            });
                            feed.update(|p| {
                                p.controls = reply.controls.map(Controls::read);
                                if reply.stop != Stop::EndTurn {
                                    p.stop_note = Some(note(reply.stop));
                                }
                            });
                        }
                        reply.output
                    })
                    .map_err(|error| {
                        if phases.snapshot() == Phase::SetupFailed {
                            match error {
                                Error::Client(ClientError::Disconnected) => {
                                    return "未发送 · 连接失败，请检查智能体程序路径与登录状态。"
                                        .into();
                                }
                                Error::Client(
                                    ClientError::TimedOut | ClientError::IdleTimedOut,
                                ) => return "未发送 · 建立会话超时。".into(),
                                _ => return format!("未发送 · {}", explain(error)),
                            }
                        }
                        if matches!(error, Error::Client(ClientError::TurnFailed))
                            && routing_failed.load(std::sync::atomic::Ordering::Relaxed) {
                            return "Codex 工作区路由发现失败，请检查网络、代理和登录状态。重发前请先核对本轮回执。".into();
                        }
                        explain(error)
                    }),
            );
        }));
        Ok((job, events))
    }
    pub(crate) fn phase(&self) -> Phase {
        self.phases.snapshot()
    }
    pub(crate) fn observer(&self) -> TurnObserver {
        self.phases.clone()
    }
    pub fn cancel(&self) {
        if *self.activity.borrow() != Activity::Finalizing {
            self.stop.cancel();
        }
    }
    /// Drains coalesced progress updates while bounding the text chunk taken in one frame.
    /// Returns `(progress, has_more)` so the UI can resume remaining text on the next frame
    /// without stalling input or scrolling during high-throughput bursts.
    pub fn take_progress_bounded(
        &self,
        available: bool,
        max_text_bytes: Option<usize>,
    ) -> (Progress, bool) {
        let (mut update, has_more) = {
            let mut pending = self.pending.lock().unwrap();
            let mut update = Progress {
                form: pending.form.take(),
                claimed: pending.claimed.take(),
                title: pending.title.take(),
                status: std::mem::take(&mut pending.status),
                text: String::new(),
                replace_text: std::mem::take(&mut pending.replace_text),
                commentary: pending.commentary.take(),
                summary: std::mem::take(&mut pending.summary),
                consumed: 0,
                report_dirty: false,
                report: if std::mem::take(&mut pending.report_dirty) {
                    pending.report.clone()
                } else {
                    None
                },
                approval: pending.approval.take(),
                controls: pending.controls.take(),
                stop_note: pending.stop_note.take(),
            };
            let start = pending.consumed;
            let tail = &pending.text[start..];
            let n = max_text_bytes.map_or(tail.len(), |limit| {
                crate::view::state::utf8_prefix_len(tail, limit)
            });
            let more = n < tail.len();
            if more {
                update.text = tail[..n].to_owned();
                pending.consumed += n;
                // Under sustained backpressure retain at most one extra backlog.
                if pending.consumed >= pending.text.len() / 2 {
                    let offset = pending.consumed;
                    pending.text.drain(..offset);
                    pending.consumed = 0;
                }
            } else {
                update.text = std::mem::take(&mut pending.text);
                update.text.drain(..start);
                pending.consumed = 0;
            }
            (update, more)
        };
        let mut more_cards = false;
        if available {
            let mut cards = self.cards.lock().unwrap();
            while let Some(card) = cards.pop_front() {
                if card.closed() {
                    continue;
                }
                match card {
                    forms::Card::Form(f) => update.form = Some(f),
                    forms::Card::Approval(a) => update.approval = Some(a),
                }
                break;
            }
            more_cards = cards.iter().any(|c| !c.closed());
        }
        (update, has_more || more_cards)
    }
    pub fn finish(self) -> Completion {
        self.result
            .lock()
            .unwrap()
            .take()
            .unwrap_or_else(|| Err("未取得任务结果，请核对会话记录。".into()))
    }
}
impl Drop for Job {
    fn drop(&mut self) {
        self.cancel();
        self.cards.lock().unwrap().clear();
    }
}

#[cfg(test)]
impl Job {
    pub fn start(request: Request) -> Result<(Self, mpsc::Receiver<()>), Error> {
        Self::launch(request, false)
    }
    pub fn start_pooled(
        request: Request,
        pool: &SessionPool,
    ) -> Result<(Self, mpsc::Receiver<()>), Error> {
        Self::launch_pooled(request, false, Some(pool))
    }
    pub fn launch(request: Request, next: bool) -> Result<(Self, mpsc::Receiver<()>), Error> {
        Self::launch_pooled(request, next, None)
    }
    pub fn launch_pooled(
        request: Request,
        next: bool,
        pool: Option<&SessionPool>,
    ) -> Result<(Self, mpsc::Receiver<()>), Error> {
        let mut waiter = None;
        let (mut job, events) = Self::submit_pooled(request, next, pool, |future| {
            waiter = Some(std::thread::spawn(move || {
                tokio::runtime::Builder::new_current_thread()
                    .build()
                    .unwrap()
                    .block_on(future)
            }));
        })?;
        job.waiter = waiter;
        Ok((job, events))
    }
    pub fn done(&self) -> bool {
        self.waiter.as_ref().is_some_and(|j| j.is_finished())
    }
    pub fn progress(&self) -> Progress {
        self.take_progress_bounded(true, None).0
    }
}

#[cfg(test)]
mod feed_tests {
    use super::{Feed, mpsc};
    use crate::report::State;

    #[test]
    fn parallel_producers_coalesce_without_losing_tool_completions() {
        let (wake, mut events) = mpsc::channel(1);
        let feed = Feed {
            wake,
            pending: Default::default(),
            cards: Default::default(),
        };
        let ready = std::sync::Barrier::new(8);
        std::thread::scope(|scope| {
            for worker in 0..8 {
                let feed = &feed;
                let ready = &ready;
                scope.spawn(move || {
                    for state in [State::Running, State::Done] {
                        for i in 0..16 {
                            feed.observe(|report| {
                                report.merge(format!("{worker}-{i}"), "读取".into(), state, None);
                            });
                        }
                        ready.wait();
                    }
                });
            }
        });
        assert!(events.try_recv().is_ok());
        assert!(events.try_recv().is_err());
        let pending = feed.pending.lock().unwrap();
        assert!(pending.report_dirty);
        let report = pending.report.as_ref().unwrap();
        assert_eq!(report.peak_running, 128);
        assert_eq!(report.omitted + report.steps.len(), 128);
        assert!(report.steps.iter().all(|s| s.state == State::Done));
    }
}
