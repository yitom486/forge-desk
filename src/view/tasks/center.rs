use super::*;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Filter {
    #[default]
    All,
    Live,
    Attention,
    History,
}
impl Filter {
    fn includes(self, live: bool, phase: Phase) -> bool {
        match self {
            Self::All => true,
            Self::Live => live,
            Self::Attention => phase.waiting() || phase == Phase::CheckReceipt,
            Self::History => !live,
        }
    }
}

struct Row<'a> {
    activity: Option<Activity>,
    info: &'a Info,
    phase: Phase,
    ended: Option<Instant>,
}

impl Tasks {
    fn rows(&self, scope: Option<&Path>) -> Vec<Row<'_>> {
        let matches = |info: &Info| scope.is_none_or(|root| info.root == root);
        let mut rows: Vec<_> = self
            .running
            .iter()
            .filter(|r| matches(&r.info))
            .map(|r| Row {
                info: &r.info,
                phase: r.observer.snapshot(),
                activity: Some(*r.activity.borrow()),
                ended: None,
            })
            .collect();
        rows.extend(
            self.remote
                .iter()
                .filter(|r| matches(&r.info))
                .map(|r| Row {
                    info: &r.info,
                    phase: r.phase,
                    activity: Some(r.meta.activity),
                    ended: None,
                }),
        );
        rows.sort_by_key(|r| !r.phase.waiting());
        rows.extend(
            self.history
                .iter()
                .filter(|r| matches(&r.info))
                .map(|r| Row {
                    info: &r.info,
                    phase: r.phase,
                    activity: None,
                    ended: Some(r.ended),
                }),
        );
        rows
    }
}

fn elapsed(d: Duration) -> String {
    let n = d.as_secs();
    match n {
        0 => "不足 1 秒".into(),
        1..60 => format!("{n} 秒"),
        60..3600 => format!("{} 分 {:02} 秒", n / 60, n % 60),
        _ => format!("{} 小时 {} 分", n / 3600, n / 60 % 60),
    }
}

fn age(d: Duration) -> String {
    let n = d.as_secs();
    match n {
        0..60 => "刚刚".into(),
        60..3600 => format!("{} 分钟前", n / 60),
        3600..86400 => format!("{} 小时前", n / 3600),
        _ => format!("{} 天前", n / 86400),
    }
}

fn advice(phase: Phase) -> &'static str {
    match phase {
        Phase::SetupFailed => "会话初始化失败，未发送提问。请在原窗口检查智能体、模型和权限设置。",
        Phase::CheckReceipt => "结果未确认，请先核对回执和工作区，避免重复执行。",
        Phase::WaitingForApproval => "打开会话核对工具请求并决定是否授权。",
        Phase::WaitingForInput => "打开会话回答问题。",
        Phase::Stopping => "正在等待智能体确认停止。",
        Phase::Cancelled => "已确认取消，已经写入的文件会保留。",
        Phase::Replayed => "已复用保存的结果，没有重新执行。",
        _ => "",
    }
}

pub(super) struct Center {
    db: PathBuf,
    project: Option<PathBuf>,
    local: bool,
    filter: Filter,
    watches: Vec<Task<()>>,
    receipt: Option<(usize, &'static str)>,
    notice: Option<String>,
}

impl Center {
    pub(super) fn open(desk: &Desk, cx: &mut Context<Desk>) {
        let db = desk.db.clone();
        let project = desk.workspace.as_ref().map(|ws| ws.root.clone());
        cx.defer(move |cx| {
            let existing = windows::<Self>(cx).next();
            if let Some((handle, view)) = existing {
                view.update(cx, |s, cx| {
                    s.project = project;
                    s.local = false;
                    s.filter = Filter::All;
                    s.notice = None;
                    cx.notify();
                });
                let _ = handle.update(cx, |_, w, _| w.activate_window());
                return;
            }
            let options = window_options("ForgeDesk · 任务中心", cx);
            gpui_kit::open_window(options, cx, move |w, cx| {
                crate::view::theme::watch(w);
                cx.new(|cx| {
                    cx.observe_global::<Tasks>(|s: &mut Self, cx| {
                        s.watches = Self::subscriptions(cx);
                        cx.notify();
                    })
                    .detach();
                    Self {
                        db,
                        project,
                        local: false,
                        filter: Filter::All,
                        watches: Self::subscriptions(cx),
                        receipt: None,
                        notice: None,
                    }
                })
            })
            .detach_and_log_err(cx);
        });
    }

    fn subscriptions(cx: &mut Context<Self>) -> Vec<Task<()>> {
        let mut subscriptions = watch_tasks(cx);
        let seconds = if subscriptions.is_empty() && cx.global::<Tasks>().remote.is_empty() {
            30
        } else {
            1
        };
        subscriptions.push(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_secs(seconds))
                    .await;
                if this.update(cx, |_, cx| cx.notify()).is_err() {
                    break;
                }
            }
        }));
        subscriptions
    }

    fn check(&mut self, number: usize, cx: &mut Context<Self>) {
        let Some(record) = cx
            .global::<Tasks>()
            .history
            .iter()
            .find(|r| r.info.number == number)
        else {
            return;
        };
        let info = record.info.clone();
        let db = self.db.clone();
        self.receipt = Some((number, "正在读取本地回执…"));
        let job = cx.background_spawn(async move {
            store::receipt(&db, &info.root, &info.topic, &info.request)
                .unwrap_or("读取失败，请检查本地会话数据库。")
        });
        cx.spawn(async move |this, cx| {
            let result = job.await;
            let _ = this.update(cx, |s, cx| {
                if s.receipt.is_some_and(|(id, _)| id == number) {
                    s.receipt = Some((number, result));
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn navigate(&mut self, number: usize, cx: &mut Context<Self>) {
        self.notice = None;
        // Resolve by the stable desktop number again: a task may finish while
        // the user is clicking, and waiting tasks can reorder at any time.
        let this = cx.weak_entity();
        cx.defer(move |cx| {
            let _ = this.update(cx, |s, cx| {
                let tasks = cx.global::<Tasks>();
                if let Some(task) = tasks.running.iter().find(|r| r.info.number == number) {
                    let window = task.window;
                    let root = task.info.root.clone();
                    let topic = task.info.topic.clone();
                    let target = windows::<Desk>(cx)
                        .find(|(handle, _)| *handle == window)
                        .map(|(_, view)| view);
                    if window
                        .update(cx, |_, w, cx| {
                            if let Some(view) = target {
                                view.update(cx, |desk, cx| {
                                    desk.focus_session(&root, topic, w, cx);
                                });
                            }
                            w.activate_window();
                        })
                        .is_err()
                    {
                        s.notice = Some("发起窗口已关闭，正在等待最终回执。".into());
                    }
                } else if let Some(task) = tasks.remote.iter().find(|r| r.info.number == number) {
                    s.open_turn(task.info.clone(), true, cx);
                } else if let Some(task) = tasks.history.iter().find(|r| r.info.number == number) {
                    let info = task.info.clone();
                    s.open_turn(info, false, cx);
                }
                cx.notify();
            });
        });
    }

    fn open_turn(&mut self, info: Info, live: bool, cx: &mut Context<Self>) {
        let existing = windows::<Desk>(cx)
            .filter(|(_, view)| {
                let desk = view.read(cx);
                desk.workspace
                    .as_ref()
                    .is_some_and(|ws| ws.root == info.root)
                    && desk.selected == info.topic
                    && desk.transcript_visible()
            })
            .max_by_key(|(_, view)| {
                let desk = view.read(cx);
                !desk.question.is_empty() && desk.report_id == info.request
            });
        if let Some((window, view)) = existing {
            view.update(cx, |s, cx| {
                if !live {
                    s.locate_task(info.number, info.request, cx);
                } else if s.data.background.is_none() && s.job.is_none() {
                    s.reload_silent(false, cx);
                }
            });
            let _ = window.update(cx, |_, w, _| w.activate_window());
            return;
        }
        // Read the original workspace without replacing a different conversation or its draft.
        let Some(ws) = Workspace::open(&info.root)
            .ok()
            .filter(|ws| ws.root == info.root)
        else {
            self.notice = Some("原工作区已移动或无法打开，请核对项目路径。".into());
            return;
        };
        let db = self.db.clone();
        let options = window_options("ForgeDesk", cx);
        let open = gpui_kit::open_window(options, cx, move |w, cx| {
            cx.new(|cx| {
                let mut desk = Desk::new(db, None, w, cx);
                desk.workspace = Some(ws);
                desk.show_topic(info.topic, w, cx);
                if !live {
                    desk.locate_task(info.number, info.request, cx);
                }
                desk
            })
        });
        cx.spawn(async move |this, cx| {
            if open.await.is_err() {
                let _ = this.update(cx, |s, cx| {
                    s.notice = Some("无法打开会话窗口。".into());
                    cx.notify();
                });
            }
        })
        .detach();
    }
}

impl Center {
    fn row(&self, row: Row<'_>, cx: &Context<Self>) -> impl IntoElement {
        let info = row.info;
        let id = info.number;
        let phase = row.phase;
        let live = row.ended.is_none();
        let color = match phase {
            Phase::CheckReceipt | Phase::WaitingForApproval | Phase::WaitingForInput => {
                palette().accent
            }
            Phase::Executing | Phase::Completed | Phase::Replayed => palette().success,
            _ => palette().muted,
        };
        let duration = elapsed(
            row.ended
                .unwrap_or_else(Instant::now)
                .duration_since(info.started),
        );
        let time = if let Some(end) = row.ended {
            format!("{} · 用时 {duration}", age(end.elapsed()))
        } else {
            format!("已运行 {duration}")
        };
        let hint = advice(phase);
        let receipt = self.receipt.filter(|(n, _)| *n == id);
        let action = if live {
            "打开任务窗口"
        } else if matches!(phase, Phase::Completed | Phase::Replayed) {
            "定位轮次"
        } else {
            "查看会话"
        };
        v_flex()
            .w_full()
            .flex_shrink_0()
            .rounded_lg()
            .border_1()
            .border_color(rgb(palette().border))
            .bg(rgb(palette().sidebar))
            .gap_2()
            .p_4()
            .child(
                h_flex()
                    .w_full()
                    .gap_3()
                    .child(
                        div()
                            .w(px(58.))
                            .text_size(px(13.))
                            .text_color(rgb(palette().muted))
                            .child(format!("#{id}")),
                    )
                    .child(
                        h_flex()
                            .w(px(103.))
                            .gap_2()
                            .child(div().size(px(7.)).rounded_full().bg(rgb(color)))
                            .child(
                                div().text_color(rgb(color)).child(
                                    row.activity
                                        .and_then(|a| a.label(phase))
                                        .unwrap_or_else(|| phase.label()),
                                ),
                            ),
                    )
                    .child(
                        v_flex()
                            .min_w_0()
                            .flex_1()
                            .gap_1()
                            .child(
                                h_flex()
                                    .gap_2()
                                    .child(
                                        div()
                                            .min_w_0()
                                            .truncate()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .child(format!(
                                                "{}  ·  {}",
                                                info.agent,
                                                info.project()
                                            )),
                                    )
                                    .child(
                                        div()
                                            .flex_shrink_0()
                                            .text_color(rgb(palette().muted))
                                            .text_size(px(12.))
                                            .child(info.access()),
                                    ),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .text_size(px(12.))
                                    .text_color(rgb(palette().muted))
                                    .child(dunce::simplified(&info.root).display().to_string()),
                            ),
                    )
                    .child(
                        div()
                            .text_color(rgb(palette().muted))
                            .text_size(px(12.))
                            .child(time),
                    )
                    .when(!live && phase != Phase::SetupFailed, |el| {
                        el.child(
                            Button::new(("receipt", id))
                                .small()
                                .ghost()
                                .label(if receipt.is_some() {
                                    "收起回执"
                                } else {
                                    "查看回执"
                                })
                                .on_click(cx.listener(move |s, _, _, cx| {
                                    if s.receipt.is_some_and(|(n, _)| n == id) {
                                        s.receipt = None;
                                        cx.notify();
                                    } else {
                                        s.check(id, cx);
                                    }
                                })),
                        )
                    })
                    .child(
                        Button::new(("visit", id))
                            .disabled(phase == Phase::SetupFailed)
                            .small()
                            .outline()
                            .label(action)
                            .on_click(cx.listener(move |s, _, _, cx| s.navigate(id, cx))),
                    ),
            )
            .when(!hint.is_empty(), |el| {
                el.child(
                    div()
                        .pl(px(70.))
                        .text_color(rgb(if phase == Phase::CheckReceipt {
                            palette().accent
                        } else {
                            palette().muted
                        }))
                        .text_size(px(13.))
                        .child(hint),
                )
            })
            .when_some(receipt, |el, (_, result)| {
                el.child(
                    div()
                        .rounded_md()
                        .bg(rgb(palette().surface))
                        .px_3()
                        .py_2()
                        .text_size(px(13.))
                        .child(format!("本地回执  ·  {result}")),
                )
            })
    }
}

impl Render for Center {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let wheel = crate::view::wheel::listener(window, cx);
        let scope = self.project.as_deref().filter(|_| self.local);
        let all = cx.global::<Tasks>().rows(scope);
        let live = all.iter().filter(|r| r.ended.is_none()).count();
        let attention = all
            .iter()
            .filter(|r| Filter::Attention.includes(r.ended.is_none(), r.phase))
            .count();
        let tabs = [
            (Filter::All, "全部", all.len()),
            (Filter::Live, "进行中", live),
            (Filter::Attention, "待处理", attention),
            (Filter::History, "历史", all.len() - live),
        ];
        let mut visible = all
            .into_iter()
            .filter(|r| self.filter.includes(r.ended.is_none(), r.phase))
            .peekable();
        let empty = visible.peek().is_none();
        let titlebar = crate::view::client_titlebar("ForgeDesk · 任务中心", window, None);
        v_flex()
            .size_full()
            .bg(rgb(palette().background))
            .text_color(rgb(palette().text))
            .text_size(px(14.))
            .when_some(titlebar, |el, bar| el.child(bar))
            .child(
                v_flex()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .child(wheel)
                    .p_6()
                    .gap_4()
                    .child(
                        h_flex()
                            .gap_3()
                            .child(logo())
                            .child(
                                div()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_size(px(22.))
                                    .child("任务中心"),
                            )
                            .child(div().flex_1())
                            .child(
                                div()
                                    .text_color(rgb(palette().muted))
                                    .text_size(px(12.))
                                    .child(format!(
                                        "本次运行 · 最多保留最近 {HISTORY_LIMIT} 条结束记录"
                                    )),
                            ),
                    )
                    .child(
                        h_flex()
                            .w_full()
                            .gap_2()
                            .children(tabs.map(|(filter, label, count)| {
                                Button::new(label)
                                    .ghost()
                                    .label(format!("{label}  {count}"))
                                    .when(self.filter == filter, |b| b.bg(rgb(palette().border)))
                                    .when(filter == Filter::Attention && count > 0, |b| {
                                        b.text_color(rgb(palette().accent))
                                    })
                                    .on_click(cx.listener(move |s, _, _, cx| {
                                        s.filter = filter;
                                        cx.notify();
                                    }))
                            }))
                            .child(div().flex_1())
                            .when_some(self.project.as_ref(), |el, path| {
                                el.child(
                                    Button::new("project-only")
                                        .outline()
                                        .small()
                                        .max_w(px(250.))
                                        .when(self.local, |b| {
                                            b.bg(rgb(palette().border))
                                                .text_color(rgb(palette().accent))
                                        })
                                        .tooltip(path.display().to_string())
                                        .child(div().truncate().child(format!(
                                        "仅本项目 · {}",
                                        path.file_name()
                                            .unwrap_or(path.as_os_str())
                                            .to_string_lossy()
                                    )))
                                        .on_click(cx.listener(|s, _, _, cx| {
                                            s.local = !s.local;
                                            cx.notify();
                                        })),
                                )
                            }),
                    )
                    .when_some(self.notice.clone(), |el, msg| {
                        el.child(div().text_color(rgb(palette().accent)).child(msg))
                    })
                    .child(
                        v_flex()
                            .id("task-records")
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scroll()
                            .gap_2()
                            .when(empty, |el| {
                                el.child(
                                    v_flex()
                                        .flex_1()
                                        .justify_center()
                                        .items_center()
                                        .gap_3()
                                        .text_color(rgb(palette().muted))
                                        .child(icon(I::GalleryVerticalEnd, palette().muted, 28.))
                                        .child(match self.filter {
                                            Filter::All => "这里会显示各对话窗口发起的任务",
                                            Filter::Live => "没有正在运行的任务",
                                            Filter::Attention => {
                                                "没有等待审批、回答或核对回执的任务"
                                            }
                                            Filter::History => "还没有结束的任务",
                                        }),
                                )
                            })
                            .children(visible.map(|row| self.row(row, cx))),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::{
        Duration, Filter, HISTORY_LIMIT, Info, Instant, Path, Phase, Record, Tasks, age, elapsed,
    };

    fn ended(number: usize, root: &str, phase: Phase) -> Record {
        let now = Instant::now();
        Record {
            info: Info {
                number,
                root: root.into(),
                topic: "shared".into(),
                request: "same-request".into(),
                write: false,
                ask: false,
                full_access: false,
                started: now,
                agent: "Codex".into(),
            },
            phase,
            ended: now,
        }
    }

    #[test]
    fn history_keeps_independent_attempts_and_scopes_by_full_workspace() {
        let mut tasks = Tasks::default();
        tasks.remember(ended(1, "a/repo", Phase::Completed));
        tasks.remember(ended(2, "b/repo", Phase::CheckReceipt));
        tasks.remember(ended(3, "a/repo", Phase::Replayed));
        let rows = tasks.rows(Some(Path::new("a/repo")));
        assert_eq!(
            rows.iter().map(|r| r.info.number).collect::<Vec<_>>(),
            [3, 1]
        );
        assert_eq!(rows[0].phase, Phase::Replayed);
        assert_eq!(tasks.rows(None).len(), 3);
        assert!(tasks.check(Path::new("b/repo"), "shared", true).is_ok());
    }

    #[test]
    fn retained_records_are_bounded_by_settlement_order() {
        let mut tasks = Tasks::default();
        for i in 1..=HISTORY_LIMIT + 2 {
            tasks.remember(ended(i, "repo", Phase::Completed));
        }
        tasks.remember(ended(0, "repo", Phase::Cancelled));
        let rows = tasks.rows(None);
        assert_eq!(rows.len(), HISTORY_LIMIT);
        assert_eq!(rows[0].info.number, 0);
        assert_eq!(rows.last().unwrap().info.number, 4);
    }

    #[test]
    fn attention_combines_live_interactions_and_unknown_results_only() {
        for phase in [Phase::WaitingForApproval, Phase::WaitingForInput] {
            assert!(Filter::Attention.includes(true, phase));
            assert!(Filter::Live.includes(true, phase));
            assert!(!Filter::History.includes(true, phase));
        }
        assert!(Filter::Attention.includes(false, Phase::CheckReceipt));
        assert!(Filter::History.includes(false, Phase::CheckReceipt));
        for phase in [Phase::Completed, Phase::Replayed, Phase::Cancelled] {
            assert!(!Filter::Attention.includes(false, phase));
            assert!(!Filter::Live.includes(false, phase));
        }
        assert!(!Filter::Attention.includes(true, Phase::Stopping));
    }

    #[test]
    fn timing_distinguishes_elapsed_duration_from_history_age() {
        assert_eq!(elapsed(Duration::ZERO), "不足 1 秒");
        assert_eq!(elapsed(Duration::from_secs(61)), "1 分 01 秒");
        assert_eq!(age(Duration::from_secs(61)), "1 分钟前");
    }
}
