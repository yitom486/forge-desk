use anyhow::{Context, Result, ensure};
use std::{
    fs,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};
use turnforge::{Channel, Harness, Key, Turn};
use uuid::Uuid;

pub fn database() -> Result<PathBuf> {
    let dirs = directories::ProjectDirs::from("dev", "TurnForge", "ForgeDesk")
        .context("找不到用户数据目录")?;
    let root = dirs.data_local_dir();
    fs::create_dir_all(root)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(root, fs::Permissions::from_mode(0o700))?;
    }
    let db = root.join("sessions.sqlite");
    Harness::open(&db)?;
    Ok(db)
}

pub fn fresh_id() -> String {
    let ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    format!("{ms:020}-{}", Uuid::new_v4())
}
#[derive(Clone)]
pub struct Workspace {
    pub root: PathBuf,
    pub scope: String,
}
impl Workspace {
    pub fn open(path: &Path) -> Result<Self> {
        let root = path.canonicalize().context("无法打开工作区")?;
        ensure!(root.is_dir(), "请选择目录");
        let scope = root.to_str().context("工作区路径需要是 UTF-8")?.to_owned();
        ensure!(
            scope.len() <= 512 && scope.trim() == scope,
            "工作区路径过长或有首尾空格"
        );
        Ok(Self { root, scope })
    }
    pub fn key(&self, id: &str) -> Key {
        Key::new(&self.scope, "local", Channel::Topic, id)
    }
    pub fn name(&self) -> String {
        self.root
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(&self.scope)
            .to_owned()
    }
    pub fn load(&self, db: &Path, selected: &str) -> Result<Snapshot> {
        let store = Harness::open(db)?;
        let mut names = store.list(&self.scope, "local", Channel::Topic)?;
        let pending = store.unfinished(&self.scope, "local", Channel::Topic)?;
        names.extend(pending.iter().map(|item| item.name.clone()));
        names.sort_unstable_by(|a, b| b.cmp(a));
        names.dedup();
        let mut sessions = Vec::new();
        let mut turns = Vec::new();
        for id in names {
            let history = store.history(&self.key(&id))?;
            let title = history
                .first()
                .map(|t| {
                    t.input
                        .trim()
                        .lines()
                        .next()
                        .unwrap_or("")
                        .chars()
                        .take(45)
                        .collect()
                })
                .unwrap_or_else(|| "未完成的任务".to_owned());
            if id == selected {
                turns = history;
            }
            sessions.push((id, title));
        }
        Ok(Snapshot {
            sessions,
            turns: std::sync::Arc::new(turns),
            pending: pending
                .iter()
                .any(|p| p.name == selected && !matches!(p.state, turnforge::State::Queued)),
            queued: pending
                .into_iter()
                .filter(|p| p.name == selected && matches!(p.state, turnforge::State::Queued))
                .map(|p| p.request)
                .collect(),
        })
    }
}

#[derive(Default)]
pub struct Snapshot {
    pub queued: Vec<String>,
    pub sessions: Vec<(String, String)>,
    pub turns: std::sync::Arc<Vec<Turn>>,
    pub pending: bool,
}

// Inspect one existing receipt without exposing its output to observer windows.
// The stored canonical scope is still usable if the directory was later moved.
pub(crate) fn receipt(db: &Path, root: &Path, topic: &str, request: &str) -> Result<&'static str> {
    use turnforge::State;
    ensure!(db.is_file(), "本地数据库不存在");
    let key = Key::new(
        root.to_str().context("路径不可用")?,
        "local",
        Channel::Topic,
        topic,
    );
    Ok(match Harness::open(db)?.status(&key, request)? {
        Some(State::Done { .. }) => "已保存执行结果，可在对应会话查看。",
        Some(State::Cancelled) => "已确认取消。请检查已产生的文件变更。",
        Some(State::Queued) => "仍在持久队列，尚未执行。",
        Some(State::Opening) => "正在建立会话或建立过程被中断，尚无最终结果。",
        Some(State::Sent) => "已允许投递，智能体是否接收或完成仍需核对。请勿直接重发。",
        Some(State::Abandoned) => "此请求已放弃，无法据此确认执行结果。",
        None => "未找到该请求的回执。请先检查原会话和工作区。",
    })
}
