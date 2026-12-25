//! Desktop choices and display limits for TurnForge's ACP controls.
use super::Request;
pub use crate::interaction::Choice;
use crate::interaction::{Controls, Group, Role};
use std::{path::Path, time::Duration};
use turnforge::native::{
    AcpControls, Agent, Error, Probe,
    stdio::{self, SessionConfigKind as Kind, SessionConfigSelectOptions as Options},
};
#[derive(Default, Clone, serde::Serialize, serde::Deserialize)]
pub struct Launch {
    pub agent: String,
    pub args: Vec<String>,
    pub builtin: Option<String>,
    pub auto: bool,
    pub selection: Vec<Choice>,
}
impl Launch {
    pub(super) fn agent(&self, request: &Request) -> Result<Agent, Error> {
        let policy = if self.auto {
            stdio::PermissionMode::Auto
        } else {
            stdio::PermissionMode::Manual
        };
        let options = stdio::SessionOptions {
            permissions: stdio::Permissions::new(policy),
            limits: stdio::Limits {
                setup: Duration::from_secs(20),
                turn: Duration::from_secs(3600),
                idle: Some(Duration::from_secs(300)),
                ..Default::default()
            },
            mcp_servers: request.servers.clone(),
            forms: None,
        };
        let agent = match (&self.builtin, &request.account) {
            (Some(id), Some(account)) => {
                Agent::builtin_acp(account, id, request.program.clone(), options)?
            }
            _ => Agent::acp(
                request.scope(),
                &self.agent,
                request.program.clone(),
                self.args.clone(),
                options,
            )?,
        };
        agent.with_acp_settings(self.selection.clone())
    }
}
fn clean(s: &str) -> String {
    s.chars().filter(|c| !c.is_control()).take(96).collect()
}
impl Request {
    /// Match the capture and interaction capabilities of a real foreground job.
    /// There is no prompt or interactive approval during preparation.
    pub(crate) async fn restore_acp_controls(
        &self,
        pool: &super::SessionPool,
    ) -> Result<Controls, Error> {
        self.agent()?
            .with_history_parts()
            .with_interactions(drop)
            .restore_acp_controls(pool, self.key.clone(), &self.db)
            .await
            .map(Controls::read)
    }

    pub(crate) async fn prepare_acp(&self, pool: &super::SessionPool) -> Result<Controls, Error> {
        let agent = self.agent()?.with_history_parts().with_interactions(drop);
        agent
            .prepare_acp(pool, self.key.clone())
            .await
            .map(Controls::read)
    }
}
impl Controls {
    pub(super) fn read(chat: AcpControls) -> Self {
        let mut groups = vec![];
        for o in chat.options.iter().take(32) {
            let id = o.id.to_string();
            let values = match &o.kind {
                Kind::Boolean(b) => [true, false]
                    .into_iter()
                    .map(|v| {
                        (
                            (if v { "开启" } else { "关闭" }).into(),
                            Choice::Toggle(id.clone(), v),
                            v == b.current_value,
                        )
                    })
                    .collect(),
                Kind::Select(s) => {
                    let choices: Vec<_> = match &s.options {
                        Options::Ungrouped(items) => items.iter().take(512).collect(),
                        Options::Grouped(g) => {
                            g.iter().flat_map(|g| &g.options).take(512).collect()
                        }
                        _ => continue,
                    };
                    choices
                        .into_iter()
                        .map(|i| {
                            (
                                clean(&i.name),
                                Choice::Select(id.clone(), i.value.to_string()),
                                i.value == s.current_value,
                            )
                        })
                        .collect()
                }
                _ => continue,
            };
            groups.push(Group {
                role: match o.category {
                    Some(stdio::SessionConfigOptionCategory::Model) => Role::Model,
                    Some(stdio::SessionConfigOptionCategory::ThoughtLevel) => Role::Thinking,
                    Some(stdio::SessionConfigOptionCategory::Mode) => Role::Mode,
                    _ => Role::Other,
                },
                label: clean(&o.name),
                values,
            });
        }
        if let Some(modes) = chat.modes {
            groups.push(Group {
                role: Role::Mode,
                label: "会话模式".into(),
                values: modes
                    .available_modes
                    .iter()
                    .take(128)
                    .map(|m| {
                        (
                            clean(&m.name),
                            Choice::Mode(m.id.to_string()),
                            m.id == modes.current_mode_id,
                        )
                    })
                    .collect(),
            });
        }
        groups.sort_by_key(|g| g.role);
        let commands = chat
            .commands
            .unwrap_or_default()
            .iter()
            .filter(|c| {
                !c.name.is_empty()
                    && c.name.len() <= 80
                    && !c
                        .name
                        .chars()
                        .any(|ch| ch.is_whitespace() || ch.is_control())
            })
            .take(128)
            .map(|c| (c.name.clone(), clean(&c.description)))
            .collect();
        Self { groups, commands }
    }
}

pub fn probe(
    program: std::path::PathBuf,
    id: &str,
    args: Vec<String>,
    builtin: Option<&str>,
    cwd: &Path,
    env: &crate::project_env::Env,
) -> anyhow::Result<String> {
    let mut options = stdio::SessionOptions::default();
    options.limits.setup = Duration::from_secs(12);
    let agent = match builtin {
        Some(recipe) => Agent::builtin_acp("probe", recipe, program, options)?,
        None => Agent::acp(
            turnforge::native::Scope::Account("probe"),
            id,
            program,
            args,
            options,
        )?,
    }
    .with_environment(env)?;
    let Probe::Acp(info) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(agent.probe(cwd))?
    else {
        anyhow::bail!("未取得 ACP 握手信息")
    };
    let caps = info.agent_capabilities;
    let mut tags = vec!["ACP v1"];
    if caps.load_session {
        tags.push("历史加载")
    }
    if caps.prompt_capabilities.image {
        tags.push("图片")
    }
    if caps.prompt_capabilities.audio {
        tags.push("音频")
    }
    if caps.prompt_capabilities.embedded_context {
        tags.push("嵌入上下文")
    }
    if caps.mcp_capabilities.http {
        tags.push("MCP HTTP")
    }
    if caps.mcp_capabilities.sse {
        tags.push("MCP SSE")
    }
    Ok(format!(
        "{} · 登录方式 {} 种（尚未验证登录）",
        tags.join(" · "),
        info.auth_methods.len()
    ))
}
