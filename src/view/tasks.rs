mod center;
mod notifications;
use super::*;
use crate::agent::{Activity, Phase, TurnObserver};
use std::{collections::VecDeque, time::Instant};

#[derive(Default)]
pub(crate) struct Tasks {
    serial: usize,
    running: Vec<Running>,
    remote: Vec<Remote>,
    history: VecDeque<Record>,
}
const HISTORY_LIMIT: usize = 50;

impl Global for Tasks {}

pub(crate) struct Finished {
    pub root: PathBuf,
    pub topic: String,
    pub window: Option<AnyWindowHandle>,
    pub phase: Phase,
}
impl Global for Finished {}

pub(super) trait PhaseDisplay {
    fn label(self) -> &'static str;
    fn waiting(self) -> bool;
}

impl PhaseDisplay for Phase {
    fn label(self) -> &'static str {
        match self {
            Self::Connecting => "连接中",
            Self::Executing => "执行中",
            Self::WaitingForApproval => "待审批",
            Self::WaitingForInput => "待回答",
            Self::Stopping => "停止中",
            Self::Cancelled => "已取消",
            Self::SetupFailed => "未发送",
            Self::Completed => "已结束",
            Self::Replayed => "已回放",
            Self::CheckReceipt => "核对回执",
        }
    }
    fn waiting(self) -> bool {
        matches!(self, Self::WaitingForApproval | Self::WaitingForInput)
    }
}

#[derive(Default, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TaskFilter {
    #[default]
    All,
    Workspace,
    Waiting,
}
impl TaskFilter {
    fn includes(self, phase: Phase, local: bool) -> bool {
        match self {
            Self::All => true,
            Self::Workspace => local,
            Self::Waiting => phase.waiting(),
        }
    }
}

// A weak route to the current owner must never retain a job, prompt or interaction handle.
#[derive(Clone)]
struct Info {
    number: usize,
    agent: String,
    root: PathBuf,
    topic: String,
    request: String,
    write: bool,
    ask: bool,
    full_access: bool,
    started: Instant,
}
impl Info {
    fn project(&self) -> String {
        self.root
            .file_name()
            .unwrap_or(self.root.as_os_str())
            .to_string_lossy()
            .into_owned()
    }
    fn access(&self) -> &'static str {
        if self.full_access {
            return "完全访问";
        }
        match (self.write, self.ask) {
            (true, true) => "可写 · 按需询问",
            (false, true) => "只读 · 按需询问",
            (true, false) => "可写",
            (false, false) => "只读",
        }
    }
}
struct Running {
    desk: WeakEntity<Desk>,
    info: Info,
    observer: TurnObserver,
    activity: tokio::sync::watch::Receiver<Activity>,
    window: AnyWindowHandle,
}
struct Record {
    info: Info,
    phase: Phase,
    ended: Instant,
}

struct Remote {
    meta: worker::Summary,
    info: Info,
    phase: Phase,
}

impl Tasks {
    // Discovery requests metadata only. Never fetch transcripts, card contents
    // or form answers on behalf of a task list.
    pub(crate) fn watch_detached(db: PathBuf, cx: &mut App) {
        notifications::install(cx);
        let executor = cx.background_executor().clone();
        cx.spawn(async move |cx| {
            loop {
                let previous = cx.update(|cx| {
                    cx.global::<Tasks>()
                        .remote
                        .iter()
                        .map(|r| r.meta.clone())
                        .collect::<Vec<_>>()
                });
                let path = db.clone();
                let old = previous.clone();
                let (next, ended) = executor
                    .spawn(async move {
                        let mut next = worker::discover(&path);
                        let mut ended = Vec::new();
                        for item in old {
                            if next.iter().any(|m| m.id == item.id) {
                                continue;
                            }
                            if let Some(phase) = item.finished(&path) {
                                ended.push((item.id.to_string(), phase));
                            } else {
                                // A transient pipe conflict is not a terminal receipt.
                                next.push(item);
                            }
                        }
                        next.sort_by_key(|m| m.id);
                        (next, ended)
                    })
                    .await;
                if next != previous {
                    cx.update(|cx| {
                        cx.update_global::<Tasks, _>(|tasks, cx| tasks.reconcile(&next, ended, cx))
                    });
                }
                executor
                    .timer(Duration::from_millis(if previous.is_empty() {
                        1200
                    } else {
                        600
                    }))
                    .await;
            }
        })
        .detach()
    }

    pub(crate) fn register(&mut self, meta: worker::Summary, cx: &mut App) {
        if !self.remote.iter().any(|r| r.meta.id == meta.id) {
            self.reconcile(&[meta], Vec::new(), cx);
        }
    }

    fn reconcile(&mut self, live: &[worker::Summary], ended: Vec<(String, Phase)>, cx: &mut App) {
        for (request, phase) in ended {
            if let Some(ix) = self.remote.iter().position(|r| r.info.request == request) {
                let row = self.remote.remove(ix);
                Self::alert(Some(row.info.number), phase, cx);
                cx.set_global(Finished {
                    root: row.info.root.clone(),
                    topic: row.info.topic.clone(),
                    window: None,
                    phase,
                });
                self.remember(Record {
                    info: row.info,
                    phase,
                    ended: Instant::now(),
                });
            }
        }
        for m in live {
            let request = m.id.to_string();
            let phase = match m.status {
                worker::Status::Approval => Phase::WaitingForApproval,
                worker::Status::Form => Phase::WaitingForInput,
                worker::Status::Stopping => Phase::Stopping,
                worker::Status::Running => Phase::Executing,
            };
            if let Some(r) = self.remote.iter_mut().find(|r| r.info.request == request) {
                if r.phase != phase {
                    Self::alert(Some(r.info.number), phase, cx);
                }
                r.phase = phase;
                r.meta.status = m.status;
                r.meta.activity = m.activity;
                continue;
            }
            let age = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs()
                .saturating_sub(m.started);
            self.serial += 1;
            Self::alert(Some(self.serial), phase, cx);
            self.remote.push(Remote {
                meta: m.clone(),
                info: Info {
                    number: self.serial,
                    agent: format!("后台 · {}", m.agent),
                    root: m.root.clone(),
                    topic: m.topic.clone(),
                    request,
                    write: m.write,
                    ask: m.ask,
                    full_access: m.full_access,
                    started: Instant::now()
                        .checked_sub(Duration::from_secs(age))
                        .unwrap_or_else(Instant::now),
                },
                phase,
            });
        }
        self.remote.sort_by_key(|r| r.meta.id);
    }

    #[cfg(any(feature = "dev-reload", desk_updates))]
    pub(crate) fn any_running(&self) -> bool {
        !self.running.is_empty()
    }

    pub fn check(&self, root: &Path, topic: &str, write: bool) -> Result<(), &'static str> {
        for running in &self.running {
            compatible(
                &running.info.root,
                &running.info.topic,
                running.info.write || running.info.ask,
                root,
                topic,
                write,
            )?;
        }
        Ok(())
    }
    // A window can own multiple background runs across different topics.
    // Match by unique task serial when known, falling back to window handle for tests.
    pub(crate) fn route(&self, serial: usize) -> Option<(AnyWindowHandle, WeakEntity<Desk>)> {
        self.running
            .iter()
            .find(|r| r.info.number == serial)
            .map(|r| (r.window, r.desk.clone()))
    }

    pub(crate) fn reassign(
        &mut self,
        serial: usize,
        window: AnyWindowHandle,
        desk: WeakEntity<Desk>,
    ) {
        if let Some(r) = self.running.iter_mut().find(|r| r.info.number == serial) {
            r.window = window;
            r.desk = desk;
        }
    }

    pub fn stop_tracking_task(number: usize, cx: &mut App) {
        cx.update_global::<Self, _>(|tasks, cx| {
            if let Some(i) = tasks.running.iter().position(|r| r.info.number == number) {
                let task = tasks.running.remove(i);
                let phase = task.observer.snapshot();
                Self::alert(Some(task.info.number), phase, cx);
                cx.set_global(Finished {
                    root: task.info.root.clone(),
                    topic: task.info.topic.clone(),
                    window: Some(task.window),
                    phase,
                });
                tasks.remember(Record {
                    info: task.info,
                    phase,
                    ended: Instant::now(),
                });
            }
        });
    }

    pub fn stop_tracking(owner: AnyWindowHandle, cx: &mut App) {
        cx.update_global::<Self, _>(|tasks, cx| {
            if let Some(i) = tasks.running.iter().position(|r| r.window == owner) {
                let task = tasks.running.remove(i);
                let phase = task.observer.snapshot();
                Self::alert(Some(task.info.number), phase, cx);
                cx.set_global(Finished {
                    root: task.info.root.clone(),
                    topic: task.info.topic.clone(),
                    window: Some(owner),
                    phase,
                });
                tasks.remember(Record {
                    info: task.info,
                    phase,
                    ended: Instant::now(),
                });
            }
        });
    }

    fn remember(&mut self, record: Record) {
        self.history.push_front(record);
        self.history.truncate(HISTORY_LIMIT);
    }

    pub(crate) fn active_phase(
        &self,
        root: &Path,
        topic: &str,
    ) -> Option<(Option<AnyWindowHandle>, Phase, Activity)> {
        if let Some(r) = self
            .running
            .iter()
            .find(|r| r.info.root == root && r.info.topic == topic)
        {
            return Some((Some(r.window), r.observer.snapshot(), *r.activity.borrow()));
        }
        self.remote
            .iter()
            .find(|r| r.info.root == root && r.info.topic == topic)
            .map(|r| (None, r.phase, r.meta.activity))
    }

    pub(crate) fn active(
        &self,
        root: &Path,
        topic: &str,
    ) -> Option<(AnyWindowHandle, &'static str)> {
        self.running
            .iter()
            .find(|r| r.info.root == root && r.info.topic == topic)
            .map(|r| (r.window, r.observer.snapshot().label()))
    }

    pub(super) fn activate_session(
        window: AnyWindowHandle,
        root: PathBuf,
        topic: String,
        w: &mut Window,
        cx: &mut App,
    ) {
        if w.window_handle() != window {
            cx.defer(move |cx| {
                let view = windows::<Desk>(cx)
                    .find(|(handle, _)| *handle == window)
                    .map(|(_, view)| view);
                let _ = window.update(cx, |_, w, cx| {
                    if let Some(view) = view {
                        view.update(cx, |desk, cx| desk.focus_session(&root, topic, w, cx));
                    }
                    w.activate_window();
                });
            });
        }
    }
}
impl Desk {
    pub(crate) fn track(&self, cx: &mut Context<Self>) -> Option<usize> {
        let (Some(ws), Some(job)) = (&self.workspace, &self.job) else {
            return None;
        };
        let agent = self.agent_name();
        let access = self.native_access(cx);
        let write = access.writes() || !self.native();
        let mut assigned = 0;
        let owner = cx.weak_entity();
        cx.update_global::<Tasks, _>(|tasks, _| {
            tasks.serial += 1;
            assigned = tasks.serial;
            tasks.running.push(Running {
                desk: owner,
                info: Info {
                    number: tasks.serial,
                    agent,
                    write,
                    ask: access.asks(),
                    full_access: access == crate::agent::NativeAccess::Full,
                    root: ws.root.clone(),
                    topic: self.selected.clone(),
                    request: self.report_id.clone(),
                    started: Instant::now(),
                },
                observer: job.observer(),
                activity: job.activity.clone(),
                window: self.window,
            });
        });
        Some(assigned)
    }

    pub(crate) fn watch_tasks(&mut self, cx: &mut Context<Self>) {
        self.task_watches = watch_tasks_with(cx, |s, cx| s.notify_sidebar(cx));
        if let Some(pool) = cx.try_global::<AgentPool>() {
            let mut changes = pool.0.subscribe_connections();
            self.task_watches.push(cx.spawn(async move |this, cx| {
                while changes.changed().await {
                    if this.update(cx, |desk, cx| desk.notify_sidebar(cx)).is_err() {
                        break;
                    }
                }
            }));
        }
        self.notify_sidebar(cx);
        self.notify_header(cx);
    }

    fn task_title(&self, info: &Info, window: Option<AnyWindowHandle>, cx: &App) -> String {
        let label = cx
            .global::<Library>()
            .labels(&info.root)
            .and_then(|labels| labels.get(&info.topic))
            .map(|n| n.title.as_str())
            .filter(|t| !t.is_empty());
        let saved = || {
            self.workspace.as_ref().filter(|ws| ws.root == info.root)?;
            self.data
                .sessions
                .iter()
                .find(|row| row.0 == info.topic)
                .map(|row| row.1.as_str())
                .filter(|t| *t != "未完成的任务")
                .or_else(|| {
                    if window == Some(self.window) && info.topic == self.selected {
                        self.question.trim().lines().next()
                    } else {
                        None
                    }
                })
        };
        match label.or_else(saved) {
            Some(title) => title.chars().take(45).collect(),
            None => format!("#{} · {} · {}", info.number, info.agent, info.project()),
        }
    }

    pub(super) fn parallel(&self, cx: &Context<Self>) -> impl IntoElement {
        let registry = cx.global::<Tasks>();
        let tasks = &registry.running;
        let total = tasks.len() + registry.remote.len();
        let mut waiting = registry.remote.iter().filter(|r| r.phase.waiting()).count();
        let mut visible = Vec::new();
        for task in tasks {
            let phase = task.observer.snapshot();
            waiting += usize::from(phase.waiting());
            let local = self
                .workspace
                .as_ref()
                .is_some_and(|ws| ws.root == task.info.root);
            if self.task_filter.includes(phase, local) {
                visible.push((
                    &task.info,
                    Some(task.window),
                    phase,
                    *task.activity.borrow(),
                ));
            }
        }
        for r in &registry.remote {
            let local = self
                .workspace
                .as_ref()
                .is_some_and(|ws| ws.root == r.info.root);
            if self.task_filter.includes(r.phase, local) {
                visible.push((&r.info, None, r.phase, r.meta.activity));
            }
        }
        visible.sort_by_key(|(_, _, phase, _)| !phase.waiting());
        let checks = registry
            .history
            .iter()
            .filter(|r| r.phase == Phase::CheckReceipt)
            .count();
        let summary = if waiting + checks > 0 {
            format!("{} 待处理", waiting + checks)
        } else if total > 0 {
            format!("{total} 进行中")
        } else {
            String::new()
        };
        v_flex()
            .gap_1()
            .px_3()
            .child(
                Button::new("task-center")
                    .ghost()
                    .w_full()
                    .icon(icon(
                        I::GalleryVerticalEnd,
                        if checks + waiting > 0 {
                            palette().accent
                        } else {
                            palette().muted
                        },
                        16.,
                    ))
                    .child(div().flex_1().text_size(px(13.)).child("任务中心"))
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(rgb(if checks + waiting > 0 {
                                palette().accent
                            } else {
                                palette().muted
                            }))
                            .child(summary),
                    )
                    .tooltip("查看运行中的任务、执行历史与回执")
                    .on_click(cx.listener(|s, _, _, cx| center::Center::open(s, cx))),
            )
            .when(
                total > 1 || (total == 1 && self.task_filter != TaskFilter::All),
                |el| {
                    el.child(
                        h_flex().gap_1().children(
                            [
                                (TaskFilter::All, "全部"),
                                (TaskFilter::Workspace, "本项目"),
                                (TaskFilter::Waiting, "待响应"),
                            ]
                            .map(|(filter, name)| {
                                Button::new(name)
                                    .small()
                                    .ghost()
                                    .flex_1()
                                    .label(name)
                                    .when(self.task_filter == filter, |b| {
                                        b.bg(rgb(palette().surface))
                                    })
                                    .disabled(
                                        filter == TaskFilter::Workspace && self.workspace.is_none(),
                                    )
                                    .on_click(cx.listener(move |s, _, _, cx| {
                                        s.task_filter = filter;
                                        s.notify_sidebar(cx);
                                    }))
                            }),
                        ),
                    )
                },
            )
            .when(total > 0, |el| {
                el.when(visible.is_empty(), |el| {
                    el.child(
                        div()
                            .px_2()
                            .py_1()
                            .text_size(px(12.))
                            .text_color(rgb(palette().muted))
                            .child("此筛选下没有任务"),
                    )
                })
                .child(
                    v_flex()
                        .id("running")
                        .overflow_y_scroll()
                        .max_h(px(112.))
                        .children(visible.into_iter().map(|(info, window, phase, activity)| {
                            Button::new(("running", info.number))
                                .small()
                                .h(px(32.))
                                .ghost()
                                .flex_shrink_0()
                                .w_full()
                                .icon(icon(
                                    I::SquareTerminal,
                                    if info.write {
                                        palette().accent
                                    } else {
                                        palette().success
                                    },
                                    15.,
                                ))
                                .tooltip(format!(
                                    "#{} · {} · {} · {}",
                                    info.number,
                                    info.agent,
                                    info.root.display(),
                                    info.access()
                                ))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .child(self.task_title(info, window, cx)),
                                )
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .text_size(px(11.))
                                        .text_color(rgb(if phase.waiting() {
                                            palette().accent
                                        } else {
                                            palette().success
                                        }))
                                        .child(
                                            activity.label(phase).unwrap_or_else(|| phase.label()),
                                        ),
                                )
                                .on_click(cx.listener({
                                    let root = info.root.clone();
                                    let topic = info.topic.clone();
                                    move |s, _, w, cx| {
                                        if window.is_none_or(|win| win == s.window) {
                                            s.focus_session(&root, topic.clone(), w, cx);
                                        } else if let Some(window) = window {
                                            Tasks::activate_session(
                                                window,
                                                root.clone(),
                                                topic.clone(),
                                                w,
                                                cx,
                                            );
                                        }
                                    }
                                }))
                        })),
                )
            })
    }
}

// Every view owns its Chord cursors. Dropping a view releases only its subscriptions.
fn watch_tasks<T: 'static>(cx: &mut Context<T>) -> Vec<Task<()>> {
    watch_tasks_with(cx, |_, cx| cx.notify())
}

fn watch_tasks_with<T: 'static>(
    cx: &mut Context<T>,
    notify: fn(&mut T, &mut Context<T>),
) -> Vec<Task<()>> {
    let observers: Vec<_> = cx
        .global::<Tasks>()
        .running
        .iter()
        .map(|r| (r.observer.clone(), r.activity.clone()))
        .collect();
    observers
        .into_iter()
        .map(|(mut observer, mut activity)| {
            cx.spawn(async move |this, cx| {
                let mut live = true;
                loop {
                    tokio::select! {
                        result = observer.changed() => if result.is_err() { break; },
                        result = activity.changed(), if live => if result.is_err() { live = false; continue; },
                    }
                    if this.update(cx, notify).is_err() {
                        break;
                    }
                }
            })
        })
        .collect()
}

fn compatible(
    active_root: &Path,
    active_topic: &str,
    _active_write: bool,
    root: &Path,
    topic: &str,
    _write: bool,
) -> Result<(), &'static str> {
    if active_root == root && active_topic == topic {
        return Err("此会话已在另一个窗口执行。");
    }
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::{Path, compatible};
    #[test]
    fn pending_user_action_takes_precedence_over_progress() {
        use super::{Phase, PhaseDisplay};
        let mut phases = [
            Phase::Executing,
            Phase::WaitingForInput,
            Phase::WaitingForApproval,
            Phase::Stopping,
        ];
        phases.sort_by_key(|p| !p.waiting());
        assert_eq!(
            phases,
            [
                Phase::WaitingForInput,
                Phase::WaitingForApproval,
                Phase::Executing,
                Phase::Stopping
            ]
        );
    }
    #[test]
    fn only_confirmed_cancellation_is_labeled_cancelled() {
        use super::{Phase, PhaseDisplay};
        assert_eq!(Phase::Stopping.label(), "停止中");
        assert_eq!(Phase::Cancelled.label(), "已取消");
        assert_eq!(Phase::CheckReceipt.label(), "核对回执");
        assert_ne!(Phase::Replayed.label(), Phase::Completed.label());
    }
    #[test]
    fn filters_distinguish_workspace_from_attention() {
        use super::{Phase, TaskFilter};
        assert!(TaskFilter::All.includes(Phase::Connecting, false));
        assert!(TaskFilter::Workspace.includes(Phase::Executing, true));
        assert!(!TaskFilter::Workspace.includes(Phase::WaitingForApproval, false));
        assert!(TaskFilter::Waiting.includes(Phase::WaitingForApproval, false));
        assert!(TaskFilter::Waiting.includes(Phase::WaitingForInput, true));
        assert!(!TaskFilter::Waiting.includes(Phase::Stopping, true));
    }
    #[test]
    fn parallel_sessions_do_not_collide() {
        let active = Path::new("repo");
        let nested = active.join("sub");
        let other = Path::new("repo-next");
        // Same session (workspace + topic) is always mutually exclusive.
        assert!(compatible(active, "a", false, active, "a", false).is_err());
        assert!(compatible(active, "a", true, active, "a", true).is_err());
        // Distinct sessions in the same, nested, or other workspaces run freely in parallel.
        assert!(compatible(active, "a", false, active, "b", false).is_ok());
        assert!(compatible(active, "a", true, active, "b", true).is_ok());
        assert!(compatible(active, "a", true, &nested, "b", true).is_ok());
        assert!(compatible(&nested, "a", true, active, "b", true).is_ok());
        assert!(compatible(active, "a", true, other, "b", true).is_ok());
    }
}
