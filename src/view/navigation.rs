use super::*;
use gpui_kit::component::input::Input;
impl Desk {
    pub(super) fn sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let locked = self.job.is_some()
            || self.fetching
            || self.loading_changes
            || self.picking
            || self.loading
            || self.queue.editing
            || self.queue.steering;
        let ws = self.workspace.as_ref();
        let query = self.session_filter.read(cx).value().trim().to_lowercase();
        let mut rows = ws
            .map(|ws| self.drafts.rows(&ws.root, &self.data.sessions))
            .unwrap_or_default();
        let lib = cx.global::<Library>();
        let labels = ws.and_then(|ws| lib.labels(&ws.root));
        if let (Some(ws), Some(drafts)) = (ws, &lib.drafts) {
            for saved in drafts.rows(&ws.root, &[]) {
                if saved.id == self.selected {
                    continue;
                }
                if let Some(row) = rows.iter_mut().find(|r| r.id == saved.id) {
                    row.draft = true;
                } else {
                    rows.push(saved);
                }
            }
        }
        let current = self.input.read(cx).value();
        if !current.is_empty() && ws.is_some() && self.job.is_none() && !self.loading {
            if let Some(row) = rows.iter_mut().find(|r| r.id == self.selected) {
                row.draft = true;
            } else {
                rows.push(drafts::Row {
                    id: &self.selected,
                    title: current.trim().lines().next().unwrap_or("新对话"),
                    draft: true,
                });
            }
        }
        let pinned = |id: &str| labels.and_then(|m| m.get(id)).is_some_and(|n| n.pinned);
        for row in &mut rows {
            if let Some(label) = labels.and_then(|m| m.get(row.id))
                && !label.title.is_empty()
            {
                row.title = &label.title;
            }
        }
        rows.sort_by_key(|row| !pinned(row.id));
        let archived = |id: &str| labels.and_then(|m| m.get(id)).is_some_and(|l| l.archived);
        let count = rows.iter().filter(|r| archived(r.id)).count();
        rows.retain(|r| archived(r.id) == self.history.archived);
        let total = rows.len();
        if !query.is_empty() {
            rows.retain(|row| {
                if self.history.full {
                    return self.history.hits.contains_key(row.id);
                }
                row.title.to_lowercase().contains(&query)
                    || crate::profiles::Profile::for_topic(&self.agents.all, row.id)
                        .is_some_and(|p| p.label.to_lowercase().contains(&query))
            });
        }
        let path = ws
            .map(|s| s.scope.clone())
            .unwrap_or_else(|| "选择本地项目".into());
        let program = self.profile().is_some_and(|p| p.program.is_some());
        v_flex()
            .w(px(242.))
            .flex_shrink_0()
            .h_full()
            .bg(rgb(SIDE))
            .border_r_1()
            .border_color(rgb(LINE))
            .child(
                h_flex().h(px(68.)).pl_5().gap_3().child(logo()).child(
                    div()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_size(px(18.))
                        .child("ForgeDesk"),
                ),
            )
            .child(
                v_flex()
                    .px_3()
                    .gap_2()
                    .child(
                        Button::new("workspace")
                            .outline()
                            .w_full()
                            .h(px(38.))
                            .disabled(locked)
                            .icon(I::FolderOpen)
                            .tooltip(format!("工作区与偏好 · {path}"))
                            .child(
                                div().flex_1().min_w_0().truncate().child(
                                    ws.map(Workspace::name)
                                        .unwrap_or_else(|| "工作区与偏好".into()),
                                ),
                            )
                            .child(icon(I::ChevronDown, DIM, 14.))
                            .on_click(cx.listener(|s, _, _, cx| {
                                s.changes = None;
                                s.catalog = None;
                                s.agents.panel = None;
                                s.workspace_panel = !s.workspace_panel;
                                cx.notify();
                            })),
                    )
                    .child(self.agent_button(locked, cx))
                    .child(
                        Button::new("new")
                            .ghost()
                            .w_full()
                            .h(px(36.))
                            .disabled(locked || ws.is_none())
                            .icon(icon(I::Plus, PEACH, 17.))
                            .child(div().flex_1().child("新建对话"))
                            .on_click(cx.listener(|s, _, w, cx| s.select(s.next_topic(), w, cx))),
                    ),
            )
            .child(self.parallel(cx))
            .child(
                div().px_3().child(
                    Button::new("terminal")
                        .ghost()
                        .w_full()
                        .disabled(ws.is_none())
                        .icon(icon(I::SquareTerminal, PEACH, 16.))
                        .child(div().flex_1().child("本机终端"))
                        .on_click(cx.listener(|s, _, _, cx| {
                            if let Some(ws) = &s.workspace {
                                terminal::Terminal::open(ws.root.clone(), cx)
                            }
                        })),
                ),
            )
            .child(
                h_flex()
                    .px_5()
                    .mt_3()
                    .mb_2()
                    .justify_between()
                    .text_size(px(12.))
                    .text_color(rgb(DIM))
                    .child(if self.history.archived {
                        "已归档"
                    } else {
                        "会话记录"
                    })
                    .child(if query.is_empty() {
                        total.to_string()
                    } else {
                        format!("{}/{total}", rows.len())
                    })
                    .when(ws.is_some(), |el| {
                        el.child(
                            Button::new("history-archive")
                                .small()
                                .ghost()
                                .label(if self.history.archived {
                                    "返回".to_string()
                                } else {
                                    format!("归档 {count}")
                                })
                                .on_click(cx.listener(|s, _, _, cx| {
                                    s.history.archived = !s.history.archived;
                                    cx.notify();
                                })),
                        )
                        .child(
                            Button::new("history-full")
                                .small()
                                .ghost()
                                .when(self.history.full, |b| {
                                    b.bg(rgb(CARD)).text_color(rgb(PEACH))
                                })
                                .label("全文")
                                .tooltip("切换标题筛选与正文查找 (Ctrl/⌘+K)")
                                .on_click(cx.listener(|s, _, w, cx| {
                                    s.history_mode(!s.history.full, w, cx)
                                })),
                        )
                    }),
            )
            .when(ws.is_some(), |el| {
                el.child(
                    div().px_3().pb_2().child(
                        Input::new(&self.session_filter)
                            .small()
                            .cleanable(true)
                            .aria_label(if self.history.full {
                                "查找本项目提问和回复"
                            } else {
                                "筛选会话标题或智能体"
                            }),
                    ),
                )
            })
            .child(
                v_flex()
                    .id("sessions")
                    .overflow_y_scroll()
                    .flex_1()
                    .min_h_0()
                    .px_3()
                    .gap_1()
                    .when(rows.is_empty(), |el| {
                        el.child(div().p_2().text_color(rgb(DIM)).text_size(px(13.)).child(
                            if self.loading {
                                "正在读取会话…"
                            } else if let Some(status) = self.history.status {
                                status
                            } else if !query.is_empty() {
                                "没有匹配的会话"
                            } else if self.history.archived {
                                "暂无归档"
                            } else {
                                "暂无会话"
                            },
                        ))
                    })
                    .children(rows.into_iter().enumerate().map(|(ix, row)| {
                        let id = row.id;
                        let title = row.title.chars().take(45).collect::<String>();
                        let key = id.to_owned();
                        let active = ws.and_then(|ws| cx.global::<Tasks>().active(&ws.root, id));
                        let title = match crate::profiles::Profile::for_topic(&self.agents.all, id)
                        {
                            Some(p) if p.native() => title.clone(),
                            Some(p) => format!("{} · {title}", p.label),
                            None => format!("不可用 · {title}"),
                        };
                        let title = match active {
                            Some((window, phase)) if window != self.window => {
                                format!("{phase} · 打开任务窗口")
                            }
                            Some((_, phase)) => format!("{phase} · 当前任务"),
                            None => title,
                        };
                        let excerpt = self.history.hits.get(id);
                        Button::new(("session", ix))
                            .when(excerpt.is_some(), |b| b.h(px(54.)))
                            .ghost()
                            .disabled(locked)
                            .w_full()
                            .flex_shrink_0()
                            .when(id == self.selected, |b| b.bg(rgb(CARD)))
                            .when(pinned(id), |b| {
                                b.child(
                                    div()
                                        .text_size(px(11.))
                                        .text_color(rgb(GREEN))
                                        .child("置顶"),
                                )
                            })
                            .when(row.draft, |b| {
                                b.child(
                                    div()
                                        .text_size(px(11.))
                                        .text_color(rgb(PEACH))
                                        .child("草稿"),
                                )
                            })
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .child(div().truncate().child(title.clone()))
                                    .when_some(excerpt, |el, text| {
                                        el.child(
                                            div()
                                                .truncate()
                                                .text_size(px(12.))
                                                .text_color(rgb(DIM))
                                                .child(text.clone()),
                                        )
                                    }),
                            )
                            .on_click(cx.listener(move |s, _, w, cx| {
                                if let Some((window, _)) = active {
                                    Tasks::activate(window, w, cx);
                                } else {
                                    let locate = s.history.hits.contains_key(&key);
                                    s.select(key.clone(), w, cx);
                                    if locate {
                                        s.locate_history(
                                            s.session_filter.read(cx).value().trim().to_owned(),
                                            w,
                                            cx,
                                        );
                                    }
                                }
                            }))
                    })),
            )
            .child(
                v_flex()
                    .border_t_1()
                    .border_color(rgb(LINE))
                    .p_5()
                    .gap_2()
                    .text_size(px(12.))
                    .text_color(rgb(DIM))
                    .child(
                        h_flex()
                            .gap_2()
                            .child(div().size(px(7.)).rounded_full().bg(rgb(if program {
                                GREEN
                            } else {
                                PEACH
                            })))
                            .child(div().truncate().child(format!(
                                "{} {}",
                                if program {
                                    "已检测到"
                                } else {
                                    "未检测到"
                                },
                                self.agent_name()
                            ))),
                    )
                    .child("TurnForge  ·  本地会话存储"),
            )
    }

    pub(super) fn welcome(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let has_ws = self.workspace.is_some();
        let starters = [
            (
                I::Map,
                "梳理项目",
                "分析项目的目录结构、入口和数据流，列出关键文件和启动方式。",
            ),
            (
                I::Search,
                "审查变更",
                "审查当前 Git 变更，按严重程度列出潜在缺陷和遗漏的测试，标明文件和行号。",
            ),
            (
                I::SquareTerminal,
                "排查故障",
                "找到项目的测试入口，定位可能的故障原因，并提出最小修复方案。",
            ),
        ];
        v_flex()
            .flex_1()
            .w_full()
            .items_center()
            .justify_center()
            .pb_6()
            .gap_3()
            .child(icon(I::SquareTerminal, PEACH, 46.))
            .child(
                div()
                    .text_size(px(28.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(if has_ws {
                        "今天想构建什么？"
                    } else {
                        "从一个项目开始"
                    }),
            )
            .child(div().text_color(rgb(DIM)).child(if has_ws {
                "选择一个起点，或直接在下方描述任务"
            } else {
                "选择受信任的本地目录，开始与智能体协作"
            }))
            .when(has_ws, |el| {
                el.child(
                    h_flex()
                        .gap_3()
                        .mt_4()
                        .children(starters.into_iter().enumerate().map(
                            |(ix, (glyph, label, prompt))| {
                                Button::new(("starter", ix))
                                    .outline()
                                    .h(px(44.))
                                    .px_4()
                                    .icon(icon(glyph, PEACH, 17.))
                                    .label(label)
                                    .disabled(
                                        self.data.pending
                                            || self.loading
                                            || !self.input.read(cx).value().is_empty(),
                                    )
                                    .on_click(cx.listener(move |s, _, w, cx| {
                                        s.input.update(cx, |i, cx| {
                                            i.set_value(prompt, w, cx);
                                            i.focus(w, cx)
                                        })
                                    }))
                            },
                        )),
                )
            })
            .when(!has_ws, |el| {
                el.child(
                    Button::new("open")
                        .mt_4()
                        .icon(I::FolderOpen)
                        .label("选择工作区")
                        .disabled(self.picking)
                        .on_click(cx.listener(|s, _, w, cx| s.choose(w, cx))),
                )
            })
    }
}
