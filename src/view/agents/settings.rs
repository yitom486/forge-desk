use super::*;
use crate::interaction::{Group, Role};
use gpui_kit::component::table::{Table, TableBody, TableCell, TableHead, TableHeader, TableRow};

const LABEL_WIDTH: f32 = 176.;
const INLINE_LIMIT: usize = 5;

impl Group {
    pub(in crate::view) fn display_label(&self) -> &str {
        match self.role {
            Role::Model => "模型",
            Role::Thinking => "思考强度",
            Role::Mode => "智能体模式",
            Role::Other => &self.label,
        }
    }
}

impl Desk {
    pub(super) fn settings_actions(&self, cx: &Context<Self>) -> impl IntoElement {
        let pending = self.agents.draft_options.loading();
        let loaded =
            !self.agents.controls.groups.is_empty() || !self.agents.controls.commands.is_empty();
        h_flex()
            .gap_2()
            .flex_shrink_0()
            .when(loaded || !self.agents.choices.is_empty(), |row| {
                row.child(
                    Button::new("defaults")
                        .small()
                        .ghost()
                        .icon(I::Undo)
                        .tooltip("清除本地选择")
                        .label("重置")
                        .disabled(self.agents.draft_options.loading())
                        .on_click(cx.listener(|s, _, _, cx| {
                            s.agents.choices.clear();
                            s.persist_acp_choices(cx);
                            if s.data.total_turns == 0
                                && s.can_prepare_acp()
                                && let (Some(ws), Some(pool)) =
                                    (&s.workspace, cx.try_global::<AgentPool>())
                            {
                                pool.0.evict_key(&ws.key(&s.selected));
                                s.agents.controls = Controls::default();
                                s.agents.draft_options = DraftOptions::Idle;
                            }
                            cx.notify()
                        })),
                )
            })
            .when(self.can_prepare_acp(), |row| {
                row.child(
                    Button::new("acp-refresh")
                        .small()
                        .outline()
                        .icon(I::RefreshCw)
                        .label(if pending {
                            "加载中…"
                        } else if loaded {
                            "刷新"
                        } else {
                            "加载选项"
                        })
                        .tooltip("从智能体读取会话设置与命令")
                        .disabled(pending || self.loading)
                        .on_click(cx.listener(|s, _, _, cx| s.prepare_acp(cx))),
                )
            })
    }

    pub(super) fn settings_content(&self, cx: &Context<Self>) -> impl IntoElement {
        let controls = &self.agents.controls;
        let pending = self.agents.draft_options.loading();
        let mut page = v_flex().w_full().flex_shrink_0().gap_5().pb_4();
        if let DraftOptions::Failed(message) = &self.agents.draft_options {
            page = page.child(
                div()
                    .text_color(rgb(palette().danger))
                    .child(format!("加载失败 · {message}")),
            );
        } else if controls.groups.is_empty() && controls.commands.is_empty() && !pending {
            page = page.child(div().text_color(rgb(palette().muted)).child(
                if self.can_prepare_acp() && matches!(self.agents.draft_options, DraftOptions::Idle)
                {
                    "加载选项后，可查看智能体提供的设置与命令。"
                } else {
                    "智能体尚未提供设置或命令。"
                },
            ));
        }
        if !controls.groups.is_empty() {
            let mut rows = TableBody::new();
            for (index, group) in controls.groups.iter().enumerate() {
                let mut field = h_flex().w_full().min_w_0().gap_1().flex_wrap();
                if group.values.is_empty() {
                    field = field.text_color(rgb(palette().muted)).child("暂无选项");
                } else if group.role == Role::Model
                    || group.values.len() > INLINE_LIMIT
                    || group
                        .values
                        .iter()
                        .any(|(name, _, _)| name.chars().count() > 20)
                {
                    field = field.child(self.acp_picker(index, self.job.is_some(), false, cx));
                } else {
                    for (i, (name, value, current)) in group.values.iter().enumerate() {
                        let selected = self
                            .agents
                            .choices
                            .iter()
                            .find(|v| v.key() == value.key())
                            .map_or(*current, |v| v == value);
                        let value = value.clone();
                        field = field.child(
                            Button::new(("setting-value", index * INLINE_LIMIT + i))
                                .small()
                                .ghost()
                                .aria_selected(selected)
                                .when(selected, |b| {
                                    b.bg(rgb(palette().surface))
                                        .text_color(rgb(palette().accent))
                                        .icon(I::Check)
                                })
                                .label(name.clone())
                                .disabled(pending || self.job.is_some())
                                .on_click(
                                    cx.listener(move |s, _, _, cx| s.choose_acp(value.clone(), cx)),
                                ),
                        );
                    }
                }
                rows = rows.child(
                    TableRow::new()
                        .child(
                            TableCell::new()
                                .w(px(LABEL_WIDTH))
                                .flex_shrink_0()
                                .py_2()
                                .child(div().min_w_0().child(group.display_label().to_owned())),
                        )
                        .child(TableCell::new().flex_1().min_w_0().py_2().child(field)),
                );
            }
            page = page.child(
                Table::new()
                    .id("settings-table")
                    .accessibility_label("会话设置")
                    .bg(rgb(palette().background))
                    .small()
                    .child(rows),
            );
        }
        if !controls.commands.is_empty() {
            page = page.child(self.command_table(cx));
        }
        page
    }

    fn command_table(&self, cx: &Context<Self>) -> impl IntoElement {
        let header = TableHeader::new()
            .bg(rgb(palette().surface))
            .text_color(rgb(palette().muted))
            .child(
                TableRow::new()
                    .child(
                        TableHead::new()
                            .w(px(LABEL_WIDTH))
                            .flex_shrink_0()
                            .py_2()
                            .child("斜杠命令"),
                    )
                    .child(TableHead::new().flex_1().min_w_0().py_2().child("说明")),
            );
        let mut rows = TableBody::new();
        for (ix, (name, description)) in self.agents.controls.commands.iter().enumerate() {
            let command = format!("/{name}");
            let insert = {
                let command = command.clone();
                let owner = cx.weak_entity();
                move |_: &ClickEvent, w: &mut Window, cx: &mut App| {
                    let _ = owner.update(cx, |s, cx| {
                        let text = format!("{command} {}", s.input.read(cx).value());
                        s.input.update(cx, |i, cx| {
                            i.set_value(text, w, cx);
                            i.focus(w, cx);
                        });
                        s.agents.panel = None;
                        cx.notify();
                    });
                }
            };
            rows = rows.child(
                TableRow::new()
                    .hover(|style| style.bg(rgb(palette().surface)))
                    .child(
                        TableCell::new()
                            .w(px(LABEL_WIDTH))
                            .flex_shrink_0()
                            .p_0()
                            .child(
                                Button::new(("slash", ix))
                                    .small()
                                    .ghost()
                                    .size_full()
                                    .px(px(6.))
                                    .text_color(rgb(palette().accent))
                                    .tooltip(format!("插入 {command}"))
                                    .accessibility_label(format!("插入 {command}"))
                                    .child(
                                        div()
                                            .id(("command-name", ix))
                                            .test_support()
                                            .w(px(LABEL_WIDTH - 16.))
                                            .text_left()
                                            .truncate()
                                            .child(command),
                                    )
                                    .on_click(insert.clone()),
                            ),
                    )
                    .child(
                        TableCell::new().flex_1().min_w_0().py_0().child(
                            h_flex()
                                .id(("command-description", ix))
                                .test_support()
                                .w_full()
                                .gap_3()
                                .py_2()
                                .cursor_pointer()
                                .child(div().flex_1().min_w_0().child(description.clone()))
                                .child(icon(I::ArrowRight, palette().muted, 14.))
                                .on_click(insert),
                        ),
                    ),
            );
        }
        Table::new()
            .id("command-table")
            .accessibility_label("斜杠命令")
            .small()
            .bg(rgb(palette().background))
            .child(header)
            .child(rows)
    }
}

#[cfg(all(test, feature = "ui-tests"))]
mod tests {
    use super::{Choice, Controls, Desk, Group, Panel, Role};
    #[cfg(windows)]
    use crate::Workspace;
    use crate::{Library, Preferences, view::Tasks};
    use gpui_kit::{AppContext, px, size};
    use gpui_kit::{TestAppContext, base::Root, test::TestWindowExt};

    fn fixture() -> Controls {
        let group = |key: &str, role, names: &[&str], current| Group {
            role,
            label: key.into(),
            values: names
                .iter()
                .enumerate()
                .map(|(i, name)| {
                    (
                        name.to_string(),
                        Choice::Select(key.into(), name.to_string()),
                        i == current,
                    )
                })
                .collect(),
        };
        Controls {
            groups: vec![
                group("Model",Role::Model,&["Gemini Neon", "Gemini Carbon", "Gemini Helium","Gemini Hydrogen","Orchestrator (Neon)","Orchestrator (Carbon)","Claude Opus 5.5","Claude Sonnet 4.5"],0),
                group("Thinking level",Role::Thinking,&["Low","Medium","High","Extra"],2),
                group("Mode",Role::Mode,&["Default","Accept edits","Auto","Plan"],0),
            ],
            commands: [
                ("goal","Run until the specified goal is completely finished."),
                ("compact","Compact the conversation now (summarize history to free up the context window)."),
                ("schedule","Run an instruction on a recurring schedule or as a one-time timer."),
                ("browser","Invoke a browser agent for web tasks."),
                ("plan","Plan carefully before executing a task."),
                ("grill-me","Interview me to align on a plan."),
                ("teamwork","Invoke a team of agents to autonomously tackle large projects."),
                ("learn","Reflect on recent successes or corrections to capture reusable skills or rules."),
            ].into_iter().map(|(name, desc)| (name.to_owned(),desc.to_owned())).collect(),
        }
    }

    #[gpui_kit::test]
    fn settings_fit_and_commands_preserve_the_draft(cx: &mut TestAppContext) {
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("sessions.sqlite");
        cx.update(|cx| {
            gpui_kit::init(cx);
            cx.set_global(Library::load(&db));
            cx.set_global(Preferences::load(&db));
            cx.set_global(Tasks::default());
        });
        for width in [870., 1440.] {
            let mut desk = None;
            let win = cx.open_window(size(px(width), px(660.)), |w, cx| {
                let view = cx.new(|cx| Desk::new(db.clone(), Some(tmp.path().to_owned()), w, cx));
                desk = Some(view.clone());
                Root::new(view, w, cx)
            });
            let desk = desk.unwrap();
            cx.run_until_parked();
            cx.update_window(win.into(), |_, w, cx| {
                desk.update(cx, |s, cx| {
                    s.selected = "settings~tf~antigravity".into();
                    s.agents.panel = Some(Panel::Settings);
                    s.agents.draft_options = super::DraftOptions::Failed("加载会话失败".into());
                    cx.notify();
                });
                w.render_frame(cx);
                assert!(w.find("acp-refresh").visible());
                assert!(w.try_find("defaults").is_none());
                desk.update(cx, |s, cx| {
                    s.agents.draft_options = super::DraftOptions::Loading(uuid::Uuid::new_v4());
                    s.agents.controls = fixture();
                    cx.notify();
                });
                w.render_frame(cx);
                w.click(("setting-value", 6usize), cx);
                assert!(desk.read(cx).agents.choices.is_empty());
                desk.update(cx, |s, cx| {
                    s.agents.draft_options = super::DraftOptions::Idle;
                    s.agents.controls.commands[0].1 = "Short".into();
                    s.agents.controls.commands[1].0 = "long-command-name-".repeat(4);
                    s.agents.controls.commands[1].1 = "Long command description ".repeat(8);
                    s.input.update(cx, |i, cx| i.set_value("保留草稿", w, cx));
                    cx.notify();
                });
                w.render_frame(cx);
                let back = w.find("back").bounds();
                let refresh = w.find("acp-refresh").bounds();
                let picker = w.find(("setting-picker", 0usize)).bounds();
                assert!(back.right() < refresh.left() && refresh.right() <= px(width));
                assert!(picker.left() > back.left() && picker.top() >= back.bottom());
                let first = w.find(("command-description", 0usize)).bounds();
                let long = w.find(("command-description", 1usize)).bounds();
                let slash = w.find(("slash", 1usize)).bounds();
                assert!(slash.right() <= long.left() && long.right() <= px(width));
                assert_eq!(first.left(), long.left());
                let short_name = w.find(("command-name", 0usize)).bounds();
                let long_name = w.find(("command-name", 1usize)).bounds();
                assert_eq!(short_name.left(), long_name.left());
                assert!(short_name.left() - slash.left() <= px(12.));
                assert!(first.bottom() <= long.top());
                w.click(("setting-value", 6usize), cx);
                assert_eq!(
                    desk.read(cx).agents.choices,
                    [Choice::Select("Thinking level".into(), "Medium".into())]
                );
                w.render_frame(cx);
                w.click("defaults", cx);
                assert!(desk.read(cx).agents.choices.is_empty());
                w.render_frame(cx);
                if width < 900. {
                    assert!(
                        long.size.height > first.size.height,
                        "short={first:?} long={long:?}"
                    );
                    w.click(("command-description", 0usize), cx);
                } else {
                    w.click(("slash", 0usize), cx);
                }
                let state = desk.read(cx);
                assert_eq!(state.input.read(cx).value().as_ref(), "/goal 保留草稿");
                assert!(state.agents.panel.is_none() && state.job.is_none());
            })
            .unwrap();
        }
    }

    #[cfg(windows)]
    #[test]
    fn native_settings_preview() {
        let Some(root) = std::env::var_os("FORGEDESK_PROBE_ROOT") else {
            return;
        };
        let base = std::path::PathBuf::from(root);
        let db = base.join("sessions.sqlite");
        gpui_kit::application()
            .with_assets(gpui_kit::assets::Assets)
            .run(move |cx| {
                gpui_kit::init(cx);
                cx.set_global(Preferences::load(&db));
                cx.set_global(Library::default());
                cx.set_global(Tasks::default());
                crate::view::theme::install(cx);
                cx.on_window_closed(|cx, _| cx.quit()).detach();
                gpui_kit::open_window(crate::window_options("ForgeDesk", cx), cx, move |w, cx| {
                    cx.new(|cx| {
                        let mut desk = Desk::new(db, None, w, cx);
                        desk.workspace = Some(Workspace::open(&base).unwrap());
                        desk.selected = "settings~tf~antigravity".into();
                        desk.data.sessions =
                            vec![(desk.selected.clone(), "Project Evaluation Request".into())];
                        desk.agents.controls = fixture();
                        desk.agents.panel = Some(Panel::Settings);
                        desk.dock.sidebar_hidden =
                            std::env::var_os("FORGEDESK_PROBE_SIDEBAR").is_none();
                        desk
                    })
                })
                .detach();
            });
    }
}
