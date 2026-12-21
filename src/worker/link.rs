//! Per-turn local endpoint. No prompt, event, approval or answer is spooled.
//! The two random capabilities authenticate each direction independently.
use super::*;
use crate::{agent::Card, interaction::Answers};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use uuid::Uuid;

#[derive(Serialize, Deserialize)]
struct Endpoint {
    id: Uuid,
    server: Uuid,
    client: Uuid,
}
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq)]
pub(crate) struct Summary {
    pub id: Uuid,
    pub root: PathBuf,
    pub topic: String,
    pub agent: String,
    pub write: bool,
    pub ask: bool,
    pub started: u64,
    pub status: Status,
}
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Status {
    Running,
    Approval,
    Form,
    Stopping,
}

#[derive(Serialize, Deserialize)]
pub(crate) enum Answer {
    Permission(bool),
    Form(Option<Answers>),
}
#[derive(Serialize, Deserialize)]
enum Query {
    Describe,
    Read {
        offset: usize,
        initial: bool,
        shown: Option<Uuid>,
    },
    Reply(Uuid, Answer),
}

#[derive(Deserialize)]
pub(crate) struct Update {
    pub question: Option<String>,
    pub text: String,
    pub current: Option<Uuid>,
    pub card: Option<Card>,
}
#[derive(Serialize)]
struct Slice<'a> {
    question: Option<&'a str>,
    text: &'a str,
    current: Option<Uuid>,
    card: Option<&'a Card>,
}

pub(super) struct State {
    meta: Summary,
    question: String,
    pub text: String,
    pub pending: Option<Card>,
    pub stopping: bool,
}
impl State {
    pub fn new(request: &Request, id: Uuid) -> Self {
        Self {
            meta: Summary::new(request, id),
            question: request.input.clone(),
            text: String::new(),
            pending: None,
            stopping: false,
        }
    }
    pub fn available(&mut self) -> bool {
        if self.pending.as_ref().is_some_and(Card::closed) {
            self.pending = None;
        }
        !self.stopping && self.pending.is_none()
    }
    fn respond(&mut self, q: Query) -> Result<Vec<u8>> {
        self.available();
        match q {
            Query::Describe => {
                self.meta.status = match &self.pending {
                    _ if self.stopping => Status::Stopping,
                    Some(Card::Approval(_)) => Status::Approval,
                    Some(Card::Form(_)) => Status::Form,
                    None => Status::Running,
                };
                Ok(serde_json::to_vec(&self.meta)?)
            }
            Query::Read {
                offset,
                initial,
                shown,
            } => {
                let text = self.text.get(offset..).context("无效偏移")?;
                let current = self.pending.as_ref().map(Card::id);
                Ok(serde_json::to_vec(&Slice {
                    question: initial.then_some(self.question.as_str()),
                    text: &text[..text.floor_char_boundary(64 * 1024)],
                    current,
                    card: self.pending.as_ref().filter(|_| current != shown),
                })?)
            }
            Query::Reply(id, answer) => {
                // Validate and consume under the same lock, including competing windows.
                let accepted = if !self.stopping
                    && self.pending.as_ref().is_some_and(|c| c.id() == id)
                {
                    match (self.pending.take(), answer) {
                        (Some(Card::Approval(a)), Answer::Permission(yes))
                            if !yes || a.allow == Some(true) =>
                        {
                            a.respond.send(if yes { a.allow } else { a.deny }).is_ok()
                        }
                        (Some(Card::Form(f)), Answer::Form(values)) => f.reply.send(values).is_ok(),
                        (card, _) => {
                            self.pending = card;
                            false
                        }
                    }
                } else {
                    false
                };
                Ok(serde_json::to_vec(&accepted)?)
            }
        }
    }
}

#[cfg(windows)]
fn name(id: Uuid) -> String {
    format!(r"\\.\pipe\forge-desk-{id}")
}
#[cfg(unix)]
fn name(id: Uuid) -> PathBuf {
    std::env::temp_dir().join(format!("fd-{id}.sock"))
}

async fn receive(stream: &mut (impl AsyncRead + Unpin)) -> Result<Vec<u8>> {
    let n = stream.read_u32().await? as usize;
    ensure!(n <= 10 * 1024 * 1024, "任务消息过长");
    let mut buf = vec![0; n];
    stream.read_exact(&mut buf).await?;
    Ok(buf)
}

async fn serve(
    mut stream: impl AsyncRead + AsyncWrite + Unpin,
    ep: &Endpoint,
    state: &Mutex<State>,
) -> Result<()> {
    stream.write_all(ep.server.as_bytes()).await?;
    let mut client = [0; 16];
    stream.read_exact(&mut client).await?;
    ensure!(client == *ep.client.as_bytes(), "无效连接");
    let query = serde_json::from_slice(&receive(&mut stream).await?)?;
    let bytes = state.lock().unwrap().respond(query)?;
    stream.write_u32(bytes.len().try_into()?).await?;
    stream.write_all(&bytes).await?;
    stream.flush().await?;
    // Windows closes a pipe with unread bytes discarded.
    let _ = stream.read_u8().await;
    Ok(())
}

pub(super) struct Listener {
    path: PathBuf,
    #[cfg(unix)]
    id: Uuid,
    task: tokio::task::JoinHandle<()>,
}
impl Drop for Listener {
    fn drop(&mut self) {
        self.task.abort();
        let _ = fs::remove_file(&self.path);
        #[cfg(unix)]
        let _ = fs::remove_file(name(self.id));
    }
}
impl Listener {
    pub fn bind(active: &Active, state: Arc<Mutex<State>>) -> Result<Self> {
        let id = active.id;
        let ep = Endpoint {
            id,
            server: Uuid::new_v4(),
            client: Uuid::new_v4(),
        };
        #[cfg(windows)]
        use tokio::net::windows::named_pipe::ServerOptions;
        #[cfg(windows)]
        let mut listener = ServerOptions::new()
            .reject_remote_clients(true)
            .first_pipe_instance(true)
            .create(name(id))?;
        #[cfg(unix)]
        let listener = tokio::net::UnixListener::bind(name(id))?;
        let path = active.path.with_extension("link");
        let mut tmp = tempfile::NamedTempFile::new_in(path.parent().context("无任务目录")?)?;
        serde_json::to_writer(&mut tmp, &ep)?;
        tmp.persist(&path)?;
        let task = tokio::spawn(async move {
            loop {
                #[cfg(windows)]
                let stream = {
                    if listener.connect().await.is_err() {
                        break;
                    }
                    let Ok(next) = ServerOptions::new()
                        .reject_remote_clients(true)
                        .create(name(id))
                    else {
                        break;
                    };
                    std::mem::replace(&mut listener, next)
                };
                #[cfg(unix)]
                let Ok((stream, _)) = listener.accept().await else {
                    break;
                };
                let _ =
                    tokio::time::timeout(Duration::from_secs(2), serve(stream, &ep, &state)).await;
            }
        });
        Ok(Self {
            path,
            task,
            #[cfg(unix)]
            id,
        })
    }
}

fn query<T: serde::de::DeserializeOwned>(ep: Endpoint, q: Query) -> Result<T> {
    // Each GPUI executor thread can service many snapshots. Reuse its I/O
    // driver instead of allocating a fresh event loop on every delta.
    thread_local! {
        static CLIENT:io::Result<tokio::runtime::Runtime>=tokio::runtime::Builder::new_current_thread().enable_all().build();
    }
    CLIENT.with(|runtime| {
        let rt = runtime.as_ref().map_err(|e| io::Error::from(e.kind()))?;
        rt.block_on(async {
            tokio::time::timeout(Duration::from_secs(2), async {
                #[cfg(windows)]
                let mut stream = loop {
                    match tokio::net::windows::named_pipe::ClientOptions::new().open(name(ep.id)) {
                        Ok(pipe) => break pipe,
                        // Another window is connecting to the previous instance.
                        Err(e) if e.raw_os_error() == Some(231) => {
                            tokio::time::sleep(Duration::from_millis(5)).await
                        }
                        Err(e) => return Err(e.into()),
                    }
                };
                #[cfg(unix)]
                let mut stream = tokio::net::UnixStream::connect(name(ep.id)).await?;
                let mut server = [0; 16];
                stream.read_exact(&mut server).await?;
                ensure!(server == *ep.server.as_bytes(), "任务来源不符");
                stream.write_all(ep.client.as_bytes()).await?;
                let bytes = serde_json::to_vec(&q)?;
                stream.write_u32(bytes.len().try_into()?).await?;
                stream.write_all(&bytes).await?;
                let reply = receive(&mut stream).await?;
                let _ = stream.write_u8(1).await;
                Ok(serde_json::from_slice(&reply)?)
            })
            .await?
        })
    })
}
impl Active {
    pub(crate) fn request_id(&self) -> String {
        self.id.to_string()
    }
    fn endpoint(&self) -> Result<Endpoint> {
        let ep: Endpoint = serde_json::from_slice(&fs::read(self.path.with_extension("link"))?)?;
        ensure!(ep.id == self.id, "任务已更换");
        Ok(ep)
    }
    pub(crate) fn read(&self, offset: usize, initial: bool, shown: Option<Uuid>) -> Result<Update> {
        query(
            self.endpoint()?,
            Query::Read {
                offset,
                initial,
                shown,
            },
        )
    }
    pub(crate) fn respond(&self, id: Uuid, answer: Answer) -> Result<bool> {
        query(self.endpoint()?, Query::Reply(id, answer))
    }
}
pub(crate) fn discover(db: &Path) -> Vec<Summary> {
    let mut found = Vec::new();
    let Ok(entries) = fs::read_dir(directory(db)) else {
        return found;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().is_none_or(|v| v != "link") {
            continue;
        }
        let Ok(bytes) = fs::read(&path) else { continue };
        let Ok(ep) = serde_json::from_slice::<Endpoint>(&bytes) else {
            continue;
        };
        let active = Active {
            path: path.with_extension(""),
            id: ep.id,
        };
        if active.running()
            && let Ok(meta) = query::<Summary>(ep, Query::Describe)
            && meta.id == active.id
            && session(db, &meta.root, &meta.topic) == active.path
        {
            found.push(meta);
        }
    }
    found.sort_by_key(|m| m.id);
    found
}

impl Summary {
    pub(crate) fn new(request: &Request, id: Uuid) -> Self {
        Self {
            id,
            root: request.cwd.clone(),
            topic: request.key.parts()[3].to_owned(),
            agent: request
                .acp
                .as_ref()
                .map_or_else(|| "Codex".into(), |a| a.agent.clone()),
            write: request.write || request.acp.is_some(),
            ask: request.ask,
            started: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs(),
            status: Status::Running,
        }
    }
    pub(crate) fn finished(&self, db: &Path) -> Option<crate::agent::Phase> {
        use crate::agent::Phase as Observed;
        let active = Active {
            path: session(db, &self.root, &self.topic),
            id: self.id,
        };
        if active.running() {
            return None;
        }
        Some(
            match Record::read(&active.path)
                .filter(|r| r.id == self.id.to_string())
                .map(|r| r.phase)
            {
                Some(Phase::Done) => Observed::Completed,
                Some(Phase::Cancelled) => Observed::Cancelled,
                _ => Observed::CheckReceipt,
            },
        )
    }
}
