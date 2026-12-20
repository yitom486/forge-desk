use super::*;

impl Desk {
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

    pub(super) fn workspace_panel(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let lib = cx.global::<Library>();
        let prefs = cx.global::<Preferences>();
        let mut panel = v_flex()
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
                            .ghost()
                            .icon(I::ArrowLeft)
                            .label("返回对话")
                            .on_click(cx.listener(|s, _, _, cx| {
                                s.workspace_panel = false;
                                cx.notify();
                            })),
                    )
                    .child(div().flex_1())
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
                    .text_color(rgb(DIM))
                    .child("只打开受信任的目录。移除记录会保留文件和会话。"),
            );
        let mut list = v_flex()
            .id("recent")
            .overflow_y_scroll()
            .flex_1()
            .min_h_0()
            .gap_2();
        if prefs.recent.is_empty() {
            list = list.child(div().py_4().text_color(rgb(DIM)).child("还没有打开过项目"));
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
                    .bg(rgb(CARD))
                    .rounded_lg()
                    .child(icon(
                        I::FolderOpen,
                        if current { GREEN } else { PEACH },
                        18.,
                    ))
                    .child(
                        v_flex()
                            .min_w_0()
                            .flex_1()
                            .gap_1()
                            .child(div().truncate().child(label))
                            .child(
                                div()
                                    .truncate()
                                    .text_color(rgb(DIM))
                                    .text_size(px(12.))
                                    .child(full.clone()),
                            ),
                    )
                    .when(drafts > 0, |el| {
                        el.child(
                            div()
                                .text_color(rgb(PEACH))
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
            .child(list)
            .when_some(self.workspace.as_ref(), |el, ws| {
                el.child(self.window_group(ws, cx))
            })
            .when_some(prefs.error.clone(), |el, e| {
                el.child(div().text_color(rgb(PEACH)).child(e))
            })
            .child(
                div()
                    .pt_3()
                    .border_t_1()
                    .border_color(rgb(LINE))
                    .text_color(rgb(DIM))
                    .child("应用偏好"),
            );
        panel = panel
            .when_some(lib.error.clone(), |el, e| {
                el.child(div().text_color(rgb(PEACH)).child(e))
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
            ("remember", "重启后保留最近 8 个项目路径", prefs.remember),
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
                        .small()
                        .outline()
                        .w(px(76.))
                        .when(enabled, |b| b.icon(icon(I::Check, GREEN, 14.)))
                        .label(if enabled { "开启" } else { "关闭" })
                        .on_click(cx.listener(move |s, _, _, cx| {
                            s.update_preferences(cx, |p| {
                                let flag = match id {
                                    "remember" => &mut p.remember,
                                    "split" => &mut p.split_diff,
                                    _ => &mut p.installed_only,
                                };
                                *flag = !*flag;
                            })
                        })),
                ),
            );
        }
        panel
    }
}
