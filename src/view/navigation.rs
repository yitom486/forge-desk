use super::{tasks::PhaseDisplay, *};
use crate::library::Unread;
use gpui_kit::component::input::Input;
use turnforge::native::ConnectionState;

#[derive(Clone, Copy, PartialEq, Eq)]
enum SessionBadge {
    Waiting(&'static str),
    Running(&'static str),
    Connection(ConnectionState),
    Receipt,
    Failed,
    Unread,
}

impl SessionBadge {
    fn label(self) -> &'static str {
        match self {
            Self::Waiting(text) | Self::Running(text) => text,
            Self::Connection(state) => match state {
                ConnectionState::Cold => "未连接",
                ConnectionState::Preparing => "连接中",
                ConnectionState::Ready => "已就绪",
                ConnectionState::Busy => "使用中",
                ConnectionState::Sleeping => "已休眠",
                ConnectionState::Disconnected => "已断开",
                ConnectionState::SetupFailed => "连接失败",
            },
            Self::Receipt => "核对回执",
            Self::Failed => "失败",
            Self::Unread => "未读",
        }
    }

    fn color(self) -> u32 {
        match self {
            Self::Waiting(_) | Self::Unread => palette().accent,
            Self::Running(_) | Self::Connection(ConnectionState::Ready) => palette().success,
            Self::Connection(ConnectionState::SetupFailed) => palette().danger,
            Self::Connection(ConnectionState::Preparing | ConnectionState::Busy) => {
                palette().accent
            }
            Self::Connection(_) => palette().muted,
            Self::Receipt | Self::Failed => palette().danger,
        }
    }

    fn emphasizes_title(self) -> bool {
        matches!(
            self,
            Self::Waiting(_) | Self::Receipt | Self::Failed | Self::Unread
        )
    }
}
fn workspace_label(path: &Path) -> String {
    path.file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into_owned()
}

impl Desk {
    fn workspace_activity(&self, root: &Path, cx: &App) -> (u64, i64) {
        let max_ms = cx.global::<Library>().labels(root).map_or(0, |labels| {
            labels.values().map(|n| n.last_sent_ms).max().unwrap_or(0)
        });
        let cached_seq = self
            .workspace_summaries
            .get(root)
            .map_or(0, |s| s.max_sequence);
        let max_seq = if self.workspace.as_ref().is_some_and(|ws| ws.root == root) {
            cached_seq.max(self.data.session_seqs.values().copied().max().unwrap_or(0))
        } else {
            cached_seq
        };
        (max_ms, max_seq)
    }

    pub(crate) fn sidebar_projects(&self, cx: &App) -> Vec<PathBuf> {
        let mut projects = cx.global::<Preferences>().recent.clone();
        if let Some(ws) = &self.workspace
            && !projects.contains(&ws.root)
        {
            projects.push(ws.root.clone());
        }
        projects.sort_by(|a, b| {
            self.workspace_activity(b, cx)
                .cmp(&self.workspace_activity(a, cx))
                .then_with(|| {
                    workspace_label(a)
                        .to_lowercase()
                        .cmp(&workspace_label(b).to_lowercase())
                })
                .then_with(|| a.cmp(b))
        });
        projects
    }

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
        let projects = self.sidebar_projects(cx);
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
                        let title = workspace_label(&path);
                        let full = dunce::simplified(&path).display().to_string();
                        let target = path.clone();
                        let toggle_path = path.clone();
                        let sessions_root = path.clone();
                        let expanded = !self.history.collapsed_workspaces.contains(&path);
                        let archive = active
                            && (self.history.archived
                                || cx
                                    .global::<Library>()
                                    .labels(&path)
                                    .is_some_and(|labels| labels.values().any(|n| n.archived)));
                        let row = h_flex()
                            .gap_0p5()
                            .flex_shrink_0()
                            .rounded_md()
                            .child(
                                Button::new(("toggle-project", i))
                                    .ghost()
                                    .small()
                                    .px_1()
                                    .icon(icon(
                                        if expanded {
                                            I::ChevronDown
                                        } else {
                                            I::ChevronRight
                                        },
                                        palette().muted,
                                        12.,
                                    ))
                                    .disabled(locked)
                                    .tooltip(if expanded {
                                        "折叠工作区"
                                    } else {
                                        "展开工作区"
                                    })
                                    .on_click(cx.listener(move |s, _, _, cx| {
                                        if s.history.collapsed_workspaces.contains(&toggle_path) {
                                            s.history.collapsed_workspaces.remove(&toggle_path);
                                        } else {
                                            s.history
                                                .collapsed_workspaces
                                                .insert(toggle_path.clone());
                                        }
                                        if s.workspace
                                            .as_ref()
                                            .is_some_and(|ws| ws.root == toggle_path)
                                        {
                                            s.history.collapsed = s
                                                .history
                                                .collapsed_workspaces
                                                .contains(&toggle_path);
                                        }
                                        s.notify_sidebar(cx);
                                    })),
                            )
                            .child(
                                Button::new(("open-project", i))
                                    .ghost()
                                    .small()
                                    .flex_1()
                                    .min_w_0()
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
                                            s.history.collapsed_workspaces.remove(&path);
                                            s.set_workspace(&path, w, cx);
                                        } else {
                                            if s.workspace_panel
                                                || s.agents.panel.is_some()
                                                || s.changes.is_some()
                                            {
                                                s.select(s.selected.clone(), w, cx);
                                                s.history.collapsed = false;
                                                s.history.collapsed_workspaces.remove(&path);
                                            } else {
                                                let now_collapsed =
                                                    !s.history.collapsed_workspaces.contains(&path);
                                                if now_collapsed {
                                                    s.history
                                                        .collapsed_workspaces
                                                        .insert(path.clone());
                                                } else {
                                                    s.history.collapsed_workspaces.remove(&path);
                                                }
                                                s.history.collapsed = now_collapsed;
                                                s.notify_sidebar(cx);
                                                return;
                                            }
                                            cx.notify();
                                        }
                                    })),
                            )
                            .when(archive, |row| {
                                let archive_root = target.clone();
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
                                        .on_click(cx.listener(move |s, _, _, cx| {
                                            s.history.collapsed = false;
                                            s.history.collapsed_workspaces.remove(&archive_root);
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
                                col.child(self.workspace_sessions_for(
                                    &sessions_root,
                                    i,
                                    active,
                                    locked,
                                    cx,
                                ))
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
        self.workspace
            .as_ref()
            .map(|ws| self.session_rows_for(&ws.root, true, current, cx))
            .unwrap_or_default()
    }

    pub(crate) fn session_rows_for<'a>(
        &'a self,
        root: &'a Path,
        active: bool,
        current: &'a str,
        cx: &'a App,
    ) -> Vec<drafts::Row<'a>> {
        let (sessions, session_seqs) = if active {
            (self.data.sessions.as_slice(), Some(&self.data.session_seqs))
        } else if let Some(summary) = self.workspace_summaries.get(root) {
            (summary.sessions.as_slice(), Some(&summary.session_seqs))
        } else {
            (&[][..], None)
        };
        let mut rows = self.drafts.rows(root, sessions);
        let lib = cx.global::<Library>();
        let labels = lib.labels(root);
        if let Some(drafts) = &lib.drafts {
            for saved in drafts.rows(root, &[]) {
                if active && saved.id == self.selected {
                    continue;
                }
                if let Some(row) = rows.iter_mut().find(|r| r.id == saved.id) {
                    row.draft = true;
                } else {
                    rows.push(saved);
                }
            }
        }
        if active && !current.is_empty() && self.job.is_none() && !self.loading {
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
        let mut known: std::collections::HashSet<_> = rows.iter().map(|r| r.id).collect();
        if active
            && (self.job.is_some() || self.data.background.is_some())
            && known.insert(&self.selected)
        {
            rows.push(drafts::Row {
                id: &self.selected,
                title: "新会话",
                draft: false,
            });
        }
        for (topic, title) in self.sessions.active_titles(root) {
            if known.insert(topic) {
                rows.push(drafts::Row {
                    id: topic,
                    title,
                    draft: false,
                });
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
        if active
            && self.job.is_some()
            && self.data.turns.is_empty()
            && let Some(row) = rows.iter_mut().find(|r| r.id == self.selected)
            && matches!(row.title, "新会话" | "未完成的任务")
        {
            row.title = self.question.trim().lines().next().unwrap_or("新会话");
        }
        for row in &mut rows {
            if let Some(label) = labels.and_then(|m| m.get(row.id))
                && !label.title.is_empty()
            {
                row.title = &label.title;
            }
        }
        // Sort stably by pinned -> real send timestamp -> SQLite turn sequence -> topic id.
        // Clicking a session or typing a draft never reorders rows; only sending a message does.
        rows.sort_by_key(|row| {
            let label = labels.and_then(|m| m.get(row.id));
            let pinned = label.is_some_and(|n| n.pinned);
            let seq = session_seqs
                .and_then(|m| m.get(row.id).copied())
                .unwrap_or(0);
            let sent_ms = label.map_or(0, |n| n.last_sent_ms);
            let activity_ms = if sent_ms > 0 {
                sent_ms
            } else if seq == 0 {
                crate::store::topic_created_ms(row.id)
            } else {
                0
            };
            (
                !pinned,
                std::cmp::Reverse(activity_ms),
                std::cmp::Reverse(seq),
                std::cmp::Reverse(row.id),
            )
        });
        rows
    }

    fn workspace_sessions_for(
        &self,
        root: &Path,
        proj_ix: usize,
        active: bool,
        locked: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let mut detached: std::collections::HashSet<&str> =
            self.sessions.detached_topics(root).collect();
        if active && self.data.background.is_some() {
            detached.insert(&self.selected);
        }
        let current = if active {
            self.input.read(cx).value()
        } else {
            SharedString::default()
        };
        let mut rows = self.session_rows_for(root, active, &current, cx);
        let query = self.session_filter.read(cx).value().trim().to_lowercase();
        let labels = cx.global::<Library>().labels(root);
        let pinned = |id: &str| labels.and_then(|m| m.get(id)).is_some_and(|n| n.pinned);
        let archived = |id: &str| labels.and_then(|m| m.get(id)).is_some_and(|l| l.archived);
        let show_archived = active && self.history.archived;
        rows.retain(|r| archived(r.id) == show_archived);
        if !query.is_empty() {
            if active && self.history.full {
                rows.retain(|row| self.history.hits.contains_key(row.id));
            } else if !self.history.full {
                rows.retain(|row| {
                    row.title.to_lowercase().contains(&query)
                        || crate::profiles::Profile::for_topic(&self.agents.all, row.id)
                            .is_some_and(|p| p.label.to_lowercase().contains(&query))
                });
            }
        }
        let target_root = root.to_owned();
        let list_el = if active {
            v_flex().id("sessions")
        } else {
            v_flex().id(("ws-sessions", proj_ix))
        };
        v_flex()
            .ml_4()
            .pl_1()
            .border_l_1()
            .border_color(rgb(palette().border))
            .py_1()
            .when(show_archived, |el| {
                el.child(
                    div()
                        .pl_2()
                        .pb_1()
                        .text_size(px(12.))
                        .text_color(rgb(palette().muted))
                        .child("已归档"),
                )
            })
            .when(active && self.history.searching, |el| {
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
                list_el
                    .flex_shrink_0()
                    .gap_1()
                    .when(
                        rows.is_empty()
                            && ((active
                                && (self.loading || self.history.archived || !query.is_empty()))
                                || (!active && query.is_empty())),
                        |el| {
                            el.child(
                                div()
                                    .p_2()
                                    .text_color(rgb(palette().muted))
                                    .text_size(px(if active { 13. } else { 12. }))
                                    .child(if active && self.loading {
                                        "正在读取会话…"
                                    } else if active && let Some(status) = self.history.status {
                                        status
                                    } else if !query.is_empty() {
                                        "没有匹配的会话"
                                    } else if show_archived {
                                        "暂无归档"
                                    } else {
                                        "暂无会话"
                                    }),
                            )
                        },
                    )
                    .children(rows.into_iter().enumerate().map(|(ix, row)| {
                        let id = row.id;
                        let title = row.title.chars().take(45).collect::<String>();
                        let key = id.to_owned();
                        let row_root = target_root.clone();
                        let active_task = cx.global::<Tasks>().active_phase(root, id);
                        let agent = crate::profiles::Profile::for_topic(&self.agents.all, id)
                            .map_or("不可用", |p| p.label.as_str());
                        let has_receipt = if active {
                            self.data.pending_receipts.contains(id)
                                || (id == self.selected && self.data.pending_info.is_some())
                        } else {
                            self.workspace_summaries
                                .get(root)
                                .is_some_and(|s| s.pending_receipts.contains(id))
                        };
                        let unread = labels.and_then(|m| m.get(id)).and_then(|n| n.unread);
                        let connection = cx.try_global::<AgentPool>().map(|pool| {
                            let key = turnforge::Key::new(
                                root.to_str().unwrap_or_default(),
                                "local",
                                turnforge::Channel::Topic,
                                id,
                            );
                            pool.0.connection_state(&key)
                        });
                        let badge = if let Some((_, phase, activity)) = active_task {
                            Some(if phase.waiting() {
                                SessionBadge::Waiting(phase.label())
                            } else {
                                SessionBadge::Running(
                                    activity.label(phase).unwrap_or_else(|| phase.label()),
                                )
                            })
                        } else if detached.contains(id) {
                            Some(SessionBadge::Running("后台执行"))
                        } else if has_receipt {
                            Some(SessionBadge::Receipt)
                        } else {
                            match unread {
                                Some(Unread::Failed) => Some(SessionBadge::Failed),
                                Some(Unread::Reply) => Some(SessionBadge::Unread),
                                None => connection
                                    .filter(|state| {
                                        *state != ConnectionState::Cold
                                            || (active && id == self.selected)
                                    })
                                    .map(SessionBadge::Connection),
                            }
                        };
                        let tooltip = match (active_task, badge) {
                            (Some((Some(window), _, _)), Some(b)) if window != self.window => {
                                format!("{title} · {agent} · {} · 打开任务窗口", b.label())
                            }
                            (_, Some(SessionBadge::Connection(ConnectionState::Ready))) => {
                                format!("{title} · {agent} · 已就绪，发送时校验连接和配置")
                            }
                            (_, Some(SessionBadge::Connection(ConnectionState::Sleeping))) => {
                                format!("{title} · {agent} · 空闲连接已回收，发送时重新连接")
                            }
                            (_, Some(SessionBadge::Connection(ConnectionState::SetupFailed))) => {
                                format!("{title} · {agent} · 预连接失败，发送时重新尝试")
                            }
                            (_, Some(b)) => format!("{title} · {agent} · {}", b.label()),
                            _ => format!("{title} · {agent}"),
                        };
                        let excerpt = active.then(|| self.history.hits.get(id)).flatten();
                        let btn = if active {
                            Button::new(("session", ix))
                        } else {
                            Button::new(("ws-session", (proj_ix + 1) * 10_000 + ix))
                        };
                        let highlight_title = badge.is_some_and(SessionBadge::emphasizes_title);
                        let button = btn
                            .small()
                            .h(px(32.))
                            .tooltip(tooltip)
                            .when(excerpt.is_some(), |b| b.h(px(54.)))
                            .ghost()
                            .disabled(locked)
                            .w_full()
                            .flex_shrink_0()
                            .when(active && id == self.selected, |b| {
                                b.bg(rgb(palette().surface))
                            })
                            .when_some(badge, |b, status| {
                                b.child(
                                    div()
                                        .w(px(6.))
                                        .h(px(6.))
                                        .rounded_full()
                                        .flex_shrink_0()
                                        .bg(rgb(status.color())),
                                )
                            })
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
                                    .child(
                                        div()
                                            .truncate()
                                            .when(highlight_title, |d| {
                                                d.font_weight(FontWeight::MEDIUM)
                                                    .text_color(rgb(palette().text))
                                            })
                                            .child(title.clone()),
                                    )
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
                            .when_some(badge, |b, status| {
                                b.child(
                                    div()
                                        .flex_shrink_0()
                                        .text_size(px(11.))
                                        .text_color(rgb(status.color()))
                                        .child(status.label()),
                                )
                            })
                            .on_click(cx.listener(move |s, _, w, cx| {
                                if let Some((Some(window), _, _)) = active_task
                                    && window != s.window
                                {
                                    Tasks::activate_session(
                                        window,
                                        row_root.clone(),
                                        key.clone(),
                                        w,
                                        cx,
                                    );
                                } else if active {
                                    let locate = s.history.hits.contains_key(&key);
                                    s.select(key.clone(), w, cx);
                                    if locate {
                                        s.locate_history(
                                            s.session_filter.read(cx).value().trim().to_owned(),
                                            w,
                                            cx,
                                        );
                                    }
                                } else {
                                    s.focus_session(&row_root, key.clone(), w, cx);
                                }
                            }));
                        let drag_ix = if active {
                            ix
                        } else {
                            (proj_ix + 1) * 10_000 + ix
                        };
                        if !locked {
                            transfer::draggable(
                                button,
                                drag_ix,
                                (root.to_owned(), id.to_owned()),
                                cx,
                            )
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
