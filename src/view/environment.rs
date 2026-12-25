use super::*;
use crate::project_env::{self as env, Grant, Grants};
use turnforge::native::mcp::McpServer;

// A settings page can outlive the selected session. Retain no secret values,
// command arguments, endpoints or authorization headers in the view state.
pub(crate) struct Preview {
    files: std::collections::BTreeSet<&'static str>,
    digest: String,
    names: Vec<String>,
    services: Vec<Service>,
}
struct Service {
    name: String,
    label: String,
    local: bool,
}
#[derive(Default)]
pub(crate) enum Page {
    #[default]
    General,
    Project {
        root: PathBuf,
        content: Result<Preview, String>,
        status: Status,
    },
}
#[derive(Default)]
pub(crate) enum Status {
    #[default]
    Idle,
    Testing(Uuid),
    Message(String),
}
impl Desk {
    pub(super) fn inspect_project(&mut self, cx: &mut Context<Self>) {
        let Some(ws) = &self.workspace else { return };
        self.environment_page = Page::Project {
            root: ws.root.clone(),
            content: env::Snapshot::read(&ws.root)
                .map(|snapshot| {
                    let mut servers = self
                        .profile()
                        .map(|p| p.servers.clone())
                        .unwrap_or_default();
                    snapshot.merge(
                        self.profile().map_or("codex", |p| p.id.as_str()),
                        &mut servers,
                    );
                    let services = servers
                        .iter()
                        .map(|server| {
                            let label = match server {
                                McpServer::Stdio(s) => s.command.display().to_string(),
                                McpServer::Http(_) => "HTTP".into(),
                                McpServer::Sse(_) => "SSE".into(),
                                _ => "未知协议".into(),
                            };
                            Service {
                                name: env::name(server).to_owned(),
                                label,
                                local: matches!(server, McpServer::Stdio(_)),
                            }
                        })
                        .collect();
                    Preview {
                        files: snapshot.files,
                        digest: snapshot.digest,
                        names: snapshot.env.into_keys().collect(),
                        services,
                    }
                })
                .map_err(|e| e.to_string()),
            status: Status::Idle,
        };
        cx.notify();
    }
    fn project_status(&mut self, message: String, cx: &mut Context<Self>) {
        if let Page::Project { status, .. } = &mut self.environment_page {
            *status = Status::Message(message);
            cx.notify();
        }
    }
    fn authorize_project(&mut self, next: Option<Grant>, cx: &mut Context<Self>) {
        let Page::Project { root, .. } = &self.environment_page else {
            return;
        };
        if !self.workspace.as_ref().is_some_and(|ws| ws.root == *root) {
            return;
        }
        let result = cx.update_global::<Grants, _>(|book, _| book.set(&self.db, root, next));
        match result {
            Ok(()) => {
                self.agents.auto = false;
                self.inspect_project(cx);
            }
            Err(e) => self.project_status(e.to_string(), cx),
        }
    }
    fn edit_project_file(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(ws) = &self.workspace else { return };
        let path = Path::new(env::FILES[index].0);
        let opened = if self.write {
            env::create(&ws.root, index)
        } else {
            crate::files::resolve(&ws.root, path).map(|_| ())
        };
        if let Err(e) = opened {
            self.project_status(e.to_string(), cx);
            return;
        }
        self.open_project(Some(env::FILES[index].0.into()), cx);
        self.inspect_project(cx);
    }

    fn check_server(&mut self, name: String, cx: &mut Context<Self>) {
        let Some(ws) = &self.workspace else { return };
        let Some(profile) = self.profile().cloned() else {
            return;
        };
        let root = ws.root.clone();
        let grant = env::for_session(cx, &root, &self.selected);
        let Page::Project { status, .. } = &mut self.environment_page else {
            return;
        };
        let id = Uuid::new_v4();
        *status = Status::Testing(id);
        cx.notify();
        let task = cx.background_spawn(async move {
            let config = env::active(&root, grant.as_ref())?;
            let mut servers = profile.servers;
            config.merge(&profile.id, &mut servers);
            let Some(McpServer::Stdio(server)) = servers.iter().find(|s| env::name(s) == name)
            else {
                anyhow::bail!("服务不可用")
            };
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?
                .block_on(turnforge::native::mcp::probe_stdio(
                    server,
                    &root,
                    &config.env,
                ))?;
            Ok::<_, anyhow::Error>(name)
        });
        cx.spawn(async move |desk, cx| {
            let message=match task.await {
                Ok(n)=>format!("{n} · MCP 握手成功"),
                Err(_)=>"握手失败，请检查程序路径、参数和环境变量".into(),
            };
            let _=desk.update(cx,|s,cx|{
                if matches!(s.environment_page,Page::Project{status:Status::Testing(token),..} if token==id){
                    s.project_status(message,cx);
                }
            });
        }).detach();
    }

    fn toggle_service(&mut self, name: &str, session: bool, cx: &mut Context<Self>) {
        let Some(ws) = &self.workspace else { return };
        let Some(mut grant) = env::grant(cx, &ws.root) else {
            return;
        };
        grant.toggle(session.then_some(self.selected.as_str()), name);
        self.authorize_project(Some(grant), cx);
    }

    pub(super) fn environment_view(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let Page::Project {
            root,
            content,
            status,
        } = &self.environment_page
        else {
            return None;
        };
        let ws = self.workspace.as_ref().filter(|ws| ws.root == *root)?;
        let grant = env::grant(cx, root);
        let current = grant
            .as_ref()
            .filter(|g| content.as_ref().is_ok_and(|c| c.digest == g.digest));
        let trusted = current.is_some();
        let busy = matches!(status, Status::Testing(_));
        let mut panel = v_flex()
            .id("environment-scroll")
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
                    .gap_2()
                    .child(
                        Button::new("project-back")
                            .ghost()
                            .icon(I::ArrowLeft)
                            .label("设置")
                            .on_click(cx.listener(|s, _, _, cx| {
                                s.environment_page = Page::General;
                                cx.notify()
                            })),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(format!("项目环境 · {}", ws.name())),
                    )
                    .child(
                        Button::new("project-refresh")
                            .small()
                            .outline()
                            .label("刷新")
                            .disabled(busy)
                            .on_click(cx.listener(|s, _, _, cx| s.inspect_project(cx))),
                    )
                    .when(grant.is_some(), |row| {
                        row.child(
                            Button::new("project-revoke")
                                .small()
                                .outline()
                                .label("停用")
                                .disabled(busy)
                                .on_click(cx.listener(|s, _, _, cx| s.authorize_project(None, cx))),
                        )
                    }),
            )
            .child(
                div()
                    .text_size(px(13.))
                    .text_color(rgb(palette().muted))
                    .child(dunce::simplified(root).display().to_string()),
            )
            .child(
                h_flex()
                    .gap_2()
                    .flex_wrap()
                    .children(env::FILES.iter().enumerate().map(|(i, (file, _))| {
                        let exists = content.as_ref().is_ok_and(|c| c.files.contains(file));
                        Button::new(("project-file", i))
                            .small()
                            .outline()
                            .label(*file)
                            .disabled(!self.write && !exists && content.is_ok())
                            .tooltip(if !self.write && !exists {
                                "允许本地编辑器写入后可创建"
                            } else if exists {
                                "打开配置文件"
                            } else {
                                "创建或打开配置文件"
                            })
                            .on_click(cx.listener(move |s, _, _, cx| s.edit_project_file(i, cx)))
                    })),
            )
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        div()
                            .text_size(px(13.))
                            .text_color(rgb(palette().muted))
                            .child(if self.write {
                                "保存文件后刷新并核对。仅影响新启动的进程。"
                            } else {
                                "编辑或创建文件需先允许本地编辑器写入。"
                            }),
                    )
                    .when(!self.write, |row| {
                        row.child(
                            Button::new("env-enable-local-write")
                                .small()
                                .outline()
                                .label("允许本地写入")
                                .disabled(self.composer_blocked() || self.job.is_some())
                                .on_click(cx.listener(|s, _, _, cx| {
                                    if !s.composer_blocked() && s.job.is_none() {
                                        s.write = true;
                                        s.confirm_commit = None;
                                        cx.notify();
                                    }
                                })),
                        )
                    }),
            );
        match status {
            Status::Testing(_) => panel = panel.child("正在检查 MCP 连接…"),
            Status::Message(text) => {
                panel = panel.child(div().text_color(rgb(palette().accent)).child(text.clone()))
            }
            Status::Idle => {}
        }
        let snapshot = match content {
            Err(msg) => {
                return Some(
                    panel
                        .child(div().text_color(rgb(palette().danger)).child(msg.clone()))
                        .into_any_element(),
                );
            }
            Ok(v) => v,
        };
        if !trusted
            && (!snapshot.files.is_empty()
                || grant.is_some()
                || self.profile().is_some_and(|p| p.server_count() > 0))
        {
            let mut next = grant
                .clone()
                .unwrap_or_else(|| Grant::approved(snapshot.digest.clone()));
            next.digest.clone_from(&snapshot.digest);
            let hint = if grant.is_some() {
                "配置已改变，启动已暂停。请核对全部文件后重新授权，或停用。"
            } else {
                "请核对全部文件。启用后智能体和新终端将获得变量，MCP 可执行本机程序。"
            };
            let trust = Button::new("project-trust")
                .small()
                .label("信任并启用")
                .disabled(busy)
                .on_click(
                    cx.listener(move |s, _, _, cx| s.authorize_project(Some(next.clone()), cx)),
                );
            panel = panel.child(
                h_flex()
                    .gap_3()
                    .p_3()
                    .rounded_md()
                    .bg(rgb(palette().surface))
                    .child(div().flex_1().min_w_0().text_size(px(13.)).child(hint))
                    .child(trust),
            );
        }
        if trusted {
            panel = panel.child(
                div()
                    .text_color(rgb(palette().success))
                    .child("已启用 · 仅限当前项目"),
            )
        }
        panel = panel.child(
            div()
                .pt_2()
                .font_weight(FontWeight::SEMIBOLD)
                .child(format!("环境变量 · {}", snapshot.names.len())),
        );
        if snapshot.names.is_empty() {
            panel = panel.child(
                div()
                    .text_color(rgb(palette().muted))
                    .child("未定义项目变量"),
            )
        }
        for key in &snapshot.names {
            panel = panel.child(
                h_flex()
                    .gap_3()
                    .child(div().flex_1().min_w_0().truncate().child(key.clone()))
                    .child(div().text_color(rgb(palette().muted)).child("••••••")),
            );
        }
        let servers = &snapshot.services;
        panel = panel.child(
            div()
                .pt_3()
                .border_t_1()
                .border_color(rgb(palette().border))
                .font_weight(FontWeight::SEMIBOLD)
                .child(format!("MCP · {} · {}", self.agent_name(), servers.len())),
        );
        if servers.is_empty() {
            panel = panel.child(
                div()
                    .text_color(rgb(palette().muted))
                    .child("当前智能体未配置服务"),
            )
        }
        for (index, server) in servers.iter().enumerate() {
            let n = server.name.clone();
            let test = n.clone();
            let muted = current.is_some_and(|g| g.muted.contains(&n));
            let local = current.is_some_and(|g| g.muted_for(&self.selected, &n));
            let scoped = n.clone();
            let label = server.label.clone();
            panel =
                panel.child(
                    h_flex()
                        .gap_2()
                        .child(div().w(px(140.)).truncate().child(n.clone()))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(px(13.))
                                .text_color(rgb(palette().muted))
                                .child(label),
                        )
                        .when(server.local, |row| {
                            row.child(
                                Button::new(("probe-mcp", index))
                                    .small()
                                    .ghost()
                                    .label("检测")
                                    .tooltip("启动本机程序并检查 MCP 握手")
                                    .disabled(
                                        busy || muted
                                            || local
                                            || (!trusted && !snapshot.files.is_empty())
                                            || self.profile().is_none(),
                                    )
                                    .on_click(cx.listener(move |s, _, _, cx| {
                                        s.check_server(test.clone(), cx)
                                    })),
                            )
                        })
                        .when(trusted, |row| {
                            let session =
                                Button::new(SharedString::from(format!("session-mcp-{index}")))
                                    .small()
                                    .ghost()
                                    .label(if local {
                                        "会话恢复"
                                    } else {
                                        "会话停用"
                                    })
                                    .disabled(muted || busy)
                                    .tooltip("仅影响当前会话")
                                    .on_click(cx.listener(move |s, _, _, cx| {
                                        s.toggle_service(&scoped, true, cx)
                                    }));
                            let project =
                                Button::new(SharedString::from(format!("toggle-mcp-{index}")))
                                    .small()
                                    .outline()
                                    .label(if muted {
                                        "项目启用"
                                    } else {
                                        "项目停用"
                                    })
                                    .disabled(busy)
                                    .tooltip("影响整个项目")
                                    .on_click(cx.listener(move |s, _, _, cx| {
                                        s.toggle_service(&n, false, cx)
                                    }));
                            row.child(session).child(project)
                        }),
                );
        }
        Some(panel.into_any_element())
    }
}

#[cfg(all(test, feature = "ui-tests"))]
mod tests {
    use super::{Desk, Grants, env};
    #[gpui_kit::test]
    fn project_environment_settings_roundtrip(cx: &mut gpui_kit::TestAppContext) {
        use crate::{Library, Preferences, view::Tasks};
        use gpui_kit::{AppContext, base::Root, px, size, test::TestWindowExt};
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let db = root.join("sessions.sqlite");
        std::fs::write(root.join(".env"), "PROJECT_SCOPE=first").unwrap();
        env::create(&root, 3).unwrap();
        let config = serde_json::json!({"mcp":{"*":[{"name":"test","command":root.join("not-launched"),"env":[],"args":[]}]}});
        std::fs::write(root.join(".forge/mcp.json"), config.to_string()).unwrap();
        cx.update(|cx| {
            gpui_kit::init(cx);
            cx.set_global(Library::load(&db));
            cx.set_global(Preferences::load(&db));
            cx.set_global(Tasks::default());
        });
        let mut desk = None;
        let handle = cx.open_window(size(px(870.), px(630.)), |w, cx| {
            let view = cx.new(|cx| Desk::new(db.clone(), Some(root.clone()), w, cx));
            desk = Some(view.clone());
            Root::new(view, w, cx)
        });
        cx.run_until_parked();
        cx.update_window(handle.into(), |_, w, cx| {
            w.render_frame(cx);
            w.click("preferences", cx);
            w.render_frame(cx);
            w.click("project-environment", cx);
            w.render_frame(cx);
            assert!(env::grant(cx, &root).is_none());
            w.click("project-trust", cx);
            w.render_frame(cx);
            let selected = desk.as_ref().unwrap().read(cx).selected.clone();
            w.click("session-mcp-0", cx);
            w.render_frame(cx);
            let saved = Grants::load(&db);
            let project = saved.get(&root).unwrap();
            assert!(project.muted_for(&selected, "test"));
            assert!(!project.muted_for("another", "test"));
            assert!(!project.muted.contains("test"));
            w.click("session-mcp-0", cx);
            w.render_frame(cx);
            w.click("toggle-mcp-0", cx);
            w.render_frame(cx);
            assert!(
                env::for_session(cx, &root, "another")
                    .unwrap()
                    .muted
                    .contains("test")
            );
            std::fs::write(root.join(".env"), "PROJECT_SCOPE=changed").unwrap();
            assert!(env::active(&root, env::grant(cx, &root).as_ref()).is_err());
            w.click("project-refresh", cx);
            w.render_frame(cx);
            w.click("project-trust", cx);
            w.render_frame(cx);
            assert_eq!(
                env::active(&root, env::grant(cx, &root).as_ref())
                    .unwrap()
                    .env["PROJECT_SCOPE"],
                "changed"
            );
            w.click("project-revoke", cx);
            w.render_frame(cx);
            assert!(Grants::load(&db).get(&root).is_none());
            w.click("project-back", cx);
            w.render_frame(cx);
            w.press("escape", cx);
        })
        .unwrap();
    }
}
