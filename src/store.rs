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
        let pending = store.unfinished(&self.scope, "local", Channel::Topic)?;
        let summary = summarize_workspace(&store, &self.scope, &pending)?;
        let page = store.history_page(&self.key(selected), None, limit)?;
        let timeline = load_timeline(&store, &self.key(selected), &page.turns)?;
        let pending_info = pending
            .iter()
            .find(|p| p.name == selected && !matches!(p.state, turnforge::State::Queued))
            .map(|p| PendingInfo {
                request: p.request.clone(),
                dispatched: matches!(p.state, turnforge::State::Sent),
            });
        Ok(Snapshot {
            timeline: std::sync::Arc::new(timeline),
            sessions: summary.sessions,
            session_seqs: summary.session_seqs,
            pending_receipts: summary.pending_receipts,
            turns: std::sync::Arc::new(page.turns),
            total_turns: page.total,
            oldest_cursor: page.next_before,
            pending: background.is_some() || pending_info.is_some(),
            pending_info,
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

#[derive(Clone, Default)]
pub struct WorkspaceSummary {
    pub sessions: Vec<(String, String)>,
    pub session_seqs: std::collections::HashMap<String, i64>,
    pub pending_receipts: std::collections::HashSet<String>,
    pub max_sequence: i64,
}

fn summarize_workspace(
    store: &Harness,
    scope: &str,
    pending: &[turnforge::Unfinished],
) -> Result<WorkspaceSummary> {
    let mut rows = std::collections::HashMap::<String, (String, i64)>::new();
    let mut max_done = 0i64;
    for row in store.summaries(scope, "local", Channel::Topic)? {
        max_done = max_done.max(row.last_sequence);
        rows.insert(
            row.name,
            (row.title.chars().take(45).collect(), row.last_sequence),
        );
    }
    let active_seq = max_done.saturating_add(1);
    let mut pending_receipts = std::collections::HashSet::new();
    for item in pending {
        if !matches!(item.state, turnforge::State::Queued) {
            pending_receipts.insert(item.name.clone());
        }
        rows.entry(item.name.clone())
            .and_modify(|(_, seq)| *seq = (*seq).max(active_seq))
            .or_insert_with(|| ("未完成的任务".to_owned(), active_seq));
    }
    let mut ordered: Vec<(String, String, i64)> = rows
        .into_iter()
        .map(|(name, (title, seq))| (name, title, seq))
        .collect();
    ordered.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| b.0.cmp(&a.0)));
    let max_sequence = ordered.first().map_or(0, |row| row.2);
    let mut sessions = Vec::with_capacity(ordered.len());
    let mut session_seqs = std::collections::HashMap::with_capacity(ordered.len());
    for (name, title, seq) in ordered {
        session_seqs.insert(name.clone(), seq);
        sessions.push((name, title));
    }
    Ok(WorkspaceSummary {
        sessions,
        session_seqs,
        pending_receipts,
        max_sequence,
    })
}

/// Load ordered session summaries and real send-activity sequences across multiple workspaces
/// using a single SQLite read handle (intended for background tasks, never the UI thread).
pub fn load_workspace_summaries(
    db: &Path,
    roots: &[PathBuf],
) -> std::collections::HashMap<PathBuf, WorkspaceSummary> {
    let mut out = std::collections::HashMap::new();
    let Ok(store) = Harness::open(db) else {
        return out;
    };
    for root in roots {
        let Some(scope) = root.to_str() else {
            continue;
        };
        let pending = store
            .unfinished(scope, "local", Channel::Topic)
            .unwrap_or_default();
        if let Ok(summary) = summarize_workspace(&store, scope, &pending) {
            out.insert(root.clone(), summary);
        }
    }
    out
}

/// Extract creation millisecond timestamp from a `fresh_id()` topic prefix (`{ms:020}-...`).
pub(crate) fn topic_created_ms(topic: &str) -> u64 {
    let Some((prefix, _)) = topic.split_once('-') else {
        return 0;
    };
    if prefix.len() == 20 && prefix.bytes().all(|b| b.is_ascii_digit()) {
        prefix.parse::<u64>().unwrap_or(0)
    } else {
        0
    }
}

pub(crate) fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

pub(crate) type Timeline = std::collections::HashMap<String, turnforge::TurnParts>;

fn load_timeline(store: &Harness, key: &Key, turns: &[Turn]) -> Result<Timeline> {
    let requests = turns
        .iter()
        .map(|turn| turn.request.as_str())
        .collect::<Vec<_>>();
    Ok(store.turn_parts(key, &requests)?)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingInfo {
    pub request: String,
    pub dispatched: bool,
}

#[derive(Default)]
pub struct Snapshot {
    pub timeline: std::sync::Arc<Timeline>,
    pub queued: Vec<String>,
    pub sessions: Vec<(String, String)>,
    pub session_seqs: std::collections::HashMap<String, i64>,
    pub pending_receipts: std::collections::HashSet<String>,
    pub turns: std::sync::Arc<Vec<Turn>>,
    pub total_turns: usize,
    pub oldest_cursor: Option<i64>,
    pub pending: bool,
    pub pending_info: Option<PendingInfo>,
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

pub(crate) enum ResolveReceipt {
    CancelOpen,
    Abandon,
    Complete(String),
}

/// Explicitly resolve an unsettled local receipt after verifying no active owner holds the session.
/// Never auto-resends; transitions strictly follow TurnForge's ledger invariants.
pub(crate) fn resolve_pending(
    db: &Path,
    root: &Path,
    topic: &str,
    expected_request: &str,
    action: ResolveReceipt,
) -> Result<&'static str> {
    ensure!(db.is_file(), "本地数据库不存在");
    ensure!(
        crate::worker::Active::find(db, root, topic).is_none(),
        "后台任务仍在运行，请先停止后台任务后再核对回执"
    );
    let _lock = crate::worker::try_lock_session(db, root, topic)
        .context("会话仍被其他窗口或后台任务占用，请等待其结束后再试")?;
    let ws = Workspace::open(root)?;
    let key = ws.key(topic);
    let mut ledger = Harness::open(db)?;
    let Some(pending) = ledger.pending(&key)? else {
        return Ok("当前会话已无未决回执。");
    };
    ensure!(
        pending.request == expected_request,
        "未决回执已变化，请先刷新回执后再核对"
    );
    match action {
        ResolveReceipt::CancelOpen => {
            ensure!(!pending.dispatched, "该请求已允许投递，不能按未发送清理");
            ledger.cancel_open(&pending.ticket)?;
            Ok("已清理未发送记录，现可继续输入。")
        }
        ResolveReceipt::Abandon => {
            ensure!(pending.dispatched, "该请求尚未投递，可直接清理未发送记录");
            ledger.abandon(&pending.ticket)?;
            Ok("已放弃此轮未决回执（不会重发），现可继续输入。")
        }
        ResolveReceipt::Complete(output) => {
            ensure!(pending.dispatched, "该请求尚未投递，不能补录回复");
            ensure!(!output.trim().is_empty(), "没有可保存的回复正文");
            ledger.complete(&pending.ticket, &output)?;
            Ok("已保存收到的回复并解锁会话。")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use turnforge::Start;

    fn add_turn(db: &Path, ws: &Workspace, topic: &str, req: &str, input: &str, output: &str) {
        let mut h = Harness::open(db).unwrap();
        let Start::Ready { ticket, .. } = h
            .begin(&ws.key(topic), "codex-app-server", req, input)
            .unwrap()
        else {
            panic!("expected ready ticket")
        };
        h.bind(&ticket, topic).unwrap();
        h.complete(&ticket, output).unwrap();
    }

    #[test]
    fn summaries_and_workspace_totals_follow_real_send_sequence() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("sessions.sqlite");
        let a_dir = dir.path().join("alpha");
        let b_dir = dir.path().join("beta");
        fs::create_dir(&a_dir).unwrap();
        fs::create_dir(&b_dir).unwrap();
        let ws_a = Workspace::open(&a_dir).unwrap();
        let ws_b = Workspace::open(&b_dir).unwrap();

        // Turn 1 in alpha/aaa, Turn 2 in alpha/zzz, Turn 3 in beta/bbb, Turn 4 in alpha/aaa.
        add_turn(&db, &ws_a, "aaa", "r1", "older topic", "ok1");
        add_turn(&db, &ws_a, "zzz", "r2", "newer topic", "ok2");
        add_turn(&db, &ws_b, "bbb", "r3", "beta topic", "ok3");
        add_turn(&db, &ws_a, "aaa", "r4", "follow up", "ok4");

        let snap = ws_a.load(&db, "zzz").unwrap();
        assert_eq!(
            snap.sessions
                .iter()
                .map(|(id, _)| id.as_str())
                .collect::<Vec<_>>(),
            ["aaa", "zzz"],
            "session with latest real turn must come first regardless of topic name"
        );
        assert!(snap.session_seqs["aaa"] > snap.session_seqs["zzz"]);

        let multi = load_workspace_summaries(&db, &[ws_a.root.clone(), ws_b.root.clone()]);
        assert!(multi[&ws_a.root].max_sequence > multi[&ws_b.root].max_sequence);
        assert_eq!(multi[&ws_b.root].sessions[0].0, "bbb");
    }
}
