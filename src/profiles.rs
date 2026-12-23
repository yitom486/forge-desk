//! Only per-user configuration can register agents. Approved project overrides live in project_env.
use anyhow::{Result, ensure};
use serde::Deserialize;
use std::{
    collections::BTreeMap,
    io::Read,
    path::{Path, PathBuf},
};
use turnforge::{
    native::mcp::McpServer,
    runtime::{self, Feature, Protocol},
};

// Preserve desktop IDs already used in topic suffixes and agents.json.
fn desktop_id(id: &str) -> &str {
    match id {
        "codex-native" => "codex",
        "antigravity-cli" => "antigravity",
        "cursor-cli" => "cursor",
        _ => id,
    }
}
fn display_name(id: &str) -> &str {
    match id {
        "codex" => "Codex",
        "claude-native" => "Claude Code",
        "gemini" => "Gemini CLI",
        "claude-acp" => "Claude Code · ACP",
        "pi-native" => "Pi",
        "antigravity" => "Antigravity",
        "cursor" => "Cursor",
        "opencode" => "OpenCode",
        "copilot" => "GitHub Copilot",
        "deepseek" => "DeepSeek Harness",
        _ => id,
    }
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct Config {
    #[serde(default)]
    agents: Vec<Custom>,
    #[serde(default)]
    accounts: BTreeMap<String, String>,
    #[serde(default)]
    mcp: BTreeMap<String, Vec<McpServer>>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Custom {
    id: String,
    name: String,
    command: PathBuf,
    #[serde(default)]
    args: Vec<String>,
}

#[derive(Clone, PartialEq, serde::Serialize)]
pub struct Profile {
    pub id: String,
    pub builtin: Option<&'static str>,
    pub protocol: &'static str,
    pub enabled: bool,
    pub steer: bool,
    account: String,
    pub label: String,
    pub program: Option<PathBuf>,
    pub args: Vec<String>,
    pub servers: Vec<McpServer>,
}
pub fn default_topic() -> String {
    format!("{}~tf~codex", crate::store::fresh_id())
}
impl Profile {
    pub fn selectable(&self) -> bool {
        self.enabled && self.program.is_some()
    }
    pub fn native(&self) -> bool {
        self.id == "codex"
    }
    pub fn topic(&self) -> String {
        let id = crate::store::fresh_id();
        format!("{id}~tf~{}", self.id)
    }
    pub fn for_topic<'a>(profiles: &'a [Self], topic: &str) -> Option<&'a Self> {
        let id = topic.split_once('~').map_or("codex", |(_, suffix)| {
            suffix.strip_prefix("tf~").unwrap_or(suffix)
        });
        profiles.iter().find(|p| p.id == id && p.enabled)
    }
    pub fn account_for(&self, topic: &str) -> Option<String> {
        topic
            .split_once('~')
            .filter(|(_, suffix)| suffix.starts_with("tf~"))
            .map(|_| self.account.clone())
    }
    pub fn server_count(&self) -> usize {
        self.servers.len()
    }
    pub fn probe(&self, cwd: &Path, env: &crate::project_env::Env) -> Result<String> {
        ensure!(self.enabled, "此程序不可探测");
        let program = self
            .program
            .clone()
            .ok_or_else(|| anyhow::anyhow!("未检测到程序"))?;
        if self.native() {
            let models = crate::agent::discover(program, cwd.to_owned(), env)?;
            return Ok(format!(
                "已连接 Codex · 返回 {} 个模型（尚未验证登录）",
                models.len()
            ));
        }
        crate::agent::acp::probe(program, &self.id, self.args.clone(), self.builtin, cwd, env)
    }
}
pub fn path() -> Option<PathBuf> {
    directories::ProjectDirs::from("dev", "TurnForge", "ForgeDesk")
        .map(|p| p.config_dir().join("agents.json"))
}
pub fn load() -> Result<Vec<Profile>> {
    let Some(path) = path() else {
        return parse("{}");
    };
    let mut raw = String::new();
    match std::fs::File::open(path) {
        Ok(f) => {
            f.take(262145).read_to_string(&mut raw)?;
            ensure!(raw.len() <= 262144, "agents.json 超出 256 KiB");
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return parse("{}"),
        Err(e) => return Err(e.into()),
    }
    parse(&raw)
}
pub(crate) fn parse(raw: &str) -> Result<Vec<Profile>> {
    let mut cfg: Config = serde_json::from_str(raw)
        .map_err(|e| anyhow::anyhow!("agents.json 第 {} 行配置无效", e.line()))?;
    let mut all = Vec::new();
    for (recipe, program) in runtime::discover() {
        let id = desktop_id(recipe.id);
        // An older custom ACP ID must never change protocol after a catalog update.
        if cfg.agents.iter().any(|custom| custom.id == id)
            && matches!(recipe.protocol, Protocol::Claude | Protocol::Pi)
        {
            continue;
        }
        let (protocol, enabled) = match recipe.protocol {
            Protocol::Codex => ("App Server", true),
            Protocol::Acp => ("ACP", true),
            Protocol::Claude => ("Claude 原生", false),
            Protocol::Pi => ("Pi RPC", false),
        };
        all.push(Profile {
            id: id.into(),
            label: display_name(id).into(),
            program,
            builtin: (recipe.protocol == Protocol::Acp).then_some(recipe.id),
            args: recipe.acp_args.iter().map(|v| v.to_string()).collect(),
            protocol,
            enabled,
            steer: recipe.capabilities().get(Feature::Steer).implemented,
            servers: vec![],
            account: String::new(),
        });
    }
    // Compatibility only. Neither legacy bridge may be mapped to another protocol.
    for recipe in runtime::LEGACY_ACP {
        let id = recipe.id;
        let program = recipe.discover();
        if !all.iter().any(|p| p.id == id)
            && (program.is_some() || cfg.mcp.contains_key(id) || cfg.accounts.contains_key(id))
        {
            all.push(Profile {
                id: id.into(),
                label: display_name(id).into(),
                program,
                args: recipe.acp_args.iter().map(|v| v.to_string()).collect(),
                builtin: None,
                protocol: "ACP · 兼容",
                enabled: true,
                steer: false,
                account: String::new(),
                servers: vec![],
            });
        }
    }
    ensure!(cfg.agents.len() <= 64, "最多配置 64 个自定义智能体");
    for a in cfg.agents {
        ensure!(
            !a.id.is_empty()
                && a.id.len() <= 48
                && a.id
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
                && !all
                    .iter()
                    .any(|p| p.id == a.id || (p.enabled && p.label == a.name))
                && !runtime::LEGACY_ACP.iter().any(|recipe| recipe.id == a.id)
                && !a.name.trim().is_empty()
                && a.name.len() <= 96
                && !a.name.chars().any(char::is_control)
                && a.command.is_absolute()
                && a.args.iter().all(|a| !a.contains('\0')),
            "自定义智能体需要唯一的小写 ID、名称和绝对路径"
        );
        all.push(Profile {
            id: a.id,
            builtin: None,
            protocol: "ACP",
            enabled: true,
            steer: false,
            account: String::new(),
            label: a.name,
            program: a.command.is_file().then_some(a.command),
            args: a.args,
            servers: vec![],
        });
    }
    for profile in &mut all {
        // One local CLI account/store by default. Do not infer authentication from discovery.
        profile.account = cfg
            .accounts
            .remove(&profile.id)
            .unwrap_or_else(|| "local".into());
        ensure!(
            !profile.account.trim().is_empty()
                && profile.account.len() <= 256
                && !profile.account.chars().any(char::is_control),
            "账户与存储标识无效"
        );
        if let Some(servers) = cfg.mcp.remove(&profile.id) {
            ensure!(
                servers.iter().all(
                    |s| !matches!(s, McpServer::Stdio(m) if !Path::new(&m.command).is_absolute())
                ),
                "MCP 程序必须使用绝对路径"
            );
            profile.servers = servers;
        }
    }
    ensure!(cfg.accounts.is_empty(), "账户配置引用了未知的智能体 ID");
    ensure!(cfg.mcp.is_empty(), "MCP 配置引用了未知的智能体 ID");
    Ok(all)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn discovery_and_new_accounts_do_not_rebind_existing_topics() {
        use crate::{agent::Request, store::Workspace};
        let entries = parse(r#"{"accounts":{"opencode":"work/store"}}"#).unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let ws = Workspace::open(tmp.path()).unwrap();
        let exe = std::env::current_exe().unwrap();
        let owner = |p: &Profile, topic: &str| {
            Request::for_profile(
                p,
                exe.clone(),
                tmp.path().join("ledger"),
                &ws,
                topic,
                "check".into(),
                "text".into(),
            )
            .agent()
            .unwrap()
            .profile()
            .to_owned()
        };
        for (recipe, _) in runtime::discover() {
            let id = desktop_id(recipe.id);
            let p = entries.iter().find(|p| p.id == id).unwrap();
            assert_eq!(p.args, recipe.acp_args);
            match recipe.protocol {
                Protocol::Claude | Protocol::Pi => {
                    assert!(Profile::for_topic(&entries, &p.topic()).is_none())
                }
                Protocol::Codex => {
                    assert_eq!(owner(p, "old"), "codex-app-server");
                    assert_ne!(owner(p, &default_topic()), owner(p, "old"));
                }
                Protocol::Acp => {
                    let old = format!("old~{id}");
                    assert_eq!(
                        owner(p, &old),
                        crate::agent::dispatch::identity(&exe, id, &p.args)
                    );
                    let topic = p.topic();
                    assert_ne!(owner(p, &topic), owner(p, &old));
                    let expected = if id == "opencode" {
                        "work/store"
                    } else {
                        "local"
                    };
                    assert_eq!(
                        owner(p, &topic),
                        turnforge::native::Agent::builtin_acp(
                            expected,
                            recipe.id,
                            exe.clone(),
                            Default::default()
                        )
                        .unwrap()
                        .profile()
                    );
                }
            }
        }
        assert!(!tmp.path().join("ledger").exists());
    }

    #[test]
    fn user_config_scopes_mcp_to_its_profile() {
        let exe = std::env::current_exe().unwrap();
        let mut cfg = serde_json::json!({
            "agents":[{"id":"local","name":"Local","command":exe,"args":["acp"]}],
            "mcp":{"local":[{"name":"docs","command":exe,"args":[],"env":[]}]}
        });
        let profiles = parse(&cfg.to_string()).unwrap();
        let selected = Profile::for_topic(&profiles, "one~local").unwrap();
        assert_eq!(selected.servers.len(), 1);
        assert_eq!(selected.args, ["acp"]);
        assert!(
            profiles
                .iter()
                .filter(|p| p.id != "local")
                .all(|p| p.servers.is_empty())
        );
        cfg["mcp"]["local"][0]["command"] = "./mcp".into();
        assert!(parse(&cfg.to_string()).is_err());
    }
    #[test]
    fn legacy_and_acp_topics_have_distinct_owners() {
        let p = parse("{}").unwrap();
        assert!(Profile::for_topic(&p, "legacy").unwrap().native());
        for a in p.iter().filter(|a| a.enabled) {
            assert_eq!(Profile::for_topic(&p, &a.topic()).unwrap().id, a.id);
        }
        assert!(Profile::for_topic(&p, "a~missing").is_none());
        assert!(parse(r#"{"agents":[{"id":"external","name":"a","command":"./agent"}]}"#).is_err());
        let path = std::env::current_exe().unwrap();
        for id in ["codex", "a~b", ""] {
            assert!(
                parse(
                    &serde_json::json!({"agents":[{"name":"Test","command":path,"id":id}]})
                        .to_string()
                )
                .is_err()
            );
        }
        assert!(parse(r#"{"mcp":{"unknown":[]}}"#).is_err());
    }
}
