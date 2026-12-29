use super::*;
use anyhow::{Context as _, ensure};
use uuid::Uuid;

#[derive(Clone)]
pub(super) enum Target {
    Sql(String),
    Local(usize),
}

pub(super) struct Edit {
    target: Target,
    position: usize,
    draft: String,
    attachment: Option<Attachments>,
}

#[derive(Default)]
pub(super) enum Editor {
    #[default]
    Idle,
    Loading,
    Ready(Edit),
    Saving(Edit),
}

impl Queue {
    pub(crate) fn in_editor(&self) -> bool {
        !matches!(self.editor, Editor::Idle)
    }
    pub(in crate::view) fn editor_pending(&self) -> bool {
        matches!(self.editor, Editor::Loading | Editor::Saving(_))
    }
    pub(in crate::view) fn editor_label(&self) -> String {
        match &self.editor {
            Editor::Idle => String::new(),
            Editor::Loading => "正在读取排队任务…".into(),
            Editor::Ready(edit) => format!("编辑排队任务 #{} · 队列已暂停", edit.position),
            Editor::Saving(_) => "正在保存修改…".into(),
        }
    }
}

// Only app-generated IDs designate media. Split at the original UTF-8 byte
// length so a receipt-looking line typed by a user never becomes an attachment.
pub(super) fn load_sql(
    db: &Path,
    key: &turnforge::Key,
    id: &str,
) -> anyhow::Result<(String, Option<Attachments>)> {
    let input = turnforge::Harness::open(db)?
        .queued_text(key, id)?
        .context("任务已变更或已开始执行")?;
    let Some(marker) = id.strip_prefix("media-") else {
        return Ok((input, None));
    };
    let (len, uuid) = marker.split_once('-').context("附件标识无效")?;
    Uuid::parse_str(uuid)?;
    let (body, suffix) = input
        .split_at_checked(len.parse()?)
        .context("附件位置无效")?;
    let (rest, refs) = media_cache::parse_question_attachments(suffix);
    ensure!(
        rest.is_empty() && (1..=8).contains(&refs.len()),
        "附件信息无效"
    );
    let mut batch = Attachments::default();
    for r in refs {
        batch.push(media_cache::load_attachment(
            db,
            &r.sha256,
            &r.mime,
            r.short_kind(),
        )?)?;
    }
    ensure!(batch.receipt(body) == input, "附件与排队记录不符");
    Ok((body.to_owned(), Some(batch)))
}

enum Saved {
    Sql {
        old: String,
        new: String,
        item: LocalQueued,
    },
    Local(usize, LocalQueued),
}

impl Desk {
    fn load_target(
        &mut self,
        target: Target,
        cx: &Context<Self>,
    ) -> gpui_kit::Task<anyhow::Result<(String, Option<Attachments>)>> {
        let db = self.db.clone();
        let key = self.workspace.as_ref().map(|ws| ws.key(&self.selected));
        let local = match &target {
            Target::Local(ix) => self.queue.local.get(*ix).cloned(),
            _ => None,
        };
        let previous = self.queue.last_write.take();
        cx.background_spawn(async move {
            if let Some(previous) = previous {
                let _ = previous.await;
            }
            match target {
                Target::Sql(id) => load_sql(&db, &key.context("工作区已关闭")?, &id),
                Target::Local(_) => {
                    let item = local.context("排队任务已变更")?;
                    let media = (!item.attachments.is_empty())
                        .then(|| load_batch_from_cache(&db, &item.attachments))
                        .transpose()?;
                    Ok((item.text, media))
                }
            }
        })
    }

    pub(super) fn edit_sqlite_queued(
        &mut self,
        id: String,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(index) = self.data.queued.iter().position(|v| v == &id) {
            self.begin_edit(Target::Sql(id), index + 1, w, cx);
        }
    }

    pub(super) fn edit_local_queued(
        &mut self,
        index: usize,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.begin_edit(
            Target::Local(index),
            self.data.queued.len() + index + 1,
            w,
            cx,
        );
    }

    fn begin_edit(
        &mut self,
        target: Target,
        position: usize,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.queue.editing
            || self.composer_blocked()
            || self.cancelling
            || self.queue.steering
            || !self.queue.interrupt.is_none()
        {
            return;
        }
        self.flush_draft(cx);
        self.queue.paused = true;
        self.queue.editing = true;
        self.queue.editor = Editor::Loading;
        self.notify_composer(cx);
        let task = self.load_target(target.clone(), cx);
        cx.spawn_in(w, async move |this, cx| {
            let loaded = task.await;
            let _ = this.update_in(cx, |s, w, cx| match loaded {
                Ok((text, media)) => {
                    let draft = s.input.read(cx).value().to_string();
                    s.queue.editor = Editor::Ready(Edit {
                        target,
                        position,
                        draft,
                        attachment: s.attachment.take(),
                    });
                    s.attachment = media;
                    s.input.update(cx, |i, cx| {
                        i.set_value(text, w, cx);
                        i.focus(w, cx);
                    });
                    s.notify_composer(cx);
                    cx.notify();
                }
                Err(e) => {
                    s.notice = Some(format!("无法读取排队任务，队列已暂停 · {e}"));
                    s.finish_edit(w, cx);
                }
            });
        })
        .detach();
    }

    pub(in crate::view) fn cancel_queue_edit(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if !self.picking && matches!(self.queue.editor, Editor::Ready(_)) {
            self.finish_edit(w, cx);
        }
    }

    fn finish_edit(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if let Editor::Ready(edit) | Editor::Saving(edit) = std::mem::take(&mut self.queue.editor) {
            self.attachment = edit.attachment;
            self.input.update(cx, |i, cx| {
                i.set_value(edit.draft, w, cx);
                i.focus(w, cx);
            });
        }
        self.queue.editing = false;
        self.queue.paused = true;
        if let Some(done) = self.queue.reload_after.take() {
            self.reload(done, cx);
        }
        self.notify_composer(cx);
        cx.notify();
    }

    pub(crate) fn save_queue_edit(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.composer_blocked() || !matches!(self.queue.editor, Editor::Ready(_)) {
            return;
        }
        let text = self.input.read(cx).value().to_string();
        if text.trim().is_empty() || text.len() > 1024 * 1024 {
            self.notice = Some("请输入非空任务，最多 1 MiB。".into());
            cx.notify();
            return;
        }
        let Some(ws) = &self.workspace else {
            return;
        };
        let root = ws.root.clone();
        let topic = self.selected.clone();
        let key = ws.key(&topic);
        let db = self.db.clone();
        let media = self.attachment.clone();
        let mut local = self.queue.local.clone();
        let mut pinned = self.queue.pinned_hashes();
        let Editor::Ready(edit) = std::mem::take(&mut self.queue.editor) else {
            unreachable!()
        };
        let target = edit.target.clone();
        self.queue.editor = Editor::Saving(edit);
        self.notify_composer(cx);
        let save = cx.background_spawn(async move {
            let mut item = LocalQueued {
                text,
                attachments: Vec::new(),
                authorized: false,
            };
            if let Some(batch) = &media {
                pinned.extend(batch.0.iter().map(|a| a.snapshot.info().sha256.clone()));
                for a in &batch.0 {
                    media_cache::store_attachment(&db, a, &pinned)?;
                    let info = a.snapshot.info();
                    item.attachments.push(CachedMediaItem {
                        name: a.name.clone(),
                        mime: a.mime.to_owned(),
                        bytes: info.bytes as u64,
                        sha256: info.sha256.clone(),
                    });
                }
            }
            Ok::<_, anyhow::Error>(match target {
                Target::Local(ix) => {
                    let slot = local.get_mut(ix).context("排队任务已移除")?;
                    *slot = item.clone();
                    save_local_queue(&db, &root, &topic, &local)?;
                    Saved::Local(ix, item)
                }
                Target::Sql(old) => {
                    let uuid = Uuid::new_v4();
                    let (new, input) = match media {
                        Some(batch) => (
                            format!("media-{}-{uuid}", item.text.len()),
                            batch.receipt(&item.text),
                        ),
                        None => (uuid.to_string(), item.text.clone()),
                    };
                    turnforge::Harness::open(&db)?.replace_queued_text(&key, &old, &new, &input)?;
                    Saved::Sql { old, new, item }
                }
            })
        });
        cx.spawn_in(w, async move |this, cx| {
            let result = save.await;
            let _ = this.update_in(cx, |s, w, cx| {
                match result {
                    Ok(Saved::Local(ix, item)) => {
                        s.queue.local[ix] = item;
                    }
                    Ok(Saved::Sql { old, new, item }) => {
                        if let Some(slot) = s.data.queued.iter_mut().find(|v| **v == old) {
                            *slot = new.clone();
                        }
                        s.queue.authorized.remove(&old);
                        s.queue.titles.remove(&old);
                        s.queue.texts.remove(&old);
                        let mut title = item.title();
                        if item.attachments.is_empty() {
                            s.queue.texts.insert(new.clone(), item.text);
                        } else {
                            title.push_str(&format!("（含 {} 个附件）", item.attachments.len()));
                        }
                        s.queue.titles.insert(new, title);
                    }
                    Err(e) => {
                        if let Editor::Saving(edit) = std::mem::take(&mut s.queue.editor) {
                            s.queue.editor = Editor::Ready(edit);
                        }
                        s.notice = Some(format!("保存失败，原任务未更改 · {e}"));
                        s.notify_composer(cx);
                        cx.notify();
                        return;
                    }
                }
                s.finish_edit(w, cx);
            });
        })
        .detach();
    }

    pub(super) fn dispatch_cached(&mut self, target: Target, cx: &mut Context<Self>) {
        let key = self.current_session_key();
        self.queue.editing = true;
        let load = self.load_target(target.clone(), cx);
        cx.spawn(async move |this, cx| {
            let result = load.await;
            let _ = this.update(cx, |s, cx| {
                s.queue.editing = false;
                if s.current_session_key() != key {
                    return;
                }
                let id = match target {
                    Target::Sql(id) => Some(id),
                    Target::Local(_) => None,
                };
                let current = s.data.queued.first() == id.as_ref();
                match result {
                    Ok((text, media))
                        if current && !s.data.pending && s.job.is_none() && !s.queue.paused =>
                    {
                        let draft = s.attachment.take();
                        s.launch_with_attachments(text, id.clone(), media, cx);
                        s.attachment = draft;
                        if s.job.is_none() {
                            s.queue.paused = true;
                        } else if let Some(id) = id {
                            s.data.queued.remove(0);
                            s.queue.titles.remove(&id);
                        } else {
                            s.queue.local.remove(0);
                            s.persist_local_queue(cx);
                        }
                    }
                    Ok(_) => s.queue.paused = true,
                    Err(e) => {
                        s.queue.paused = true;
                        s.notice = Some(format!("排队任务无法读取，已暂停队列 · {e}"));
                    }
                }
                s.notify_composer(cx);
                cx.notify();
            });
        })
        .detach();
    }
}
