mod editor;
use super::*;
use crate::{
    attachment::Attachments,
    media_cache::{self, AttachmentRef},
};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    io::Write,
    sync::{Mutex, OnceLock},
};

fn local_queue_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

fn local_queue_path(db: &Path) -> PathBuf {
    db.with_file_name("local-queue.json")
}

fn local_queue_key(root: &Path, topic: &str) -> String {
    format!(
        "{}:{}",
        crate::library::scope(root),
        crate::library::scope(Path::new(topic))
    )
}

#[derive(Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
struct PersistedLocalQueues {
    entries: BTreeMap<String, Vec<LocalQueued>>,
}

fn read_persisted_queues(db: &Path) -> anyhow::Result<PersistedLocalQueues> {
    match std::fs::read(local_queue_path(db)) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(PersistedLocalQueues::default()),
        Err(e) => Err(e.into()),
    }
}

fn write_persisted_queues(db: &Path, store: &PersistedLocalQueues) -> anyhow::Result<()> {
    let path = local_queue_path(db);
    if store.entries.is_empty() {
        return match std::fs::remove_file(path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
            _ => Ok(()),
        };
    }
    let mut tmp = tempfile::NamedTempFile::new_in(db.parent().unwrap_or(Path::new(".")))?;
    serde_json::to_writer(&mut tmp, store)?;
    tmp.flush()?;
    tmp.persist(path)?;
    Ok(())
}

pub(crate) fn save_local_queue(
    db: &Path,
    root: &Path,
    topic: &str,
    items: &[LocalQueued],
) -> anyhow::Result<()> {
    let _guard = local_queue_lock().lock().unwrap_or_else(|e| e.into_inner());
    let mut store = read_persisted_queues(db)?;
    let k = local_queue_key(root, topic);
    if items.is_empty() {
        store.entries.remove(&k);
    } else {
        store.entries.insert(k, items.to_vec());
    }
    write_persisted_queues(db, &store)
}

pub(crate) fn load_local_queue(db: &Path, root: &Path, topic: &str) -> Vec<LocalQueued> {
    let _guard = local_queue_lock().lock().unwrap_or_else(|e| e.into_inner());
    let store = read_persisted_queues(db).unwrap_or_default();
    store
        .entries
        .get(&local_queue_key(root, topic))
        .cloned()
        .unwrap_or_default()
}

pub(crate) fn persisted_pinned_hashes(db: &Path) -> HashSet<String> {
    let mut out = HashSet::new();
    if db.is_file()
        && let Ok(tails) = turnforge::Harness::open(db).and_then(|ledger| {
            ledger.queued_receipt_tails("local", turnforge::Channel::Topic, "media-")
        })
    {
        for tail in tails {
            out.extend(
                media_cache::parse_question_attachments(&tail)
                    .1
                    .into_iter()
                    .map(|item| item.sha256),
            );
        }
    }
    let _guard = local_queue_lock().lock().unwrap_or_else(|e| e.into_inner());
    let store = read_persisted_queues(db).unwrap_or_default();
    for items in store.entries.values() {
        for item in items {
            for media in &item.attachments {
                out.insert(media.sha256.clone());
            }
        }
    }
    out
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct CachedMediaItem {
    pub(crate) name: String,
    pub(crate) mime: String,
    pub(crate) bytes: u64,
    pub(crate) sha256: String,
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub(crate) struct LocalQueued {
    pub(crate) text: String,
    #[serde(default)]
    pub(crate) attachments: Vec<CachedMediaItem>,
    #[serde(skip)]
    pub(crate) authorized: bool,
}

impl LocalQueued {
    pub(crate) fn title(&self) -> String {
        self.text
            .trim()
            .lines()
            .next()
            .unwrap_or("")
            .chars()
            .take(40)
            .collect()
    }
}

/// Explicit state machine for interrupting an active turn to either send a replacement
/// immediately ("插队发送") or restore the active turn into the composer ("停止并编辑").
#[derive(Clone, Default)]
pub(crate) enum PendingInterrupt {
    #[default]
    None,
    Send {
        text: String,
        attachments: Option<Attachments>,
    },
    Edit {
        text: String,
        attachments: Vec<AttachmentRef>,
    },
}

impl PendingInterrupt {
    pub(crate) fn is_none(&self) -> bool {
        matches!(self, Self::None)
    }

    pub(crate) fn is_send(&self) -> bool {
        matches!(self, Self::Send { .. })
    }
}

/// The durable text queue lives in TurnForge. Media-carrying follow-ups and
/// window-local editing state live in `local` and `texts` until dispatched.
#[derive(Default)]
pub(crate) struct Queue {
    editor: editor::Editor,
    last_write: Option<tokio::sync::oneshot::Receiver<()>>,
    pub editing: bool,
    pub reload_after: Option<bool>,
    pub paused: bool,
    pub steering: bool,
    pub expanded: bool,
    pub local: Vec<LocalQueued>,
    pub interrupt: PendingInterrupt,
    authorized: HashSet<String>,
    titles: HashMap<String, String>,
    texts: HashMap<String, String>,
}

impl Queue {
    pub(crate) fn pinned_hashes(&self) -> HashSet<String> {
        let mut hashes = HashSet::new();
        for item in &self.local {
            for media in &item.attachments {
                hashes.insert(media.sha256.clone());
            }
        }
        if let PendingInterrupt::Send {
            attachments: Some(batch),
            ..
        } = &self.interrupt
        {
            for item in &batch.0 {
                hashes.insert(item.snapshot.info().sha256.clone());
            }
        }
        hashes
    }

    pub(crate) fn pause_all(&mut self) {
        self.paused = true;
        for item in &mut self.local {
            item.authorized = false;
        }
    }

    pub(crate) fn restore_local(&mut self, db: &Path, root: &Path, topic: &str) {
        let restored = load_local_queue(db, root, topic);
        if !restored.is_empty() {
            self.local = restored;
            // Restored queued work stays paused until explicitly resumed.
            self.paused = true;
        }
    }

    pub(crate) fn authorize_all(&mut self, sqlite_ids: &[String]) {
        self.authorized.extend(sqlite_ids.iter().cloned());
        for item in &mut self.local {
            item.authorized = true;
        }
    }
}

impl Desk {
    fn persist_local_queue(&mut self, cx: &Context<Self>) {
        let Some(ws) = &self.workspace else { return };
        let db = self.db.clone();
        let root = ws.root.clone();
        let topic = self.selected.clone();
        let items = self.queue.local.clone();
        let (done, wait) = tokio::sync::oneshot::channel();
        let previous = self.queue.last_write.replace(wait);
        cx.background_spawn(async move {
            if let Some(previous) = previous {
                let _ = previous.await;
            }
            let _ = save_local_queue(&db, &root, &topic, &items);
            let _ = done.send(());
        })
        .detach();
    }

    pub(crate) fn has_queued(&self) -> bool {
        !self.data.queued.is_empty() || !self.queue.local.is_empty()
    }

    pub(crate) fn total_queued(&self) -> usize {
        self.data.queued.len() + self.queue.local.len()
    }

    pub(crate) fn enqueue_draft(
        &mut self,
        input: String,
        attachment: Option<Attachments>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.total_queued() >= 32 {
            self.notice = Some("队列已满，最多排队 32 条。".into());
            cx.notify();
            return;
        }
        // Pure text goes to TurnForge's durable SQLite FIFO when no local media items sit ahead.
        if attachment.is_none() && self.queue.local.is_empty() {
            self.edit_queue(Some(input), w, cx);
            return;
        }
        let mut media_refs = Vec::new();
        if let Some(batch) = attachment {
            cx.update_default_global::<media_cache::Thumbnails, _>(|thumbs, _| {
                for item in &batch.0 {
                    let info = item.snapshot.info();
                    media_refs.push(CachedMediaItem {
                        name: item.name.clone(),
                        mime: item.mime.to_owned(),
                        bytes: info.bytes as u64,
                        sha256: info.sha256.clone(),
                    });
                    if let Some(preview) = item.preview.clone() {
                        thumbs.put(info.sha256.clone(), preview);
                    }
                }
            });
            let db = self.db.clone();
            let mut pinned = self.queue.pinned_hashes();
            for item in &media_refs {
                pinned.insert(item.sha256.clone());
            }
            let (done, wait) = tokio::sync::oneshot::channel();
            let previous = self.queue.last_write.replace(wait);
            cx.background_spawn(async move {
                if let Some(previous) = previous {
                    let _ = previous.await;
                }
                media_cache::store_batch(&db, &batch, &pinned);
                let _ = done.send(());
            })
            .detach();
        }
        self.queue.local.push(LocalQueued {
            text: input.clone(),
            attachments: media_refs,
            authorized: true,
        });
        self.persist_local_queue(cx);
        if self.input.read(cx).value().as_ref() == input.as_str() {
            self.input.update(cx, |i, cx| i.set_value("", w, cx));
            self.save_text(String::new(), cx);
        }
        self.attachment = None;
        self.notice = None;
        if self.job.is_none() && !self.queue.paused {
            self.next(cx);
        }
        cx.notify();
    }

    pub(crate) fn edit_queue(
        &mut self,
        add: Option<String>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(id) = self.data.queued.first().cloned()
            && add.is_none()
        {
            self.remove_sqlite_queued(id, w, cx);
            return;
        }
        if self.queue.editing {
            return;
        }
        let Some(input) = add else {
            if !self.queue.local.is_empty() {
                self.queue.local.remove(0);
                self.persist_local_queue(cx);
                cx.notify();
            }
            return;
        };
        if self.queue.editing || self.loading || self.cancelling {
            return;
        }
        let Some(ws) = &self.workspace else {
            return;
        };
        if self.total_queued() >= 32 {
            self.notice = Some("队列已满，最多排队 32 条。".into());
            cx.notify();
            return;
        }
        let key = ws.key(&self.selected);
        let db = self.db.clone();
        let profile = self.profile().cloned();
        let workspace = ws.clone();
        let grant = crate::project_env::for_session(cx, &ws.root, &self.selected);
        let id = Uuid::new_v4().to_string();
        let request = id.clone();
        self.queue.editing = true;
        let task = cx.background_spawn(async move {
            let p = profile.ok_or_else(|| anyhow::anyhow!("无法找到原智能体"))?;
            let program = p
                .program
                .clone()
                .ok_or_else(|| anyhow::anyhow!("未检测到原智能体"))?;
            let mut queued = agent::Request::for_profile(
                &p,
                program,
                db,
                &workspace,
                key.parts()[3],
                request,
                input.clone(),
            );
            queued.apply_project(grant.as_ref())?;
            queued.enqueue()?;
            Ok::<_, anyhow::Error>(input)
        });
        cx.spawn_in(w, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |s, w, cx| {
                s.queue.editing = false;
                match result {
                    Ok(input) => {
                        let title = input
                            .trim()
                            .lines()
                            .next()
                            .unwrap_or("")
                            .chars()
                            .take(40)
                            .collect();
                        s.queue.titles.insert(id.clone(), title);
                        s.queue.texts.insert(id.clone(), input.clone());
                        s.queue.authorized.insert(id.clone());
                        s.data.queued.push(id);
                        if s.input.read(cx).value().as_ref() == input.as_str() {
                            s.input.update(cx, |i, cx| i.set_value("", w, cx));
                            s.save_text(String::new(), cx);
                        }
                    }
                    Err(e) => {
                        s.queue.paused = true;
                        s.notice = Some(format!("队列操作失败 · {e}"));
                    }
                }
                if let Some(completed) = s.queue.reload_after.take() {
                    s.reload(completed, cx);
                } else if s.job.is_none() {
                    s.reload(false, cx);
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn remove_sqlite_queued(&mut self, id: String, w: &mut Window, cx: &mut Context<Self>) {
        if self.queue.editing || self.loading || self.cancelling {
            return;
        }
        let Some(ws) = &self.workspace else {
            return;
        };
        let key = ws.key(&self.selected);
        let db = self.db.clone();
        let request = id.clone();
        self.queue.editing = true;
        let task = cx.background_spawn(async move {
            turnforge::Harness::open(db)?.cancel_queued(&key, &request)?;
            Ok::<_, anyhow::Error>(())
        });
        cx.spawn_in(w, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |s, _, cx| {
                s.queue.editing = false;
                match result {
                    Ok(()) => {
                        s.data.queued.retain(|v| v != &id);
                        s.queue.titles.remove(&id);
                        s.queue.texts.remove(&id);
                        s.queue.authorized.remove(&id);
                    }
                    Err(e) => {
                        s.queue.paused = true;
                        s.notice = Some(format!("移除队列项失败 · {e}"));
                    }
                }
                if let Some(completed) = s.queue.reload_after.take() {
                    s.reload(completed, cx);
                } else if s.job.is_none() {
                    s.reload(false, cx);
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn promote_queued(&mut self, global_index: usize, w: &mut Window, cx: &mut Context<Self>) {
        let sql_len = self.data.queued.len();
        if global_index == 0 || self.queue.editing || self.loading || self.cancelling {
            return;
        }
        if global_index >= sql_len {
            let local_ix = global_index - sql_len;
            if local_ix >= self.queue.local.len() {
                return;
            }
            if sql_len == 0 {
                let item = self.queue.local.remove(local_ix);
                self.queue.local.insert(0, item);
                self.persist_local_queue(cx);
                cx.notify();
                return;
            }
            // Migrating SQLite items behind a promoted media item preserves exact order
            // without hitting TurnForge's queued-row guard on direct attachment send.
            if !self
                .data
                .queued
                .iter()
                .all(|id| self.queue.texts.contains_key(id))
            {
                self.notice = Some("队列前面存在重启前保存的纯文本任务，暂不支持跨层置顶。".into());
                cx.notify();
                return;
            }
            let Some(ws) = &self.workspace else { return };
            let key = ws.key(&self.selected);
            let db = self.db.clone();
            let ids = self.data.queued.clone();
            self.queue.editing = true;
            let task = cx.background_spawn(async move {
                let mut ledger = turnforge::Harness::open(db)?;
                for id in &ids {
                    ledger.cancel_queued(&key, id)?;
                }
                Ok::<_, anyhow::Error>(ids)
            });
            cx.spawn_in(w, async move |this, cx| {
                let result = task.await;
                let _ = this.update_in(cx, |s, _, cx| {
                    s.queue.editing = false;
                    match result {
                        Ok(ids) => {
                            let mut migrated = Vec::with_capacity(ids.len());
                            for id in ids {
                                s.data.queued.retain(|v| v != &id);
                                s.queue.titles.remove(&id);
                                let auth = s.queue.authorized.remove(&id);
                                if let Some(text) = s.queue.texts.remove(&id) {
                                    migrated.push(LocalQueued {
                                        text,
                                        attachments: Vec::new(),
                                        authorized: auth,
                                    });
                                }
                            }
                            if local_ix < s.queue.local.len() {
                                let promoted = s.queue.local.remove(local_ix);
                                let mut combined =
                                    Vec::with_capacity(1 + migrated.len() + s.queue.local.len());
                                combined.push(promoted);
                                combined.extend(migrated);
                                combined.append(&mut s.queue.local);
                                s.queue.local = combined;
                            } else {
                                migrated.append(&mut s.queue.local);
                                s.queue.local = migrated;
                            }
                            s.persist_local_queue(cx);
                        }
                        Err(e) => {
                            s.notice = Some(format!("置顶失败 · {e}"));
                        }
                    }
                    if let Some(completed) = s.queue.reload_after.take() {
                        s.reload(completed, cx);
                    }
                    cx.notify();
                });
            })
            .detach();
            cx.notify();
            return;
        }
        // Promoting one SQLite item ahead of earlier SQLite items: re-enqueue in new order.
        if !self
            .data
            .queued
            .iter()
            .all(|id| self.queue.texts.contains_key(id))
        {
            self.notice = Some("存在重启前保存的排队项，暂不支持调整其顺序。".into());
            cx.notify();
            return;
        }
        let Some(ws) = &self.workspace else { return };
        let Some(profile) = self.profile().cloned() else {
            return;
        };
        let Some(program) = profile.program.clone() else {
            return;
        };
        let key = ws.key(&self.selected);
        let db = self.db.clone();
        let workspace = ws.clone();
        let grant = crate::project_env::for_session(cx, &ws.root, &self.selected);
        let mut reordered_ids = self.data.queued.clone();
        let chosen = reordered_ids.remove(global_index);
        reordered_ids.insert(0, chosen);
        let items: Vec<(String, String, bool)> = reordered_ids
            .iter()
            .filter_map(|id| {
                Some((
                    id.clone(),
                    self.queue.texts.get(id)?.clone(),
                    self.queue.authorized.contains(id),
                ))
            })
            .collect();
        let old_ids = self.data.queued.clone();
        self.queue.editing = true;
        let task = cx.background_spawn(async move {
            let mut ledger = turnforge::Harness::open(&db)?;
            for id in &old_ids {
                ledger.cancel_queued(&key, id)?;
            }
            drop(ledger);
            let mut inserted = Vec::with_capacity(items.len());
            for (_, text, auth) in items {
                let new_id = Uuid::new_v4().to_string();
                let mut req = agent::Request::for_profile(
                    &profile,
                    program.clone(),
                    db.clone(),
                    &workspace,
                    key.parts()[3],
                    new_id.clone(),
                    text.clone(),
                );
                req.apply_project(grant.as_ref())?;
                req.enqueue()?;
                inserted.push((new_id, text, auth));
            }
            Ok::<_, anyhow::Error>(inserted)
        });
        cx.spawn_in(w, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |s, _, cx| {
                s.queue.editing = false;
                match result {
                    Ok(inserted) => {
                        s.data.queued.clear();
                        s.queue.titles.clear();
                        s.queue.texts.clear();
                        s.queue.authorized.clear();
                        for (id, text, auth) in inserted {
                            let title = text
                                .trim()
                                .lines()
                                .next()
                                .unwrap_or("")
                                .chars()
                                .take(40)
                                .collect();
                            s.queue.titles.insert(id.clone(), title);
                            s.queue.texts.insert(id.clone(), text);
                            if auth {
                                s.queue.authorized.insert(id.clone());
                            }
                            s.data.queued.push(id);
                        }
                    }
                    Err(e) => {
                        s.queue.paused = true;
                        s.notice = Some(format!("调整队列顺序失败 · {e}"));
                        s.reload(false, cx);
                    }
                }
                if let Some(completed) = s.queue.reload_after.take() {
                    s.reload(completed, cx);
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(crate) fn interrupt_send_draft(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.job.is_none()
            || self.finalizing()
            || self.submit_blocked()
            || !self.active_surface().is_transcript()
        {
            return;
        }
        let text = self.input.read(cx).value().to_string();
        if text.trim().is_empty() {
            self.input.update(cx, |i, cx| i.focus(w, cx));
            return;
        }
        if text.len() > 1024 * 1024 {
            self.notice = Some("单次输入最多 1 MiB，请改用工作区内的文件路径。".into());
            cx.notify();
            return;
        }
        let attachment = self.attachment.take();
        if self.input.read(cx).value().as_ref() == text.as_str() {
            self.input.update(cx, |i, cx| i.set_value("", w, cx));
            self.save_text(String::new(), cx);
        }
        self.arm_interrupt_send(text, attachment, cx);
    }

    fn arm_interrupt_send(
        &mut self,
        text: String,
        attachments: Option<Attachments>,
        cx: &mut Context<Self>,
    ) {
        if self.job.is_none() {
            return;
        }
        self.queue.interrupt = PendingInterrupt::Send { text, attachments };
        self.notice = Some("正在停止当前轮次，确认停止后将自动发送插队消息…".into());
        self.cancel_turn(cx);
    }

    fn interrupt_send_queued(
        &mut self,
        global_index: usize,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.job.is_none() || self.finalizing() || self.submit_blocked() {
            return;
        }
        let sql_len = self.data.queued.len();
        if global_index < sql_len {
            let id = self.data.queued[global_index].clone();
            let Some(text) = self.queue.texts.get(&id).cloned() else {
                return;
            };
            let Some(ws) = &self.workspace else { return };
            let key = ws.key(&self.selected);
            let db = self.db.clone();
            let request = id.clone();
            self.queue.editing = true;
            let task = cx.background_spawn(async move {
                turnforge::Harness::open(db)?.cancel_queued(&key, &request)?;
                Ok::<_, anyhow::Error>(())
            });
            cx.spawn_in(w, async move |this, cx| {
                let result = task.await;
                let _ = this.update_in(cx, |s, _, cx| {
                    s.queue.editing = false;
                    if result.is_ok() {
                        s.data.queued.retain(|v| v != &id);
                        s.queue.titles.remove(&id);
                        s.queue.texts.remove(&id);
                        s.queue.authorized.remove(&id);
                        if s.job.is_some() {
                            s.arm_interrupt_send(text, None, cx);
                        } else {
                            s.launch_with_attachments(text, None, None, cx);
                        }
                    } else if let Err(e) = result {
                        s.notice = Some(format!("插队发送失败 · {e}"));
                    }
                    cx.notify();
                });
            })
            .detach();
            cx.notify();
            return;
        }
        let local_ix = global_index - sql_len;
        if local_ix >= self.queue.local.len() {
            return;
        }
        let item = self.queue.local.remove(local_ix);
        self.persist_local_queue(cx);
        if item.attachments.is_empty() {
            self.arm_interrupt_send(item.text, None, cx);
            return;
        }
        let db = self.db.clone();
        let media_items = item.attachments.clone();
        let text = item.text.clone();
        let key = self.current_session_key();
        self.queue.editing = true;
        let load = cx.background_spawn(async move { load_batch_from_cache(&db, &media_items) });
        cx.spawn_in(w, async move |this, cx| {
            let loaded = load.await;
            let _ = this.update_in(cx, |s, _, cx| {
                s.queue.editing = false;
                if s.current_session_key() != key {
                    return;
                }
                match loaded {
                    Ok(batch) => {
                        if s.job.is_some() {
                            s.arm_interrupt_send(text, Some(batch), cx);
                        } else {
                            s.launch_with_attachments(text, None, Some(batch), cx);
                        }
                    }
                    Err(e) => {
                        s.queue.local.insert(0, item);
                        s.persist_local_queue(cx);
                        s.notice = Some(format!("无法读取排队附件缓存 · {e}"));
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(crate) fn stop_and_edit_active(&mut self, cx: &mut Context<Self>) {
        if self.job.is_none() || self.finalizing() || self.cancelling || self.queue.editing {
            return;
        }
        let (body, attachments) = media_cache::parse_question_attachments(&self.question);
        self.queue.interrupt = PendingInterrupt::Edit {
            text: body.to_owned(),
            attachments,
        };
        self.notice = Some("正在停止当前轮次，停止后将回填到输入框…".into());
        self.cancel_turn(cx);
    }

    pub(crate) fn settle_pending_interrupt(&mut self, cx: &mut Context<Self>) {
        let pending = std::mem::take(&mut self.queue.interrupt);
        match pending {
            PendingInterrupt::None => {}
            PendingInterrupt::Edit { text, attachments } => {
                let current_empty = self.input.read(cx).value().is_empty();
                let window = self.window;
                let desk = cx.weak_entity();
                if current_empty && !text.is_empty() {
                    let restored = text.clone();
                    cx.defer(move |cx| {
                        let _ = window.update(cx, |_, w, cx| {
                            let _ = desk.update(cx, |s, cx| {
                                if s.input.read(cx).value().is_empty() {
                                    s.input.update(cx, |i, cx| {
                                        i.set_value(restored.clone(), w, cx);
                                        i.focus(w, cx);
                                    });
                                    s.save_text(restored, cx);
                                }
                            });
                        });
                    });
                }
                if !attachments.is_empty() && self.attachment.is_none() {
                    let cached: Vec<CachedMediaItem> = attachments
                        .into_iter()
                        .map(|a| CachedMediaItem {
                            name: a.display_title(),
                            mime: a.mime,
                            bytes: a.bytes,
                            sha256: a.sha256,
                        })
                        .collect();
                    self.restore_cached_attachments(cached, cx);
                }
            }
            PendingInterrupt::Send { text, attachments } => {
                if self.data.pending || self.job.is_some() || self.data.background.is_some() {
                    // Safety invariant: never auto-send when cancellation was unconfirmed.
                    self.restore_interrupted_draft(text, attachments, cx);
                    self.notice =
                        Some("上一轮停止未确认，已取消插队发送并保留草稿，请先核对回执。".into());
                    return;
                }
                if !self.data.queued.is_empty() {
                    // Move known SQLite items behind our interrupt send or hold draft safely.
                    if self
                        .data
                        .queued
                        .iter()
                        .all(|id| self.queue.texts.contains_key(id))
                    {
                        self.migrate_sqlite_and_launch(text, attachments, cx);
                    } else {
                        self.restore_interrupted_draft(text, attachments, cx);
                        self.notice = Some(
                            "存在重启前保留的排队项，已取消自动插队并保留草稿，请先清空或继续队列。"
                                .into(),
                        );
                    }
                    return;
                }
                self.launch_with_attachments(text, None, attachments, cx);
            }
        }
    }

    fn restore_interrupted_draft(
        &mut self,
        text: String,
        attachments: Option<Attachments>,
        cx: &mut Context<Self>,
    ) {
        if self.attachment.is_none() {
            self.attachment = attachments;
        }
        let window = self.window;
        let desk = cx.weak_entity();
        cx.defer(move |cx| {
            let _ = window.update(cx, |_, w, cx| {
                let _ = desk.update(cx, |s, cx| {
                    if s.input.read(cx).value().is_empty() {
                        s.input.update(cx, |i, cx| {
                            i.set_value(text.clone(), w, cx);
                            i.focus(w, cx);
                        });
                        s.save_text(text, cx);
                    }
                });
            });
        });
    }

    fn migrate_sqlite_and_launch(
        &mut self,
        text: String,
        attachments: Option<Attachments>,
        cx: &mut Context<Self>,
    ) {
        let Some(ws) = &self.workspace else { return };
        let key = ws.key(&self.selected);
        let session_key = (ws.root.clone(), self.selected.clone());
        let db = self.db.clone();
        let ids = self.data.queued.clone();
        self.queue.editing = true;
        let task = cx.background_spawn(async move {
            let mut ledger = turnforge::Harness::open(db)?;
            for id in &ids {
                ledger.cancel_queued(&key, id)?;
            }
            Ok::<_, anyhow::Error>(ids)
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |s, cx| {
                s.queue.editing = false;
                if !s.is_current_session(&session_key) {
                    return;
                }
                match result {
                    Ok(ids) => {
                        let mut migrated = Vec::with_capacity(ids.len());
                        for id in ids {
                            s.data.queued.retain(|v| v != &id);
                            s.queue.titles.remove(&id);
                            let auth = s.queue.authorized.remove(&id);
                            if let Some(q_text) = s.queue.texts.remove(&id) {
                                migrated.push(LocalQueued {
                                    text: q_text,
                                    attachments: Vec::new(),
                                    authorized: auth,
                                });
                            }
                        }
                        migrated.append(&mut s.queue.local);
                        s.queue.local = migrated;
                        s.persist_local_queue(cx);
                        s.launch_with_attachments(text, None, attachments, cx);
                    }
                    Err(e) => {
                        s.restore_interrupted_draft(text, attachments, cx);
                        s.notice = Some(format!("插队发送失败 · {e}"));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn restore_cached_attachments(&mut self, items: Vec<CachedMediaItem>, cx: &mut Context<Self>) {
        let db = self.db.clone();
        let key = self.current_session_key();
        let task = cx.background_spawn(async move { load_batch_from_cache(&db, &items) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |s, cx| {
                if s.current_session_key() != key {
                    return;
                }
                match result {
                    Ok(batch) if !batch.0.is_empty() => {
                        if s.attachment.is_none() {
                            s.attachment = Some(batch);
                        }
                    }
                    Err(_) => {
                        s.notice = Some("部分附件缓存已过期，仅恢复了文字内容。".into());
                    }
                    _ => {}
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn next(&mut self, cx: &mut Context<Self>) {
        if self.agents.draft_options.loading()
            || self.job.is_some()
            || self.cancelling
            || self.queue.paused
            || self.queue.editing
            || self.loading
            || self.data.pending
        {
            return;
        }
        if let Some(id) = self.data.queued.first().cloned() {
            if !self.queue.authorized.remove(&id) {
                self.queue.paused = true;
                return;
            }
            if id.starts_with("media-") {
                self.dispatch_cached(editor::Target::Sql(id), cx);
                return;
            }
            let title = self
                .queue
                .titles
                .remove(&id)
                .unwrap_or_else(|| "正在读取排队任务…".into());
            self.queue.texts.remove(&id);
            self.launch(title, Some(id.clone()), cx);
            if self.job.is_some() {
                self.data.queued.retain(|key| key != &id);
            } else {
                self.queue.paused = true;
            }
            return;
        }
        let Some(first) = self.queue.local.first() else {
            return;
        };
        if !first.authorized {
            self.queue.paused = true;
            return;
        }
        self.dispatch_cached(editor::Target::Local(0), cx);
    }

    pub(super) fn queue_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let total = self.total_queued();
        let (first_title, first_media) = if let Some(first) = self.data.queued.first() {
            (
                self.queue.titles.get(first).cloned().unwrap_or_else(|| {
                    format!("已保存 · {}", first.chars().take(8).collect::<String>())
                }),
                0usize,
            )
        } else if let Some(first) = self.queue.local.first() {
            (first.title(), first.attachments.len())
        } else {
            (String::new(), 0)
        };
        let summary = if first_media > 0 {
            format!("队列 {total} · {first_title}（含 {first_media} 个附件）")
        } else {
            format!("队列 {total} · {first_title}")
        };
        let disabled = self.queue.editing || self.loading || self.cancelling || self.picking;
        let expanded = self.queue.expanded;
        let busy = self.job.is_some() && !self.finalizing();
        let sql_len = self.data.queued.len();

        v_flex()
            .w_full()
            .gap_1()
            .rounded_lg()
            .bg(rgb(palette().surface))
            .border_1()
            .border_color(rgb(palette().border))
            .px_2()
            .py_1()
            .text_size(px(12.))
            .child(
                h_flex()
                    .gap_1()
                    .w_full()
                    .child(
                        Button::new("toggle-queue")
                            .small()
                            .ghost()
                            .icon(if expanded {
                                I::ChevronDown
                            } else {
                                I::ChevronRight
                            })
                            .on_click(cx.listener(|s, _, _, cx| {
                                s.queue.expanded = !s.queue.expanded;
                                s.notify_composer(cx);
                            })),
                    )
                    .child(
                        div()
                            .id("queue-summary")
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .cursor_pointer()
                            .child(summary)
                            .on_click(cx.listener(|s, _, _, cx| {
                                s.queue.expanded = !s.queue.expanded;
                                s.notify_composer(cx);
                            })),
                    )
                    .child(
                        Button::new("resume")
                            .small()
                            .ghost()
                            .disabled(disabled || self.data.pending)
                            .label(if self.queue.paused || self.job.is_none() {
                                "继续队列"
                            } else {
                                "暂停队列"
                            })
                            .tooltip("按当前会话的模型和权限依次执行，失败或切换会话后暂停")
                            .on_click(cx.listener(|s, _, _, cx| {
                                if s.job.is_some() && !s.queue.paused {
                                    s.queue.paused = true;
                                } else {
                                    s.queue.paused = false;
                                    let ids = s.data.queued.clone();
                                    s.queue.authorize_all(&ids);
                                    s.next(cx);
                                }
                                cx.notify();
                            })),
                    )
                    .when(!expanded, |el| {
                        el.child(
                            Button::new("dequeue")
                                .small()
                                .ghost()
                                .disabled(disabled)
                                .label("移除首条")
                                .on_click(cx.listener(|s, _, w, cx| s.edit_queue(None, w, cx))),
                        )
                    }),
            )
            .when(expanded, |el| {
                let mut list = v_flex()
                    .id("queue-list")
                    .max_h(px(184.))
                    .overflow_y_scroll()
                    .gap_1()
                    .pt_1()
                    .border_t_1()
                    .border_color(rgb(palette().border));
                for (ix, id) in self.data.queued.iter().enumerate() {
                    let known = self.queue.texts.contains_key(id);
                    let title = self.queue.titles.get(id).cloned().unwrap_or_else(|| {
                        format!("已保存 · {}", id.chars().take(8).collect::<String>())
                    });
                    let id_edit = id.clone();
                    let id_del = id.clone();
                    list = list.child(
                        h_flex()
                            .w_full()
                            .gap_1()
                            .px_1()
                            .py_1()
                            .rounded_md()
                            .bg(rgb(palette().background))
                            .child(
                                div()
                                    .w(px(22.))
                                    .text_color(rgb(palette().muted))
                                    .child(format!("#{}", ix + 1)),
                            )
                            .child(div().flex_1().min_w_0().truncate().child(title))
                            .map(|row| {
                                row.child(
                                    Button::new(("queue-edit-sql", ix))
                                        .small()
                                        .ghost()
                                        .label("编辑")
                                        .disabled(disabled)
                                        .on_click(cx.listener(move |s, _, w, cx| {
                                            s.edit_sqlite_queued(id_edit.clone(), w, cx);
                                        })),
                                )
                            })
                            .when(ix > 0 && known, |row| {
                                row.child(
                                    Button::new(("queue-top-sql", ix))
                                        .small()
                                        .ghost()
                                        .label("置顶")
                                        .disabled(disabled)
                                        .on_click(cx.listener(move |s, _, w, cx| {
                                            s.promote_queued(ix, w, cx);
                                        })),
                                )
                            })
                            .when(busy && known, |row| {
                                row.child(
                                    Button::new(("queue-now-sql", ix))
                                        .small()
                                        .ghost()
                                        .label("插队")
                                        .tooltip("停止当前轮次并立即发送此条")
                                        .disabled(disabled || self.submit_blocked())
                                        .on_click(cx.listener(move |s, _, w, cx| {
                                            s.interrupt_send_queued(ix, w, cx);
                                        })),
                                )
                            })
                            .child(
                                Button::new(("queue-del-sql", ix))
                                    .small()
                                    .ghost()
                                    .icon(I::Close)
                                    .tooltip("删除此条")
                                    .disabled(disabled)
                                    .on_click(cx.listener(move |s, _, w, cx| {
                                        s.remove_sqlite_queued(id_del.clone(), w, cx);
                                    })),
                            ),
                    );
                }
                for (l_ix, item) in self.queue.local.iter().enumerate() {
                    let g_ix = sql_len + l_ix;
                    let media_note = (!item.attachments.is_empty())
                        .then(|| format!("[{} 个附件]", item.attachments.len()));
                    let thumbs: Vec<_> = item
                        .attachments
                        .iter()
                        .take(3)
                        .filter_map(|m| {
                            cx.try_global::<media_cache::Thumbnails>()
                                .and_then(|t| t.get(&m.sha256))
                        })
                        .collect();
                    list = list.child(
                        h_flex()
                            .w_full()
                            .gap_1()
                            .px_1()
                            .py_1()
                            .rounded_md()
                            .bg(rgb(palette().background))
                            .child(
                                div()
                                    .w(px(22.))
                                    .text_color(rgb(palette().muted))
                                    .child(format!("#{}", g_ix + 1)),
                            )
                            .children(thumbs.into_iter().map(|t| {
                                img(t)
                                    .size(px(20.))
                                    .rounded_sm()
                                    .object_fit(ObjectFit::Cover)
                            }))
                            .child(div().flex_1().min_w_0().truncate().child(item.title()))
                            .when_some(media_note, |row, note| {
                                row.child(div().text_color(rgb(palette().muted)).child(note))
                            })
                            .child(
                                Button::new(SharedString::from(format!("queue-edit-local-{l_ix}")))
                                    .small()
                                    .ghost()
                                    .label("编辑")
                                    .disabled(disabled)
                                    .on_click(cx.listener(move |s, _, w, cx| {
                                        s.edit_local_queued(l_ix, w, cx);
                                    })),
                            )
                            .when(g_ix > 0, |row| {
                                row.child(
                                    Button::new(SharedString::from(format!(
                                        "queue-top-local-{l_ix}"
                                    )))
                                    .small()
                                    .ghost()
                                    .label("置顶")
                                    .disabled(disabled)
                                    .on_click(cx.listener(move |s, _, w, cx| {
                                        s.promote_queued(g_ix, w, cx);
                                    })),
                                )
                            })
                            .when(busy, |row| {
                                row.child(
                                    Button::new(SharedString::from(format!(
                                        "queue-now-local-{l_ix}"
                                    )))
                                    .small()
                                    .ghost()
                                    .label("插队")
                                    .tooltip("停止当前轮次并立即发送此条")
                                    .disabled(disabled || self.submit_blocked())
                                    .on_click(cx.listener(move |s, _, w, cx| {
                                        s.interrupt_send_queued(g_ix, w, cx);
                                    })),
                                )
                            })
                            .child(
                                Button::new(SharedString::from(format!("queue-del-local-{l_ix}")))
                                    .small()
                                    .ghost()
                                    .icon(I::Close)
                                    .tooltip("删除此条")
                                    .disabled(disabled)
                                    .on_click(cx.listener(move |s, _, _, cx| {
                                        if l_ix < s.queue.local.len() {
                                            s.queue.local.remove(l_ix);
                                            s.persist_local_queue(cx);
                                            cx.notify();
                                        }
                                    })),
                            ),
                    );
                }
                el.child(list)
            })
    }

    pub(crate) fn steer(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.finalizing() {
            return;
        }
        let Some(steer) = self.job.as_ref().and_then(|job| job.steering.clone()) else {
            return;
        };
        let draft = self.input.read(cx).value().to_string();
        if draft.trim().is_empty() || self.queue.steering || self.cancelling || self.queue.editing {
            return;
        }
        if draft.len() > 1024 * 1024 {
            self.notice = Some("单次追加最多 1 MiB。".into());
            cx.notify();
            return;
        }
        let turn = self.report_id.clone();
        self.queue.steering = true;
        cx.spawn_in(w, async move |this, cx| {
            let result = steer.steer(&draft).await;
            let _ = this.update_in(cx, |s, w, cx| {
                if s.report_id != turn {
                    return;
                }
                s.queue.steering = false;
                match result {
                    Ok(()) => {
                        if s.input.read(cx).value().as_ref() == draft.as_str() {
                            s.input.update(cx, |i, cx| i.set_value("", w, cx));
                            s.save_text(String::new(), cx);
                        }
                        s.notice = Some("Codex 已确认本轮补充指令。".into());
                    }
                    Err(_) => {
                        s.notice = Some("未确认追加，已保留草稿，请核对当前轮次。".into());
                    }
                }
                cx.notify()
            });
        })
        .detach();
        cx.notify()
    }
}

fn load_batch_from_cache(db: &Path, items: &[CachedMediaItem]) -> anyhow::Result<Attachments> {
    let mut batch = Attachments::default();
    for item in items {
        let restored = media_cache::load_attachment(db, &item.sha256, &item.mime, &item.name)?;
        batch.push(restored)?;
    }
    Ok(batch)
}

#[cfg(all(test, feature = "ui-tests"))]
mod tests {
    use super::PendingInterrupt;
    use crate::{
        Desk, Library, Preferences,
        attachment::{Attachment, Attachments},
        media_cache,
        view::Tasks,
    };
    use gpui_kit::{AppContext, BorrowAppContext, base::Root, px, size, test::TestWindowExt};
    use std::io::Cursor;
    use uuid::Uuid;

    fn sample_png() -> Vec<u8> {
        let mut out = Cursor::new(Vec::new());
        image::RgbaImage::from_pixel(12, 12, image::Rgba([40, 120, 220, 255]))
            .write_to(&mut out, image::ImageFormat::Png)
            .unwrap();
        out.into_inner()
    }

    #[gpui_kit::test]
    fn composer_stays_editable_during_approval_and_queue_supports_media_edit_promote_delete(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("sessions.sqlite");
        cx.update(|cx| {
            gpui_kit::init(cx);
            cx.set_global(Library::load(&db));
            cx.set_global(Preferences::load(&db));
            cx.set_global(Tasks::default());
        });
        let mut desk = None;
        let handle = cx.open_window(size(px(1100.), px(720.)), |w, cx| {
            let view = cx.new(|cx| Desk::new(db.clone(), Some(tmp.path().to_owned()), w, cx));
            desk = Some(view.clone());
            Root::new(view, w, cx)
        });
        let desk = desk.unwrap();
        cx.run_until_parked();

        let att = Attachment::pasted(sample_png()).unwrap();
        let sha = att.snapshot.info().sha256.clone();
        let mut batch = Attachments::default();
        batch.push(att).unwrap();

        cx.update_window(handle.into(), |_, w, cx| {
            desk.update(cx, |s, cx| {
                // Simulate an active approval card: drafting must remain unblocked while submit is blocked.
                let (tx, _rx) = tokio::sync::oneshot::channel();
                s.agents.approval = Some(crate::interaction::Approval {
                    id: Uuid::new_v4(),
                    title: "执行命令".into(),
                    details: r#"{"toolCall":{"name":"run_command","rawInput":{"command":"ls"}}}"#
                        .into(),
                    review: Default::default(),
                    allow: Some(true),
                    deny: Some(false),
                    respond: crate::agent::DecisionPort::Local(tx),
                });
                assert!(!s.composer_blocked());
                assert!(s.submit_blocked());
                s.agents.approval = None;

                // Enqueue two media/local items while queue is paused, expand, promote, edit, delete.
                s.queue.paused = true;
                s.enqueue_draft("第一条带图".into(), Some(batch.clone()), w, cx);
                s.enqueue_draft("第二条文字".into(), None, w, cx);
                assert_eq!(s.total_queued(), 2);
                assert_eq!(s.queue.local[0].attachments[0].sha256, sha);
            });
            w.render_frame(cx);
            w.click("toggle-queue", cx);
            w.render_frame(cx);
            assert!(desk.read(cx).queue.expanded);
            // Promote second item to front.
            w.click("queue-top-local-1", cx);
            w.render_frame(cx);
            assert_eq!(desk.read(cx).queue.local[0].text, "第二条文字");
            assert_eq!(desk.read(cx).queue.local[1].text, "第一条带图");
            desk.update(cx, |s, cx| {
                s.input.update(cx, |i, cx| i.set_value("未发送草稿", w, cx));
                s.attachment = Some(batch.clone());
            });
            w.click("queue-edit-local-1", cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(handle.into(), |_, w, cx| {
            w.render_frame(cx);
            let s = desk.read(cx);
            assert_eq!(s.total_queued(), 2);
            assert_eq!(s.input.read(cx).value().as_ref(), "第一条带图");
            assert_eq!(
                s.attachment.as_ref().unwrap().0[0].snapshot.info().sha256,
                sha
            );
            desk.update(cx, |s, cx| {
                s.input.update(cx, |i, cx| i.set_value("不要保存", w, cx));
                s.attachment = None;
            });
            w.click("cancel-queue-edit", cx);
            w.render_frame(cx);
            let s = desk.read(cx);
            assert_eq!(s.input.read(cx).value().as_ref(), "未发送草稿");
            assert_eq!(
                s.attachment.as_ref().unwrap().0[0].snapshot.info().sha256,
                sha
            );
            assert_eq!(s.queue.local[1].text, "第一条带图");
            assert!(s.queue.paused);
            w.click("queue-del-local-0", cx);
            w.render_frame(cx);
            assert_eq!(desk.read(cx).total_queued(), 1);
            w.click("queue-edit-local-0", cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(handle.into(), |_, w, cx| {
            desk.update(cx, |s, cx| {
                s.input.update(cx, |i, cx| i.set_value("修改后", w, cx));
            });
            w.render_frame(cx);
            w.click("save-queue-edit", cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(handle.into(), |_, w, cx| {
            let s = desk.read(cx);
            assert_eq!(s.queue.local[0].text, "修改后");
            assert_eq!(
                super::load_local_queue(&db, &s.workspace.as_ref().unwrap().root, &s.selected)[0]
                    .text,
                "修改后"
            );
            w.render_frame(cx);
            w.click("queue-del-local-0", cx);
            assert!(!desk.read(cx).has_queued());
        })
        .unwrap();
        cx.run_until_parked();
    }

    #[gpui_kit::test]
    fn restored_text_queue_accepts_picture_and_preserves_fifo_and_draft(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("sessions.sqlite");
        cx.update(|cx| {
            gpui_kit::init(cx);
            cx.set_global(Library::load(&db));
            cx.set_global(Preferences::load(&db));
            cx.set_global(Tasks::default());
        });
        let mut desk = None;
        let handle = cx.open_window(size(px(1100.), px(720.)), |w, cx| {
            let view = cx.new(|cx| Desk::new(db.clone(), Some(tmp.path().to_owned()), w, cx));
            desk = Some(view.clone());
            Root::new(view, w, cx)
        });
        let desk = desk.unwrap();
        cx.run_until_parked();
        cx.update_window(handle.into(), |_, w, cx| {
            desk.update(cx, |s, cx| {
                let key = s.workspace.as_ref().unwrap().key(&s.selected);
                let mut h = turnforge::Harness::open(&db).unwrap();
                h.enqueue(&key, "agent", "a", "原问题").unwrap();
                h.enqueue(&key, "agent", "b", "下一个问题").unwrap();
                s.data.queued = vec!["a".into(), "b".into()];
                s.input.update(cx, |i, cx| i.set_value("另一个草稿", w, cx));
                s.edit_sqlite_queued("a".into(), w, cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(handle.into(), |_, w, cx| {
            desk.update(cx, |s, cx| {
                assert_eq!(s.input.read(cx).value().as_ref(), "原问题");
                assert!(s.queue.paused && s.queue.editing);
                s.input.update(cx, |i, cx| i.set_value("看看这张图", w, cx));
                s.import(crate::view::media::Import::Picture(sample_png()), w, cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(handle.into(), |_, w, cx| {
            desk.update(cx, |s, cx| {
                assert!(s.attachment.is_some());
                s.send(w, cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
        cx.update(|cx| {
            let s = desk.read(cx);
            assert!(s.queue.paused && !s.queue.editing);
            assert!(s.attachment.is_none());
            assert_eq!(s.input.read(cx).value().as_ref(), "另一个草稿");
            assert_eq!(s.total_queued(), 2);
            assert_eq!(s.data.queued[1], "b");
            let key = s.workspace.as_ref().unwrap().key(&s.selected);
            let id = &s.data.queued[0];
            let (text, media) = super::editor::load_sql(&db, &key, id).unwrap();
            assert_eq!(text, "看看这张图");
            let media = media.unwrap();
            assert_eq!(media.0.len(), 1);
            assert!(
                super::persisted_pinned_hashes(&db).contains(&media.0[0].snapshot.info().sha256)
            );
            let mut h = turnforge::Harness::open(&db).unwrap();
            assert!(h.claim_expected(&key, "agent", "a").unwrap().is_none());
            assert!(h.claim_expected(&key, "agent", "b").unwrap().is_none());
            let image = &media.0[0];
            let path =
                media_cache::file_path(&db, &image.snapshot.info().sha256, image.mime).unwrap();
            std::fs::remove_file(path).unwrap();
            desk.update(cx, |s, cx| {
                s.queue.paused = false;
                s.queue.authorize_all(&s.data.queued);
                s.next(cx);
            });
        });
        cx.run_until_parked();
        cx.update(|cx| {
            let s = desk.read(cx);
            assert!(s.queue.paused && !s.queue.editing && s.job.is_none());
            assert!(s.notice.as_deref().unwrap().contains("已暂停队列"));
            assert_eq!(s.total_queued(), 2);
            assert_eq!(s.data.queued[1], "b");
            assert_eq!(s.input.read(cx).value().as_ref(), "另一个草稿");
            let key = s.workspace.as_ref().unwrap().key(&s.selected);
            let mut h = turnforge::Harness::open(&db).unwrap();
            assert!(h.claim_expected(&key, "agent", "b").unwrap().is_none());
            assert!(
                h.claim_expected(&key, "agent", &s.data.queued[0])
                    .unwrap()
                    .is_some()
            );
        });
    }

    #[gpui_kit::test]
    fn interrupt_send_never_dispatches_when_pending_receipt_is_unconfirmed(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("sessions.sqlite");
        cx.update(|cx| {
            gpui_kit::init(cx);
            cx.set_global(Library::load(&db));
            cx.set_global(Preferences::load(&db));
            cx.set_global(Tasks::default());
        });
        let mut desk = None;
        let handle = cx.open_window(size(px(1100.), px(720.)), |w, cx| {
            let view = cx.new(|cx| Desk::new(db.clone(), Some(tmp.path().to_owned()), w, cx));
            desk = Some(view.clone());
            Root::new(view, w, cx)
        });
        let desk = desk.unwrap();
        cx.run_until_parked();
        cx.update_window(handle.into(), |_, _, cx| {
            desk.update(cx, |s, cx| {
                s.data.pending = true;
                s.queue.interrupt = PendingInterrupt::Send {
                    text: "不要自动发".into(),
                    attachments: None,
                };
                s.settle_pending_interrupt(cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
        cx.update(|cx| {
            let s = desk.read(cx);
            assert!(s.job.is_none());
            assert!(s.queue.interrupt.is_none());
            assert_eq!(s.input.read(cx).value().as_ref(), "不要自动发");
            assert!(s.notice.as_deref().is_some_and(|n| n.contains("未确认")));
        });
    }

    #[gpui_kit::test]
    fn question_bubble_renders_cached_thumbnail_and_clean_fallback_without_raw_hash(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("sessions.sqlite");
        cx.update(|cx| {
            gpui_kit::init(cx);
            cx.set_global(Library::load(&db));
            cx.set_global(Preferences::load(&db));
            cx.set_global(Tasks::default());
        });
        let mut desk = None;
        let handle = cx.open_window(size(px(1100.), px(720.)), |w, cx| {
            let view = cx.new(|cx| Desk::new(db.clone(), Some(tmp.path().to_owned()), w, cx));
            desk = Some(view.clone());
            Root::new(view, w, cx)
        });
        let desk = desk.unwrap();
        cx.run_until_parked();

        let att = Attachment::pasted(sample_png()).unwrap();
        let receipt = att.receipt("请看截图");
        let missing_sha = "f".repeat(64);
        let uncached = format!("旧记录\n\n[附件 · image/png · 512 B · {missing_sha}]");
        cx.update(|cx| {
            cx.update_default_global::<media_cache::Thumbnails, _>(|thumbs, _| {
                thumbs.put(
                    att.snapshot.info().sha256.clone(),
                    att.preview.clone().unwrap(),
                );
            });
        });

        cx.update_window(handle.into(), |_, w, cx| {
            desk.update(cx, |s, cx| {
                s.data.turns = std::sync::Arc::new(vec![
                    turnforge::Turn {
                        request: "r1".into(),
                        input: receipt,
                        output: "收到".into(),
                        images: vec![],
                        audio: vec![],
                    },
                    turnforge::Turn {
                        request: "r2".into(),
                        input: uncached,
                        output: "收到".into(),
                        images: vec![],
                        audio: vec![],
                    },
                ]);
                s.restore_rows(
                    0,
                    vec![
                        crate::view::AnswerParts::from_source("收到"),
                        crate::view::AnswerParts::from_source("收到"),
                    ],
                    true,
                );
                cx.notify();
            });
            w.render_frame(cx);
            assert!(w.find("q-media-r1-0").visible());
            assert!(w.find("q-media-r2-0").visible());
        })
        .unwrap();
    }

    #[test]
    fn local_save_preserves_unreadable_queue_file() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("sessions.sqlite");
        let path = super::local_queue_path(&db);
        std::fs::write(&path, b"broken").unwrap();
        assert!(super::save_local_queue(&db, dir.path(), "topic", &[]).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"broken");
    }

    #[test]
    fn local_media_queue_persists_across_restarts_and_pins_hashes() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("sessions.sqlite");
        let root = dir.path().join("repo");
        let items = vec![super::LocalQueued {
            text: "带图排队项".into(),
            attachments: vec![super::CachedMediaItem {
                name: "shot.png".into(),
                mime: "image/png".into(),
                bytes: 123,
                sha256: "a".repeat(64),
            }],
            authorized: true,
        }];
        super::save_local_queue(&db, &root, "topic-1", &items).unwrap();
        let restored = super::load_local_queue(&db, &root, "topic-1");
        assert_eq!(restored.len(), 1);
        assert_eq!(restored[0].text, "带图排队项");
        assert!(!restored[0].authorized, "restored queue items start paused");
        assert!(super::persisted_pinned_hashes(&db).contains(&"a".repeat(64)));
        super::save_local_queue(&db, &root, "topic-1", &[]).unwrap();
        assert!(super::load_local_queue(&db, &root, "topic-1").is_empty());
    }
}
