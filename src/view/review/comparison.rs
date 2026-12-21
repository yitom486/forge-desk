use super::*;
use changes::baseline::{Baseline, Change, Row};

#[derive(Default)]
pub(super) struct Comparison {
    pub(super) current: Option<Arc<Baseline>>,
    rows: Vec<Row>,
    only_changes: bool,
    pub(super) open: bool,
}

impl Review {
    pub(crate) fn comparison_filter(&self) -> Option<bool> {
        self.comparison.open.then_some(self.comparison.only_changes)
    }
    pub(crate) fn compare(
        &mut self,
        current: Option<Arc<Baseline>>,
        base: Option<&Baseline>,
        reopen: Option<bool>,
    ) {
        let open = reopen.is_some() && base.is_some() && current.is_some();
        self.comparison = Comparison {
            rows: base
                .zip(current.as_deref())
                .map_or_else(Vec::new, |(base, now)| base.compare(now)),
            current,
            open,
            only_changes: reopen.unwrap_or(false),
        };
    }

    pub(super) fn focus_patch(&mut self, group: changes::Group, path: &str, cx: &mut App) -> bool {
        for (i, tab) in self.tabs.iter_mut().enumerate() {
            if tab.group == Some(group)
                && !tab.truncated
                && let Body::Patch(patch) = &mut tab.content
                && let Some(file) = patch.files.iter().position(|f| f.path().as_str() == path)
            {
                self.index = i;
                patch.select(Some(file), cx);
                self.comparison.open = false;
                return true;
            }
        }
        false
    }
}

impl Desk {
    fn pin_baseline(&mut self, clear: bool, cx: &mut Context<Self>) {
        if self.loading_changes {
            return;
        }
        let Some(review) = &mut self.changes else {
            return;
        };
        let current = review.comparison.current.clone();
        if !clear && current.is_none() {
            return;
        }
        self.review_base = if clear { None } else { current.clone() };
        review.compare(current, self.review_base.as_deref(), None);
        self.confirm_commit = None;
        cx.notify();
    }

    pub(super) fn baseline_bar(&self, review: &Review, cx: &mut Context<Self>) -> impl IntoElement {
        let compare = &review.comparison;
        let pinned = self.review_base.is_some();
        let available = compare.current.is_some();
        let changed = compare.rows.partition_point(|r| r.change.different());
        let hint = if !available {
            "预览不完整或无法核对路径，暂不能比较。"
        } else if pinned {
            "包含手动修改。未跟踪和二进制只比较路径。"
        } else {
            "执行任务前记住当前预览，之后可核对补丁变化。"
        };
        let toggle = if compare.open {
            "返回补丁".to_owned()
        } else {
            format!("对比基准 · {changed} 项变化")
        };
        let pin_tip = "记住当前预览的路径和补丁摘要，仅在本窗口和当前项目有效";
        h_flex()
            .w_full()
            .gap_2()
            .text_size(px(13.))
            .text_color(rgb(palette().muted))
            .when(available, |el| {
                el.child(
                    Button::new("pin-baseline")
                        .small()
                        .outline()
                        .disabled(self.loading_changes)
                        .label(if pinned {
                            "重设基准"
                        } else {
                            "设为基准"
                        })
                        .tooltip(pin_tip)
                        .on_click(cx.listener(|s, _, _, cx| s.pin_baseline(false, cx))),
                )
            })
            .when(pinned && available, |el| {
                el.child(
                    Button::new("compare-baseline")
                        .small()
                        .outline()
                        .disabled(self.loading_changes)
                        .label(toggle)
                        .on_click(cx.listener(|s, _, _, cx| {
                            if let Some(r) = &mut s.changes {
                                r.comparison.open = !r.comparison.open;
                                s.confirm_commit = None;
                                cx.notify();
                            }
                        })),
                )
            })
            .when(compare.open, |el| {
                el.child(
                    Checkbox::new("filter-changes")
                        .label("只看变化")
                        .checked(compare.only_changes)
                        .on_change(cx.listener(|s, value: &bool, _, cx| {
                            if let Some(r) = &mut s.changes {
                                r.comparison.only_changes = *value;
                                cx.notify();
                            }
                        })),
                )
            })
            .child(div().min_w_0().flex_1().truncate().child(hint))
            .when(pinned, |el| {
                el.child(
                    Button::new("clear-baseline")
                        .small()
                        .ghost()
                        .label("清除基准")
                        .disabled(self.loading_changes)
                        .on_click(cx.listener(|s, _, _, cx| s.pin_baseline(true, cx))),
                )
            })
    }

    pub(super) fn comparison_rows(&self, review: &Review, cx: &mut Context<Self>) -> AnyElement {
        let comparison = &review.comparison;
        let n = if comparison.only_changes {
            comparison.rows.partition_point(|r| r.change.different())
        } else {
            comparison.rows.len()
        };
        if n == 0 {
            return div()
                .p_3()
                .child(if comparison.rows.is_empty() {
                    "两次预览均无变更。"
                } else {
                    "未发现能确认的变化。取消筛选可查看仅核对路径的文件。"
                })
                .into_any_element();
        }
        uniform_list(
            ("baseline-files",usize::from(comparison.only_changes)),
            n,
            cx.processor(|s, range: std::ops::Range<usize>, _, cx| {
                let Some(review) = &s.changes else {
                    return vec![];
                };
                range
                    .filter_map(|i| {
                        let row = review.comparison.rows.get(i)?;
                        let group = row.group;
                        let path = row.path.clone();
                        let label = match group {
                            changes::Group::Working => "未暂存",
                            changes::Group::Staged => "已暂存",
                            changes::Group::Untracked => "未跟踪",
                        };
                        let (change, color) = match row.change {
                            Change::Entered => ("组内新增", palette().success),
                            Change::Changed => ("补丁变化", palette().accent),
                            Change::Left => ("移出分组", palette().muted),
                            Change::PathOnly => ("仅路径相同", palette().muted),
                            Change::Same => ("补丁相同", palette().muted),
                        };
                        let untracked = group == changes::Group::Untracked;
                        Some(
                            h_flex()
                                .w_full()
                                .h(px(40.))
                                .gap_2()
                                .text_size(px(13.))
                                .child(div().w(px(85.)).text_color(rgb(color)).child(change))
                                .child(div().w(px(62.)).text_color(rgb(palette().muted)).child(label))
                                .child(div().min_w_0().flex_1().truncate().child(path.clone()))
                                .when(row.change != Change::Left, |el| {
                                    el.child(
                                        Button::new(("baseline-open", i))
                                            .small()
                                            .ghost()
                                            .label(if untracked {
                                                "打开文件"
                                            } else {
                                                "查看补丁"
                                            })
                                            .tooltip(if untracked {path.clone()} else {format!("{path} · 打开当前 Git 完整补丁，包括基准中已有的修改")})
                                            .disabled(untracked && !safe_path(&path))
                                            .on_click(cx.listener(move |s, _, _, cx| {
                                                if untracked {
                                                    s.open_project(Some(path.clone().into()), cx);
                                                } else if let Some(review) = &mut s.changes {
                                                    review.focus_patch(group, &path, cx);
                                                    s.confirm_commit = None;
                                                    cx.notify();
                                                }
                                            })),
                                    )
                                }),
                        )
                    })
                    .collect::<Vec<_>>()
            }),
        )
        .flex_1()
        .min_h_0()
        .w_full()
        .into_any_element()
    }
}
