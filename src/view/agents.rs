use super::*;
mod settings;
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
pub(crate) enum DraftOptions {
    #[default]
    Idle,
    Loading(Uuid),
    Ready,
    Failed(String),
}
impl DraftOptions {
    pub(crate) fn loading(&self) -> bool {
        matches!(self, Self::Loading(_))
    }

    #[cfg(test)]
    pub(crate) fn error(&self) -> Option<&str> {
        match self {
            Self::Failed(msg) => Some(msg),
            _ => None,
        }
    }

    fn finish(
        &mut self,
        id: Uuid,
        controls: &mut Controls,
        choices: &mut Vec<Choice>,
        result: Result<(Controls, Vec<Choice>), String>,
    ) {
        if !matches!(self, Self::Loading(active) if *active == id) {
            return;
        }
        match result {
            Ok((snapshot, confirmed)) => {
                *choices = confirmed;
                *controls = snapshot;
                *self = Self::Ready;
            }
            Err(message) => *self = Self::Failed(message),
        }
    }
}

#[derive(Default)]
pub(crate) struct SessionAgentState {
    pub draft_options: DraftOptions,
    pub controls: Controls,
    pub choices: Vec<Choice>,
    pub auto: bool,
    pub auto_grant: Option<crate::project_env::Grant>,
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
    pub draft_options: DraftOptions,
    pub controls: Controls,
    pub choices: Vec<Choice>,
    pub auto: bool,
    pub auto_grant: Option<crate::project_env::Grant>,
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
        self.draft_options = DraftOptions::Idle;
        self.controls = Controls::default();
        self.choices.clear();
        self.auto = false;
        self.auto_grant = None;
        self.ask = false;
        self.plan = false;
        self.approval = None;
        self.stop_note = None;
    }
    pub(crate) fn take_session(&mut self, agent_write: bool, write: bool) -> SessionAgentState {
        self.probe = None;
        self.panel = None;
        SessionAgentState {
            draft_options: std::mem::take(&mut self.draft_options),
            controls: std::mem::take(&mut self.controls),
            choices: std::mem::take(&mut self.choices),
            auto: std::mem::take(&mut self.auto),
            auto_grant: self.auto_grant.take(),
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
        self.draft_options = state.draft_options;
        self.controls = state.controls;
        self.choices = state.choices;
        self.auto = state.auto;
        self.auto_grant = state.auto_grant;
        self.ask = state.ask;
        self.plan = state.plan;
        self.approval = state.approval;
        self.stop_note = state.stop_note;
        (state.agent_write, state.write)
    }
}

impl Desk {
    pub(super) fn can_prepare_acp(&self) -> bool {
        !self.native()
            && self.job.is_none()
            && !self.has_queued()
            && !self.data.pending
            && self.data.background.is_none()
    }

    pub(crate) fn restore_session_controls(&mut self, cx: &mut Context<Self>) {
        if self.data.total_turns > 0
            && self
                .profile()
                .is_some_and(|p| p.builtin.is_some() && p.selectable())
            && self.agents.controls.groups.is_empty()
            && matches!(self.agents.draft_options, DraftOptions::Idle)
        {
            self.prepare_acp(cx);
        }
    }

    pub(crate) fn prepare_acp(&mut self, cx: &mut Context<Self>) {
        self.prepare_choices(self.agents.choices.clone(), None, cx);
    }

    fn prepare_choices(
        &mut self,
        choices: Vec<Choice>,
        explicit: Option<Choice>,
        cx: &mut Context<Self>,
    ) {
        if !self.can_prepare_acp() || self.agents.draft_options.loading() {
            return;
        }
        let (Some(ws), Some(profile), Some(pool)) = (
            &self.workspace,
            self.profile(),
            cx.try_global::<AgentPool>(),
        ) else {
            return;
        };
        let Some(program) = profile.program.clone() else {
            return;
        };
        let pool = pool.0.clone();
        let key = (ws.root.clone(), self.selected.clone());
        let id = Uuid::new_v4();
        let mut request = Request::for_profile(
            profile,
            program,
            self.db.clone(),
            ws,
            &self.selected,
            id.to_string(),
            String::new(),
        );
        let grant = crate::project_env::for_session(cx, &ws.root, &self.selected);
        let Some(launch) = request.acp.as_mut() else {
            return;
        };
        launch.auto = self.auto_once(cx);
        let bound = self.data.total_turns > 0;
        let saved = if choices.is_empty() {
            let session_choices = self
                .saved_settings(cx)
                .map(|v| v.choices.clone())
                .unwrap_or_default();
            if !session_choices.is_empty() {
                session_choices
            } else if !bound {
                self.agent_default_settings(cx)
                    .map(|v| v.choices.clone())
                    .unwrap_or_default()
            } else {
                Vec::new()
            }
        } else {
            Vec::new()
        };
        if !bound {
            launch.selection = choices.clone();
        }
        self.agents.draft_options = DraftOptions::Loading(id);
        let initial_empty = choices.is_empty();
        let saved_for_sync = saved.clone();
        let work = cx.background_spawn(async move {
            request
                .apply_project(grant.as_ref())
                .map_err(|e| e.to_string())?;
            // Reading ACP models/modes never sends a prompt or touches workspace files.
            // Lock only this session so another active session in the same workspace
            // never blocks model discovery.
            let _lock = worker::try_lock_session(&request.db, &request.cwd, request.key.parts()[3])
                .map_err(|_| "当前会话正在使用，请稍后重试".to_string())?;
            if bound {
                request
                    .restore_acp_controls(&pool)
                    .await
                    .map_err(|e| e.to_string())
            } else {
                let mut controls = request
                    .prepare_acp(&pool)
                    .await
                    .map_err(|e| e.to_string())?;
                // Apply saved session/agent defaults onto the already-warm unbound session
                // without ever failing the initial load if a remembered option became stale.
                if initial_empty && !saved_for_sync.is_empty() {
                    let pass1 = crate::session_settings::validated(&controls, &saved_for_sync);
                    if crate::session_settings::needs_sync(&controls, &pass1) {
                        if let Some(launch) = request.acp.as_mut() {
                            launch.selection = pass1;
                        }
                        if let Ok(updated) = request.prepare_acp(&pool).await {
                            controls = updated;
                            let pass2 =
                                crate::session_settings::validated(&controls, &saved_for_sync);
                            if crate::session_settings::needs_sync(&controls, &pass2) {
                                if let Some(launch) = request.acp.as_mut() {
                                    launch.selection = pass2;
                                }
                                if let Ok(updated2) = request.prepare_acp(&pool).await {
                                    controls = updated2;
                                }
                            }
                        }
                    }
                }
                Ok(controls)
            }
        });
        cx.spawn(async move |this, cx| {
            let result = work.await.map(|controls| {
                let selected = if choices.is_empty() {
                    crate::session_settings::validated(&controls, &saved)
                } else {
                    choices
                };
                (controls, selected)
            });
            let _ = this.update(cx, |s, cx| {
                if s.is_current_session(&key) {
                    let applied = matches!(s.agents.draft_options, DraftOptions::Loading(active) if active == id)
                        && result.is_ok();
                    s.agents.draft_options.finish(
                        id,
                        &mut s.agents.controls,
                        &mut s.agents.choices,
                        result,
                    );
                    if applied {
                        if let Some(choice) = explicit {
                            s.record_acp_choice(choice, cx);
                        } else if !bound && !s.agents.choices.is_empty() {
                            s.persist_acp_session_choices(cx);
                        }
                    }
                    cx.notify();
                } else if let Some(parked) = s.sessions.get_mut(&key) {
                    parked.agent.draft_options.finish(
                        id,
                        &mut parked.agent.controls,
                        &mut parked.agent.choices,
                        result,
                    );
                }
            });
        })
        .detach();
        cx.notify();
    }

    pub(crate) fn choose_acp(&mut self, value: Choice, cx: &mut Context<Self>) {
        if self.agents.draft_options.loading() || self.job.is_some() {
            return;
        }
        let mut choices = self.agents.choices.clone();
        crate::session_settings::merge_choice(&mut choices, value.clone(), &self.agents.controls);
        if self.data.total_turns == 0
            && matches!(
                self.agents.draft_options,
                DraftOptions::Ready | DraftOptions::Failed(_)
            )
        {
            self.prepare_choices(choices, Some(value), cx);
            return;
        }
        self.agents.choices = choices;
        self.record_acp_choice(value, cx);
        cx.notify();
    }

    fn persist_acp_session_choices(&mut self, cx: &mut Context<Self>) {
        let choices =
            crate::session_settings::validated(&self.agents.controls, &self.agents.choices);
        self.edit_settings(cx, |saved| saved.choices = choices);
    }

    fn record_acp_choice(&mut self, choice: Choice, cx: &mut Context<Self>) {
        let choices =
            crate::session_settings::validated(&self.agents.controls, &self.agents.choices);
        let controls = &self.agents.controls;
        let valid_choice =
            crate::session_settings::validated(controls, std::slice::from_ref(&choice))
                .into_iter()
                .next();
        let controls_roles: Vec<_> = controls
            .groups
            .iter()
            .map(|g| {
                (
                    g.role,
                    g.values
                        .iter()
                        .map(|(_, v, _)| v.clone())
                        .collect::<Vec<_>>(),
                )
            })
            .collect();
        self.edit_settings_with_defaults(
            cx,
            |saved| saved.choices = choices,
            valid_choice.map(|picked| {
                move |defaults: &mut crate::session_settings::Saved| {
                    let role_of = |c: &Choice| {
                        controls_roles
                            .iter()
                            .find(|(_, vals)| vals.iter().any(|v| v == c))
                            .map(|(role, _)| *role)
                    };
                    let is_model = role_of(&picked) == Some(crate::interaction::Role::Model);
                    defaults.choices.retain(|existing| {
                        existing.key() != picked.key()
                            && !(is_model
                                && role_of(existing) == Some(crate::interaction::Role::Thinking))
                    });
                    if is_model {
                        defaults.choices.insert(0, picked);
                    } else {
                        defaults.choices.push(picked);
                    }
                }
            }),
        );
    }

    pub(super) fn clear_acp_choices(&mut self, cx: &mut Context<Self>) {
        self.edit_settings_with_defaults(
            cx,
            |saved| saved.choices.clear(),
            Some(|defaults: &mut crate::session_settings::Saved| defaults.choices.clear()),
        );
    }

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
            .on_click(cx.listener(|s, _, w, cx| s.toggle_agents(w, cx)))
    }

    pub(super) fn toggle_agents(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.agents.panel == Some(Panel::Agents) {
            self.dismiss_escape_layer(state::EscapeLayer::AgentsPanel, w, cx);
            return;
        }
        self.workspace_panel = false;
        self.close_review(cx);
        self.agents.panel = Some(Panel::Agents);
        self.navigation_focus.focus(w, cx);
        cx.notify();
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
        let grant = root
            .as_deref()
            .and_then(|r| crate::project_env::grant(cx, r));
        let task = cx.background_spawn(async move {
            let cwd = cwd.map(Ok).unwrap_or_else(std::env::current_dir)?;
            profile.probe(&cwd, &crate::project_env::active(&cwd, grant.as_ref())?.env)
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
            body = body.child(self.settings_content(cx));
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
            .when(!settings, |el| el.max_w(px(860.)))
            .flex_1()
            .min_h_0()
            .child(
                h_flex()
                    .gap_3()
                    .child(
                        Button::new("back")
                            .track_focus(&self.navigation_focus)
                            .ghost()
                            .icon(I::ArrowLeft)
                            .accessibility_label("返回对话")
                            .tooltip("返回对话 (Esc)")
                            .when(!settings, |b| b.label("返回对话"))
                            .on_click(cx.listener(|s, _, w, cx| {
                                s.dismiss_escape_layer(state::EscapeLayer::AgentsPanel, w, cx)
                            })),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .when(settings, |el| {
                                el.text_size(px(17.)).font_weight(FontWeight::SEMIBOLD)
                            })
                            .child(if settings {
                                "会话设置与命令"
                            } else {
                                "智能体管理"
                            }),
                    )
                    .child(div().flex_1())
                    .when(settings, |el| el.child(self.settings_actions(cx)))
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

    #[test]
    fn draft_options_reject_stale_and_unconfirmed_selections() {
        use super::{Controls, DraftOptions, Uuid};
        let id = Uuid::new_v4();
        let mut state = DraftOptions::Loading(id);
        let mut controls = Controls::default();
        let mut choices = vec![Choice::Mode("read".into())];
        state.finish(
            Uuid::new_v4(),
            &mut controls,
            &mut choices,
            Ok((Controls::default(), vec![])),
        );
        assert!(state.loading());
        state.finish(id, &mut controls, &mut choices, Err("refused".into()));
        assert!(matches!(state, DraftOptions::Failed(_)));
        assert_eq!(choices, [Choice::Mode("read".into())]);
    }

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
