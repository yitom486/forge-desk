//! Per-turn local endpoint. No prompt, event, approval or answer is spooled.
//! The two random capabilities authenticate each direction independently.
use super::*;
use crate::ipc::{self, Endpoint, query};
use crate::{agent::Card, interaction::Answers};
use std::sync::{Arc, Mutex};
use uuid::Uuid;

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
    #[serde(default)]
    pub activity: crate::agent::Activity,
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
#[derive(Serialize, Deserialize, Clone)]
pub(crate) struct ToolSnapshot {
    pub id: String,
    pub label: String,
    /// 0 = Running, 1 = Done, 2 = Failed, 3 = Unconfirmed
    pub state: u8,
    pub files: Option<usize>,
    #[serde(default)]
    pub details: turnforge::ToolDetails,
}

#[derive(Serialize, Deserialize)]
enum Query {
    Describe,
    Read {
        offset: usize,
        #[serde(default)]
        thought_offset: usize,
        initial: bool,
        shown: Option<Uuid>,
    },
    Reply(Uuid, Answer),
}

#[derive(Deserialize)]
pub(crate) struct Update {
    pub question: Option<String>,
    pub text: String,
    #[serde(default)]
    pub thought: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub tools: Vec<ToolSnapshot>,
    pub current: Option<Uuid>,
    pub card: Option<Card>,
}
#[derive(Serialize)]
struct Slice<'a> {
    question: Option<&'a str>,
    text: &'a str,
    thought: &'a str,
    title: Option<&'a str>,
    tools: &'a [ToolSnapshot],
    current: Option<Uuid>,
    card: Option<&'a Card>,
}

pub(super) struct State {
    pub(super) meta: Summary,
    pub question: String,
    pub text: String,
    pub thought: String,
    pub title: Option<String>,
    pub tools: Vec<ToolSnapshot>,
    pub pending: Option<Card>,
    pub stopping: bool,
}
impl State {
    pub fn new(request: &Request, id: Uuid) -> Self {
        let question = request
            .attachment
            .as_ref()
            .map(|a| a.receipt(&request.input))
            .unwrap_or_else(|| request.input.clone());
        Self {
            meta: Summary::new(request, id),
            question,
            text: String::new(),
            thought: String::new(),
            title: None,
            tools: Vec::new(),
            pending: None,
            stopping: false,
        }
    }
    pub fn update_report(&mut self, report: &crate::report::Report) {
        self.tools = report
            .steps
            .iter()
            .map(|step| ToolSnapshot {
                id: format!("step-{}", step.number),
                label: step.label.clone(),
                state: match step.state {
                    crate::report::State::Running => 0,
                    crate::report::State::Done => 1,
                    crate::report::State::Failed => 2,
                    crate::report::State::Unconfirmed => 3,
                },
                files: step.files,
                details: step.details.clone(),
            })
            .collect();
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
                thought_offset,
                initial,
                shown,
            } => {
                let text = self.text.get(offset..).context("无效偏移")?;
                let thought = self.thought.get(thought_offset..).unwrap_or("");
                let current = self.pending.as_ref().map(Card::id);
                Ok(serde_json::to_vec(&Slice {
                    question: initial.then_some(self.question.as_str()),
                    text: &text[..text.floor_char_boundary(64 * 1024)],
                    thought: &thought[..thought.floor_char_boundary(16 * 1024)],
                    title: self.title.as_deref(),
                    tools: &self.tools,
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

pub(super) fn listen(active: &Active, state: Arc<Mutex<State>>) -> Result<ipc::Listener> {
    ipc::Listener::bind(
        active.path.with_extension("link"),
        active.id,
        move |query| state.lock().unwrap().respond(query),
    )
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
    #[cfg(test)]
    pub(crate) fn read(&self, offset: usize, initial: bool, shown: Option<Uuid>) -> Result<Update> {
        self.read_with_thought(offset, 0, initial, shown)
    }
    pub(crate) fn read_with_thought(
        &self,
        offset: usize,
        thought_offset: usize,
        initial: bool,
        shown: Option<Uuid>,
    ) -> Result<Update> {
        query(
            self.endpoint()?,
            Query::Read {
                offset,
                thought_offset,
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
            activity: Default::default(),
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
