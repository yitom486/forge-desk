use super::*;
use gpui_kit::component::input::Input;
impl Desk {
    pub(super) fn sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let locked =
            self.loading_changes || self.picking || self.queue.editing || self.queue.steering;
        let ws = self.workspace.as_ref();
        let mut projects = cx.global::<Preferences>().recent.clone();
        if let Some(ws) = ws {
            projects.retain(|p| *p != ws.root);
            projects.insert(0, ws.root.clone());
        }
        v_flex()
            .size_full()
            .bg(rgb(palette().sidebar))
            .border_r_1()
            .border_color(rgb(palette().border))
            .child(
                h_flex()
                    .px_3()
                    .h(px(52.))
                    .gap_2()
                    .flex_shrink_0()
                    .child(logo())
                    .child(
                        div().min_w_0().flex_1().child(
                            h_flex()
                                .gap_1()
                                .child(
                                    Button::new("new")
                                        .outline()
                                        .flex_1()
                                        .icon(I::Plus)
                                        .disabled(locked)
                                        .tooltip("新建会话 · Ctrl / ⌘ N")
                                        .child(div().flex_1().child("新建会话"))
                                        .on_click(
                                            cx.listener(|s, _, w, cx| {
                                                s.start_session(false, w, cx)
                                            }),
                                        ),
                                )
                                .child(
                                    Button::new("parallel")
                                        .ghost()
                                        .icon(I::WindowMaximize)
                                        .tooltip("在新窗口创建会话 · Ctrl / ⌘ Shift N")
                                        .on_click(
                                            cx.listener(|s, _, w, cx| s.start_session(true, w, cx)),
                                        ),
                                ),
                        ),
                    ),
            )
            .child(self.parallel(cx))
            .child(
                div()
                    .mt_2()
                    .px_3()
                    .border_t_1()
                    .border_color(rgb(palette().border))
                    .pt_2()
                    .child(
                        h_flex()
                            .gap_1()
                            .child(
                                Button::new("workspace")
                                    .small()
                                    .ghost()
                                    .label("工作区")
                                    .disabled(locked)
                                    .tooltip("管理工作区和偏好")
                                    .on_click(cx.listener(|s, _, _, cx| {
                                        s.close_review(cx);
                                        s.agents.panel = None;
                                        s.workspace_panel = !s.workspace_panel;
                                        cx.notify()
                                    })),
                            )
                            .child(div().flex_1())
                            .when(ws.is_some(), |el| {
                                el.child(
                                    Button::new("switcher")
                                        .small()
                                        .ghost()
                                        .icon(I::SquareTerminal)
                                        .tooltip("快速切换 · Ctrl / ⌘ Shift P")
                                        .disabled(locked)
                                        .on_click(
                                            cx.listener(|s, _, w, cx| s.open_switcher(w, cx)),
                                        ),
                                )
                                .child(
                                    Button::new("search-sessions")
                                        .small()
                                        .ghost()
                                        .icon(I::Search)
                                        .tooltip("筛选当前工作区会话 · Ctrl / ⌘ K 全文查找")
                                        .on_click(cx.listener(|s, _, w, cx| {
                                            if s.history.searching && !s.history.collapsed {
                                                s.close_history_search(w, cx);
                                            } else {
                                                s.history_mode(false, w, cx);
                                            }
                                        })),
                                )
                            })
                            .child(
                                Button::new("pick-workspace")
                                    .small()
                                    .ghost()
                                    .icon(I::FolderOpen)
                                    .tooltip("打开其他工作区")
                                    .disabled(locked)
                                    .on_click(cx.listener(|s, _, w, cx| s.choose(w, cx))),
                            ),
                    ),
            )
            .child(
                v_flex()
                    .id("workspace-list")
                    .test_support()
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .px_2()
                    .gap_1()
                    .children(projects.into_iter().enumerate().map(|(i, path)| {
                        let active = ws.is_some_and(|ws| ws.root == path);
                        let title = path
                            .file_name()
                            .unwrap_or(path.as_os_str())
                            .to_string_lossy()
                            .into_owned();
                        let full = dunce::simplified(&path).display().to_string();
                        let target = path.clone();
                        let expanded = active && !self.history.collapsed;
                        let row = h_flex()
                            .gap_1()
                            .flex_shrink_0()
                            .rounded_md()
                            .child(
                                Button::new(("open-project", i))
                                    .ghost()
                                    .small()
                                    .flex_1()
                                    .min_w_0()
                                    .icon(icon(
                                        if expanded {
                                            I::ChevronDown
                                        } else {
                                            I::ChevronRight
                                        },
                                        palette().muted,
                                        12.,
                                    ))
                                    .child(icon(
                                        if expanded { I::FolderOpen } else { I::Folder },
                                        if active {
                                            palette().text
                                        } else {
                                            palette().muted
                                        },
                                        16.,
                                    ))
                                    .disabled(locked)
                                    .tooltip(full)
                                    .child(div().flex_1().truncate().child(title.clone()))
                                    .when(!active && self.dock.running(&path, cx), |b| {
                                        b.child(icon(I::SquareTerminal, palette().success, 14.))
                                    })
                                    .when(active, |b| {
                                        b.child(
                                            div()
                                                .text_size(px(11.))
                                                .text_color(rgb(palette().muted))
                                                .child("当前"),
                                        )
                                    })
                                    .on_click(cx.listener(move |s, _, w, cx| {
                                        if !active {
                                            s.set_workspace(&path, w, cx);
                                        } else {
                                            if s.workspace_panel
                                                || s.agents.panel.is_some()
                                                || s.changes.is_some()
                                            {
                                                s.select(s.selected.clone(), w, cx);
                                                s.history.collapsed = false;
                                            } else {
                                                s.history.collapsed = !s.history.collapsed;
                                                s.notify_sidebar(cx);
                                                return;
                                            }
                                            cx.notify();
                                        }
                                    })),
                            )
                            .child(
                                Button::new(("session-plus", i))
                                    .ghost()
                                    .small()
                                    .icon(I::Plus)
                                    .tooltip(format!("在 {title} 新建会话"))
                                    .disabled(locked)
                                    .on_click(cx.listener(move |s, _, w, cx| {
                                        s.new_session(target.clone(), None, false, w, cx)
                                    })),
                            );
                        v_flex()
                            .w_full()
                            .flex_shrink_0()
                            .child(row)
                            .when(expanded, |col| {
                                col.child(self.workspace_sessions(locked, cx))
                            })
                    })),
            )
            .child(
                h_flex()
                    .border_t_1()
                    .border_color(rgb(palette().border))
                    .px_3()
                    .py_2()
                    .child(
                        Button::new("preferences")
                            .ghost()
                            .small()
                            .label("工作区偏好")
                            .disabled(locked)
                            .on_click(cx.listener(|s, _, _, cx| {
                                s.agents.panel = None;
                                s.close_review(cx);
                                s.workspace_panel = true;
                                cx.notify()
                            })),
                    )
                    .child(
                        Button::new("manage-agents")
                            .ghost()
                            .small()
                            .label("智能体管理")
                            .disabled(locked)
                            .on_click(cx.listener(|s, _, _, cx| {
                                s.workspace_panel = false;
                                s.close_review(cx);
                                s.agents.panel = Some(Panel::Agents);
                                cx.notify()
                            })),
                    ),
            )
    }

    pub(super) fn session_rows<'a>(
        &'a self,
        current: &'a str,
        cx: &'a App,
    ) -> Vec<drafts::Row<'a>> {
        let ws = self.workspace.as_ref();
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
        // Merge explicit creations with drafts and durable turns by topic.
        // The launcher can also send its first message without opening the dialog.
        let mut known: std::collections::HashSet<_> = rows.iter().map(|r| r.id).collect();
        if (self.job.is_some() || self.data.background.is_some()) && known.insert(&self.selected) {
            rows.push(drafts::Row {
                id: &self.selected,
                title: "新会话",
                draft: false,
            });
        }
        if let Some(ws) = ws {
            for (topic, title) in self.sessions.active_titles(&ws.root) {
                if known.insert(topic) {
                    rows.push(drafts::Row {
                        id: topic,
                        title,
                        draft: false,
                    });
                }
            }
        }
        if let Some(labels) = labels {
            for (id, note) in labels {
                if note.created && known.insert(id) {
                    rows.push(drafts::Row {
                        id,
                        title: "新会话",
                        draft: false,
                    });
                }
            }
        }
        if self.job.is_some()
            && self.data.turns.is_empty()
            && let Some(row) = rows.iter_mut().find(|r| r.id == self.selected)
        {
            row.title = self.question.trim().lines().next().unwrap_or("新会话");
        }
        let pinned = |id: &str| labels.and_then(|m| m.get(id)).is_some_and(|n| n.pinned);
        for row in &mut rows {
            if let Some(label) = labels.and_then(|m| m.get(row.id))
                && !label.title.is_empty()
            {
                row.title = &label.title;
            }
        }
        rows.sort_by_key(|row| {
            (
                !pinned(row.id),
                !self.data.turns.is_empty() || row.id != self.selected,
            )
        });
        rows
    }

    fn workspace_sessions(&self, locked: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let ws = self.workspace.as_ref();
        let mut detached: std::collections::HashSet<&str> = ws
            .into_iter()
            .flat_map(|ws| self.sessions.detached_topics(&ws.root))
            .collect();
        if self.data.background.is_some() {
            detached.insert(&self.selected);
        }
        let current = self.input.read(cx).value();
        let mut rows = self.session_rows(&current, cx);
        let query = self.session_filter.read(cx).value().trim().to_lowercase();
        let labels = ws.and_then(|ws| cx.global::<Library>().labels(&ws.root));
        let pinned = |id: &str| labels.and_then(|m| m.get(id)).is_some_and(|n| n.pinned);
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
        v_flex()
            .ml_4()
            .pl_1()
            .border_l_1()
            .border_color(rgb(palette().border))
            .py_1()
            .child(
                h_flex()
                    .pl_2()
                    .mb_1()
                    .justify_between()
                    .text_size(px(12.))
                    .text_color(rgb(palette().muted))
                    .child(if self.history.archived {
                        "已归档"
                    } else {
                        "会话"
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
                                    b.bg(rgb(palette().surface))
                                        .text_color(rgb(palette().accent))
                                })
                                .label("全文")
                                .tooltip("切换标题筛选与正文查找 (Ctrl/⌘+K)")
                                .on_click(cx.listener(|s, _, w, cx| {
                                    s.history_mode(!s.history.full, w, cx)
                                })),
                        )
                    }),
            )
            .when(self.history.searching, |el| {
                el.child(
                    div().pb_1().child(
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
                    .flex_shrink_0()
                    .gap_1()
                    .when(rows.is_empty(), |el| {
                        el.child(
                            div()
                                .p_2()
                                .text_color(rgb(palette().muted))
                                .text_size(px(13.))
                                .child(if self.loading {
                                    "正在读取会话…"
                                } else if let Some(status) = self.history.status {
                                    status
                                } else if !query.is_empty() {
                                    "没有匹配的会话"
                                } else if self.history.archived {
                                    "暂无归档"
                                } else {
                                    "暂无会话"
                                }),
                        )
                    })
                    .children(rows.into_iter().enumerate().map(|(ix, row)| {
                        let id = row.id;
                        let title = row.title.chars().take(45).collect::<String>();
                        let key = id.to_owned();
                        let active = ws.and_then(|ws| cx.global::<Tasks>().active(&ws.root, id));
                        let agent = crate::profiles::Profile::for_topic(&self.agents.all, id)
                            .map_or("不可用", |p| p.label.as_str());
                        let detail = match active {
                            Some((window, phase)) if window != self.window => {
                                format!("{phase} · 打开任务窗口")
                            }
                            Some((_, phase)) if id == self.selected => {
                                format!("{phase} · 当前任务")
                            }
                            Some((_, phase)) => format!("{phase} · 后台运行"),
                            None if detached.contains(id) => "后台执行".into(),
                            None => agent.to_owned(),
                        };
                        let excerpt = self.history.hits.get(id);
                        Button::new(("session", ix))
                            .small()
                            .h(px(32.))
                            .tooltip(format!("{title} · {detail}"))
                            .when(excerpt.is_some(), |b| b.h(px(54.)))
                            .ghost()
                            .disabled(locked)
                            .w_full()
                            .flex_shrink_0()
                            .when(id == self.selected, |b| b.bg(rgb(palette().surface)))
                            .when(pinned(id), |b| {
                                b.child(
                                    div()
                                        .text_size(px(11.))
                                        .text_color(rgb(palette().success))
                                        .child("置顶"),
                                )
                            })
                            .when(row.draft, |b| {
                                b.child(
                                    div()
                                        .text_size(px(11.))
                                        .text_color(rgb(palette().accent))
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
                                                .text_color(rgb(palette().muted))
                                                .child(text.clone()),
                                        )
                                    }),
                            )
                            .child(
                                div()
                                    .max_w(px(68.))
                                    .truncate()
                                    .text_size(px(11.))
                                    .text_color(rgb(if active.is_some() || detached.contains(id) {
                                        palette().success
                                    } else {
                                        palette().muted
                                    }))
                                    .child(detail),
                            )
                            .on_click(cx.listener(move |s, _, w, cx| {
                                if let Some((window, _)) = active
                                    && window != s.window
                                {
                                    if let Some(ws) = &s.workspace {
                                        Tasks::activate_session(
                                            window,
                                            ws.root.clone(),
                                            key.clone(),
                                            w,
                                            cx,
                                        );
                                    }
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
            .size_full()
            .items_center()
            .justify_center()
            .pb_6()
            .gap_3()
            .child(mark(54., palette().accent))
            .child(
                div()
                    .text_size(px(28.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(if has_ws {
                        "开始新的对话"
                    } else {
                        "从一个项目开始"
                    }),
            )
            .child(div().text_color(rgb(palette().muted)).child(if has_ws {
                "输入任务，或从以下操作开始"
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
                                    .icon(icon(glyph, palette().accent, 17.))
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
