//! A new session is staged separately from the live conversation until confirmation.
use super::{
    controls::{Catalog, Change, Item, Models, Picker, picker},
    *,
};
use crate::{
    agent::NativeAccess,
    profiles::Profile,
    session_settings::{ProjectScope, project_scope},
};
use gpui_kit::component::{WindowExt as _, checkbox::Checkbox, select::Select};

fn projects(root: &Path, recent: &[PathBuf]) -> Vec<PathBuf> {
    std::iter::once(root.to_owned())
        .chain(recent.iter().filter(|p| *p != root).cloned())
        .collect()
}

#[cfg(all(test, feature = "ui-tests"))]
mod tests;

struct Draft {
    project: Picker,
    roots: Vec<PathBuf>,
    agent: Picker,
    profiles: Vec<Profile>,
    selection: Option<(PathBuf, String)>,
    models: Option<Entity<Models>>,
    access: NativeAccess,
    access_scope: Option<ProjectScope>,
    plan: bool,
    auto: bool,
    local: bool,
    separate: bool,
    error: Option<String>,
    defaults: std::collections::HashMap<PathBuf, Catalog>,
}

struct Config {
    workspace: Workspace,
    agent: Profile,
    models: Catalog,
    access: NativeAccess,
    access_scope: Option<ProjectScope>,
    plan: bool,
    auto: bool,
    local: bool,
}

impl Draft {
    fn root(&self, cx: &App) -> &Path {
        let i = self
            .project
            .read(cx)
            .selected_value()
            .and_then(|s| s.parse::<usize>().ok())
            .unwrap_or(0);
        &self.roots[i]
    }
    fn profile(&self, cx: &App) -> Option<&Profile> {
        let key = self.agent.read(cx).selected_value()?;
        self.profiles
            .iter()
            .find(|p| p.id == *key && p.selectable())
    }
    fn reset(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let next = self
            .profile(cx)
            .map(|p| (self.root(cx).to_owned(), p.id.clone()));
        if self.selection == next {
            return;
        }
        if let (Some((path, _)), Some(models)) = (self.selection.take(), self.models.take()) {
            self.defaults.insert(path, models.read(cx).catalog.clone());
        }
        self.selection = next;
        let profile = self.profile(cx).cloned();
        let saved = profile.as_ref().and_then(|p| {
            cx.try_global::<crate::session_settings::SessionSettings>()?
                .agent_defaults(p)
                .cloned()
        });
        self.access_scope = profile
            .as_ref()
            .filter(|p| p.native())
            .and_then(|p| project_scope(self.root(cx), "", p, cx));
        if profile.as_ref().is_some_and(Profile::native) {
            let policy = profile
                .as_ref()
                .and_then(|p| crate::session_settings::project_policy(self.root(cx), "", p, cx))
                .unwrap_or_default();
            self.access = policy.access();
            self.plan = policy.plan;
            self.auto = false;
        } else {
            self.access = NativeAccess::ReadOnly;
            self.plan = false;
            self.auto = saved.as_ref().and_then(|s| s.remember_auto) == Some(true);
        }
        self.local = false;
        self.error = None;
        self.models = profile
            .filter(Profile::native)
            .and_then(|p| p.program)
            .map(|program| {
                let mut defaults = self
                    .defaults
                    .get(self.root(cx))
                    .cloned()
                    .unwrap_or_default();
                if defaults.selection.is_none()
                    && let Some((selected, models)) = saved.as_ref().and_then(|s| s.native.as_ref())
                    && models.iter().any(|m| {
                        m.model == selected.model
                            && selected
                                .effort
                                .as_ref()
                                .is_none_or(|e| m.efforts.contains(e))
                    })
                {
                    defaults = Catalog::from_saved(selected.clone(), models.clone());
                }
                Models::build(program, self.root(cx).to_owned(), defaults, w, cx)
            });
        cx.notify();
    }
    fn config(&self, cx: &App) -> anyhow::Result<Config> {
        let agent = self
            .profile(cx)
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("请选择可用的智能体"))?;
        let workspace = Workspace::open(self.root(cx))?;
        anyhow::ensure!(
            workspace.root == self.root(cx),
            "工作区路径已改变，请重新打开目录"
        );
        if self.access == NativeAccess::Full {
            anyhow::ensure!(
                agent.native()
                    && self.access_scope.is_some()
                    && self.access_scope == project_scope(&workspace.root, "", &agent, cx),
                "项目授权或配置已变化，请重新打开新建会话窗口"
            );
        }
        Ok(Config {
            access_scope: self.access_scope.clone(),
            workspace,
            agent,
            models: self
                .models
                .as_ref()
                .map(|m| m.read(cx).catalog.clone())
                .unwrap_or_default(),
            access: self.access,
            plan: self.plan,
            auto: self.auto,
            local: self.local,
        })
    }
}

fn field(label: &'static str, control: impl IntoElement) -> impl IntoElement {
    v_flex()
        .gap_1()
        .child(
            div()
                .text_color(rgb(palette().muted))
                .text_size(px(12.))
                .child(label),
        )
        .child(control)
}
impl Render for Draft {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let native = self.profile(cx).is_some_and(Profile::native);
        v_flex()
            .gap_3()
            .w_full()
            .child(field(
                "工作区",
                Select::new(&self.project)
                    .id("draft-project")
                    .accessibility_label("工作区")
                    .search_placeholder("搜索工作区")
                    .w_full(),
            ))
            .child(field(
                "智能体",
                Select::new(&self.agent)
                    .id("draft-agent")
                    .accessibility_label("智能体")
                    .placeholder("没有可用的智能体")
                    .w_full(),
            ))
            .when_some(self.models.clone(), |el, models| {
                el.child(field("模型与推理强度", models))
            })
            .when(self.profile(cx).is_none(), |el| {
                el.child(
                    div()
                        .text_color(rgb(palette().accent))
                        .child("请先在智能体管理中检测程序或配置 ACP。"),
                )
            })
            .when(native, |el| {
                el.child(
                    h_flex()
                        .gap_4()
                        .child(
                            Checkbox::new("agent-write")
                                .checked(self.access.writes())
                                .disabled(self.access==NativeAccess::Full)
                                .label("允许修改工作区")
                                .on_click(cx.listener(|s, v, _, cx| {
                                    s.access=NativeAccess::restricted(*v,s.access.asks());
                                    cx.notify()
                                })),
                        )
                        .child(
                            Checkbox::new("ask-permission")
                                .checked(self.access.asks()).disabled(self.access==NativeAccess::Full)
                                .label("额外权限先询问")
                                .on_click(cx.listener(|s, v, _, cx| {
                                    s.access=NativeAccess::restricted(s.access.writes(),*v);
                                    cx.notify()
                                })),
                        )
                        .child(
                            Checkbox::new("plan-mode")
                                .checked(self.plan)
                                .label("计划模式")
                                .on_click(cx.listener(|s, v, _, cx| {
                                    s.plan = *v;
                                    cx.notify()
                                })),
                        ),
                ).child(Checkbox::new("full-access").checked(self.access==NativeAccess::Full)
                    .label("完全访问 · 记住此项目")
                    .on_click(cx.listener(|s,v,_,cx|{
                        s.access=if *v{NativeAccess::Full}else{NativeAccess::ReadOnly};
                        cx.notify();
                    })))
                .when(self.access==NativeAccess::Full, |el|el.child(div().text_size(px(12.)).text_color(rgb(palette().accent))
                    .child("Codex 可访问项目外文件、联网和执行 Git 命令，无需逐次审批。仅在可信项目中开启。取消勾选并创建会话会撤销项目授权。")))
            })
            .when(!native && self.profile(cx).is_some(), |el| {
                el.child(
                    Checkbox::new("auto")
                        .checked(self.auto)
                        .label("自动允许普通单次授权请求")
                        .on_click(cx.listener(|s, v, _, cx| {
                            s.auto = *v;
                            cx.notify()
                        })),
                )
            })
            .child(
                Checkbox::new("local-write")
                    .checked(self.local)
                    .label("允许本地编辑器和 Git 写入")
                    .on_click(cx.listener(|s, v, _, cx| {
                        s.local = *v;
                        cx.notify()
                    })),
            )
            .when(!native && self.profile(cx).is_some(), |el| {
                el.child(
                    div()
                        .text_size(px(12.))
                        .text_color(rgb(palette().muted))
                        .child("仅处理智能体主动上报的审批请求，不改变外部程序的系统权限。"),
                )
            })
            .when_some(self.error.clone(), |el, e| {
                el.child(div().text_color(rgb(palette().accent)).child(e))
            })
    }
}

impl Desk {
    pub(super) fn start_session(&mut self, separate: bool, w: &mut Window, cx: &mut Context<Self>) {
        if let Some(ws) = &self.workspace {
            self.new_session(ws.root.clone(), None, separate, w, cx);
        } else {
            self.choose_for_session(None, separate, w, cx);
        }
    }

    pub(crate) fn new_session(
        &mut self,
        root: PathBuf,
        preferred: Option<String>,
        separate: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if w.has_active_dialog(cx)
            || self.picking
            || (!separate && (self.queue.editing || self.queue.steering || self.loading_changes))
        {
            return;
        }
        let roots = projects(&root, &cx.global::<Preferences>().recent);
        let profiles = self.agents.all.clone();
        // Only reuse model metadata from this window and the same project.
        // Every new session starts with fresh write and approval preferences.
        let mut defaults = std::collections::HashMap::new();
        for path in &roots {
            if let Some(topic) = self.last_topics.get(path)
                && let Some(catalog) = self.session_models.get(&(path.clone(), topic.clone()))
            {
                defaults.insert(path.clone(), catalog.clone());
            }
        }
        if let (Some(ws), Some(m)) = (&self.workspace, &self.models) {
            defaults.insert(ws.root.clone(), m.read(cx).catalog.clone());
        }
        let preferred = preferred
            .or_else(|| {
                self.workspace
                    .as_ref()
                    .filter(|ws| ws.root == root)
                    .and_then(|_| self.profile())
                    .map(|p| p.id.clone())
            })
            .or_else(|| {
                self.last_topics
                    .get(&root)
                    .and_then(|id| Profile::for_topic(&profiles, id))
                    .map(|p| p.id.clone())
            })
            .or_else(|| self.profile().map(|p| p.id.clone()));
        let id = profiles
            .iter()
            .find(|p| p.selectable() && Some(&p.id) == preferred.as_ref())
            .or_else(|| profiles.iter().find(|p| p.selectable()))
            .map(|p| p.id.clone())
            .unwrap_or_default();
        let draft = cx.new(|cx| {
            let project = picker(
                roots
                    .iter()
                    .enumerate()
                    .map(|(i, p)| {
                        Item::new(&i.to_string(), dunce::simplified(p).display().to_string())
                    })
                    .collect(),
                "0",
                true,
                w,
                cx,
            );
            let agent = picker(
                profiles
                    .iter()
                    .map(|p| {
                        let reason = if !p.enabled {
                            " · 暂不支持"
                        } else if p.program.is_none() {
                            " · 未安装"
                        } else {
                            ""
                        };
                        Item {
                            key: p.id.clone(),
                            label: format!("{}  ·  {}{reason}", p.label, p.protocol),
                            disabled: !p.selectable(),
                        }
                    })
                    .collect(),
                &id,
                false,
                w,
                cx,
            );
            for state in [&project, &agent] {
                cx.subscribe_in(state, w, |s: &mut Draft, _, event: &Change, w, cx| {
                    if matches!(event, Change::Confirm(_)) {
                        s.reset(w, cx);
                    }
                })
                .detach();
            }
            let mut draft = Draft {
                project,
                roots,
                agent,
                profiles,
                selection: None,
                defaults,
                models: None,
                access_scope: None,
                access: NativeAccess::ReadOnly,
                plan: false,
                local: false,
                auto: false,
                separate,
                error: None,
            };
            draft.reset(w, cx);
            draft
        });
        let desk = cx.weak_entity();
        w.open_dialog(cx, move |dialog, _, _| {
            let owner = desk.clone();
            let form = draft.clone();

            dialog
                .title(if separate {
                    "在新窗口创建会话"
                } else {
                    "新建会话"
                })
                .w(px(496.))
                .overlay_closable(false)
                .child(draft.clone())
                .footer(
                    h_flex()
                        .justify_end()
                        .gap_2()
                        .child(
                            Button::new("cancel-create")
                                .ghost()
                                .label("取消")
                                .on_click(|_, w, cx| w.close_dialog(cx)),
                        )
                        .child(
                            Button::new("confirm-create")
                                .primary()
                                .label("创建会话")
                                .on_click(move |_, w, cx| {
                                    if Self::confirm(&owner, &form, w, cx) {
                                        w.close_dialog(cx);
                                    }
                                }),
                        ),
                )
                .on_ok({
                    let owner = desk.clone();
                    let form = draft.clone();
                    move |_, w, cx| Self::confirm(&owner, &form, w, cx)
                })
        });
    }
    fn confirm(
        owner: &WeakEntity<Desk>,
        draft: &Entity<Draft>,
        w: &mut Window,
        cx: &mut App,
    ) -> bool {
        let result = draft.read(cx).config(cx);
        let config = match result {
            Ok(c) => c,
            Err(e) => {
                draft.update(cx, |s, cx| {
                    s.error = Some(e.to_string());
                    cx.notify()
                });
                return false;
            }
        };
        let separate = draft.read(cx).separate;
        owner
            .update(cx, |s, cx| {
                if separate {
                    let db = s.db.clone();
                    gpui_kit::open_window(window_options("ForgeDesk", cx), cx, move |w, cx| {
                        cx.new(|cx| {
                            let mut desk = Desk::new(db, None, w, cx);
                            desk.install_session(config, w, cx);
                            desk
                        })
                    })
                    .detach_and_log_err(cx);
                } else {
                    if s.queue.editing || s.queue.steering || s.loading_changes {
                        return false;
                    }
                    s.install_session(config, w, cx);
                }
                true
            })
            .unwrap_or(false)
    }
    fn install_session(&mut self, c: Config, w: &mut Window, cx: &mut Context<Self>) {
        let topic = c.agent.topic();
        cx.update_global::<Library, _>(|library, _| {
            library.edit(&c.workspace.root, &topic, |n| n.created = true);
            library.save(&self.db);
        });
        self.enter_workspace(c.workspace, Some(topic), w, cx);
        self.agents.access = NativeAccess::ReadOnly;
        self.agents.plan = c.agent.native() && c.plan;
        self.write = c.local;
        if c.agent.native() {
            let scope = self
                .workspace
                .as_ref()
                .zip(self.profile())
                .and_then(|(ws, p)| project_scope(&ws.root, &self.selected, p, cx));
            if c.access == NativeAccess::Full && (scope.is_none() || scope != c.access_scope) {
                self.notice = Some("项目授权或配置已变化，本会话保持只读。".into());
                cx.notify();
                return;
            }
            self.set_native_access(c.access, true, cx);
        } else {
            use crate::session_settings::ApprovalMode;
            self.set_approval_mode(
                if c.auto {
                    ApprovalMode::Remember
                } else {
                    ApprovalMode::Ask
                },
                cx,
            );
            if c.agent.builtin.is_some() {
                self.prepare_acp(cx);
            }
        }
        if c.agent.native()
            && let Some(key) = self.current_session_key()
        {
            let chosen = c.models.selection.is_some();
            self.session_models.insert(key, c.models);
            self.reset_models(w, cx);
            if chosen {
                self.persist_catalog(cx);
            }
            self.prepare_new_codex(cx);
        }
        cx.notify();
    }

    pub(super) fn prepare_new_codex(&self, cx: &mut Context<Self>) {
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
        let mut request = Request::for_profile(
            profile,
            program,
            self.db.clone(),
            ws,
            &self.selected,
            String::new(),
            String::new(),
        );
        self.configure_turn(&mut request, cx);
        let pool = pool.0.clone();
        let grant = crate::project_env::for_session(cx, &ws.root, &self.selected);
        // Read trusted project configuration off the UI thread. A fast send,
        // session switch or prune can win the race before the worker starts.
        let expected_grant = grant.clone();
        let work = cx.background_spawn(async move {
            request.apply_project(grant.as_ref()).ok()?;
            let agent = request.agent().ok()?.with_history_parts();
            let agent = if request.access.asks() {
                agent.with_reviewed_interactions(drop)
            } else {
                agent.with_interactions(drop)
            };
            Some((request, agent))
        });
        cx.spawn(async move |this, cx| {
            let Some((request, agent)) = work.await else {
                return;
            };
            let _ = this.update(cx, |s, cx| {
                let Some(ws) = &s.workspace else { return };
                if s.job.is_some()
                    || s.data.pending
                    || s.data.total_turns != 0
                    || s.data.background.is_some()
                    || s.has_queued()
                    || ws.key(&s.selected) != request.key
                    || !s.native()
                    || s.native_access(cx) != request.access
                    || s.agents.plan != request.plan
                    || s.model_selection(cx) != request.selection
                    || crate::project_env::for_session(cx, &ws.root, &s.selected) != expected_grant
                {
                    return;
                }
                // Best effort only. A failed setup leaves the normal send path intact.
                drop(agent.prepare_codex(&pool, request.key));
            });
        })
        .detach();
    }
}
