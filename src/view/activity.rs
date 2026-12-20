use super::*;
use crate::report::{Report, State, Step};
use gpui_kit::component::{clipboard::Clipboard, progress::Progress};

const PAGE: usize = 8;

#[derive(Default, Clone, Copy)]
pub(crate) struct ToolView {
    mode: Filter,
    // Anchor by original call number, even when the retained window shifts.
    through: Option<usize>,
}

fn status(state: State) -> (&'static str, u32) {
    match state {
        State::Running => ("进行中", PEACH),
        State::Failed => ("失败或拒绝", 0xff9890),
        State::Unconfirmed => ("结果未确认", PEACH),
        State::Done => ("已完成", GREEN),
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
            .enumerate()
            .filter(|(_, step)| self.mode.includes(step.state))
            .map(|(i, step)| (report.omitted + i + 1, step))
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
    Summary,
    All,
    Issues,
    Running,
}

impl Filter {
    fn includes(self, state: State) -> bool {
        match self {
            Self::Summary => false,
            Self::All => true,
            Self::Running => state == State::Running,
            Self::Issues => matches!(state, State::Failed | State::Unconfirmed),
        }
    }
}

impl Desk {
    fn show_tools(
        &mut self,
        ix: usize,
        mode: Filter,
        through: Option<usize>,
        cx: &mut Context<Self>,
    ) {
        // Keep the filter buttons under the pointer as the card expands.
        if mode != Filter::Summary {
            self.transcript_list
                .scroll_to(self.transcript_list.logical_scroll_top());
        }
        self.tool_view = ToolView { mode, through };
        self.remeasure_header(ix);
        cx.notify();
    }
    pub(super) fn activity(&self, ix: usize, desk: Entity<Self>) -> impl IntoElement {
        let report = &self.report;
        let mut detail = v_flex()
            .gap_2()
            .text_size(px(12.))
            .text_color(rgb(DIM))
            .child(
                h_flex()
                    .gap_2()
                    .child(icon(I::Cpu, DIM, 14.))
                    .child(div().truncate().child(if report.model.is_empty() {
                        "模型未报告".into()
                    } else {
                        report.model.clone()
                    }))
                    .child(div().flex_1())
                    .when_some(report.context, |el, (used, total)| {
                        let percent = 100. * used as f32 / total as f32;
                        el.child(
                            div().w(px(80.)).child(
                                Progress::new("context")
                                    .small()
                                    .color(rgb(GREEN))
                                    .accessibility_label("上下文占用")
                                    .value(percent),
                            ),
                        )
                        .child(if used > 0 && percent < 0.1 {
                            format!("上下文  {used} / {total}  ·  <0.1%")
                        } else {
                            format!("上下文  {used} / {total}  ·  {percent:.1}%")
                        })
                    })
                    .when(report.context.is_none(), |el| el.child("上下文未报告")),
            )
            .when_some(report.usage.clone(), |el, usage| el.child(usage))
            .when(report.verification_failed, |el| {
                el.child(
                    div()
                        .text_color(rgb(PEACH))
                        .child("未能核实服务端实际使用的模型或推理强度。已保留回复。"),
                )
            });
        if !report.steps.is_empty() {
            let failed = report
                .steps
                .iter()
                .filter(|s| s.state == State::Failed)
                .count();
            let running = report.running_tools();
            let mut summary = format!("工具调用  {}", report.steps.len());
            if report.omitted > 0 {
                summary = format!("最近 {} 次工具调用", report.steps.len());
            }
            if let Some((count, _)) = running {
                summary.push_str(&format!("  ·  {count} 进行中"))
            }
            if failed > 0 {
                summary.push_str(&format!("  ·  {failed} 失败"))
            }
            let unknown = report
                .steps
                .iter()
                .filter(|s| s.state == State::Unconfirmed)
                .count();
            if unknown > 0 {
                summary.push_str(&format!("  ·  {unknown} 未确认"));
            }
            let issues = failed + unknown > 0;
            let view = self.tool_view;
            let expanded = view.mode != Filter::Summary;
            let show_all = desk.clone();
            let review = desk.clone();
            detail = detail.child(
                h_flex()
                    .gap_2()
                    .flex_wrap()
                    .child(
                        Button::new("activity")
                            .small()
                            .ghost()
                            .icon(if expanded {
                                I::ChevronDown
                            } else {
                                I::ChevronRight
                            })
                            .label(summary)
                            .on_click(move |_, _, cx| {
                                show_all.update(cx, |s, cx| {
                                    s.show_tools(
                                        ix,
                                        if expanded {
                                            Filter::Summary
                                        } else {
                                            Filter::All
                                        },
                                        None,
                                        cx,
                                    );
                                })
                            }),
                    )
                    .children(
                        [
                            (Filter::Issues, "只看异常", issues),
                            (Filter::Running, "只看进行中", running.is_some()),
                        ]
                        .into_iter()
                        .filter(|(mode, _, available)| *available || view.mode == *mode)
                        .map(|(mode, label, _)| {
                            let filter = desk.clone();
                            let selected = view.mode == mode;
                            Button::new(label)
                                .small()
                                .ghost()
                                .label(if selected { "显示全部" } else { label })
                                .on_click(move |_, _, cx| {
                                    filter.update(cx, |s, cx| {
                                        s.show_tools(
                                            ix,
                                            if selected { Filter::All } else { mode },
                                            None,
                                            cx,
                                        )
                                    })
                                })
                        }),
                    )
                    .when(
                        self.review_base.is_some()
                            || report
                                .steps
                                .iter()
                                .any(|step| step.files.is_some_and(|count| count > 0)),
                        |el| {
                            el.child(
                                Button::new("tool-review")
                                    .small()
                                    .ghost()
                                    .label(if self.review_base.is_some() {
                                        "核对项目变更"
                                    } else {
                                        "查看项目变更"
                                    })
                                    .disabled(self.job.is_some() || self.loading_changes)
                                    .tooltip("预览当前项目全部 Git 变更，包含已有修改")
                                    .on_click(move |_, _, cx| {
                                        review.update(cx, |s, cx| s.preview(cx))
                                    }),
                            )
                        },
                    )
                    .when(!expanded, |el| {
                        el.child(div().truncate().child(running.map_or_else(
                            || report.steps.back().unwrap().label.clone(),
                            |(_, label)| label.to_owned(),
                        )))
                    }),
            );
            if expanded {
                let page = view.page(report);
                let end = page.start + page.calls.len();
                let count = if page.total == 0 {
                    "没有符合条件的调用".to_owned()
                } else {
                    format!("第 {}–{end} 项 / 共 {} 项", page.start + 1, page.total)
                };
                let tools = h_flex()
                    .gap_2()
                    .child(count)
                    .when(report.omitted > 0, |el| {
                        el.child(format!("已省略较早的 {} 项", report.omitted))
                    })
                    .child(div().flex_1())
                    .when(page.total > PAGE, |el| {
                        el.children(
                            [
                                ("上一页", page.earlier, false),
                                ("下一页", page.later, end + PAGE >= page.total),
                            ]
                            .map(|(label, target, latest)| {
                                let handle = desk.clone();
                                let through = if latest { None } else { target };
                                Button::new(label)
                                    .small()
                                    .ghost()
                                    .label(label)
                                    .disabled(target.is_none())
                                    .on_click(move |_, _, cx| {
                                        handle.update(cx, |s, cx| {
                                            s.show_tools(ix, view.mode, through, cx)
                                        })
                                    })
                            }),
                        )
                    })
                    .when(page.total > 0, |el| {
                        el.child(
                            Clipboard::new("copy-tools")
                                .tooltip("复制本页工具摘要")
                                .accessibility_label("复制本页工具摘要")
                                .value(page.summary()),
                        )
                    });
                detail = detail.child(
                    v_flex()
                        .rounded_lg()
                        .bg(rgb(CARD))
                        .px_3()
                        .py_2()
                        .gap_1()
                        .child(tools)
                        .children(page.calls.into_iter().map(|(number, item)| {
                            let (label, color) = status(item.state);
                            h_flex()
                                .gap_3()
                                .py_1()
                                .child(div().w(px(36.)).child(format!("#{number}")))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_color(rgb(FG))
                                        .child(item.label.clone()),
                                )
                                .when_some(item.files, |el, n| el.child(format!("{n} 个文件")))
                                .child(div().text_color(rgb(color)).child(label))
                        })),
                );
            }
        }
        detail
    }
}

#[cfg(test)]
mod tests {
    use super::{Filter, Report, State, ToolView};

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
        };
        assert_eq!(
            view.page(&report).summary(),
            "#2 修改文件 · 失败或拒绝 · 2 个文件\n#3 读取 · 结果未确认"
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
        assert!(
            states
                .iter()
                .all(|s| Filter::All.includes(*s) && !Filter::Summary.includes(*s))
        );
    }
}
