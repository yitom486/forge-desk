mod center;
use super::*;
use crate::agent::{Phase, TurnObserver};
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
    pub window: AnyWindowHandle,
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

// Shared metadata only. Never retain the job, prompt, output or interaction handles.
#[derive(Clone)]
struct Info {
    number: usize,
    agent: String,
    root: PathBuf,
    topic: String,
    request: String,
    write: bool,
    ask: bool,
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
        match (self.write, self.ask) {
            (true, true) => "可写 · 按需询问",
            (false, true) => "只读 · 按需询问",
            (true, false) => "可写",
            (false, false) => "只读",
        }
    }
}
struct Running {
    info: Info,
    observer: TurnObserver,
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
                        cx.update_global::<Tasks, _>(|tasks, _| tasks.reconcile(&next, ended))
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

    pub(crate) fn register(&mut self, meta: worker::Summary) {
        if !self.remote.iter().any(|r| r.meta.id == meta.id) {
            self.reconcile(&[meta], Vec::new());
        }
    }

    fn reconcile(&mut self, live: &[worker::Summary], ended: Vec<(String, Phase)>) {
        for (request, phase) in ended {
            if let Some(ix) = self.remote.iter().position(|r| r.info.request == request) {
                let row = self.remote.remove(ix);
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
                r.phase = phase;
                r.meta.status = m.status;
                continue;
            }
            let age = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs()
                .saturating_sub(m.started);
            self.serial += 1;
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
                    started: Instant::now()
                        .checked_sub(Duration::from_secs(age))
                        .unwrap_or_else(Instant::now),
                },
                phase,
            });
        }
        self.remote.sort_by_key(|r| r.meta.id);
    }

    #[cfg(any(feature = "dev-reload", all(windows, target_arch = "x86_64")))]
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
    pub fn stop_tracking_task(number: usize, cx: &mut App) {
        cx.update_global::<Self, _>(|tasks, cx| {
            if let Some(i) = tasks.running.iter().position(|r| r.info.number == number) {
                let task = tasks.running.remove(i);
                cx.set_global(Finished {
                    root: task.info.root.clone(),
                    topic: task.info.topic.clone(),
                    window: task.window,
                });
                tasks.remember(Record {
                    info: task.info,
                    phase: task.observer.snapshot(),
                    ended: Instant::now(),
                });
            }
        });
    }

    pub fn stop_tracking(owner: AnyWindowHandle, cx: &mut App) {
        cx.update_global::<Self, _>(|tasks, cx| {
            if let Some(i) = tasks.running.iter().position(|r| r.window == owner) {
                let task = tasks.running.remove(i);
                cx.set_global(Finished {
                    root: task.info.root.clone(),
                    topic: task.info.topic.clone(),
                    window: owner,
                });
                tasks.remember(Record {
                    info: task.info,
                    phase: task.observer.snapshot(),
                    ended: Instant::now(),
                });
            }
        });
    }

    fn remember(&mut self, record: Record) {
        self.history.push_front(record);
        self.history.truncate(HISTORY_LIMIT);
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
        let write = self.agent_write || !self.native();
        let mut assigned = 0;
        cx.update_global::<Tasks, _>(|tasks, _| {
            tasks.serial += 1;
            assigned = tasks.serial;
            tasks.running.push(Running {
                info: Info {
                    number: tasks.serial,
                    agent,
                    write,
                    ask: self.agents.ask,
                    root: ws.root.clone(),
                    topic: self.selected.clone(),
                    request: self.report_id.clone(),
                    started: Instant::now(),
                },
                observer: job.observer(),
                window: self.window,
            });
        });
        Some(assigned)
    }

    pub(crate) fn watch_tasks(&mut self, cx: &mut Context<Self>) {
        self.task_watches = watch_tasks_with(cx, |s, cx| s.notify_sidebar(cx));
        self.notify_sidebar(cx);
        self.notify_header(cx);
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
                visible.push((&task.info, Some(task.window), phase));
            }
        }
        for r in &registry.remote {
            let local = self
                .workspace
                .as_ref()
                .is_some_and(|ws| ws.root == r.info.root);
            if self.task_filter.includes(r.phase, local) {
                visible.push((&r.info, None, r.phase));
            }
        }
        visible.sort_by_key(|(_, _, phase)| !phase.waiting());
        let checks = registry
            .history
            .iter()
            .filter(|r| r.phase == Phase::CheckReceipt)
            .count();
        let last = registry.history.front();
        let summary = if waiting + checks > 0 {
            format!("{} 待处理", waiting + checks)
        } else if total > 0 {
            format!("{total} 进行中")
        } else if last.is_some() {
            format!("{} 条记录", registry.history.len())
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
                    .child(div().flex_1().child("任务中心"))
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
                    .child(icon(I::ChevronRight, palette().muted, 14.))
                    .tooltip("查看运行中的任务、执行历史与回执")
                    .on_click(cx.listener(|s, _, _, cx| center::Center::open(s, cx))),
            )
            .when_some(last.filter(|_| total == 0), |el, last| {
                el.child(
                    div()
                        .px_2()
                        .text_size(px(12.))
                        .truncate()
                        .text_color(rgb(if last.phase == Phase::CheckReceipt {
                            palette().accent
                        } else {
                            palette().muted
                        }))
                        .child(format!(
                            "#{} · {} · {} · {}",
                            last.info.number,
                            last.phase.label(),
                            last.info.agent,
                            last.info.project()
                        )),
                )
            })
            .when(total > 0, |el| {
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
                                .when(self.task_filter == filter, |b| b.bg(rgb(palette().surface)))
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
                .when(visible.is_empty(), |el| {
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
                        .children(visible.into_iter().map(|(info, window, phase)| {
                            Button::new(("running", info.number))
                                .small()
                                .h(px(49.))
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
                                .tooltip(format!("{} · {}", info.root.display(), info.access()))
                                .child(
                                    v_flex()
                                        .min_w_0()
                                        .flex_1()
                                        .child(div().truncate().child(
                                            if window == Some(self.window) {
                                                self.question
                                                    .trim()
                                                    .lines()
                                                    .next()
                                                    .unwrap_or("当前任务")
                                                    .chars()
                                                    .take(45)
                                                    .collect::<String>()
                                            } else {
                                                format!(
                                                    "#{} · {} · {}",
                                                    info.number,
                                                    info.agent,
                                                    info.project()
                                                )
                                            },
                                        ))
                                        .child(
                                            h_flex()
                                                .gap_1()
                                                .text_size(px(11.))
                                                .child(
                                                    div()
                                                        .text_color(rgb(if phase.waiting() {
                                                            palette().accent
                                                        } else {
                                                            palette().success
                                                        }))
                                                        .child(phase.label()),
                                                )
                                                .child(
                                                    div()
                                                        .flex_1()
                                                        .truncate()
                                                        .text_color(rgb(palette().muted))
                                                        .child(if window == Some(self.window) {
                                                            format!(
                                                                "#{} · {}",
                                                                info.number, info.agent
                                                            )
                                                        } else {
                                                            "打开任务窗口".to_string()
                                                        }),
                                                ),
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
        .map(|r| r.observer.clone())
        .collect();
    observers
        .into_iter()
        .map(|mut observer| {
            cx.spawn(async move |this, cx| {
                while observer.changed().await.is_ok() {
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
    active_write: bool,
    root: &Path,
    topic: &str,
    write: bool,
) -> Result<(), &'static str> {
    if active_root == root && active_topic == topic {
        return Err("此会话已在另一个窗口执行。");
    }
    if write && active_write && (root.starts_with(active_root) || active_root.starts_with(root)) {
        return Err("另一个智能体正在修改此工作区。可以切换到只读，或选择其他目录。");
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
        assert!(compatible(active, "a", false, active, "a", false).is_err());
        assert!(compatible(active, "a", false, active, "b", false).is_ok());
        assert!(compatible(active, "a", true, active, "b", false).is_ok());
        assert!(compatible(active, "a", true, &nested, "b", true).is_err());
        assert!(compatible(&nested, "a", true, active, "b", true).is_err());
        assert!(compatible(active, "a", true, other, "b", true).is_ok());
    }
}
