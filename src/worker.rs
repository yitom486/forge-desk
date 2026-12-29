//! An explicitly detached turn. The client transfers the request once via an
//! anonymous pipe. Only TurnForge owns delivery, history and final receipts.
mod link;
use crate::{
    agent::{Job, Request, acp},
    attachment::{Attachment, Attachments},
    checkpoint,
    library::scope,
    media_cache,
    report::Selection,
    store::{self, Workspace},
    view::CachedMediaItem,
};
use anyhow::{Context, Result, ensure};
pub(crate) use link::{Answer, Status, Summary, discover};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File, TryLockError},
    io::{self, Read},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

#[derive(Serialize, Deserialize)]
struct Input {
    db: PathBuf,
    cwd: PathBuf,
    topic: String,
    #[serde(default)]
    servers: Vec<turnforge::native::mcp::McpServer>,
    #[serde(default)]
    environment: crate::project_env::Env,
    program: PathBuf,
    account: Option<String>,
    acp: Option<acp::Launch>,
    selection: Option<Selection>,
    #[serde(default)]
    access: crate::agent::NativeAccess,
    #[serde(default)]
    plan: bool,
    text: String,
    id: String,
    #[serde(default)]
    attachments: Vec<CachedMediaItem>,
}

fn directory(db: &Path) -> PathBuf {
    db.with_extension("workers")
}

fn session(db: &Path, root: &Path, topic: &str) -> PathBuf {
    directory(db).join(format!("{}-{}", scope(root), scope(Path::new(topic))))
}

fn lock(path: &Path, shared: bool) -> io::Result<File> {
    let file = File::options()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path)?;
    if shared {
        file.try_lock_shared()?
    } else {
        file.try_lock()?
    }
    Ok(file)
}

pub(crate) fn try_lock_session(db: &Path, root: &Path, topic: &str) -> io::Result<File> {
    let dir = directory(db);
    fs::create_dir_all(&dir)?;
    lock(&session(db, root, topic).with_extension("lock"), false)
}

// Use OS locks so a dead owner never leaves a permanent reservation.
// Lock strictly per logical session (workspace + topic) so distinct sessions
// in the same workspace can run concurrently while one session never overlaps itself.
pub(crate) fn reserve(r: &Request) -> io::Result<Vec<File>> {
    Ok(vec![try_lock_session(&r.db, &r.cwd, r.key.parts()[3])?])
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
enum Phase {
    Running,
    Done,
    Cancelled,
    Interaction,
    Failed,
}

#[derive(Serialize, Deserialize)]
struct Record {
    id: String,
    phase: Phase,
}

impl Record {
    fn publish(&self, path: &Path) -> Result<()> {
        let mut tmp = tempfile::NamedTempFile::new_in(path.parent().context("无任务目录")?)?;
        serde_json::to_writer(&mut tmp, self)?;
        tmp.persist(path)?;
        Ok(())
    }
    fn read(path: &Path) -> Option<Self> {
        serde_json::from_slice(&fs::read(path).ok()?).ok()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Active {
    path: PathBuf,
    id: uuid::Uuid,
}
impl Active {
    pub(crate) fn find(db: &Path, root: &Path, topic: &str) -> Option<Self> {
        let path = session(db, root, topic);
        let record = Record::read(&path)?;
        let active = Self {
            path,
            id: record.id.parse().ok()?,
        };
        (record.phase == Phase::Running && active.running()).then_some(active)
    }
    fn control(&self, suffix: &str) -> PathBuf {
        self.path.with_extension(format!("{}.{suffix}", self.id))
    }
    pub(crate) fn running(&self) -> bool {
        File::open(self.control("live"))
            .is_ok_and(|f| matches!(f.try_lock_shared(), Err(TryLockError::WouldBlock)))
    }
    pub(crate) fn stop(&self) -> io::Result<()> {
        if self.running() {
            File::create(self.control("stop"))?;
        }
        Ok(())
    }
    pub(crate) fn outcome(&self) -> Option<&'static str> {
        let phase = Record::read(&self.path)
            .filter(|r| r.id == self.id.to_string())
            .map(|r| r.phase);
        match phase {
            Some(Phase::Done) => None,
            Some(Phase::Cancelled) => Some("已请求停止后台任务，请核对回执和文件变更。"),
            Some(Phase::Interaction) => {
                Some("后台任务需要交互，已请求停止。请核对回执后在前台处理。")
            }
            _ => Some("后台任务未正常结束，请检查智能体与本地回执。"),
        }
    }
}

pub(crate) fn launch(r: Request) -> Result<Active> {
    let attachments = if let Some(media) = &r.attachment {
        let pinned = std::collections::HashSet::new();
        media_cache::store_batch(&r.db, media, &pinned);
        media
            .0
            .iter()
            .map(|item| {
                let info = item.snapshot.info();
                CachedMediaItem {
                    name: item.name.clone(),
                    mime: info.mime_type.clone(),
                    bytes: info.bytes as u64,
                    sha256: info.sha256.clone(),
                }
            })
            .collect()
    } else {
        Vec::new()
    };
    let active = Active {
        path: session(&r.db, &r.cwd, r.key.parts()[3]),
        id: r.id.parse()?,
    };
    let input = Input {
        db: r.db,
        cwd: r.cwd,
        topic: r.key.parts()[3].to_owned(),
        servers: r.servers,
        environment: r.environment,
        program: r.program,
        account: r.account,
        acp: r.acp,
        selection: r.selection,
        access: r.access,
        plan: r.plan,
        text: r.input,
        id: r.id,
        attachments,
    };
    let mut command = Command::new(std::env::current_exe()?);
    #[cfg(not(test))]
    command.arg("--forge-background-turn");
    #[cfg(test)]
    command.env("FORGEDESK_CHILD_WORKER", "1").args([
        "--exact",
        "worker::tests::worker_entry",
        "--ignored",
        "--nocapture",
    ]);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let sent = serde_json::to_writer(child.stdin.take().context("后台进程未连接")?, &input);
    let start = Instant::now();
    let result = loop {
        if let Some(v) = Record::read(&active.path).filter(|v| v.id == input.id) {
            if v.phase == Phase::Failed {
                break Err(anyhow::anyhow!("后台任务启动失败，请先核对回执。"));
            }
            break Ok(active);
        }
        if sent.is_err() || child.try_wait()?.is_some() {
            break Err(anyhow::anyhow!(
                "后台进程未确认接收，请检查工作区占用和本地回执。"
            ));
        }
        if start.elapsed() > Duration::from_secs(15) {
            break Err(anyhow::anyhow!(
                "后台启动超时，请先核对会话记录，避免重发。"
            ));
        }
        thread::sleep(Duration::from_millis(25));
    };
    thread::spawn(move || {
        let _ = child.wait();
    });
    result
}

pub(crate) fn run() -> Result<()> {
    let input: Input = serde_json::from_reader(io::stdin().lock().take(8 * 1024 * 1024))?;
    let ws = Workspace::open(&input.cwd)?;
    let attachment = if input.attachments.is_empty() {
        None
    } else {
        let mut rebuilt = Vec::with_capacity(input.attachments.len());
        for item in &input.attachments {
            let bytes = media_cache::load_verified_bytes(&input.db, &item.sha256, &item.mime)
                .with_context(|| format!("找不到附件缓存：{}", item.name))?;
            rebuilt.push(Attachment::from_cached(&item.name, bytes)?);
        }
        Some(Attachments(rebuilt))
    };
    ensure!(
        ws.root == input.cwd
            && (!input.text.trim().is_empty() || attachment.is_some())
            && input.text.len() <= 1024 * 1024,
        "无效后台请求"
    );
    let task = Active {
        path: session(&input.db, &ws.root, &input.topic),
        id: input.id.parse()?,
    };
    let db_for_cp = input.db.clone();
    let root_for_cp = ws.root.clone();
    let topic_for_cp = input.topic.clone();
    let request_id = input.id.clone();
    let request = Request {
        db: input.db,
        cwd: input.cwd,
        key: ws.key(&input.topic),
        program: input.program,
        account: input.account,
        acp: input.acp,
        selection: input.selection,
        access: input.access,
        input: input.text,
        id: input.id,
        attachment,
        servers: input.servers,
        environment: input.environment,

        plan: input.plan,
    };
    let _locks = reserve(&request)?;
    let state = ws.load_tail(&request.db, &input.topic, 1)?;
    ensure!(!state.pending, "会话有未结任务");
    let live = lock(&task.control("live"), false)?;
    let mut record = Record {
        id: request.id.clone(),
        phase: Phase::Running,
    };
    record.phase = execute(request, &task, &record).unwrap_or(Phase::Failed);
    if record.phase == Phase::Done {
        checkpoint::clear(&db_for_cp, &root_for_cp, &topic_for_cp, Some(&request_id));
    }
    let result = record.publish(&task.path);
    drop(live);
    let _ = fs::remove_file(task.control("stop"));
    let _ = fs::remove_file(task.control("live"));
    result
}

fn execute(request: Request, task: &Active, record: &Record) -> Result<Phase> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let auto_approve = request.acp.as_ref().is_some_and(|a| a.auto);
    let cp_db = request.db.clone();
    let cp_root = request.cwd.clone();
    let cp_topic = request.key.parts()[3].to_owned();
    let cp_req = request.id.clone();
    runtime.block_on(async {
        let state = std::sync::Arc::new(std::sync::Mutex::new(link::State::new(&request, task.id)));
        let _listener = link::listen(task, state.clone())?;
        record.publish(&task.path)?;
        let (job, mut events) = Job::submit_pooled(request, false, None, |future| {
            tokio::spawn(future);
        })?;
        let mut phase = Phase::Running;
        let mut tick = tokio::time::interval(Duration::from_millis(200));
        let stop = task.control("stop");
        let mut last_cp = Instant::now();
        let mut last_cp_len = 0usize;
        loop {
            tokio::select! {
                event = events.recv() => if event.is_none() {break},
                _ = tick.tick() => if phase==Phase::Running && stop.exists() && *job.activity.borrow()!=crate::agent::Activity::Finalizing{
                    phase=Phase::Cancelled;
                    let mut shared=state.lock().unwrap();
                    shared.stopping=true;
                    shared.pending=None;
                    job.cancel();
                }
            }
            let cp_snapshot = {
                let mut shared = state.lock().unwrap();
                let (update, _) = job.take_progress_bounded(shared.available(), None);
                shared.meta.activity = *job.activity.borrow();
                if update.replace_text {
                    shared.revision += 1;
                    shared.text.clear();
                }
                shared.text.push_str(&update.text);
                shared.thought.push_str(&update.summary);
                if let Some(text) = update.commentary {
                    shared.commentary_revision += 1;
                    shared.commentary = text;
                }
                if let Some(title) = update.title {
                    shared.title = Some(title);
                }
                if let Some(report) = update.report {
                    shared.update_report(&report);
                }
                if let Some(approval) = update.approval {
                    if auto_approve && crate::view::client_auto_approve_action(&approval).is_some()
                    {
                        let _ = approval.respond.send(approval.allow);
                    } else {
                        shared.pending = Some(crate::agent::Card::Approval(approval));
                    }
                } else if let Some(form) = update.form {
                    shared.pending = Some(crate::agent::Card::Form(form));
                }
                let cur_len = shared.text.len() + shared.thought.len() + shared.tools.len();
                if update.replace_text || (cur_len != last_cp_len && last_cp.elapsed() >= Duration::from_millis(400)) {
                    last_cp = Instant::now();
                    last_cp_len = cur_len;
                    Some(checkpoint::LiveCheckpoint {
                        request_id: cp_req.clone(),
                        question: shared.question.clone(),
                        partial: shared.text.clone(),
                        thought: shared.thought.clone(),
                        completed_tools: shared.tools.iter().filter(|t| t.state == 1).count(),
                        updated_ms: store::now_ms(),
                    })
                } else {
                    None
                }
            };
            if let Some(cp) = cp_snapshot {
                checkpoint::save(&cp_db, &cp_root, &cp_topic, cp);
            }
        }
        let confirmed = job.observer().snapshot() == crate::agent::Phase::Cancelled;
        Ok(match job.finish() {
            Ok(_) => Phase::Done,
            Err(_) if confirmed => Phase::Cancelled,
            Err(_) => Phase::Failed,
        })
    })
}

#[cfg(test)]
mod tests {
    #[test]
    #[ignore = "subprocess entry point"]
    fn worker_entry() {
        if std::env::var_os("FORGEDESK_CHILD_WORKER").is_some() {
            super::run().unwrap();
            return;
        }
        // An abrupt worker exit may leave both files behind. Only the OS
        // lock is authoritative, never the presence of the marker alone.
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("state");
        let active = super::Active {
            path: super::session(&db, tmp.path(), "stale"),
            id: uuid::Uuid::new_v4(),
        };
        std::fs::create_dir_all(super::directory(&db)).unwrap();
        let lease = super::lock(&active.control("live"), false).unwrap();
        super::Record {
            id: active.id.to_string(),
            phase: super::Phase::Running,
        }
        .publish(&active.path)
        .unwrap();
        assert!(super::Active::find(&db, tmp.path(), "stale").is_some());
        drop(lease);
        assert!(super::Active::find(&db, tmp.path(), "stale").is_none());
    }
}
