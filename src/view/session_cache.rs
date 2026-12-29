//! Window-local LRU warm session cache and parked background runtime store.
//!
//! Decouples live [`Job`] ownership and parsed conversation state from the currently
//! displayed session on [`Desk`]:
//! - Switching away from a session moves its turns, parsed [`AnswerParts`], fold/raw
//!   view states, scroll anchor, live [`TextViewState`], and active [`Job`] into
//!   [`SessionCache`] without cloning text buffers or losing execution state.
//! - Switching back to a warm session restores it directly without setting `loading = true`
//!   or blocking on SQLite.
//! - Idle parked sessions are evicted strictly by LRU beyond [`MAX_WARM_SESSIONS`];
//!   sessions with an active job, pending form/approval, or in-flight queue mutation are
//!   pinned until idle and never evicted.

use super::{agents::SessionAgentState, cold_pack::ColdPack, *};
use std::collections::{HashMap, VecDeque};

/// Number of most recently visited idle sessions kept hot (uncompressed).
pub(crate) const MAX_HOT_PARKED: usize = 4;
/// Maximum total number of idle warm + cold-packed sessions retained per window.
pub(crate) const MAX_WARM_SESSIONS: usize = 12;

/// Unique key identifying a session within a window: `(workspace_root, topic)`.
pub(crate) type SessionKey = (PathBuf, String);

/// Complete per-session UI and runtime state parked while another session is displayed.
pub(crate) struct ParkedSession {
    pub(crate) data: Snapshot,
    pub(crate) reading: Reading,
    pub(crate) scroll_anchor: ListOffset,
    pub(crate) follow_tail: bool,
    pub(crate) reply: Entity<TextViewState>,
    pub(crate) job: Option<Job>,
    pub(crate) task_serial: Option<usize>,
    pub(crate) cancelling: bool,
    pub(crate) question: String,
    pub(crate) partial: String,
    pub(crate) recovered_checkpoint: Option<crate::checkpoint::LiveCheckpoint>,
    pub(crate) status: String,
    pub(crate) turn_bar: TurnBar,
    pub(crate) report: report::Report,
    pub(crate) report_id: String,
    pub(crate) tool_view: ToolView,
    pub(crate) form: Option<FormView>,
    pub(crate) queue: Queue,
    pub(crate) agent: SessionAgentState,
    pub(crate) notice: Option<String>,
    /// True when SQLite may have newer persisted state (e.g. another window or a
    /// background job finished on this workspace while parked).
    pub(crate) dirty_db: bool,
    /// True when this parked session's background turn finished successfully and
    /// needs a completed-handoff refresh to clear live turn fields once persisted rows load.
    pub(crate) pending_completed_reload: bool,
    /// Deflate-compressed offscreen history for cold-tier parked sessions.
    pub(crate) cold_pack: Storage,
    pub(crate) last_used: u64,
}

#[derive(Default)]
pub(crate) enum Storage {
    #[default]
    Hot,
    Packing,
    Cold(ColdPack),
}

impl ParkedSession {
    pub(super) fn change_window(&mut self) {
        self.agent.auto = false;
        self.agent.agent_write = false;
        self.agent.write = false;
        self.agent.ask = false;
        self.queue.pause_all();
        self.queue.interrupt = Default::default();
        // Packing callbacks belong to the old window. The hot data is still intact.
        if matches!(self.cold_pack, Storage::Packing) {
            self.cold_pack = Storage::Hot;
        }
    }

    /// Sessions carrying live execution or unresolved interactive prompts are pinned
    /// and never evicted by LRU pressure.
    pub(crate) fn is_pinned(&self) -> bool {
        self.job.is_some()
            || self.data.background.is_some()
            || self.reading.finish_after_drain.is_some()
            || self.form.is_some()
            || self.agent.approval.is_some()
            || self.queue.editing
            || self.queue.steering
            || !self.queue.local.is_empty()
            || !self.queue.interrupt.is_none()
            || self.cancelling
    }

    pub(crate) fn restore_cold(
        self_storage: Storage,
        desk: &mut Desk,
        anchor: ListOffset,
        follow: bool,
        dirty: bool,
        cx: &mut Context<Desk>,
    ) -> bool {
        let Storage::Cold(pack) = self_storage else {
            return false;
        };
        desk.loading = true;
        desk.transcript_list.reset(0);
        let token = std::sync::Arc::downgrade(&desk.reading.load_token);
        let task = cx.background_spawn(async move {
            let (turns, timeline) = pack.unpack().ok()?;
            let refs = Reading::index_references(&turns);
            let parts = turns
                .iter()
                .map(|t| AnswerParts::from_source(&t.output))
                .collect::<Vec<_>>();
            Some((turns, timeline, refs, parts))
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |desk, cx| {
                if token.strong_count() == 0 {
                    return;
                }
                let Some((turns, timeline, refs, parts)) = result else {
                    desk.reload(false, cx);
                    return;
                };
                desk.loading = false;
                desk.data.timeline = std::sync::Arc::new(timeline);
                desk.data.turns = std::sync::Arc::new(turns);
                desk.reading.references = refs;
                desk.reading.rows.apply_saved(0, parts, false);
                desk.restore_warm_list(anchor, follow);
                let locate = std::mem::take(&mut desk.history.locate);
                desk.refresh_find(locate, cx);
                desk.reveal_task(cx);
                if dirty {
                    desk.reload_silent(false, cx);
                }
                cx.notify();
            });
        })
        .detach();
        true
    }

    pub(crate) fn apply_reloaded(
        &mut self,
        data: Snapshot,
        keep: usize,
        references: Vec<Vec<Reference>>,
        parts: Vec<AnswerParts>,
        completed: bool,
        cx: &mut App,
    ) {
        if completed {
            self.cold_pack = Storage::Hot;
            self.reading
                .finish_stream(&data.turns, &self.report_id, &self.partial, &self.reply);
            self.question = String::new();
            self.partial = String::new();
            self.recovered_checkpoint = None;
            self.reading.reset_drip_after_reload();
            self.reply = cx.new(|cx| TextViewState::markdown("", cx));
        }
        self.data = data;
        self.reading.apply_reloaded_rows(
            keep,
            references,
            parts,
            completed,
            &self.data.turns,
            &self.question,
            &self.partial,
        );
        if !self.data.queued.is_empty() || !self.queue.local.is_empty() {
            self.queue.pause_all();
        }
        self.dirty_db = false;
        self.pending_completed_reload = false;
    }
}

// A lightweight position survives eviction and process restarts.
// Use a request and a source offset: prepending history, folding and reflow
// can change the same paragraph's virtual row number.
#[derive(Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub(crate) struct Bookmark {
    request: String,
    source: usize,
    offset: f32,
    depth: usize,
    total: usize,
}

impl Bookmark {
    pub(crate) fn load_limit(&self, total: usize) -> usize {
        self.depth
            .saturating_add(total.saturating_sub(self.total))
            .saturating_add(crate::store::OLDER_PAGE_TURNS)
    }
}

// The file contains only hashed workspace scopes, opaque IDs and offsets.
// Keep it independent of the drafts and permission settings.
#[derive(Clone, PartialEq, serde::Serialize, serde::Deserialize)]
struct Entry {
    scope: String,
    topic: String,
    mark: Option<Bookmark>,
}

#[derive(Default)]
pub(crate) struct Positions {
    items: VecDeque<Entry>,
    revision: std::sync::Arc<std::sync::Mutex<u64>>,
}

impl Global for Positions {}

impl Positions {
    pub(crate) fn load(db: &Path) -> Self {
        let mut items = std::fs::read(db.with_file_name("reading.json"))
            .ok()
            .and_then(|bytes| serde_json::from_slice::<VecDeque<Entry>>(&bytes).ok())
            .unwrap_or_default();
        items.retain(|e| {
            !e.topic.is_empty()
                && e.topic.len() <= 512
                && e.mark.as_ref().is_none_or(|m| {
                    m.depth > 0
                        && m.depth <= m.total
                        && m.depth <= 100_000
                        && m.offset.is_finite()
                        && m.offset >= 0.
                })
        });
        items.truncate(128);
        Self {
            items,
            ..Default::default()
        }
    }

    pub(crate) fn last_topic(&self, root: &Path) -> Option<&String> {
        let scope = crate::library::scope(root);
        self.items
            .iter()
            .find(|e| e.scope == scope)
            .map(|e| &e.topic)
    }

    fn save(&mut self, db: &Path, entry: Entry, closing: bool, cx: &mut App) {
        if self.items.front() == Some(&entry) && !closing {
            return;
        }
        self.items
            .retain(|e| e.scope != entry.scope || e.topic != entry.topic);
        self.items.push_front(entry);
        self.items.truncate(128);
        let revision = self.revision.clone();
        let version = {
            let mut guard = revision.lock().unwrap();
            *guard += 1;
            *guard
        };
        let snapshot = self.items.clone();
        let file = db.with_file_name("reading.json");
        let write = move || -> anyhow::Result<()> {
            let mut tmp = tempfile::NamedTempFile::new_in(file.parent().unwrap_or(Path::new(".")))?;
            serde_json::to_writer(&mut tmp, &snapshot)?;
            let current = revision.lock().unwrap();
            if *current == version {
                tmp.persist(file)?;
            }
            Ok(())
        };
        if closing {
            let _ = write();
        } else {
            cx.background_spawn(async move {
                let _ = write();
            })
            .detach();
        }
    }
}

impl Desk {
    pub(crate) fn save_position(&self, closing: bool, cx: &mut App) {
        let Some((root, topic)) = self.current_session_key() else {
            return;
        };
        if self.loading || (self.data.turns.is_empty() && !self.data.pending && self.job.is_none())
        {
            return;
        }
        let anchor = self.transcript_list.logical_scroll_top();
        let mark =
            if self.remember_tail() || anchor.item_ix >= self.reading.row_count(&self.question) {
                None
            } else {
                let (turn, source, _) = self.reading.rows.locate(anchor.item_ix);
                self.data.turns.get(turn).map(|saved| Bookmark {
                    request: saved.request.clone(),
                    source,
                    offset: anchor.offset_in_item.into(),
                    depth: self.data.turns.len() - turn,
                    total: self.data.total_turns,
                })
            };
        let entry = Entry {
            scope: crate::library::scope(&root),
            topic,
            mark,
        };
        cx.update_global::<Positions, _>(|history, cx| history.save(&self.db, entry, closing, cx));
    }

    pub(crate) fn position_to_restore(&self, cx: &App) -> Option<Bookmark> {
        if !self.data.turns.is_empty() || !self.question.is_empty() {
            return None;
        }
        let scope = crate::library::scope(&self.workspace.as_ref()?.root);
        cx.global::<Positions>()
            .items
            .iter()
            .find(|e| e.scope == scope && e.topic == self.selected)?
            .mark
            .clone()
    }

    pub(crate) fn restore_position(&mut self, mark: &Bookmark) {
        if let Some(turn) = self
            .data
            .turns
            .iter()
            .position(|t| t.request == mark.request)
        {
            let item_ix = self.reading.rows.answer_row(turn, mark.source);
            self.transcript_list.scroll_to(ListOffset {
                item_ix,
                offset_in_item: px(mark.offset),
            });
            self.reading
                .navigation
                .sync_from_list(&self.transcript_list);
        }
    }
}

/// Window-local LRU store of warm parked sessions and background runtimes.
pub(crate) struct SessionCache {
    entries: HashMap<SessionKey, ParkedSession>,
    clock: u64,
    max_hot: usize,
    max_idle: usize,
}

impl Default for SessionCache {
    fn default() -> Self {
        Self::with_tiers(MAX_HOT_PARKED, MAX_WARM_SESSIONS)
    }
}

impl SessionCache {
    pub(crate) fn with_tiers(max_hot: usize, max_idle: usize) -> Self {
        Self {
            entries: HashMap::new(),
            clock: 0,
            max_hot: max_hot.min(max_idle),
            max_idle,
        }
    }

    #[cfg(all(test, feature = "ui-tests"))]
    pub(crate) fn with_capacity(max_idle: usize) -> Self {
        Self::with_tiers(max_idle, max_idle)
    }

    fn next_tick(&mut self) -> u64 {
        self.clock = self.clock.wrapping_add(1);
        self.clock
    }

    /// Park a session before scheduling background compression of idle entries.
    pub(crate) fn park(&mut self, key: SessionKey, mut session: ParkedSession) {
        session.last_used = self.next_tick();
        self.entries.insert(key, session);
        self.evict_idle_overflow();
    }

    /// Removes and returns a parked session, leaving decompression to the foreground session loader.
    pub(crate) fn take(&mut self, key: &SessionKey) -> Option<ParkedSession> {
        self.entries.remove(key)
    }

    pub(crate) fn compact_cold_tier(&mut self, cx: &mut Context<Desk>) {
        let mut idle: Vec<(SessionKey, u64)> = self
            .entries
            .iter()
            .filter(|(_, s)| !s.is_pinned())
            .map(|(k, s)| (k.clone(), s.last_used))
            .collect();
        if idle.len() <= self.max_hot {
            return;
        }
        // Newest idle sessions stay hot (uncompressed); older ones get cold-packed.
        idle.sort_by_key(|(_, ts)| std::cmp::Reverse(*ts));
        for (key, _) in idle.into_iter().skip(self.max_hot) {
            let Some(session) = self.entries.get_mut(&key) else {
                continue;
            };
            if !matches!(session.cold_pack, Storage::Hot)
                || session.data.turns.is_empty()
                || session.pending_completed_reload
                || !session.question.is_empty()
            {
                continue;
            }
            let turns = session.data.turns.clone();
            let timeline = session.data.timeline.clone();
            let generation = session.last_used;
            session.cold_pack = Storage::Packing;
            let task = cx.background_spawn(async move { ColdPack::pack(&turns, &timeline) });
            cx.spawn(async move |this, cx| {
                let pack = task.await;
                let _ = this.update(cx, |desk, cx| {
                    let Some(session) = desk.sessions.get_mut(&key) else {
                        return;
                    };
                    // A round trip through the foreground invalidates this job.
                    if session.last_used != generation
                        || !matches!(session.cold_pack, Storage::Packing)
                    {
                        return;
                    }
                    session.cold_pack = Storage::Hot;
                    let Some(pack) = pack else { return };
                    if session.is_pinned() {
                        return;
                    }
                    session.cold_pack = Storage::Cold(pack);
                    let old = (
                        std::mem::take(&mut session.data.turns),
                        std::mem::take(&mut session.data.timeline),
                    );
                    session.reading.release_derived_for_cold_pack();
                    session.reply = cx.new(|cx| TextViewState::markdown("", cx));
                    cx.background_spawn(async move { drop(old) }).detach();
                });
            })
            .detach();
        }
    }

    pub(crate) fn invalidate_profiles(
        &mut self,
        old: &[crate::profiles::Profile],
        new: &[crate::profiles::Profile],
    ) {
        use crate::profiles::Profile;
        for ((_, topic), session) in &mut self.entries {
            if Profile::for_topic(old, topic) != Profile::for_topic(new, topic) {
                let a = &mut session.agent;
                a.auto = false;
                a.agent_write = false;
                a.write = false;
                a.plan = false;
                a.ask = false;
                a.choices.clear();
                a.controls = Default::default();
                a.draft_options = Default::default();
            }
        }
    }

    pub(super) fn live_keys(&self) -> Vec<SessionKey> {
        self.entries
            .iter()
            .filter(|(_, s)| s.job.is_some())
            .map(|(k, _)| k.clone())
            .collect()
    }

    pub(super) fn can_move(&self, key: &SessionKey) -> bool {
        self.entries.get(key).is_none_or(|s| {
            s.data.background.is_none()
                && s.form.is_none()
                && s.agent.approval.is_none()
                && !s.queue.editing
                && !s.queue.steering
                && !s.pending_completed_reload
        })
    }

    pub(super) fn can_receive(&self, key: &SessionKey) -> bool {
        self.entries.get(key).is_none_or(|s| !s.is_pinned())
    }

    pub(crate) fn get(&self, key: &SessionKey) -> Option<&ParkedSession> {
        self.entries.get(key)
    }

    pub(crate) fn get_mut(&mut self, key: &SessionKey) -> Option<&mut ParkedSession> {
        self.entries.get_mut(key)
    }

    /// Marks every parked session belonging to `root` as needing a silent DB refresh
    /// upon next activation (without clearing its warm parsed rows).
    pub(crate) fn mark_workspace_dirty(&mut self, root: &Path) {
        for ((entry_root, _), session) in &mut self.entries {
            if entry_root == root {
                session.dirty_db = true;
            }
        }
    }

    pub(crate) fn detached_topics<'a>(&'a self, root: &'a Path) -> impl Iterator<Item = &'a str> {
        self.entries.iter().filter_map(move |((r, topic), s)| {
            (r == root && s.data.background.is_some()).then_some(topic.as_str())
        })
    }

    /// Iterates active background sessions (those with a running [`Job`]) under `root`,
    /// yielding `(topic, preview_title)` so unsaved live sessions remain visible in the sidebar.
    pub(crate) fn active_titles<'a>(
        &'a self,
        root: &'a Path,
    ) -> impl Iterator<Item = (&'a str, &'a str)> {
        self.entries.iter().filter_map(move |((r, topic), s)| {
            if r == root && (s.job.is_some() || s.data.background.is_some()) {
                let title = s
                    .data
                    .sessions
                    .iter()
                    .find(|row| &row.0 == topic)
                    .map(|row| row.1.as_str())
                    .filter(|t| *t != "未完成的任务")
                    .or_else(|| s.question.trim().lines().next())
                    .unwrap_or("新会话");
                Some((topic.as_str(), title))
            } else {
                None
            }
        })
    }

    #[cfg(any(feature = "dev-reload", desk_updates))]
    pub(crate) fn blocking_receipt(&self) -> Option<&SessionKey> {
        use crate::restart::{Receipt, saved_receipt};
        self.entries.iter().find_map(|(key, s)| {
            if s.job.is_some() || s.data.background.is_some() || s.pending_completed_reload {
                return None;
            }
            let blocked = match saved_receipt(
                &s.data,
                &s.question,
                &s.report_id,
                &s.partial,
                s.recovered_checkpoint.as_ref(),
            ) {
                Receipt::Blocked(_) => true,
                Receipt::None => s.dirty_db && !s.partial.is_empty(),
                Receipt::Preserved => false,
            };
            blocked.then_some(key)
        })
    }

    #[cfg(any(feature = "dev-reload", desk_updates))]
    pub(crate) fn any_busy(&self) -> bool {
        self.entries.values().any(ParkedSession::is_pinned)
    }

    /// Drops every parked [`Job`] on window teardown so worker threads cancel and release cleanly.
    pub(crate) fn drop_all_jobs(&mut self) {
        for session in self.entries.values_mut() {
            drop(session.job.take());
        }
    }

    #[cfg(all(test, feature = "ui-tests"))]
    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    #[cfg(all(test, feature = "ui-tests"))]
    pub(crate) fn contains(&self, key: &SessionKey) -> bool {
        self.entries.contains_key(key)
    }

    pub(crate) fn evict_idle_overflow(&mut self) {
        loop {
            let idle_count = self.entries.values().filter(|s| !s.is_pinned()).count();
            if idle_count <= self.max_idle {
                break;
            }
            let oldest_idle = self
                .entries
                .iter()
                .filter(|(_, s)| !s.is_pinned())
                .min_by_key(|(_, s)| s.last_used)
                .map(|(k, _)| k.clone());
            let Some(evict_key) = oldest_idle else {
                break;
            };
            self.entries.remove(&evict_key);
        }
    }
}

#[cfg(all(test, feature = "ui-tests"))]
mod tests {
    use super::{
        App, ListOffset, ParkedSession, PathBuf, Positions, Queue, Reading, SessionAgentState,
        SessionCache, Snapshot, TextViewState, ToolView, TurnBar, report,
    };
    use gpui_kit::AppContext;

    fn idle_entry(cx: &mut App, tag: &str) -> ParkedSession {
        ParkedSession {
            data: Snapshot::default(),
            reading: Reading::default(),
            scroll_anchor: ListOffset::default(),
            follow_tail: true,
            reply: cx.new(|cx| TextViewState::markdown(tag, cx)),
            job: None,
            task_serial: None,
            cancelling: false,
            question: String::new(),
            partial: String::new(),
            recovered_checkpoint: None,
            status: String::new(),
            turn_bar: TurnBar::default(),
            report: report::Report::default(),
            report_id: tag.into(),
            tool_view: ToolView::default(),
            form: None,
            queue: Queue::default(),
            agent: SessionAgentState::default(),
            notice: None,
            dirty_db: false,
            pending_completed_reload: false,
            cold_pack: Default::default(),
            last_used: 0,
        }
    }

    #[gpui_kit::test]
    fn lru_evicts_oldest_idle_sessions_but_never_evicts_pinned_sessions(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        let root = PathBuf::from("/tmp/project");
        let k1 = (root.clone(), "s1".to_owned());
        let k2 = (root.clone(), "s2".to_owned());
        let k3 = (root.clone(), "s3".to_owned());
        let k4 = (root.clone(), "s4".to_owned());

        cx.update(|cx| {
            let mut cache = SessionCache::with_capacity(2);
            let mut pinned = idle_entry(cx, "s1");
            pinned.cancelling = true; // marks pinned without needing an external CLI process
            cache.park(k1.clone(), pinned);
            cache.park(k2.clone(), idle_entry(cx, "s2"));
            cache.park(k3.clone(), idle_entry(cx, "s3"));
            assert_eq!(cache.len(), 3);
            assert!(cache.contains(&k1));

            // Touching s2 refreshes its LRU timestamp, so inserting s4 evicts s3 (not s2 or pinned s1).
            let s2 = cache.take(&k2).unwrap();
            cache.park(k2.clone(), s2);
            cache.park(k4.clone(), idle_entry(cx, "s4"));

            assert!(cache.contains(&k1), "pinned session must never be evicted");
            assert!(cache.contains(&k2), "recently used idle session stays warm");
            assert!(!cache.contains(&k3), "oldest idle session must be evicted");
            assert!(cache.contains(&k4), "newly parked session stays warm");
            assert_eq!(cache.len(), 3);

            // Marking workspace dirty only touches matching workspace entries.
            let other = (PathBuf::from("/tmp/other"), "o1".to_owned());
            cache.park(other.clone(), idle_entry(cx, "o1"));
            cache.mark_workspace_dirty(&root);
            assert!(cache.get_mut(&k1).unwrap().dirty_db);
            assert!(!cache.get_mut(&other).unwrap().dirty_db);
        });
    }

    #[cfg(feature = "ui-tests")]
    #[gpui_kit::test]
    fn warm_and_cold_switch_restore_turns_folds_and_scroll(cx: &mut gpui_kit::TestAppContext) {
        use super::super::{Desk, Library, Preferences, Tasks, syntax};
        use gpui_kit::{base::Root, px, size, test::TestWindowExt};
        use turnforge::{Harness, Start};

        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("sessions.sqlite");
        let ws = crate::store::Workspace::open(tmp.path()).unwrap();
        {
            let mut h = Harness::open(&db).unwrap();
            for (topic, req, input, output) in [
                (
                    "topic-a",
                    "req-a1",
                    "第一轮提问",
                    "第一轮长回复\n\n".repeat(40),
                ),
                (
                    "topic-a",
                    "req-a2",
                    "第二轮提问",
                    "第二轮回复\n\n".repeat(30),
                ),
                ("topic-b", "req-b1", "会话B提问", "会话B回复".to_owned()),
            ] {
                let Start::Ready { ticket, .. } = h
                    .begin(&ws.key(topic), "codex-app-server", req, input)
                    .unwrap()
                else {
                    panic!("expected ready ticket");
                };
                h.bind(&ticket, topic).unwrap();
                if req == "req-a1" {
                    h.complete_with_parts(
                        &ticket,
                        &output,
                        &turnforge::TurnParts {
                            items: vec![turnforge::TurnPart::Summary {
                                text: "折叠摘要".into(),
                            }],
                            ..Default::default()
                        },
                    )
                    .unwrap();
                } else {
                    h.complete(&ticket, &output).unwrap();
                }
            }
        }
        cx.update(|cx| {
            gpui_kit::init(cx);
            syntax::install_palette(cx);
            cx.set_global(Library::load(&db));
            cx.set_global(Preferences::load(&db));
            cx.set_global(Tasks::default());
        });
        let mut desk = None;
        let handle = cx.open_window(size(px(1100.), px(720.)), |w, cx| {
            let view = cx.new(|cx| Desk::new(db.clone(), Some(ws.root.clone()), w, cx));
            desk = Some(view.clone());
            Root::new(view, w, cx)
        });
        let desk = desk.unwrap();
        cx.run_until_parked();

        // Load topic-a (cold), wait for DB load, scroll to top and fold turn 0.
        cx.update_window(handle.into(), |_, w, cx| {
            desk.update(cx, |s, cx| s.select("topic-a".into(), w, cx));
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(handle.into(), |_, w, cx| {
            w.render_frame(cx);
            desk.update(cx, |s, cx| {
                assert!(!s.loading);
                assert_eq!(s.data.turns.len(), 2);
                s.show_row(0);
                s.toggle_question_disclosure(0, "req-a1".into(), cx);
                assert!(!s.transcript_list.is_following_tail());
            });
            w.render_frame(cx);
        })
        .unwrap();

        // Switch to topic-b (cold), wait for load.
        cx.update_window(handle.into(), |_, w, cx| {
            desk.update(cx, |s, cx| {
                s.select("topic-b".into(), w, cx);
                assert!(s.sessions.contains(&(ws.root.clone(), "topic-a".into())));
            });
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(handle.into(), |_, _, cx| {
            let s = desk.read(cx);
            assert_eq!(s.selected, "topic-b");
            assert_eq!(s.data.turns.len(), 1);
            assert_eq!(s.data.turns[0].output, "会话B回复");
        })
        .unwrap();

        // A warm hit must restore the visible rows without a loading transition.
        cx.update_window(handle.into(), |_, w, cx| {
            desk.update(cx, |s, cx| {
                s.select("topic-a".into(), w, cx);
                assert!(
                    !s.loading,
                    "returning to a warm session must not enter loading state"
                );
                assert_eq!(s.data.turns.len(), 2);
                assert_eq!(s.data.turns[0].request, "req-a1");
                assert!(!s.transcript_list.is_following_tail());
                assert_eq!(s.transcript_list.logical_scroll_top().item_ix, 0);
                assert!(s.sessions.contains(&(ws.root.clone(), "topic-b".into())));
            });
        })
        .unwrap();

        cx.update_window(handle.into(), |_, w, cx| {
            desk.update(cx, |s, cx| {
                s.sessions.max_hot = 0;
                s.select("topic-b".into(), w, cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(handle.into(), |_, w, cx| {
            desk.update(cx, |s, cx| {
                let parked = s
                    .sessions
                    .get_mut(&(ws.root.clone(), "topic-a".into()))
                    .unwrap();
                assert!(matches!(parked.cold_pack, super::Storage::Cold(_)));
                assert!(parked.data.turns.is_empty());
                assert!(parked.data.timeline.is_empty());
                s.select("topic-a".into(), w, cx);
                assert!(s.loading);
            });
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(handle.into(), |_, w, cx| {
            w.render_frame(cx);
            let s = desk.read(cx);
            assert!(!s.loading);
            assert_eq!(s.data.turns.len(), 2);
            assert_eq!(s.data.turns[0].request, "req-a1");
            assert!(matches!(&s.data.timeline["req-a1"].items[0],turnforge::TurnPart::Summary{text} if text=="折叠摘要"));
            assert!(!s.transcript_list.is_following_tail());
        })
        .unwrap();
    }

    #[cfg(feature = "ui-tests")]
    #[gpui_kit::test]
    fn restart_preserves_a_single_long_answer_and_return_to_latest(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        use super::super::{Desk, Library, Preferences, Tasks, syntax};
        use gpui_kit::{base::Root, px, size, test::TestWindowExt};
        use turnforge::{Harness, Start};

        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("sessions.sqlite");
        let ws = crate::store::Workspace::open(tmp.path()).unwrap();
        let mut h = Harness::open(&db).unwrap();
        let Start::Ready { ticket, .. } = h
            .begin(&ws.key("history"), "codex-app-server", "first", "提问")
            .unwrap()
        else {
            panic!()
        };
        h.bind(&ticket, "original").unwrap();
        h.complete(
            &ticket,
            &"一段长回答，含有 **Markdown** 正文。\n\n".repeat(90),
        )
        .unwrap();
        cx.update(|cx| {
            gpui_kit::init(cx);
            syntax::install_palette(cx);
            cx.set_global(Library::load(&db));
            cx.set_global(Preferences::load(&db));
            cx.set_global(Tasks::default());
        });
        for pass in 0..4 {
            cx.update(|cx| cx.set_global(Positions::load(&db)));
            let mut desk = None;
            let window = cx.open_window(size(px(1080.), px(720.)), |w, cx| {
                let view = cx.new(|cx| {
                    let mut s = Desk::new(db.clone(), None, w, cx);
                    s.open_workspace(&ws.root, Some("history".into()), w, cx);
                    s
                });
                desk = Some(view.clone());
                Root::new(view, w, cx)
            });
            let desk = desk.unwrap();
            cx.run_until_parked();
            cx.update_window(window.into(), |_, w, cx| {
                w.render_frame(cx);
                w.render_frame(cx);
                desk.update(cx, |s, cx| {
                    let list = s.transcript_list.clone();
                    assert!(list.max_offset_for_scrollbar().y > px(200.));
                    match pass {
                        0 => {
                            assert!(s.follows_reply());
                            list.scroll_to(ListOffset {
                                item_ix: 0,
                                offset_in_item: px(93.),
                            });
                        }
                        1 => {
                            assert_eq!(list.logical_scroll_top().offset_in_item, px(93.));
                            s.show_row(0);
                        }
                        2 => {
                            assert!(!s.follows_reply());
                            assert_eq!(list.logical_scroll_top().offset_in_item, px(0.));
                            list.set_follow_mode(gpui_kit::FollowMode::Normal);
                            list.set_offset_from_scrollbar(gpui_kit::point(
                                px(0.),
                                -list.max_offset_for_scrollbar().y,
                            ));
                            assert!(s.remember_tail());
                        }
                        _ => assert!(s.follows_reply()),
                    }
                    s.save_position(true, cx);
                });
                w.remove_window();
            })
            .unwrap();
            drop(desk);
            cx.run_until_parked();
        }
    }

    #[cfg(feature = "ui-tests")]
    #[gpui_kit::test]
    fn long_session_opens_hot_tail_copies_all_and_prepends_older_page_without_jump(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        use super::super::{Desk, Library, Preferences, Tasks, syntax};
        use gpui_kit::{base::Root, px, size, test::TestWindowExt};
        use turnforge::{Harness, Start};

        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("sessions.sqlite");
        let ws = crate::store::Workspace::open(tmp.path()).unwrap();
        let total = 60usize;
        {
            let mut h = Harness::open(&db).unwrap();
            for i in 0..total {
                let Start::Ready { ticket, .. } = h
                    .begin(
                        &ws.key("long-topic"),
                        "codex-app-server",
                        &format!("req-{i}"),
                        &format!("第 {i} 轮提问"),
                    )
                    .unwrap()
                else {
                    panic!("expected ready ticket");
                };
                h.bind(&ticket, "long-thread").unwrap();
                h.complete_with_parts(
                    &ticket,
                    &format!("第 {i} 轮回复内容"),
                    &turnforge::TurnParts {
                        items: vec![turnforge::TurnPart::Summary {
                            text: format!("摘要 {i}"),
                        }],
                        ..Default::default()
                    },
                )
                .unwrap();
            }
        }
        cx.update(|cx| {
            gpui_kit::init(cx);
            syntax::install_palette(cx);
            cx.set_global(Library::load(&db));
            cx.set_global(Preferences::load(&db));
            cx.set_global(Tasks::default());
        });
        let mut desk = None;
        let handle = cx.open_window(size(px(1100.), px(720.)), |w, cx| {
            let view = cx.new(|cx| Desk::new(db.clone(), Some(ws.root.clone()), w, cx));
            desk = Some(view.clone());
            Root::new(view, w, cx)
        });
        let desk = desk.unwrap();
        cx.run_until_parked();

        cx.update_window(handle.into(), |_, w, cx| {
            desk.update(cx, |s, cx| s.select("long-topic".into(), w, cx));
        })
        .unwrap();
        cx.run_until_parked();

        // Only the newest HOT_TAIL_TURNS (36) are loaded initially; copy-conversation still copies all 60.
        let mut anchor_before = 0usize;
        cx.update_window(handle.into(), |_, w, cx| {
            w.render_frame(cx);
            {
                let s = desk.read(cx);
                assert_eq!(s.data.turns.len(), crate::store::HOT_TAIL_TURNS);
                assert_eq!(s.data.total_turns, total);
                assert!(s.data.oldest_cursor.is_some());
                assert_eq!(s.data.timeline.len(), crate::store::HOT_TAIL_TURNS);
                assert!(!s.data.timeline.contains_key("req-0"));
                assert_eq!(s.data.turns[0].request, "req-24");
                assert_eq!(s.data.turns.last().unwrap().request, "req-59");
            }
            desk.update(cx, |s, cx| {
                s.open_find(w, cx);
                assert!(!s.loading_older, "empty find must not defeat pagination");
                s.close_find(w, cx);
            });
            w.render_frame(cx);
            w.click("session-actions", cx);
            w.render_frame(cx);
            assert!(w.find("popup-menu").visible());
            w.press("down", cx);
            w.press("enter", cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(handle.into(), |_, _, cx| {
            let copied = cx.read_from_clipboard().unwrap().text().unwrap();
            assert!(copied.contains("第 0 轮提问"));
            assert!(copied.contains("第 59 轮回复内容"));

            // Anchor on turn index 5 (req-29), then load the older page.
            desk.update(cx, |s, cx| {
                s.show_row(s.reading.rows.first(5));
                anchor_before = s.transcript_list.logical_scroll_top().item_ix;
                s.load_older_turns(crate::store::OLDER_PAGE_TURNS, cx);
            });
        })
        .unwrap();
        cx.run_until_parked();

        // Older 24 turns prepended cleanly; scroll anchor shifted by 24 rows (zero visual jump).
        cx.update_window(handle.into(), |_, w, cx| {
            w.render_frame(cx);
            let s = desk.read(cx);
            assert_eq!(s.data.turns.len(), total);
            assert!(s.data.oldest_cursor.is_none());
            assert_eq!(s.data.timeline.len(), total);
            assert!(s.data.timeline.contains_key("req-0"));
            assert_eq!(s.data.turns[0].request, "req-0");
            assert_eq!(s.data.turns[29].request, "req-29");
            assert_eq!(
                s.transcript_list.logical_scroll_top().item_ix,
                anchor_before + 24
            );
        })
        .unwrap();

        // Evict the entire transcript, then reload an older page by request ID.
        // The offset belongs to A, while B starts at the bottom independently.
        cx.update_window(handle.into(), |_, w, cx| {
            desk.update(cx, |s, cx| {
                s.sessions = SessionCache::with_capacity(0);
                s.transcript_list.scroll_to(ListOffset {
                    item_ix: s.reading.rows.first(3),
                    offset_in_item: px(9.),
                });
                s.select("elsewhere".into(), w, cx);
                assert_eq!(s.sessions.len(), 0);
            });
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(handle.into(), |_, w, cx| {
            // Discard all in-memory marks to force the same read as a new process.
            cx.set_global(Positions::load(&db));
            assert_eq!(
                cx.global::<Positions>().last_topic(&ws.root).unwrap(),
                "long-topic"
            );
            desk.update(cx, |s, cx| s.select("long-topic".into(), w, cx));
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(handle.into(), |_, w, cx| {
            w.render_frame(cx);
            desk.update(cx, |s, cx| {
                let top = s.transcript_list.logical_scroll_top();
                assert_eq!(top.item_ix, s.reading.rows.first(3));
                assert_eq!(top.offset_in_item, px(9.));
                assert_eq!(s.data.turns[3].request, "req-3");
                assert!(!s.follows_reply());
                s.transcript_list
                    .set_follow_mode(gpui_kit::FollowMode::Tail);
                s.select("elsewhere".into(), w, cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(handle.into(), |_, w, cx| {
            cx.set_global(Positions::load(&db));
            desk.update(cx, |s, cx| s.select("long-topic".into(), w, cx));
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(handle.into(), |_, w, cx| {
            w.render_frame(cx);
            let s = desk.read(cx);
            assert!(s.follows_reply());
            assert_eq!(s.data.turns.len(), crate::store::HOT_TAIL_TURNS);
        })
        .unwrap();
    }
}
