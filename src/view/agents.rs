use super::*;
use crate::{
    interaction::{Approval, Choice, Controls},
    profiles::{self, Profile},
};
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Panel {
    Agents,
    Settings,
}

#[derive(Default)]
pub(crate) struct Agents {
    pub all: Vec<Profile>,
    pub error: Option<String>,
    pub panel: Option<Panel>,
    pub controls: Controls,
    pub choices: Vec<Choice>,
    pub auto: bool,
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
            return Some("当前智能体不可用。选择其他智能体会将草稿移到新对话。");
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
        self.plan = false;
        self.approval = None;
        self.stop_note = None;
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
            .outline()
            .w_full()
            .h(px(36.))
            .disabled(locked || self.fetching || self.loading_changes)
            .icon(icon(I::Cpu, PEACH, 16.))
            .tooltip("选择智能体并检测能力")
            .child(div().flex_1().truncate().child(self.agent_name()))
            .child(icon(I::ChevronDown, DIM, 14.))
            .on_click(cx.listener(|s, _, _, cx| {
                s.workspace_panel = false;
                s.changes = None;
                s.catalog = None;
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
                        .bg(rgb(CARD))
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
            body = body.child(
                div().text_color(rgb(PEACH)).child(
                    "检测能力会启动程序并读取模型或握手信息，不创建会话。仅运行可信程序，外部 ACP 拥有本机权限。"
                )
            );
            if let Some(err) = &self.agents.error {
                body = body.child(div().text_color(rgb(PEACH)).child(err.clone()));
                body = body.child("修正下方配置文件后，点击“重新检测本机”。");
            } else if let Some(hint) = self.agents.setup_hint(&self.selected) {
                body = body.child(hint);
            } else {
                body = body.child("切换智能体会将文字草稿移到新对话，附件需重新选择。");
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
                    .child(div().flex_1().text_color(rgb(DIM)).child(format!(
                        "可选 {selectable} · 已检测 {detected} · 全部 {}",
                        self.agents.all.len()
                    )))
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
            for (ix, p) in self.agents.all.iter().enumerate() {
                if installed_only && p.program.is_none() {
                    continue;
                }
                let active = self.profile().is_some_and(|a| a.id == p.id);
                let path = p
                    .program
                    .as_ref()
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|| "未找到可执行程序".into());
                let probe = self.agents.probe.as_ref().filter(|(i, _)| *i == ix);
                let busy = self.agents.probing.is_some();
                body = body.child(
                    v_flex()
                        .flex_shrink_0()
                        .rounded_lg()
                        .p_3()
                        .gap_2()
                        .bg(rgb(CARD))
                        .child(
                            h_flex()
                                .gap_2()
                                .child(
                                    v_flex()
                                        .flex_1()
                                        .min_w_0()
                                        .gap_1()
                                        .child(format!(
                                            "{}   ·   {}   ·   MCP {}",
                                            p.label,
                                            p.protocol,
                                            p.server_count()
                                        ))
                                        .child(
                                            div()
                                                .text_size(px(12.))
                                                .text_color(rgb(DIM))
                                                .truncate()
                                                .child(path),
                                        ),
                                )
                                .when(p.selectable(), |el| {
                                    el.child(
                                        Button::new(("probe", ix))
                                            .outline()
                                            .small()
                                            .disabled(busy)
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
                                .child(
                                    Button::new(("agent", ix))
                                        .small()
                                        .disabled(!p.selectable() || busy)
                                        .label(if !p.enabled {
                                            "暂不支持投递"
                                        } else if p.program.is_none() {
                                            if active {
                                                "当前 · 未检测到"
                                            } else {
                                                "未检测到"
                                            }
                                        } else if active {
                                            "当前智能体"
                                        } else {
                                            "使用"
                                        })
                                        .on_click(cx.listener(move |s, _, w, cx| {
                                            if !active {
                                                let id = s.agents.all[ix].topic();
                                                let draft = s.input.read(cx).value().to_string();
                                                // Changing agent transfers this draft to a fresh topic.
                                                s.save_text(String::new(), cx);
                                                s.show_topic(id, w, cx);
                                                s.input
                                                    .update(cx, |i, cx| i.set_value(draft, w, cx));
                                            }
                                            s.agents.panel = None;
                                            cx.notify();
                                        })),
                                ),
                        )
                        .when_some(probe, |el, (_, text)| {
                            el.child(div().text_color(rgb(DIM)).child(text.clone()))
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
                        "智能体"
                    })
                    .child(div().flex_1())
                    .when(!settings, |el| {
                        el.child(
                            Button::new("reload-agents")
                                .outline()
                                .disabled(self.agents.probing.is_some())
                                .label("重新检测本机")
                                .on_click(cx.listener(|s, _, _, cx| {
                                    if s.agents.refresh(&s.selected, Agents::load()) {
                                        s.selection = None;
                                        s.write = false;
                                    }
                                    cx.notify()
                                })),
                        )
                    }),
            )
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
                                .text_color(rgb(DIM))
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
