use super::*;

impl Desk {
    pub(super) fn recover_workspaces(&mut self, remember: bool, cx: &mut Context<Self>) {
        let db = self.db.clone();
        let task = cx.background_spawn(async move {
            let ledger = turnforge::Harness::open(&db)?;
            let roots = Preferences::history_roots(&ledger)?;
            let missing = Preferences::missing(&roots);
            Ok::<_, anyhow::Error>((roots, missing))
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |s, cx| {
                match result {
                    Ok((roots, missing)) if !roots.is_empty() => {
                        s.update_preferences(cx, |p| {
                            p.remember |= remember;
                            for root in roots {
                                if !p.recent.contains(&root) && p.recent.len() < 8 {
                                    p.recent.push(root.clone());
                                }
                                if missing.contains(&root) {
                                    p.unavailable.insert(root);
                                } else {
                                    p.unavailable.remove(&root);
                                }
                            }
                        });
                        s.refresh_workspace_summaries(cx);
                        s.notice=Some(if cx.global::<Preferences>().remember {
                            "已从会话历史找回最近项目，点击左侧项目即可打开。"
                        } else {
                            "已找回项目。要在下次启动时恢复，请在设置中开启「记住最近 8 个项目」。"
                        }.into());
                    }
                    Ok(_) => s.notice = Some("本机还没有可恢复的工作区记录。".into()),
                    Err(e) => s.notice = Some(format!("无法读取历史工作区 · {e}")),
                }
                s.notify_sidebar(cx);
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn update_preferences(
        &self,
        cx: &mut Context<Self>,
        edit: impl FnOnce(&mut Preferences),
    ) {
        cx.update_global::<Preferences, _>(|prefs, _| {
            edit(prefs);
            prefs.save(&self.db);
        });
    }

    pub(super) fn workspace_panel(&self, cx: &mut Context<Self>) -> AnyElement {
        if let Some(page) = self.environment_view(cx) {
            return page;
        }
        let lib = cx.global::<Library>();
        let prefs = cx.global::<Preferences>();
        let mut panel = v_flex()
            .id("workspace-preferences")
            .overflow_y_scroll()
            .w_full()
            .max_w(px(790.))
            .flex_1()
            .min_h_0()
            .px_6()
            .py_4()
            .gap_3()
            .child(
                h_flex()
                    .gap_3()
                    .child(
                        Button::new("workspace-back")
                            .track_focus(&self.navigation_focus)
                            .ghost()
                            .icon(I::ArrowLeft)
                            .label("返回对话")
                            .on_click(cx.listener(|s, _, w, cx| {
                                s.dismiss_escape_layer(state::EscapeLayer::WorkspacePanel, w, cx)
                            })),
                    )
                    .child(div().flex_1())
                    .when(self.workspace.is_some(), |row| {
                        row.child(
                            Button::new("project-environment")
                                .outline()
                                .label("项目环境")
                                .on_click(cx.listener(|s, _, _, cx| s.inspect_project(cx))),
                        )
                    })
                    .child(
                        Button::new("pick-directory")
                            .outline()
                            .icon(I::FolderOpen)
                            .label("打开其他目录")
                            .disabled(self.picking || self.loading)
                            .on_click(cx.listener(|s, _, w, cx| s.choose(w, cx))),
                    ),
            )
            .child(
                div()
                    .text_size(px(19.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("最近工作区"),
            )
            .child(
                div()
                    .text_color(rgb(palette().muted))
                    .child("只打开受信任的目录。移除记录会保留文件和会话。"),
            );
        let mut list = v_flex()
            .id("recent")
            .overflow_y_scroll()
            .flex_1()
            .min_h(px(56.))
            .gap_2();
        if prefs.recent.is_empty() {
            list = list.child(
                div()
                    .py_4()
                    .text_color(rgb(palette().muted))
                    .child("还没有打开过项目"),
            );
        }
        for (i, root) in prefs.recent.iter().enumerate() {
            let current = self.workspace.as_ref().is_some_and(|ws| ws.root == *root);
            let saved = lib.drafts.as_ref().map_or(0, |d| {
                d.rows(root, &[])
                    .iter()
                    .filter(|r| {
                        !(current && r.id == self.selected)
                            && self.drafts.get(root, r.id).is_empty()
                    })
                    .count()
            });
            let drafts = saved
                + self.drafts.count(root)
                + usize::from(current && !self.input.read(cx).value().is_empty());
            let path = root.clone();
            let other = path.clone();
            let target = path.clone();
            let remove = path.clone();
            let label = path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned();
            let full = dunce::simplified(&path).display().to_string();
            list = list.child(
                h_flex()
                    .flex_shrink_0()
                    .gap_2()
                    .p_3()
                    .bg(rgb(palette().surface))
                    .rounded_lg()
                    .child(icon(
                        I::FolderOpen,
                        if current {
                            palette().success
                        } else {
                            palette().accent
                        },
                        18.,
                    ))
                    .child(
                        v_flex()
                            .min_w_0()
                            .flex_1()
                            .gap_1()
                            .child(div().truncate().child(label))
                            .when(prefs.unavailable.contains(root), |el| {
                                el.child(
                                    div()
                                        .text_color(rgb(palette().accent))
                                        .child("目录不可用 · 已保留会话"),
                                )
                            })
                            .child(
                                div()
                                    .truncate()
                                    .text_color(rgb(palette().muted))
                                    .text_size(px(12.))
                                    .child(full.clone()),
                            ),
                    )
                    .when(drafts > 0, |el| {
                        el.child(
                            div()
                                .text_color(rgb(palette().accent))
                                .text_size(px(12.))
                                .child(format!("{drafts} 份草稿")),
                        )
                    })
                    .child(
                        Button::new(("create-in", i))
                            .small()
                            .ghost()
                            .icon(I::Plus)
                            .tooltip("在此工作区新建会话")
                            .disabled(self.picking || self.loading)
                            .on_click(cx.listener(move |s, _, w, cx| {
                                s.new_session(target.clone(), None, false, w, cx)
                            })),
                    )
                    .child(
                        Button::new(("switch", i))
                            .small()
                            .outline()
                            .label(if current { "当前" } else { "打开" })
                            .tooltip(full.clone())
                            .disabled(current || self.picking || self.loading)
                            .on_click(
                                cx.listener(move |s, _, w, cx| s.set_workspace(&path, w, cx)),
                            ),
                    )
                    .child(
                        Button::new(("new-window", i))
                            .small()
                            .ghost()
                            .icon(I::WindowMaximize)
                            .tooltip(format!("新窗口打开 {full}"))
                            .on_click(cx.listener(move |s, _, w, cx| {
                                s.new_session(other.clone(), None, true, w, cx)
                            })),
                    )
                    .child(
                        Button::new(("forget", i))
                            .small()
                            .ghost()
                            .icon(I::Close)
                            .tooltip("移除最近记录")
                            .on_click(cx.listener(move |s, _, _, cx| {
                                s.update_preferences(cx, |prefs| {
                                    prefs.recent.retain(|p| p != &remove)
                                })
                            })),
                    ),
            );
        }
        panel = panel
            .when(prefs.recent.len() < 8, |el| {
                el.child(
                    Button::new("restore-recent")
                        .small()
                        .ghost()
                        .label("从会话历史找回工作区")
                        .on_click(cx.listener(|s, _, _, cx| s.recover_workspaces(false, cx))),
                )
            })
            .child(list)
            .when_some(self.workspace.as_ref(), |el, ws| {
                el.child(self.window_group(ws, cx))
            })
            .when_some(prefs.error.clone(), |el, e| {
                el.child(div().text_color(rgb(palette().accent)).child(e))
            })
            .child(
                div()
                    .pt_3()
                    .border_t_1()
                    .border_color(rgb(palette().border))
                    .text_color(rgb(palette().muted))
                    .child("应用偏好"),
            )
            .child({
                use crate::preferences::Appearance;
                let mut choices = h_flex().gap_1();
                for (id, label, mode) in [
                    ("theme-system", "跟随系统", Appearance::System),
                    ("theme-light", "浅色", Appearance::Light),
                    ("theme-dark", "深色", Appearance::Dark),
                ] {
                    choices = choices.child(
                        Button::new(id)
                            .small()
                            .outline()
                            .label(label)
                            .when(prefs.appearance == mode, |b| {
                                b.icon(icon(I::Check, palette().success, 14.))
                            })
                            .on_click(cx.listener(move |s, _, w, cx| {
                                s.update_preferences(cx, |p| p.appearance = mode);
                                theme::transition(mode, w, cx);
                            })),
                    );
                }
                h_flex().justify_between().child("外观").child(choices)
            });
        panel = panel
            .when_some(lib.error.clone(), |el, e| {
                el.child(div().text_color(rgb(palette().accent)).child(e))
            })
            .child(
                h_flex()
                    .justify_between()
                    .child("本机明文保存草稿及项目路径 · 关闭会清除备份")
                    .child(
                        Button::new("keep-drafts")
                            .small()
                            .outline()
                            .w(px(76.))
                            .label(if lib.drafts.is_some() {
                                "开启"
                            } else {
                                "关闭"
                            })
                            .on_click(cx.listener(|s, _, _, cx| {
                                cx.update_global::<Library, _>(|lib, _| {
                                    if let Some(saved) = lib.drafts.take() {
                                        s.drafts.merge_missing(&saved);
                                        if let Some(ws) = &s.workspace {
                                            s.drafts.take(&ws.root, &s.selected);
                                        }
                                    } else {
                                        lib.drafts = Some(std::mem::take(&mut s.drafts));
                                    }
                                    lib.save(&s.db);
                                });
                                s.flush_draft(cx);
                            })),
                    ),
            );
        for (id, name, enabled) in [
            (
                "remember",
                "记住最近 8 个项目，启动时打开上次项目",
                prefs.remember,
            ),
            (
                "restore-layout",
                "启动时恢复会话窗口与位置（需记住最近项目）",
                prefs.restore_windows,
            ),
            (
                "smooth-wheel",
                "平滑滚轮滚动（跟随系统减少动态效果）",
                !prefs.direct_wheel,
            ),
            (
                "notifications",
                "后台会话系统通知",
                !prefs.mute_notifications,
            ),
            (
                "notification-questions",
                "在完成通知中显示本轮提问摘要",
                !prefs.hide_notification_questions,
            ),
            ("split", "默认并排查看 Git 变更", prefs.split_diff),
            (
                "available",
                "智能体列表仅显示已检测到的程序",
                prefs.installed_only,
            ),
        ] {
            panel = panel.child(
                h_flex().justify_between().child(name).child(
                    Button::new(id)
                        .disabled(
                            (id == "restore-layout" && !prefs.remember)
                                || (id == "notification-questions" && prefs.mute_notifications),
                        )
                        .small()
                        .outline()
                        .w(px(76.))
                        .when(enabled, |b| b.icon(icon(I::Check, palette().success, 14.)))
                        .label(if enabled { "开启" } else { "关闭" })
                        .on_click(cx.listener(move |s, _, _, cx| {
                            s.update_preferences(cx, |p| {
                                let flag = match id {
                                    "remember" => &mut p.remember,
                                    "restore-layout" => &mut p.restore_windows,
                                    "smooth-wheel" => &mut p.direct_wheel,
                                    "notifications" => &mut p.mute_notifications,
                                    "notification-questions" => &mut p.hide_notification_questions,
                                    "split" => &mut p.split_diff,
                                    _ => &mut p.installed_only,
                                };
                                *flag = !*flag;
                            });
                            if id == "restore-layout" {
                                placement::schedule(&s.db, cx);
                            }
                        })),
                ),
            );
        }
        #[cfg(desk_updates)]
        if let Some(state) = cx.try_global::<updates::State>() {
            let (status, action) = state.label();
            let mut message = status.clone();
            let mut color = match state {
                updates::State::Failed(_) => palette().danger,
                updates::State::Ready {
                    blocked: Some(_), ..
                } => palette().accent,
                _ => palette().muted,
            };
            use crate::restart::{self, Receipt};
            let ready = matches!(state, updates::State::Ready { .. });
            let receipt = if ready && self.job.is_none() && self.data.background.is_none() {
                restart::receipt(self)
            } else {
                Receipt::None
            };
            let target = if ready && !matches!(receipt, Receipt::Blocked(_)) {
                self.sessions.blocking_receipt().cloned()
            } else {
                None
            };
            let hint = match (&receipt, &target) {
                (Receipt::Blocked(reason), _) => Some(*reason),
                (_, Some(_)) => Some("请核对其他会话的回执"),
                (Receipt::Preserved, _) => Some("更新后仍可核对回执，不会重发"),
                _ => None,
            };
            if target.is_some() || matches!(receipt, Receipt::Blocked(_)) {
                color = palette().accent;
            }
            if let Some(hint) = hint
                && !message.contains(hint)
            {
                message.push_str(" · ");
                message.push_str(hint);
            }
            let summary = div()
                .id("update-status")
                .test_support()
                .w_full()
                .min_w_0()
                .text_size(px(12.))
                .text_color(rgb(color))
                .child(message);
            let controls = h_flex()
                    .w_full()
                    .gap_2()
                    .flex_wrap()
                    .child(format!("ForgeDesk {}", env!("CARGO_PKG_VERSION")))
                    .child(div().flex_1())
                    .when(hint.is_some(), |row| {
                        row.child(
                            Button::new("update-review-receipt")
                                .small()
                                .outline()
                                .label("去核对")
                                .disabled(target.is_some() && (self.nav_blocked() || self.attachment.is_some()))
                                .tooltip("打开对应会话查看回执，不会重发请求")
                                .on_click(cx.listener(move |s, _, w, cx| {
                                    if let Some(key) = &target {
                                        if s.attachment.is_none() && s.sessions.get(key).is_some() {
                                            s.focus_session(&key.0, key.1.clone(), w, cx);
                                        }
                                    } else {
                                        s.dismiss_escape_layer(state::EscapeLayer::WorkspacePanel, w, cx)
                                    }
                                })),
                        )
                    })
                    .when(!matches!(state, updates::State::Disabled), |row| {
                        let auto_enabled = !prefs.disable_auto_updates;
                        row.child(
                            Button::new("startup-update-check")
                                .small()
                                .ghost()
                                .label("自动更新")
                                .tooltip(if auto_enabled {
                                    "已开启后台自动检测并静默下载更新，点击关闭"
                                } else {
                                    "已关闭自动更新，点击开启后台静默更新"
                                })
                                .when(auto_enabled, |b| {
                                    b.icon(icon(I::Check, palette().success, 14.))
                                })
                                .on_click(cx.listener(|s, _, _, cx| {
                                    s.update_preferences(cx, |p| {
                                        p.disable_auto_updates = !p.disable_auto_updates;
                                    })
                                })),
                        )
                    })
                    .when_some(state.version(), |row, version| {
                        let url = format!("{}/releases/tag/v{}",env!("CARGO_PKG_REPOSITORY"), version);
                        row.child(
                            Button::new("release-notes").small().ghost().label("更新日志")
                                .on_click(move |_, _, cx| cx.open_url(&url))
                        )
                    })
                    .when_some(
                        state.schedule_button().filter(|(a, _)| *a == updates::Action::Schedule),
                        |row, (action, label)| {
                            row.child(
                                Button::new("schedule-update").small().outline().label(label)
                                    .tooltip("本次运行内，所有任务、队列和编辑结束后尝试更新。Linux 仍需系统授权。")
                                    .on_click(move |_, w, cx| updates::run(action, w, cx))
                            )
                        },
                    )
                    .when_some(action, |row, (action, label)| {
                        row.child(
                            Button::new("update-action")
                                .small()
                                .outline()
                                .label(label)
                                .tooltip(status)
                                .on_click(move |_, w, cx| updates::run(action, w, cx)),
                        )
                    });
            return v_flex()
                .w_full()
                .max_w(px(790.))
                .flex_1()
                .min_h_0()
                .child(panel)
                .child(
                    v_flex()
                        .w_full()
                        .flex_shrink_0()
                        .px_6()
                        .pb_3()
                        .gap_1()
                        .child(summary)
                        .child(controls),
                )
                .into_any_element();
        }
        panel.into_any_element()
    }
}
