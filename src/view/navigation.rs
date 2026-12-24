use super::*;
use gpui_kit::component::input::Input;
impl Desk {
    fn toggle_settings(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.workspace_panel {
            self.dismiss_escape_layer(state::EscapeLayer::WorkspacePanel, w, cx);
            return;
        }
        self.close_review(cx);
        self.agents.panel = None;
        self.environment_page = Default::default();
        self.workspace_panel = true;
        self.navigation_focus.focus(w, cx);
        cx.notify();
    }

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
                                        .on_drop::<transfer::SessionDrag>(|drag, _, cx| {
                                            drag.split(cx)
                                        })
                                        .drag_over::<transfer::SessionDrag>(|s, _, _, _| {
                                            s.bg(rgb(palette().surface))
                                        })
                                        .ghost()
                                        .icon(I::WindowMaximize)
                                        .tooltip(
                                            "在新窗口创建会话 · Ctrl / ⌘ Shift N，也可拖入已有会话",
                                        )
                                        .on_click(
                                            cx.listener(|s, _, w, cx| s.start_session(true, w, cx)),
                                        ),
                                ),
                        ),
                    ),
            )
            .child(
                div().px_3().flex_shrink_0().child(
                    Button::new("manage-agents")
                        .ghost()
                        .w_full()
                        .icon(
                            Icon::new(gpui_kit::assets::IconName::Bot)
                                .with_size(px(16.))
                                .text_color(rgb(palette().muted)),
                        )
                        .child(div().flex_1().text_size(px(13.)).child("智能体"))
                        .accessibility_label("智能体管理")
                        .tooltip("管理智能体")
                        .disabled(locked)
                        .when(self.agents.panel == Some(Panel::Agents), |b| {
                            b.bg(rgb(palette().surface))
                        })
                        .on_click(cx.listener(|s, _, w, cx| s.toggle_agents(w, cx))),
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
                                    .text_color(rgb(palette().muted))
                                    .disabled(locked)
                                    .tooltip("管理工作区和偏好")
                                    .on_click(cx.listener(|s, _, w, cx| s.toggle_settings(w, cx))),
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
                        let archive = active
                            && (self.history.archived
                                || cx
                                    .global::<Library>()
                                    .labels(&path)
                                    .is_some_and(|labels| labels.values().any(|n| n.archived)));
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
                            .when(archive, |row| {
                                row.child(
                                    Button::new("history-archive")
                                        .ghost()
                                        .small()
                                        .icon(if self.history.archived {
                                            I::ArrowLeft
                                        } else {
                                            I::Inbox
                                        })
                                        .tooltip(if self.history.archived {
                                            "返回会话列表"
                                        } else {
                                            "查看归档会话"
                                        })
                                        .on_click(cx.listener(|s, _, _, cx| {
                                            s.history.collapsed = false;
                                            s.history.archived = !s.history.archived;
                                            s.notify_sidebar(cx);
                                        })),
                                )
                            })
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
            .when_some(
                {
                    #[cfg(all(windows, target_arch = "x86_64"))]
                    {
                        cx.try_global::<crate::updates::State>()
                            .and_then(|state| state.ready_version())
                            .map(|(version, blocked)| (version.to_owned(), blocked))
                    }
                    #[cfg(not(all(windows, target_arch = "x86_64")))]
                    {
                        Option::<(String, bool)>::None
                    }
                },
                |sidebar, (version, blocked)| {
                    #[cfg(all(windows, target_arch = "x86_64"))]
                    {
                        let label = if blocked {
                            format!("待更新 {version} · 请先完成当前任务")
                        } else {
                            format!("重启更新至 {version}")
                        };
                        let tooltip = if blocked {
                            "请保存编辑、结束运行中任务并关闭其他窗口后点击重试"
                        } else {
                            "新版本已在后台下载并校验完成，点击立即重启更新"
                        };
                        sidebar.child(
                            div()
                                .flex_shrink_0()
                                .border_t_1()
                                .border_color(rgb(palette().border))
                                .px_3()
                                .py_1()
                                .child(
                                    Button::new("sidebar-update-ready")
                                        .small()
                                        .outline()
                                        .w_full()
                                        .icon(icon(I::ArrowUp, palette().accent, 14.))
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .truncate()
                                                .text_size(px(12.))
                                                .text_color(rgb(palette().accent))
                                                .child(label),
                                        )
                                        .tooltip(tooltip)
                                        .on_click(|_, _, cx| {
                                            crate::updates::run(crate::updates::Action::Restart, cx)
                                        }),
                                ),
                        )
                    }
                    #[cfg(not(all(windows, target_arch = "x86_64")))]
                    {
                        let _ = (version, blocked);
                        sidebar
                    }
                },
            )
            .child(
                h_flex()
                    .flex_shrink_0()
                    .border_t_1()
                    .border_color(rgb(palette().border))
                    .px_3()
                    .py_1()
                    .gap_1()
                    .child(
                        Button::new("preferences")
                            .ghost()
                            .flex_1()
                            .icon(
                                Icon::new(gpui_kit::assets::IconName::Settings)
                                    .with_size(px(16.))
                                    .text_color(rgb(palette().muted)),
                            )
                            .child(div().flex_1().text_size(px(13.)).child("设置"))
                            .accessibility_label("设置")
                            .tooltip("工作区与应用偏好")
                            .disabled(locked)
                            .when(self.workspace_panel, |b| b.bg(rgb(palette().surface)))
                            .on_click(cx.listener(|s, _, w, cx| s.toggle_settings(w, cx))),
                    )
                    .child({
                        let is_dark = theme::dark();
                        let next = if is_dark {
                            crate::preferences::Appearance::Light
                        } else {
                            crate::preferences::Appearance::Dark
                        };
                        let label = if is_dark {
                            "切换浅色外观"
                        } else {
                            "切换深色外观"
                        };
                        Button::new("quick-theme")
                            .ghost()
                            .icon(icon(
                                if is_dark { I::Sun } else { I::Moon },
                                palette().muted,
                                16.,
                            ))
                            .accessibility_label(label)
                            .tooltip(label)
                            .on_click(cx.listener(move |s, _, w, cx| {
                                s.update_preferences(cx, |p| p.appearance = next);
                                theme::transition(next, w, cx);
                            }))
                    }),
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
            && matches!(row.title, "新会话" | "未完成的任务")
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
        rows.retain(|r| archived(r.id) == self.history.archived);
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
            .when(self.history.archived, |el| {
                el.child(
                    div()
                        .pl_2()
                        .pb_1()
                        .text_size(px(12.))
                        .text_color(rgb(palette().muted))
                        .child("已归档"),
                )
            })
            .when(self.history.searching, |el| {
                el.child(
                    h_flex()
                        .gap_1()
                        .pb_1()
                        .child(
                            div().flex_1().min_w_0().child(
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
                        .child(
                            Button::new("history-full")
                                .small()
                                .ghost()
                                .flex_shrink_0()
                                .when(self.history.full, |b| {
                                    b.bg(rgb(palette().surface))
                                        .text_color(rgb(palette().accent))
                                })
                                .label("全文")
                                .tooltip("切换标题筛选与正文查找 (Ctrl/⌘+K)")
                                .on_click(cx.listener(|s, _, w, cx| {
                                    s.history_mode(!s.history.full, w, cx)
                                })),
                        ),
                )
            })
            .child(
                v_flex()
                    .id("sessions")
                    .flex_shrink_0()
                    .gap_1()
                    .when(
                        rows.is_empty()
                            && (self.loading || self.history.archived || !query.is_empty()),
                        |el| {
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
                                    } else {
                                        "暂无归档"
                                    }),
                            )
                        },
                    )
                    .children(rows.into_iter().enumerate().map(|(ix, row)| {
                        let id = row.id;
                        let title = row.title.chars().take(45).collect::<String>();
                        let key = id.to_owned();
                        let active = ws.and_then(|ws| cx.global::<Tasks>().active(&ws.root, id));
                        let agent = crate::profiles::Profile::for_topic(&self.agents.all, id)
                            .map_or("不可用", |p| p.label.as_str());
                        let status = active
                            .map(|(_, phase)| phase)
                            .or_else(|| detached.contains(id).then_some("后台执行"));
                        let tooltip = match active {
                            Some((window, _)) if window != self.window => {
                                format!("{title} · {agent} · 打开任务窗口")
                            }
                            _ => format!("{title} · {agent}"),
                        };
                        let excerpt = self.history.hits.get(id);
                        let button = Button::new(("session", ix))
                            .small()
                            .h(px(32.))
                            .tooltip(tooltip)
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
                            .when_some(status, |b, phase| {
                                b.child(
                                    div()
                                        .flex_shrink_0()
                                        .text_size(px(11.))
                                        .text_color(rgb(palette().success))
                                        .child(phase),
                                )
                            })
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
                            }));
                        if let Some(ws) = ws
                            && !locked
                        {
                            transfer::draggable(button, ix, (ws.root.clone(), id.to_owned()), cx)
                                .into_any_element()
                        } else {
                            button.into_any_element()
                        }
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
                        .tooltip("打开受信任的本地目录")
                        .disabled(self.picking)
                        .on_click(cx.listener(|s, _, w, cx| s.choose(w, cx))),
                )
            })
    }
}
