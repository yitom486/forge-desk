use super::*;
use crate::report::{Report, State, Step};
use gpui_kit::component::{clipboard::Clipboard, progress::Progress};

const PAGE: usize = 8;

#[derive(Default, Clone, Copy)]
pub(crate) struct ToolView {
    mode: Filter,
    pub(super) expanded: bool,
    breakdown: bool,
    // Anchor by original call number, even when the retained window shifts.
    through: Option<usize>,
}

fn status(state: State) -> (&'static str, u32) {
    match state {
        State::Running => ("进行中", palette().accent),
        State::Failed => ("失败或拒绝", palette().danger),
        State::Unconfirmed => ("结果未确认", palette().accent),
        State::Done => ("已完成", palette().success),
    }
}

struct Page<'a> {
    calls: Vec<(usize, &'a Step)>,
    earlier: Option<usize>,
    later: Option<usize>,
    total: usize,
    start: usize,
}

impl ToolView {
    fn page(self, report: &Report) -> Page<'_> {
        let mut calls: Vec<_> = report
            .steps
            .iter()
            .filter(|step| self.mode.includes(step.state))
            .map(|step| (step.number, step))
            .collect();
        let total = calls.len();
        let end = self.through.filter(|_| total > PAGE).map_or(total, |last| {
            let n = calls.partition_point(|(number, _)| *number <= last);
            if n == 0 { total.min(PAGE) } else { n }
        });
        let start = end.saturating_sub(PAGE);
        let earlier = start.checked_sub(1).map(|i| calls[i].0);
        let later = (end < total).then(|| calls[(end + PAGE).min(total) - 1].0);
        calls.truncate(end);
        calls.drain(..start);
        Page {
            calls,
            earlier,
            later,
            total,
            start,
        }
    }
}

impl Page<'_> {
    fn summary(&self) -> String {
        self.calls
            .iter()
            .rev()
            .map(|(number, step)| {
                let files = step
                    .files
                    .map_or_else(String::new, |n| format!(" · {n} 个文件"));
                format!("#{number} {} · {}{files}", step.label, status(step.state).0)
            })
            .collect::<Vec<_>>()
            .join("\n")
    }
}

#[derive(Default, Clone, Copy, PartialEq, Eq)]
enum Filter {
    #[default]
    All,
    Issues,
    Running,
}

impl Filter {
    fn includes(self, state: State) -> bool {
        match self {
            Self::All => true,
            Self::Running => state == State::Running,
            Self::Issues => matches!(state, State::Failed | State::Unconfirmed),
        }
    }
}

fn count(value: u64) -> String {
    let digits = value.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

fn scope_name(scope: turnforge::UsageScope) -> &'static str {
    use turnforge::UsageScope::*;
    match scope {
        Turn => "本轮",
        Session => "会话累计",
        LastCall => "最近调用",
        Snapshot => "用量快照",
    }
}

fn context_label(context: Option<(u64, u64)>, estimated: bool) -> Option<String> {
    let (used, limit) = context.filter(|&(_, limit)| limit != 0)?;
    let percent = 100. * used as f64 / limit as f64;
    let value = if used > 0 && percent < 0.1 {
        "<0.1%".to_owned()
    } else {
        format!("{percent:.1}%")
    };
    Some(format!(
        "上下文 {}{value}",
        if estimated { "≈" } else { "" }
    ))
}

fn usage_rows(report: &Report, codex: bool) -> Vec<(&'static str, String)> {
    let Some((_, u)) = report.usage else {
        return vec![];
    };
    // Keep each native measurement independent. Only Codex specifies that
    // cached reads and reasoning are already included in input and output.
    [
        ("输入", u.input_tokens),
        (
            if codex {
                "　其中缓存读取"
            } else {
                "缓存读取"
            },
            u.cached_read_tokens,
        ),
        ("输出", u.output_tokens),
        (
            if codex { "　其中推理" } else { "推理" },
            u.reasoning_tokens,
        ),
        ("缓存写入", u.cached_write_tokens),
    ]
    .into_iter()
    .filter_map(|(key, value)| Some((key, count(value?.try_into().ok()?))))
    .collect()
}

fn usage_heading(report: &Report) -> Option<String> {
    let (scope, usage) = report.usage?;
    let scope = scope_name(scope);
    match usage.total_tokens.and_then(|n| u64::try_from(n).ok()) {
        Some(total) => Some(format!("{scope} {} Token", count(total))),
        None if !usage_rows(report, false).is_empty() => Some(format!("{scope} Token 明细")),
        _ => None,
    }
}

fn tool_row(number: usize, step: &Step, inline: bool) -> impl IntoElement {
    let (label, color) = status(step.state);
    h_flex()
        .id((if inline { "inline-step" } else { "tool-step" }, number - 1))
        .test_support()
        .w_full()
        .min_w_0()
        .flex_shrink_0()
        .gap_2()
        .child(format!("#{number}"))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_color(rgb(palette().text))
                .child(step.label.clone()),
        )
        .when_some(step.files, |el, n| el.child(format!("{n} 个文件")))
        .child(div().text_color(rgb(color)).child(label))
}

impl Desk {
    pub(super) fn usage_link(&self, desk: Entity<Self>, live: bool) -> Option<impl IntoElement> {
        let context = context_label(self.report.context, self.native());
        let total = usage_heading(&self.report);
        let label = context.clone().or_else(|| total.clone())?;
        let tip = [context, total, Some("查看用量明细".to_owned())]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(" · ");
        Some(
            Button::new("usage-details")
                .small()
                .ghost()
                .text_color(rgb(palette().muted))
                .label(label)
                .when(!live, |b| {
                    b.child(icon(I::ChevronRight, palette().muted, 12.))
                })
                .tooltip(tip)
                .on_click(move |_, w, cx| {
                    desk.update(cx, |s, cx| {
                        let open = s.active_pane() == Some(dock::Pane::Tools);
                        if !open || s.tool_view.breakdown {
                            s.toggle_pane(dock::Pane::Tools, w, cx);
                        }
                        s.tool_view.breakdown = true;
                        cx.notify();
                    })
                }),
        )
    }

    pub(super) fn tool_feed(&self, cx: &Context<Self>) -> impl IntoElement {
        let report = &self.report;
        let total = report.omitted + report.steps.len();
        let view = self.tool_view;
        let page = view.page(report);
        let context = context_label(report.context, self.native()).zip(report.context);
        let usage = usage_rows(report, self.native());
        let scroll = div()
            .id("tool-feed")
            .test_support()
            .size_full()
            .overflow_y_scroll();
        let mut feed = v_flex()
            .w_full()
            .p_3()
            .gap_3()
            .text_size(px(12.))
            .text_color(rgb(palette().muted))
            .when(
                !report.model.is_empty() && report.model != self.agent_name(),
                |el| {
                    el.child(
                        div()
                            .truncate()
                            .text_color(rgb(palette().text))
                            .child(report.model.clone()),
                    )
                },
            )
            .when_some(context, |el, (label, (used, limit))| {
                el.child(
                    v_flex()
                        .gap_1()
                        .child(h_flex().justify_between().child(label).child(format!(
                            "{} / {}",
                            count(used),
                            count(limit)
                        )))
                        .child(
                            Progress::new("context")
                                .small()
                                .color(rgb(palette().success))
                                .accessibility_label("上下文占用")
                                .value((100. * used as f64 / limit as f64).min(100.) as f32),
                        )
                        .when(self.native(), |el| el.child("按最近一次模型调用估算。")),
                )
            })
            .when_some(usage_heading(report), |el, title| {
                el.child(
                    v_flex()
                        .gap_1()
                        .child(
                            Button::new("usage-breakdown")
                                .small()
                                .ghost()
                                .icon(if view.breakdown {
                                    I::ChevronDown
                                } else {
                                    I::ChevronRight
                                })
                                .label(title)
                                .tooltip("展开或收起 Token 明细")
                                .on_click(cx.listener(|s, _, _, cx| {
                                    s.tool_view.breakdown = !s.tool_view.breakdown;
                                    cx.notify();
                                })),
                        )
                        .when(view.breakdown, |el| {
                            el.children(usage.into_iter().map(|(label, n)| {
                                h_flex()
                                    .justify_between()
                                    .child(label)
                                    .child(div().text_color(rgb(palette().text)).child(n))
                            }))
                            .when(
                                self.native()
                                    && report.usage.is_some_and(|(scope, _)| {
                                        scope == turnforge::UsageScope::Session
                                    }),
                                |el| el.child("本轮用量无法单独确认，显示会话累计值。"),
                            )
                            .when(self.native() && report.context.is_some(), |el| {
                                el.child("上下文取最近一次调用，累计用量可超过窗口容量。")
                            })
                        }),
                )
            });
        if total == 0 {
            return scroll.child(feed.child(if self.job.is_some() {
                "本轮暂未收到工具事件"
            } else {
                "暂无工具调用记录"
            }));
        }
        feed = feed
            .child(
                h_flex()
                    .border_t_1()
                    .border_color(rgb(palette().border))
                    .pt_3()
                    .child(
                        div()
                            .text_color(rgb(palette().text))
                            .child(format!("工具调用 · {total}")),
                    )
                    .child(div().flex_1())
                    .when(page.total > 0, |el| {
                        el.child(
                            Clipboard::new("copy-tools")
                                .tooltip("复制本页工具摘要")
                                .accessibility_label("复制本页工具摘要")
                                .value(page.summary()),
                        )
                    }),
            )
            .child(
                h_flex().gap_1().children(
                    [
                        (Filter::All, "全部"),
                        (Filter::Running, "进行中"),
                        (Filter::Issues, "异常"),
                    ]
                    .map(|(mode, label)| {
                        Button::new(label)
                            .small()
                            .ghost()
                            .label(label)
                            .when(view.mode == mode, |b| {
                                b.bg(rgb(palette().surface)).text_color(rgb(palette().text))
                            })
                            .on_click(cx.listener(move |s, _, _, cx| {
                                s.tool_view.mode = mode;
                                s.tool_view.through = None;
                                cx.notify();
                            }))
                    }),
                ),
            )
            .when(report.peak_running > 1, |el| {
                let running = report.running_tools().map_or(0, |(n, _)| n);
                el.child(format!(
                    "当前进行中 {running}  ·  本轮并发峰值 {}",
                    report.peak_running
                ))
            })
            .when(report.omitted > 0, |el| {
                el.child(format!("已省略 {} 条结束记录", report.omitted))
            })
            .when(report.incomplete, |el| {
                el.child("并发记录超出显示上限，统计不完整")
            })
            .when(page.total == 0, |el| el.child("没有符合条件的调用"))
            .children(
                page.calls
                    .iter()
                    .rev()
                    .map(|(number, step)| tool_row(*number, step, false)),
            );
        let end = page.start + page.calls.len();
        scroll.child(
            feed.when(page.total > PAGE, |el| {
                el.child(
                    h_flex()
                        .gap_1()
                        .child(format!("{}–{end} / {}", page.start + 1, page.total))
                        .child(div().flex_1())
                        .children(
                            [
                                ("较早", page.earlier, false),
                                ("较新", page.later, end + PAGE >= page.total),
                            ]
                            .map(|(label, target, latest)| {
                                Button::new(label)
                                    .small()
                                    .ghost()
                                    .label(label)
                                    .disabled(target.is_none())
                                    .on_click(cx.listener(move |s, _, _, cx| {
                                        s.tool_view.through = if latest { None } else { target };
                                        cx.notify();
                                    }))
                            }),
                        ),
                )
            })
            .when(
                self.review_base.is_some()
                    || report
                        .steps
                        .iter()
                        .any(|step| step.files.is_some_and(|n| n > 0)),
                |el| {
                    el.child(
                        Button::new("tool-review")
                            .small()
                            .outline()
                            .label("查看项目变更")
                            .disabled(self.job.is_some() || self.loading_changes)
                            .tooltip("包含本轮之前的 Git 修改")
                            .on_click(cx.listener(|s, _, _, cx| s.preview(cx))),
                    )
                },
            )
            .child("仅显示调用摘要，不含参数和输出。"),
        )
    }

    pub(super) fn inline_tools(&self, desk: Entity<Self>) -> impl IntoElement {
        let report = &self.report;
        let issues = report
            .steps
            .iter()
            .any(|s| Filter::Issues.includes(s.state));
        let link = |mode, id, label| {
            let handle = desk.clone();
            Button::new(id)
                .small()
                .ghost()
                .label(label)
                .on_click(move |_, w, cx| {
                    handle.update(cx, |s, cx| {
                        s.tool_view.mode = mode;
                        s.tool_view.through = None;
                        s.tool_view.breakdown = false;
                        if s.active_pane() != Some(dock::Pane::Tools) {
                            s.toggle_pane(dock::Pane::Tools, w, cx);
                        }
                        cx.notify();
                    })
                })
        };
        v_flex()
            .w_full()
            .min_w_0()
            .pl_3()
            .gap_2()
            .border_l_1()
            .border_color(rgb(palette().border))
            .text_size(px(12.))
            .text_color(rgb(palette().muted))
            .children(
                report
                    .steps
                    .iter()
                    .rev()
                    .take(3)
                    .map(|step| tool_row(step.number, step, true)),
            )
            .child(
                h_flex()
                    .gap_1()
                    .child(link(Filter::All, "all-calls", "查看全部"))
                    .when(issues, |el| {
                        el.child(
                            link(Filter::Issues, "issue-calls", "只看异常")
                                .text_color(rgb(palette().accent)),
                        )
                    }),
            )
    }

    pub(super) fn activity(&self, ix: usize, desk: Entity<Self>) -> impl IntoElement {
        let report = &self.report;
        let mut label = format!("工具 {}", report.steps.len() + report.omitted);
        for (state, name) in [
            (State::Running, "进行中"),
            (State::Failed, "失败"),
            (State::Unconfirmed, "未确认"),
        ] {
            let n = report.steps.iter().filter(|s| s.state == state).count();
            if n > 0 {
                label.push_str(&format!(" · {n} {name}"));
            }
        }
        Button::new("activity")
            .small()
            .ghost()
            .text_color(rgb(palette().muted))
            .icon(if self.tool_view.expanded {
                I::ChevronDown
            } else {
                I::ChevronRight
            })
            .label(label)
            .tooltip("展开或收起最近三次工具调用")
            .on_click(move |_, _, cx| {
                desk.update(cx, |s, cx| {
                    s.toggle_inline_tools(ix, cx);
                })
            })
    }
}

#[cfg(test)]
mod tests {
    use super::{Filter, Report, State, ToolView};
    use turnforge::{UsageScope, UsageSnapshot};

    #[test]
    fn context_is_independent_of_server_totals_and_inclusive_subcounts() {
        let mut report = Report {
            context: Some((75597, 258400)),
            usage: Some((
                UsageScope::Turn,
                UsageSnapshot {
                    total_tokens: Some(779233),
                    input_tokens: Some(772512),
                    output_tokens: Some(6721),
                    reasoning_tokens: Some(307),
                    cached_read_tokens: Some(712101),
                    ..Default::default()
                },
            )),
            ..Default::default()
        };
        assert_eq!(
            super::context_label(report.context, true).unwrap(),
            "上下文 ≈29.3%"
        );
        let rows = super::usage_rows(&report, true);
        assert_eq!(super::usage_heading(&report).unwrap(), "本轮 779,233 Token");
        assert_eq!(rows.len(), 4);
        assert_eq!(rows[1].1, "712,101");
        assert_eq!(rows[3].1, "307");
        assert_eq!(super::context_label(Some((5, 0)), true), None);
        assert_eq!(
            super::context_label(Some((1, 10000)), false).unwrap(),
            "上下文 <0.1%"
        );
        let (_, u) = report.usage.as_mut().unwrap();
        u.total_tokens = None;
        u.cached_write_tokens = Some(0);
        u.reasoning_tokens = Some(-1);
        let rows = super::usage_rows(&report, false);
        assert_eq!(rows.len(), 4);
        assert_eq!(rows[0].0, "输入");
        assert_eq!(rows.last().unwrap().1, "0");
    }

    #[test]
    fn totals_are_scoped_and_never_inferred_from_components() {
        let mut report = Report::default();
        for (scope, label) in [
            (UsageScope::Turn, "本轮"),
            (UsageScope::Session, "会话累计"),
            (UsageScope::LastCall, "最近调用"),
            (UsageScope::Snapshot, "用量快照"),
        ] {
            let mut usage = UsageSnapshot {
                input_tokens: Some(100),
                output_tokens: Some(40),
                ..Default::default()
            };
            report.usage = Some((scope, usage));
            assert_eq!(
                super::usage_heading(&report).unwrap(),
                format!("{label} Token 明细")
            );
            usage.total_tokens = Some(119);
            report.usage = Some((scope, usage));
            assert_eq!(
                super::usage_heading(&report).unwrap(),
                format!("{label} 119 Token")
            );
        }
        report.usage = Some((UsageScope::Turn, UsageSnapshot::default()));
        assert!(super::usage_heading(&report).is_none());
    }

    #[test]
    fn paging_is_bounded_and_anchored_across_retention_and_new_calls() {
        let mut report = Report::default();
        let add = |r: &mut Report, n: usize| {
            r.merge(format!("private-{n}"), "读取".into(), State::Done, None)
        };
        for n in 1..=67 {
            add(&mut report, n);
        }
        let mut view = ToolView {
            mode: Filter::All,
            through: None,
            ..Default::default()
        };
        let newest = view.page(&report);
        assert_eq!(newest.calls.len(), 8);
        assert_eq!(newest.calls[0].0, 60);
        assert_eq!(newest.later, None);
        view.through = newest.earlier;
        add(&mut report, 68);
        let older = view.page(&report);
        assert_eq!((older.calls[0].0, older.calls[7].0), (52, 59));
        assert_eq!(older.later, Some(67));
        view.through = Some(2);
        assert_eq!(view.page(&report).calls[0].0, 5);
    }

    #[test]
    fn filtered_summary_uses_only_visible_fields_and_original_ordinals() {
        let mut report = Report::default();
        report.merge("a".into(), "等待".into(), State::Running, None);
        report.merge("private".into(), "修改文件".into(), State::Failed, Some(2));
        report.merge("c".into(), "读取".into(), State::Unconfirmed, None);
        let mut view = ToolView {
            mode: Filter::Issues,
            through: None,
            ..Default::default()
        };
        assert_eq!(
            view.page(&report).summary(),
            "#3 读取 · 结果未确认\n#2 修改文件 · 失败或拒绝 · 2 个文件"
        );
        view.mode = Filter::Running;
        assert_eq!(view.page(&report).summary(), "#1 等待 · 进行中");
        report.finish();
        assert!(view.page(&report).calls.is_empty());
    }

    #[test]
    fn tool_filter_keeps_unconfirmed_separate_from_running_and_done() {
        let states = [
            State::Running,
            State::Done,
            State::Failed,
            State::Unconfirmed,
        ];
        assert_eq!(
            states.map(|s| Filter::Issues.includes(s)),
            [false, false, true, true]
        );
        assert!(states.iter().all(|s| Filter::All.includes(*s)));
    }
}
