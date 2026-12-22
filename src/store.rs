use anyhow::{Context, Result, ensure};
use std::{
    fs,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};
use turnforge::{Channel, Harness, Key, Turn};
use uuid::Uuid;

pub fn database_path() -> Result<PathBuf> {
    let dirs = directories::ProjectDirs::from("dev", "TurnForge", "ForgeDesk")
        .context("找不到用户数据目录")?;
    let root = dirs.data_local_dir();
    fs::create_dir_all(root)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(root, fs::Permissions::from_mode(0o700))?;
    }
    Ok(root.join("sessions.sqlite"))
}

pub fn fresh_id() -> String {
    let ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    format!("{ms:020}-{}", Uuid::new_v4())
}
/// Initial hot-tail window loaded when opening a conversation from SQLite.
pub const HOT_TAIL_TURNS: usize = 36;
/// Number of older turns fetched per incremental upward pagination step.
pub const OLDER_PAGE_TURNS: usize = 36;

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
    #[cfg(test)]
    pub fn load(&self, db: &Path, selected: &str) -> Result<Snapshot> {
        self.load_tail(db, selected, HOT_TAIL_TURNS)
    }
    pub fn load_tail(&self, db: &Path, selected: &str, limit: usize) -> Result<Snapshot> {
        // Read the worker marker first. A finish racing this load is then
        // observed by the watcher, or already visible in the following DB read.
        let background = crate::worker::Active::find(db, &self.root, selected);
        let store = Harness::open(db)?;
        let mut titles = store
            .summaries(&self.scope, "local", Channel::Topic)?
            .into_iter()
            .map(|row| (row.name, row.title.chars().take(45).collect::<String>()))
            .collect::<std::collections::BTreeMap<_, _>>();
        let pending = store.unfinished(&self.scope, "local", Channel::Topic)?;
        for item in &pending {
            titles
                .entry(item.name.clone())
                .or_insert_with(|| "未完成的任务".to_owned());
        }
        let sessions = titles.into_iter().rev().collect();
        let page = store.history_page(&self.key(selected), None, limit)?;
        let timeline = load_timeline(&store, &self.key(selected), &page.turns)?;
        Ok(Snapshot {
            timeline: std::sync::Arc::new(timeline),
            sessions,
            turns: std::sync::Arc::new(page.turns),
            total_turns: page.total,
            oldest_cursor: page.next_before,
            pending: background.is_some()
                || pending
                    .iter()
                    .any(|p| p.name == selected && !matches!(p.state, turnforge::State::Queued)),
            background,
            queued: pending
                .into_iter()
                .filter(|p| p.name == selected && matches!(p.state, turnforge::State::Queued))
                .map(|p| p.request)
                .collect(),
        })
    }
    pub fn load_older_page(
        &self,
        db: &Path,
        selected: &str,
        before: i64,
        limit: usize,
    ) -> Result<(turnforge::HistoryPage, Timeline)> {
        let store = Harness::open(db)?;
        let key = self.key(selected);
        let page = store.history_page(&key, Some(before), limit)?;
        let timeline = load_timeline(&store, &key, &page.turns)?;
        Ok((page, timeline))
    }
    pub fn load_all_turns(&self, db: &Path, selected: &str) -> Result<Vec<Turn>> {
        Ok(Harness::open(db)?.history(&self.key(selected))?)
    }
}

pub(crate) type Timeline = std::collections::HashMap<String, turnforge::TurnParts>;

fn load_timeline(store: &Harness, key: &Key, turns: &[Turn]) -> Result<Timeline> {
    let requests = turns
        .iter()
        .map(|turn| turn.request.as_str())
        .collect::<Vec<_>>();
    Ok(store.turn_parts(key, &requests)?)
}

#[derive(Default)]
pub struct Snapshot {
    pub timeline: std::sync::Arc<Timeline>,
    pub queued: Vec<String>,
    pub sessions: Vec<(String, String)>,
    pub turns: std::sync::Arc<Vec<Turn>>,
    pub total_turns: usize,
    pub oldest_cursor: Option<i64>,
    pub pending: bool,
    pub(crate) background: Option<crate::worker::Active>,
}

impl Snapshot {
    pub(crate) fn set_title(&mut self, topic: &str, title: &str, question: &str) {
        let text = if title.is_empty() {
            self.turns.first().map_or(question, |turn| &turn.input)
        } else {
            title
        };
        let text = text
            .trim()
            .lines()
            .next()
            .unwrap_or("新会话")
            .chars()
            .take(45)
            .collect();
        if let Some(row) = self.sessions.iter_mut().find(|row| row.0 == topic) {
            row.1 = text;
        } else {
            self.sessions.insert(0, (topic.into(), text));
        }
    }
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
