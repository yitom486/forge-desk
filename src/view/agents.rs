use super::*;
use crate::{
    interaction::{Approval, Choice, Controls},
    profiles::{self, Profile},
};
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Panel {
    Agents,
    Settings,
}

#[derive(Default)]
pub(crate) struct SessionAgentState {
    pub controls: Controls,
    pub choices: Vec<Choice>,
    pub auto: bool,
    pub ask: bool,
    pub plan: bool,
    pub approval: Option<Approval>,
    pub stop_note: Option<String>,
    pub agent_write: bool,
    pub write: bool,
}

#[derive(Default)]
pub(crate) struct Agents {
    pub all: Vec<Profile>,
    pub error: Option<String>,
    pub panel: Option<Panel>,
    pub controls: Controls,
    pub choices: Vec<Choice>,
    pub auto: bool,
    pub ask: bool,
    pub plan: bool,
    pub approval: Option<Approval>,
    pub stop_note: Option<String>,
    probing: Option<usize>,
    probe: Option<(usize, String)>,
}
impl Agents {
    pub fn load() -> Self {
        Self::from_catalog(profiles::load())
    }
    fn from_catalog(result: anyhow::Result<Vec<Profile>>) -> Self {
        let mut out = Self::default();
        match result {
            Ok(mut list) => {
                list.sort_by_key(|p| (!p.selectable(), p.program.is_none()));
                out.all = list;
            }
            Err(e) => out.error = Some(e.to_string()),
        }
        out
    }
    pub(crate) fn setup_hint(&self, topic: &str) -> Option<&'static str> {
        if self.error.is_some() {
            return Some("无法读取智能体配置，请检查 agents.json。");
        }
        let current = Profile::for_topic(&self.all, topic);
        if current.is_some_and(Profile::selectable) {
            return None;
        }
        if self.all.iter().any(Profile::selectable) {
            return Some("当前智能体不可用。请选择其他智能体开启新对话。");
        }
        if self.all.iter().any(|p| p.program.is_some()) {
            return Some("检测到的程序暂不支持发送，请配置其他智能体。");
        }
        Some("未检测到智能体。请安装支持的 CLI 或配置本机 ACP 程序后重新检测。")
    }
    // Only keep session choices and automatic approvals for an unchanged profile.
    fn refresh(&mut self, topic: &str, next: Self) -> bool {
        let changed = Profile::for_topic(&self.all, topic) != Profile::for_topic(&next.all, topic);
        if changed {
            self.reset();
        }
        self.all = next.all;
        self.error = next.error;
        self.probe = None;
        self.panel = Some(Panel::Agents);
        changed
    }
    pub fn reset(&mut self) {
        self.probe = None;
        self.panel = None;
        self.controls = Controls::default();
        self.choices.clear();
        self.auto = false;
        self.ask = false;
        self.plan = false;
        self.approval = None;
        self.stop_note = None;
    }
    pub(crate) fn take_session(&mut self, agent_write: bool, write: bool) -> SessionAgentState {
        self.probe = None;
        self.panel = None;
        SessionAgentState {
            controls: std::mem::take(&mut self.controls),
            choices: std::mem::take(&mut self.choices),
            auto: std::mem::take(&mut self.auto),
            ask: std::mem::take(&mut self.ask),
            plan: std::mem::take(&mut self.plan),
            approval: self.approval.take(),
            stop_note: self.stop_note.take(),
            agent_write,
            write,
        }
    }
    pub(crate) fn restore_session(&mut self, state: SessionAgentState) -> (bool, bool) {
        self.probe = None;
        self.panel = None;
        self.controls = state.controls;
        self.choices = state.choices;
        self.auto = state.auto;
        self.ask = state.ask;
        self.plan = state.plan;
        self.approval = state.approval;
        self.stop_note = state.stop_note;
        (state.agent_write, state.write)
    }
}

impl Desk {
    pub(crate) fn profile(&self) -> Option<&Profile> {
        Profile::for_topic(&self.agents.all, &self.selected)
    }
    pub(crate) fn agent_name(&self) -> String {
        self.profile()
            .map(|a| a.label.clone())
            .unwrap_or_else(|| "智能体不可用".into())
    }
    pub(crate) fn native(&self) -> bool {
        self.profile().is_some_and(Profile::native)
    }
    pub(crate) fn next_topic(&self) -> String {
        self.profile()
            .map(Profile::topic)
            .unwrap_or_else(profiles::default_topic)
    }
    pub(super) fn agent_button(&self, locked: bool, cx: &Context<Self>) -> impl IntoElement {
        Button::new("agents")
            .ghost()
            .small()
            .disabled(locked || self.loading_changes)
            .icon(icon(I::Cpu, palette().accent, 16.))
            .tooltip(self.profile().map_or_else(
                || "管理智能体".to_owned(),
                |p| format!("{} · {} · 管理智能体", p.label, p.protocol),
            ))
            .child(div().max_w(px(132.)).truncate().child(self.agent_name()))
            .on_click(cx.listener(|s, _, _, cx| {
                s.workspace_panel = false;
                s.close_review(cx);
                s.agents.panel = if s.agents.panel == Some(Panel::Agents) {
                    None
                } else {
                    Some(Panel::Agents)
                };
                cx.notify()
            }))
    }
    fn probe(&mut self, ix: usize, cx: &mut Context<Self>) {
        if self.agents.probing.is_some() {
            return;
        }
        let Some(profile) = self.agents.all.get(ix).cloned() else {
            return;
        };
        self.agents.probe = None;
        self.agents.probing = Some(ix);
        let cwd = self.workspace.as_ref().map(|ws| ws.root.clone());
        let root = cwd.clone();
        let task = cx.background_spawn(async move {
            let cwd = cwd.map(Ok).unwrap_or_else(std::env::current_dir)?;
            profile.probe(&cwd)
        });
        cx.spawn(async move |this, cx| {
            let result = task.await.unwrap_or_else(|e| format!("检测失败 · {e}"));
            let _ = this.update(cx, |s, cx| {
                if s.workspace.as_ref().map(|ws| &ws.root) == root.as_ref() {
                    s.agents.probe = Some((ix, result));
                }
                s.agents.probing = None;
                cx.notify()
            });
        })
        .detach();
        cx.notify();
    }
    pub(super) fn agent_panel(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let settings = self.agents.panel == Some(Panel::Settings);
        let config_path = if settings { None } else { profiles::path() };
        let mut body = v_flex()
            .gap_3()
            .id("agent-options")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll();
        if settings {
            body = body.child("选项由智能体在对话时报告，下一轮发送前会再次校验。");
            if self.agents.controls.groups.is_empty() && self.agents.controls.commands.is_empty() {
                body = body.child("还没有可用的设置或命令。发送一轮消息后再查看。");
            }
            body = body.child(
                Button::new("defaults")
                    .outline()
                    .label("清除本地选择")
                    .on_click(cx.listener(|s, _, _, cx| {
                        s.agents.choices.clear();
                        cx.notify()
                    })),
            );
            let mut n = 0usize;
            for group in &self.agents.controls.groups {
                let mut row = h_flex().flex_wrap().gap_2();
                for (name, choice, current) in &group.values {
                    n += 1;
                    let chosen = self.agents.choices.iter().find(|c| c.key() == choice.key());
                    let selected = chosen.map_or(*current, |c| c == choice);
                    let value = choice.clone();
                    row = row.child(
                        Button::new(("opt", n))
                            .small()
                            .outline()
                            .label(if selected {
                                format!("✓ {name}")
                            } else {
                                name.clone()
                            })
                            .on_click(cx.listener(move |s, _, _, cx| {
                                s.agents.choices.retain(|v| v.key() != value.key());
                                s.agents.choices.push(value.clone());
                                cx.notify();
                            })),
                    );
                }
                body = body.child(
                    v_flex()
                        .flex_shrink_0()
                        .p_3()
                        .gap_2()
                        .rounded_lg()
                        .bg(rgb(palette().surface))
                        .child(group.label.clone())
                        .child(row),
                );
            }
            for (ix, (name, description)) in self.agents.controls.commands.iter().enumerate() {
                let cmd = format!("/{name} ");
                body = body.child(
                    Button::new(("slash", ix))
                        .ghost()
                        .label(format!("/{name}   {description}"))
                        .on_click(cx.listener(move |s, _, w, cx| {
                            let text = format!("{}{}", cmd, s.input.read(cx).value());
                            s.input.update(cx, |i, cx| {
                                i.set_value(text, w, cx);
                                i.focus(w, cx);
                            });
                            s.agents.panel = None;
                            cx.notify()
                        })),
                );
            }
        } else {
            body = body.gap_1();
            if let Some(err) = &self.agents.error {
                body = body.child(div().text_color(rgb(palette().accent)).child(err.clone()));
                body = body.child("修正下方配置文件后，点击“重新检测本机”。");
            } else if let Some(hint) = self.agents.setup_hint(&self.selected) {
                body = body.child(hint);
            }
            let installed_only = cx.global::<Preferences>().installed_only;
            let selectable = self.agents.all.iter().filter(|p| p.selectable()).count();
            let detected = self
                .agents
                .all
                .iter()
                .filter(|p| p.program.is_some())
                .count();
            body = body.child(
                h_flex()
                    .gap_3()
                    .pb_2()
                    .child(
                        div()
                            .flex_1()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(format!("可用智能体 · {selectable}")),
                    )
                    .child(
                        Button::new("filter-agents")
                            .small()
                            .outline()
                            .label(if installed_only {
                                "显示全部"
                            } else {
                                "仅已检测"
                            })
                            .on_click(cx.listener(|s, _, _, cx| {
                                s.update_preferences(cx, |p| p.installed_only = !p.installed_only)
                            })),
                    ),
            );
            if detected == 0 && installed_only && !self.agents.all.is_empty() {
                body = body.child("点击“显示全部”查看支持的程序。");
            }
            let mut unavailable = false;
            for (ix, p) in self.agents.all.iter().enumerate() {
                if installed_only && p.program.is_none() {
                    continue;
                }
                let active = self.profile().is_some_and(|a| a.id == p.id);
                if !p.selectable() && !unavailable {
                    unavailable = true;
                    body = body.child(
                        div()
                            .pt_4()
                            .pb_1()
                            .text_color(rgb(palette().muted))
                            .text_size(px(12.))
                            .child("暂不可用"),
                    );
                }
                let path = p
                    .program
                    .as_ref()
                    .map(|p| dunce::simplified(p).display().to_string());
                let probe = self.agents.probe.as_ref().filter(|(i, _)| *i == ix);
                let busy = self.agents.probing.is_some();
                body = body.child(
                    v_flex()
                        .flex_shrink_0()
                        .px_3()
                        .py_2()
                        .gap_1()
                        .border_b_1()
                        .border_color(rgb(palette().border))
                        .when(active, |row| row.bg(rgb(palette().surface)).rounded_md())
                        .child(
                            h_flex()
                                .gap_2()
                                .child(
                                    v_flex()
                                        .flex_1()
                                        .min_w_0()
                                        .gap_1()
                                        .child(
                                            h_flex()
                                                .gap_2()
                                                .child(icon(
                                                    I::Cpu,
                                                    if active {
                                                        palette().accent
                                                    } else {
                                                        palette().muted
                                                    },
                                                    16.,
                                                ))
                                                .child(
                                                    div()
                                                        .min_w_0()
                                                        .truncate()
                                                        .font_weight(FontWeight::SEMIBOLD)
                                                        .child(p.label.clone()),
                                                )
                                                .child(
                                                    div()
                                                        .text_color(rgb(palette().muted))
                                                        .text_size(px(12.))
                                                        .child(p.protocol),
                                                )
                                                .when(active, |row| {
                                                    row.child(
                                                        div()
                                                            .text_color(rgb(palette().accent))
                                                            .text_size(px(12.))
                                                            .child("当前会话"),
                                                    )
                                                })
                                                .when(p.server_count() > 0, |row| {
                                                    row.child(
                                                        div()
                                                            .text_color(rgb(palette().muted))
                                                            .text_size(px(12.))
                                                            .child(format!(
                                                                "MCP {}",
                                                                p.server_count()
                                                            )),
                                                    )
                                                }),
                                        )
                                        .when_some(path, |col, path| {
                                            col.child(
                                                div()
                                                    .text_size(px(12.))
                                                    .text_color(rgb(palette().muted))
                                                    .truncate()
                                                    .child(path),
                                            )
                                        }),
                                )
                                .when(p.selectable(), |el| {
                                    el.child(
                                        Button::new(("probe", ix))
                                            .ghost()
                                            .small()
                                            .disabled(busy)
                                            .tooltip("启动程序并读取能力，不发送消息")
                                            .label(if self.agents.probing == Some(ix) {
                                                "检测中…"
                                            } else {
                                                "检测能力"
                                            })
                                            .on_click(
                                                cx.listener(move |s, _, _, cx| s.probe(ix, cx)),
                                            ),
                                    )
                                })
                                .when(p.selectable(), |row| {
                                    row.child(
                                        Button::new(("agent", ix))
                                            .small()
                                            .outline()
                                            .icon(I::Plus)
                                            .label("新建会话")
                                            .on_click(cx.listener(move |s, _, w, cx| {
                                                let agent = Some(s.agents.all[ix].id.clone());
                                                if let Some(ws) = &s.workspace {
                                                    s.new_session(
                                                        ws.root.clone(),
                                                        agent,
                                                        false,
                                                        w,
                                                        cx,
                                                    );
                                                } else {
                                                    s.choose_for_session(agent, false, w, cx);
                                                }
                                            })),
                                    )
                                })
                                .when(!p.selectable(), |row| {
                                    row.child(
                                        div()
                                            .text_size(px(12.))
                                            .text_color(rgb(palette().muted))
                                            .child(if !p.enabled {
                                                "暂不支持"
                                            } else {
                                                "未检测到"
                                            }),
                                    )
                                }),
                        )
                        .when_some(probe, |el, (_, text)| {
                            el.child(div().text_color(rgb(palette().muted)).child(text.clone()))
                        }),
                );
            }
        }
        v_flex()
            .px_6()
            .py_4()
            .gap_3()
            .w_full()
            .max_w(px(860.))
            .flex_1()
            .min_h_0()
            .child(
                h_flex()
                    .gap_3()
                    .child(
                        Button::new("back")
                            .ghost()
                            .icon(I::ArrowLeft)
                            .label("返回对话")
                            .on_click(cx.listener(|s, _, _, cx| {
                                s.agents.panel = None;
                                cx.notify()
                            })),
                    )
                    .child(if settings {
                        "会话设置与命令"
                    } else {
                        "智能体管理"
                    })
                    .child(div().flex_1())
                    .when(!settings, |el| {
                        el.child(
                            Button::new("reload-agents")
                                .outline()
                                .disabled(self.agents.probing.is_some())
                                .label("重新检测本机")
                                .on_click(cx.listener(|s, _, w, cx| {
                                    let next = Agents::load();
                                    s.sessions.invalidate_profiles(&s.agents.all, &next.all);
                                    if s.agents.refresh(&s.selected, next) {
                                        s.session_models.clear();
                                        s.reset_models(w, cx);
                                        s.agent_write = false;
                                        s.write = false;
                                    }
                                    cx.notify()
                                })),
                        )
                    }),
            )
            .when(!settings, |el| {
                el.child(
                    div()
                        .text_size(px(12.))
                        .text_color(rgb(palette().muted))
                        .child("外部 ACP 程序使用本机权限。检测能力会启动程序，不会发送消息。"),
                )
            })
            .child(body)
            .when_some(config_path, |el, path| {
                el.child(
                    h_flex()
                        .gap_2()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_color(rgb(palette().muted))
                                .child(format!("ACP 与 MCP 配置 · {}", path.display())),
                        )
                        .child(
                            Button::new("copy-agent-path")
                                .small()
                                .outline()
                                .label("复制配置路径")
                                .on_click(cx.listener(move |_, _, _, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(
                                        path.display().to_string(),
                                    ));
                                })),
                        ),
                )
            })
    }
}

#[cfg(test)]
mod tests {
    use super::{Agents, Choice, Profile, profiles};

    fn catalog() -> Vec<Profile> {
        let mut list = profiles::parse("{}").unwrap();
        for p in &mut list {
            p.program = None;
        }
        list
    }

    #[test]
    fn discovery_prioritizes_selectable_agents_without_redirecting_existing_topics() {
        let mut list = catalog();
        let codex = "old~tf~codex";
        let empty = Agents::from_catalog(Ok(list.clone()));
        assert!(empty.setup_hint(codex).unwrap().contains("未检测到"));
        let detected = list.iter_mut().find(|p| !p.enabled).unwrap();
        detected.program = Some("detected".into());
        let only_detected = Agents::from_catalog(Ok(list.clone()));
        assert!(
            only_detected
                .setup_hint(codex)
                .unwrap()
                .contains("暂不支持")
        );
        let usable = list.iter_mut().find(|p| p.enabled && !p.native()).unwrap();
        usable.program = Some("available".into());
        let topic = usable.topic();
        let agents = Agents::from_catalog(Ok(list));
        assert!(agents.all[0].selectable());
        assert!(!agents.all[1].enabled && agents.all[1].program.is_some());
        assert!(agents.setup_hint(&topic).is_none());
        assert!(agents.setup_hint(codex).unwrap().contains("新对话"));
        assert!(agents.setup_hint("old~removed").is_some());
        assert_eq!(Profile::for_topic(&agents.all, codex).unwrap().id, "codex");
    }

    #[test]
    fn refresh_preserves_choices_only_for_the_same_launch_configuration() {
        let mut list = catalog();
        let active = list.iter_mut().find(|p| p.id == "opencode").unwrap();
        active.program = Some("opencode".into());
        let topic = active.topic();
        let mut agents = Agents::from_catalog(Ok(list.clone()));
        agents.auto = true;
        agents.choices.push(Choice::Mode("test".into()));
        agents.probe = Some((0, "old".into()));
        list.iter_mut().find(|p| p.native()).unwrap().program = Some("codex".into());
        assert!(!agents.refresh(&topic, Agents::from_catalog(Ok(list.clone()))));
        assert!(agents.auto && !agents.choices.is_empty());
        assert!(agents.probe.is_none());
        list.iter_mut()
            .find(|p| p.id == "opencode")
            .unwrap()
            .args
            .push("--changed".into());
        assert!(agents.refresh(&topic, Agents::from_catalog(Ok(list))));
        assert!(!agents.auto && agents.choices.is_empty());
        agents.auto = true;
        assert!(agents.refresh(&topic, Agents::from_catalog(profiles::parse("{"))));
        assert!(!agents.auto && agents.all.is_empty());
        assert!(agents.setup_hint(&topic).unwrap().contains("agents.json"));
    }
}
