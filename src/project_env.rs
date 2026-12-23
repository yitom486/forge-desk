//! Repository input is inert until this user approves these exact bytes for this root.
use crate::library::scope;
use anyhow::{Context as _, Result, bail, ensure};
use gpui_kit::{App, Global};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{ErrorKind, Read, Write},
    path::Path,
};
use turnforge::native::mcp::McpServer;

pub const FILES: [(&str, &str); 4] = [
    (".env", ""),
    (".env.local", ""),
    (
        ".forge/settings.json",
        "{\n  \"env\": {},\n  \"disabledMcp\": []\n}\n",
    ),
    (".forge/mcp.json", "{\n  \"mcp\": {\"*\": []}\n}\n"),
];
pub type Env = BTreeMap<String, String>;

#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
struct Settings {
    env: Env,
    disabled_mcp: BTreeSet<String>,
}
#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
struct Servers {
    mcp: BTreeMap<String, Vec<McpServer>>,
}
#[derive(Clone, Default)]
pub struct Snapshot {
    pub digest: String,
    pub files: BTreeSet<&'static str>,
    pub env: Env,
    pub servers: BTreeMap<String, Vec<McpServer>>,
    pub disabled: BTreeSet<String>,
}

#[derive(Default, Serialize, Deserialize, Clone, PartialEq, Eq)]
pub struct Grant {
    pub digest: String,
    pub muted: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    sessions: BTreeMap<String, BTreeSet<String>>,
}
impl Grant {
    pub fn approved(digest: String) -> Self {
        Self {
            digest,
            ..Default::default()
        }
    }
    pub fn muted_for(&self, topic: &str, service: &str) -> bool {
        self.sessions
            .get(&scope(Path::new(topic)))
            .is_some_and(|set| set.contains(service))
    }
    pub fn toggle(&mut self, topic: Option<&str>, service: &str) {
        let key = topic.map(|id| scope(Path::new(id)));
        let set = match &key {
            Some(k) => self.sessions.entry(k.clone()).or_default(),
            None => &mut self.muted,
        };
        if !set.remove(service) {
            set.insert(service.to_owned());
        }
        if set.is_empty()
            && let Some(k) = key
        {
            self.sessions.remove(&k);
        }
    }
    fn for_session(&self, topic: &str) -> Self {
        let mut muted = self.muted.clone();
        if let Some(names) = self.sessions.get(&scope(Path::new(topic))) {
            muted.extend(names.iter().cloned());
        }
        Self {
            digest: self.digest.clone(),
            muted,
            ..Default::default()
        }
    }
}

#[derive(Default)]
pub struct Grants {
    entries: BTreeMap<String, Grant>,
    unreadable: bool,
}
impl Global for Grants {}
impl Grants {
    pub fn load(db: &Path) -> Self {
        match fs::read(db.with_file_name("project-trust.json")) {
            Ok(raw) => {
                if let Ok(entries) = serde_json::from_slice(&raw) {
                    return Self {
                        entries,
                        unreadable: false,
                    };
                }
            }
            Err(e) if e.kind() == ErrorKind::NotFound => return Self::default(),
            Err(_) => {}
        }
        Self {
            unreadable: true,
            ..Default::default()
        }
    }
    pub fn get(&self, root: &Path) -> Option<&Grant> {
        self.entries.get(&scope(root))
    }
    pub fn set(&mut self, db: &Path, root: &Path, grant: Option<Grant>) -> Result<()> {
        ensure!(
            !self.unreadable,
            "无法读取项目授权记录，请检查 project-trust.json"
        );
        let mut entries = self.entries.clone();
        if let Some(value) = grant {
            ensure!(
                Snapshot::read(root)?.digest == value.digest,
                "文件已更改，请刷新后重新核对"
            );
            entries.insert(scope(root), value);
        } else {
            entries.remove(&scope(root));
        }
        let mut tmp = tempfile::NamedTempFile::new_in(db.parent().context("数据目录无效")?)?;
        serde_json::to_writer(&mut tmp, &entries)?;
        tmp.flush()?;
        tmp.persist(db.with_file_name("project-trust.json"))?;
        self.entries = entries;
        Ok(())
    }
}

pub fn grant(cx: &App, root: &Path) -> Option<Grant> {
    cx.try_global::<Grants>()?.get(root).cloned()
}

pub fn for_session(cx: &App, root: &Path, topic: &str) -> Option<Grant> {
    Some(cx.try_global::<Grants>()?.get(root)?.for_session(topic))
}

pub fn active(root: &Path, grant: Option<&Grant>) -> Result<Snapshot> {
    let Some(grant) = grant else {
        return Ok(Snapshot::default());
    };
    let mut snapshot = Snapshot::read(root)?;
    ensure!(
        snapshot.digest == grant.digest,
        "项目配置已变化，请在设置的「项目环境」重新核对或停用"
    );
    snapshot.disabled.extend(grant.muted.iter().cloned());
    Ok(snapshot)
}

pub fn name(server: &McpServer) -> &str {
    match server {
        McpServer::Stdio(s) => &s.name,
        McpServer::Http(s) => &s.name,
        McpServer::Sse(s) => &s.name,
        _ => "",
    }
}

fn regular(root: &Path, relative: &str) -> Result<bool> {
    let path = root.join(relative);
    match fs::symlink_metadata(&path) {
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        Err(_) => bail!("无法读取 {relative}"),
        Ok(meta) => {
            ensure!(
                if relative == ".forge" {
                    meta.is_dir()
                } else {
                    meta.is_file()
                },
                "{relative} 类型不安全"
            );
            ensure!(
                path.canonicalize().is_ok_and(|p| p == path),
                "{relative} 不支持链接"
            );
            Ok(true)
        }
    }
}

pub fn create(root: &Path, index: usize) -> Result<()> {
    let (relative, sample) = FILES[index];
    if relative.starts_with(".forge/") && !regular(root, ".forge")? {
        fs::create_dir(root.join(".forge"))?;
    }
    if !regular(root, relative)? {
        crate::files::create_file(root, Path::new(relative), sample)?;
    }
    Ok(())
}

fn insert(env: &mut Env, key: &str, value: &str) -> Result<()> {
    ensure!(
        key.len() <= 256
            && key
                .as_bytes()
                .first()
                .is_some_and(|c| c.is_ascii_alphabetic() || *c == b'_')
            && key.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
            && !value.contains('\0'),
        "环境变量格式错误"
    );
    let upper = key.to_ascii_uppercase();
    ensure!(
        !upper.starts_with("FORGEDESK_"),
        "不可设置客户端内部环境变量"
    );
    // Keep a single deterministic entry under Windows' case-insensitive rules.
    let normalized = if cfg!(windows) { upper } else { key.into() };
    env.insert(normalized, value.into());
    ensure!(env.len() <= 1024, "环境变量数量超过上限");
    Ok(())
}

fn dotenv(env: &mut Env, line: &str) -> Result<()> {
    let line = line.trim();
    if line.is_empty() || line.starts_with('#') {
        return Ok(());
    }
    let line = line.strip_prefix("export ").unwrap_or(line);
    let (key, value) = line.split_once('=').context("缺少等号")?;
    let value = value.trim();
    let value = if let Some(q @ ('\'' | '"')) = value.chars().next() {
        let (value, end) = value[1..].split_once(q).context("引号不完整")?;
        ensure!(
            end.trim().is_empty() || end.trim().starts_with('#'),
            "引号后含其他内容"
        );
        value
    } else {
        value.split_once(" #").map_or(value, |(v, _)| v.trim_end())
    };
    insert(env, key.trim(), value)
}

impl Snapshot {
    pub fn read(root: &Path) -> Result<Self> {
        let mut out = Self::default();
        let mut hash = Sha256::new();
        hash.update(scope(root));
        regular(root, ".forge")?;
        for (relative, _) in FILES {
            if !regular(root, relative)? {
                continue;
            }
            let mut raw = Vec::new();
            fs::File::open(root.join(relative))?
                .take(262145)
                .read_to_end(&mut raw)?;
            ensure!(raw.len() <= 262144, "{relative} 超过 256 KiB");
            hash.update(relative);
            hash.update((raw.len() as u64).to_le_bytes());
            hash.update(&raw);
            out.files.insert(relative);
            let text = std::str::from_utf8(&raw)
                .map_err(|_| anyhow::anyhow!("{relative} 需要 UTF-8"))?
                .trim_start_matches('\u{feff}');
            let invalid =
                |e: serde_json::Error| anyhow::anyhow!("{relative} 第 {} 行格式错误", e.line());
            match relative {
                ".forge/settings.json" => {
                    let settings: Settings = serde_json::from_str(text).map_err(invalid)?;
                    for (k, v) in settings.env {
                        insert(&mut out.env, &k, &v)?;
                    }
                    out.disabled = settings.disabled_mcp;
                }
                ".forge/mcp.json" => {
                    out.servers = serde_json::from_str::<Servers>(text).map_err(invalid)?.mcp;
                    ensure!(
                        out.servers.values().map(Vec::len).sum::<usize>() <= 256,
                        "MCP 服务数量超过上限"
                    );
                    for servers in out.servers.values() {
                        let mut names = BTreeSet::new();
                        for server in servers {
                            let n = name(server);
                            ensure!(
                                !n.is_empty()
                                    && n.len() <= 128
                                    && !n.contains(char::is_control)
                                    && !n.contains(char::is_whitespace)
                                    && names.insert(n),
                                "MCP 名称重复或无效"
                            );
                            if let McpServer::Stdio(s) = server {
                                ensure!(s.command.is_absolute(), "MCP 程序必须使用绝对路径");
                            }
                        }
                    }
                }
                _ => {
                    for (i, line) in text.lines().enumerate() {
                        dotenv(&mut out.env, line)
                            .with_context(|| format!("{relative} 第 {} 行无效", i + 1))?;
                    }
                }
            }
        }
        out.digest = format!("{:x}", hash.finalize());
        Ok(out)
    }

    pub fn merge(&self, id: &str, servers: &mut Vec<McpServer>) {
        for key in ["*", id] {
            for server in self.servers.get(key).into_iter().flatten() {
                servers.retain(|s| name(s) != name(server));
                servers.push(server.clone());
            }
        }
        servers.retain(|s| !self.disabled.contains(name(s)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use turnforge::native::mcp::McpServerStdio;

    #[test]
    fn project_configuration_is_opt_in_scoped_and_content_bound() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().canonicalize().unwrap();
        let db = base.join("test.sqlite");
        let root = base.join("one");
        let other = base.join("two");
        for dir in [&root, &other] {
            fs::create_dir(dir).unwrap();
            create(dir, 2).unwrap();
            fs::write(
                dir.join(".env"),
                "REGION=global\nexport API_KEY='do not persist' # comment\nLITERAL=$(never)\n",
            )
            .unwrap();
            fs::write(
                dir.join(".env.local"),
                "REGION=local\nLOCAL=value # comment\n",
            )
            .unwrap();
            fs::write(
                dir.join(".forge/settings.json"),
                r#"{"env":{"REGION":"project"},"disabledMcp":["off"]}"#,
            )
            .unwrap();
        }
        let mut settings = Grants::load(&db);
        assert!(active(&root, None).unwrap().env.is_empty());
        let preview = Snapshot::read(&root).unwrap();
        assert_eq!(preview.env["LOCAL"], "value");
        assert_eq!(preview.env["REGION"], "project");
        assert_eq!(preview.env["LITERAL"], "$(never)");
        assert_eq!(preview.env["API_KEY"], "do not persist");
        let grant = Grant {
            digest: preview.digest,
            ..Default::default()
        };
        settings.set(&db, &root, Some(grant.clone())).unwrap();
        let mut saved = Grants::load(&db);
        assert!(saved.get(&other).is_none());
        assert!(active(&other, Some(&grant)).is_err());
        assert_eq!(
            active(&root, saved.get(&root)).unwrap().env["REGION"],
            "project"
        );
        let raw = fs::read_to_string(base.join("project-trust.json")).unwrap();
        assert!(
            !raw.contains("API_KEY") && !raw.contains("do not persist") && !raw.contains("REGION")
        );
        fs::write(root.join(".env.local"), "REGION=secret-changed").unwrap();
        assert!(active(&root, saved.get(&root)).is_err());
        assert!(saved.set(&db, &root, Some(grant)).is_err());
        saved.set(&db, &root, None).unwrap();
        assert!(Grants::load(&db).get(&root).is_none());
    }

    #[test]
    fn project_mcp_uses_agent_overrides_and_respects_disables() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        create(&root, 3).unwrap();
        let stdio =
            |name: &str, cmd: &str| McpServer::Stdio(McpServerStdio::new(name, root.join(cmd)));
        let servers = serde_json::json!({"mcp":{"*":[stdio("docs","common"),stdio("off","off")],"peer":[stdio("docs","specific"),stdio("local","local")]}});
        fs::write(root.join(FILES[3].0), servers.to_string()).unwrap();
        fs::write(root.join(FILES[2].0), r#"{"disabledMcp":["off"]}"#).unwrap();
        let cfg = Snapshot::read(&root).unwrap();
        let local = Grant {
            digest: cfg.digest,
            muted: ["local".into()].into(),
            ..Default::default()
        };
        let cfg = active(&root, Some(&local)).unwrap();
        let mut peer = vec![stdio("docs", "user"), stdio("shared", "shared")];
        cfg.merge("peer", &mut peer);
        assert_eq!(peer, [stdio("shared", "shared"), stdio("docs", "specific")]);
        let mut other = vec![];
        cfg.merge("other", &mut other);
        assert_eq!(other, [stdio("docs", "common")]);
        fs::write(
            root.join(FILES[3].0),
            r#"{"mcp":{"*":[{"name":"bad","command":"relative","env":[],"args":[]}]}}"#,
        )
        .unwrap();
        assert!(Snapshot::read(&root).is_err());
    }

    #[test]
    fn project_rejects_invalid_files_without_printing_secrets() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        for text in [
            "PRIVATE=bad\0secret",
            "FORGEDESK_CHILD_WORKER=secret",
            "secret",
            "X='secret",
        ] {
            fs::write(root.join(".env"), text).unwrap();
            let e = Snapshot::read(&root).err().unwrap();
            assert!(!format!("{e:#}").contains("secret"));
        }
        fs::write(root.join(".env"), vec![b'A'; 262145]).unwrap();
        assert!(Snapshot::read(&root).is_err());
        #[cfg(unix)]
        {
            fs::remove_file(root.join(".env")).unwrap();
            std::os::unix::fs::symlink("/dev/null", root.join(".env")).unwrap();
            assert!(Snapshot::read(&root).is_err());
        }
    }
}
