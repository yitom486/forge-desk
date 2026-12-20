mod center;
use super::*;
use crate::agent::{Phase, TurnObserver};
use std::{collections::VecDeque, time::Instant};

#[derive(Default)]
pub(crate) struct Tasks {
    serial: usize,
    running: Vec<Running>,
    history: VecDeque<Record>,
}
const HISTORY_LIMIT: usize = 50;

impl Global for Tasks {}

pub(crate) struct Finished {
    pub root: PathBuf,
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
        if self.write { "可写" } else { "只读" }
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

impl Tasks {
    pub fn check(&self, root: &Path, topic: &str, write: bool) -> Result<(), &'static str> {
        for running in &self.running {
            compatible(
                &running.info.root,
                &running.info.topic,
                running.info.write,
                root,
                topic,
                write,
            )?;
        }
        Ok(())
    }
    // A window owns at most one live turn. Request IDs can repeat across workspaces.
    pub fn stop_tracking(owner: AnyWindowHandle, cx: &mut App) {
        cx.update_global::<Self, _>(|tasks, cx| {
            if let Some(i) = tasks.running.iter().position(|r| r.window == owner) {
                let task = tasks.running.remove(i);
                cx.set_global(Finished {
                    root: task.info.root.clone(),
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

    pub(super) fn activate(window: AnyWindowHandle, w: &mut Window, cx: &mut App) {
        if w.window_handle() != window {
            cx.defer(move |cx| {
                let _ = window.update(cx, |_, w, _| w.activate_window());
            });
        }
    }
}
impl Desk {
    pub(crate) fn track(&self, cx: &mut Context<Self>) {
        let (Some(ws), Some(job)) = (&self.workspace, &self.job) else {
            return;
        };
        let agent = self.agent_name();
        let write = self.write || !self.native();
        cx.update_global::<Tasks, _>(|tasks, _| {
            tasks.serial += 1;
            tasks.running.push(Running {
                info: Info {
                    number: tasks.serial,
                    agent,
                    write,
                    root: ws.root.clone(),
                    topic: self.selected.clone(),
                    request: self.report_id.clone(),
                    started: Instant::now(),
                },
                observer: job.observer(),
                window: self.window,
            });
        });
    }

    pub(crate) fn watch_tasks(&mut self, cx: &mut Context<Self>) {
        self.task_watches = watch_tasks(cx);
        cx.notify();
    }

    pub(super) fn parallel(&self, cx: &Context<Self>) -> impl IntoElement {
        let new = Button::new("parallel")
            .ghost()
            .w_full()
            .icon(icon(I::WindowMaximize, PEACH, 16.))
            .child(div().flex_1().child("新建智能体窗口"))
            .on_click(cx.listener(|s, _, _, cx| {
                open_desk(
                    s.db.clone(),
                    s.workspace.as_ref().map(|ws| ws.root.clone()),
                    cx,
                )
            }));
        let registry = cx.global::<Tasks>();
        let tasks = &registry.running;
        let mut waiting = 0;
        let mut visible = Vec::new();
        for task in tasks {
            let phase = task.observer.snapshot();
            waiting += usize::from(phase.waiting());
            let local = self
                .workspace
                .as_ref()
                .is_some_and(|ws| ws.root == task.info.root);
            if self.task_filter.includes(phase, local) {
                visible.push((task, phase));
            }
        }
        visible.sort_by_key(|(_, phase)| !phase.waiting());
        let checks = registry
            .history
            .iter()
            .filter(|r| r.phase == Phase::CheckReceipt)
            .count();
        let last = registry.history.front();
        let summary = if waiting + checks > 0 {
            format!("{} 待处理", waiting + checks)
        } else if !tasks.is_empty() {
            format!("{} 进行中", tasks.len())
        } else if last.is_some() {
            format!("{} 条记录", registry.history.len())
        } else {
            String::new()
        };
        v_flex()
            .gap_1()
            .px_3()
            .child(new)
            .child(
                Button::new("task-center")
                    .ghost()
                    .w_full()
                    .icon(icon(
                        I::GalleryVerticalEnd,
                        if checks + waiting > 0 { PEACH } else { DIM },
                        16.,
                    ))
                    .child(div().flex_1().child("任务中心"))
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(rgb(if checks + waiting > 0 { PEACH } else { DIM }))
                            .child(summary),
                    )
                    .child(icon(I::ChevronRight, DIM, 14.))
                    .tooltip("查看运行中的任务、执行历史与回执")
                    .on_click(cx.listener(|s, _, _, cx| center::Center::open(s, cx))),
            )
            .when_some(last.filter(|_| tasks.is_empty()), |el, last| {
                el.child(
                    div()
                        .px_2()
                        .text_size(px(12.))
                        .truncate()
                        .text_color(rgb(if last.phase == Phase::CheckReceipt {
                            PEACH
                        } else {
                            DIM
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
            .when(!tasks.is_empty(), |el| {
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
                                .when(self.task_filter == filter, |b| b.bg(rgb(CARD)))
                                .disabled(
                                    filter == TaskFilter::Workspace && self.workspace.is_none(),
                                )
                                .on_click(cx.listener(move |s, _, _, cx| {
                                    s.task_filter = filter;
                                    cx.notify();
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
                            .text_color(rgb(DIM))
                            .child("此筛选下没有任务"),
                    )
                })
                .child(
                    v_flex()
                        .id("running")
                        .overflow_y_scroll()
                        .max_h(px(112.))
                        .children(visible.into_iter().map(|(r, phase)| {
                            let window = r.window;
                            Button::new(("running", r.info.number))
                                .small()
                                .h(px(49.))
                                .ghost()
                                .flex_shrink_0()
                                .w_full()
                                .icon(icon(
                                    I::SquareTerminal,
                                    if r.info.write { PEACH } else { GREEN },
                                    15.,
                                ))
                                .tooltip(format!("{} · {}", r.info.root.display(), r.info.access()))
                                .child(
                                    v_flex()
                                        .min_w_0()
                                        .flex_1()
                                        .child(div().truncate().child(if window == self.window {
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
                                                r.info.number,
                                                r.info.agent,
                                                r.info.project()
                                            )
                                        }))
                                        .child(
                                            h_flex()
                                                .gap_1()
                                                .text_size(px(11.))
                                                .child(
                                                    div()
                                                        .text_color(rgb(if phase.waiting() {
                                                            PEACH
                                                        } else {
                                                            GREEN
                                                        }))
                                                        .child(phase.label()),
                                                )
                                                .child(
                                                    div()
                                                        .flex_1()
                                                        .truncate()
                                                        .text_color(rgb(DIM))
                                                        .child(if window == self.window {
                                                            format!(
                                                                "#{} · {}",
                                                                r.info.number, r.info.agent
                                                            )
                                                        } else {
                                                            "打开任务窗口".to_string()
                                                        }),
                                                ),
                                        ),
                                )
                                .on_click(move |_, w, cx| Tasks::activate(window, w, cx))
                        })),
                )
            })
    }
}

// Every view owns its Chord cursors. Dropping a view releases only its subscriptions.
fn watch_tasks<T: 'static>(cx: &mut Context<T>) -> Vec<Task<()>> {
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
                    if this.update(cx, |_, cx| cx.notify()).is_err() {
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
