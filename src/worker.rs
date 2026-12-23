//! An explicitly detached turn. The client transfers the request once via an
//! anonymous pipe. Only TurnForge owns delivery, history and final receipts.
mod link;
use crate::{
    agent::{Job, Request, acp},
    library::scope,
    report::Selection,
    store::Workspace,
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
    ask: bool,
    #[serde(default)]
    plan: bool,
    write: bool,
    text: String,
    id: String,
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

// Use OS locks so a dead owner never leaves a permanent reservation. Writers
// share ancestors but exclusively own their root. Disjoint siblings can run.
pub(crate) fn reserve(r: &Request) -> io::Result<Vec<File>> {
    let dir = directory(&r.db);
    fs::create_dir_all(&dir)?;
    let mut locks = vec![lock(
        &session(&r.db, &r.cwd, r.key.parts()[3]).with_extension("lock"),
        false,
    )?];
    if r.write || r.ask || r.acp.is_some() {
        for (n, path) in r.cwd.ancestors().enumerate() {
            locks.push(lock(&dir.join(scope(path)), n != 0)?);
        }
    }
    Ok(locks)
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
    ensure!(
        r.attachment.is_none() && !r.acp.as_ref().is_some_and(|a| a.auto),
        "含附件或自动授权的任务请使用普通发送。"
    );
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
        write: r.write,
        ask: r.ask,
        plan: r.plan,
        text: r.input,
        id: r.id,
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
    ensure!(
        ws.root == input.cwd
            && !input.text.trim().is_empty()
            && input.text.len() <= 1024 * 1024
            && !input.acp.as_ref().is_some_and(|a| a.auto),
        "无效后台请求"
    );
    let task = Active {
        path: session(&input.db, &ws.root, &input.topic),
        id: input.id.parse()?,
    };
    let request = Request {
        db: input.db,
        cwd: input.cwd,
        key: ws.key(&input.topic),
        program: input.program,
        account: input.account,
        acp: input.acp,
        selection: input.selection,
        write: input.write,
        input: input.text,
        id: input.id,
        attachment: None,
        servers: input.servers,
        environment: input.environment,
        ask: input.ask,
        plan: input.plan,
    };
    let _locks = reserve(&request)?;
    let state = ws.load_tail(&request.db, &input.topic, 1)?;
    ensure!(!state.pending && state.queued.is_empty(), "会话有未结任务");
    let live = lock(&task.control("live"), false)?;
    let mut record = Record {
        id: request.id.clone(),
        phase: Phase::Running,
    };
    record.phase = execute(request, &task, &record).unwrap_or(Phase::Failed);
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
        loop {
            tokio::select! {
                event = events.recv() => if event.is_none() {break},
                _ = tick.tick() => if phase==Phase::Running && stop.exists(){
                    phase=Phase::Cancelled;
                    let mut shared=state.lock().unwrap();
                    shared.stopping=true;
                    shared.pending=None;
                    job.cancel();
                }
            }
            let mut shared = state.lock().unwrap();
            let (update, _) = job.take_progress_bounded(shared.available(), None);
            shared.text.push_str(&update.text);
            if let Some(approval) = update.approval {
                shared.pending = Some(crate::agent::Card::Approval(approval));
            } else if let Some(form) = update.form {
                shared.pending = Some(crate::agent::Card::Form(form));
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
