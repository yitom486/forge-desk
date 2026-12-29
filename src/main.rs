#![cfg_attr(all(windows, not(test)), windows_subsystem = "windows")]
extern crate gpui_kit as gpui;
mod agent;
mod attachment;
mod background_host;
mod changes;
mod checkpoint;
#[cfg(feature = "dev-reload")]
mod dev;
mod drafts;
mod files;
mod instance;
mod interaction;
mod ipc;
mod library;
mod media_cache;
#[cfg(feature = "frame-profiler")]
mod scroll_bench;
use library::Library;
mod preferences;
mod session_settings;
use preferences::Preferences;
mod profiles;
mod project_env;
mod report;
#[cfg(any(feature = "dev-reload", desk_updates))]
mod restart;
mod shell;
mod store;
#[cfg(test)]
mod tests;
mod turn;
#[cfg(desk_updates)]
mod updates;
mod view;
mod worker;
use agent::{Job, Request};
use gpui_kit::{
    component::{
        Theme, ThemeMode,
        input::{InputEvent, InputState, TextareaState},
        text::TextViewState,
    },
    *,
};
use std::{
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use store::{Snapshot, Workspace};
use uuid::Uuid;

#[derive(Clone, Default)]
struct AgentPool(agent::SessionPool);

impl Global for AgentPool {}

// The DB handoff owns at most one explicit submit. Navigation or a changed
// draft cancels it, and a failed/unknown receipt never dispatches anything.
#[derive(Default)]
enum Handoff {
    #[default]
    Idle,
    Refreshing,
    Submit {
        text: String,
        media: Option<String>,
    },
}

pub(crate) fn unread_kind_for_phase(phase: agent::Phase, failed: bool) -> Option<library::Unread> {
    use agent::Phase;
    if failed || matches!(phase, Phase::SetupFailed | Phase::CheckReceipt) {
        Some(library::Unread::Failed)
    } else if matches!(phase, Phase::Completed | Phase::Replayed) {
        Some(library::Unread::Reply)
    } else {
        None
    }
}

struct Desk {
    attachment: Option<attachment::Attachments>,
    db: PathBuf,
    form: Option<view::FormView>,
    mentions: view::Mentions,
    agents: view::Agents,
    queue: view::Queue,
    window: AnyWindowHandle,
    workspace: Option<Workspace>,
    workspace_panel: bool,
    environment_page: view::environment::Page,
    navigation_focus: FocusHandle,
    dock: view::Dock,
    restoring: bool,
    window_note: Option<String>,
    selected: String,
    drafts: drafts::Drafts,
    draft_base: String,
    // Conflict baselines stay window-local, including across topic switches.
    stashed_bases: drafts::Drafts,
    backup: Option<Task<()>>,
    rename: Option<Entity<InputState>>,
    session_filter: Entity<InputState>,
    history: view::History,
    last_topics: std::collections::HashMap<PathBuf, String>,
    data: Snapshot,
    input: Entity<TextareaState>,
    transcript_list: ListState,
    find: Option<view::Find>,
    reading: view::Reading,
    task_filter: view::TaskFilter,
    task_watches: Vec<Task<()>>,
    reply: Entity<TextViewState>,
    write: bool,
    job: Option<Job>,
    task_serial: Option<usize>,
    frames: turn::ProgressFrames,
    closing: view::Closing,
    cancelling: bool,
    question: String,
    partial: String,
    status: String,
    turn_bar: view::TurnBar,
    models: Option<Entity<view::Models>>,
    session_models: std::collections::HashMap<(PathBuf, String), view::Catalog>,
    agent_write: bool,
    report: report::Report,
    report_id: String,
    tool_view: view::ToolView,
    notice: Option<String>,
    loading: bool,
    loading_older: bool,
    handoff: Handoff,
    pending_action: view::PendingAction,
    recovered_checkpoint: Option<checkpoint::LiveCheckpoint>,
    last_checkpoint: Option<Instant>,
    last_checkpoint_len: usize,
    picking: bool,
    editors: Vec<WeakEntity<view::Project>>,
    changes: Option<view::Review>,
    review_base: Option<std::sync::Arc<changes::baseline::Baseline>>,
    loading_changes: bool,
    commit: Entity<InputState>,
    confirm_commit: Option<String>,
    git_notice: Option<String>,
    views: view::Panes,
    sessions: view::SessionCache,
    workspace_summaries: std::collections::HashMap<PathBuf, store::WorkspaceSummary>,
    workspace_summaries_token: std::sync::Arc<()>,
}

impl Desk {
    fn new(
        db: PathBuf,
        initial: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        #[cfg(feature = "frame-profiler")]
        window.set_debug_frame_overlay_mode(DebugFrameOverlayMode::Full);

        if cx.try_global::<project_env::Grants>().is_none() {
            cx.set_global(project_env::Grants::load(&db));
        }
        cx.observe_global::<project_env::Grants>(|s, cx| {
            s.notify_composer(cx);
            if s.workspace_panel {
                cx.notify();
            }
        })
        .detach();
        if cx.try_global::<view::Positions>().is_none() {
            cx.set_global(view::Positions::load(&db));
        }
        if cx
            .try_global::<session_settings::SessionSettings>()
            .is_none()
        {
            cx.set_global(session_settings::SessionSettings::load(&db));
        }
        cx.observe_global::<session_settings::SessionSettings>(|s, cx| s.notify_composer(cx))
            .detach();
        view::theme::watch(window);
        instance::track(window, cx);
        cx.observe_window_bounds(window, |s, _, cx| {
            view::placement::schedule(&s.db, cx);
            s.notify_header(cx);
        })
        .detach();
        cx.observe_window_appearance(window, |s, _, cx| s.notify_header(cx))
            .detach();
        let weak = cx.weak_entity();
        window.on_window_should_close(cx, move |w, cx| {
            weak.update(cx, |desk, cx| desk.request_close(w, cx))
                .unwrap_or(true)
        });
        cx.observe_self(|s, cx| s.notify_all_panes(cx)).detach();
        cx.observe_global::<Library>(|s, cx| {
            if cx.global::<Library>().drafts.is_none() {
                s.draft_base.clear();
                s.stashed_bases = Default::default();
            }
            cx.notify();
        })
        .detach();
        #[cfg(desk_updates)]
        cx.observe_global::<updates::State>(|s, cx| {
            s.notify_sidebar(cx);
            cx.notify();
        })
        .detach();
        cx.observe_global::<Preferences>(|s, cx| {
            s.refresh_workspace_summaries(cx);
            cx.notify();
        })
        .detach();
        cx.observe_global::<view::Tasks>(|s, cx| s.watch_tasks(cx))
            .detach();
        cx.observe_global::<view::Finished>(|s, cx| {
            let finished = cx.global::<view::Finished>();
            let finished_root = finished.root.clone();
            let finished_topic = finished.topic.clone();
            let finished_window = finished.window;
            let finished_phase = finished.phase;
            s.sessions.mark_workspace_dirty(&finished_root);
            if finished_window.is_none()
                && !s.is_current_session(&(finished_root.clone(), finished_topic.clone()))
                && !s.is_viewed_in_other_window(&finished_root, &finished_topic, cx)
                && let Some(kind) = unread_kind_for_phase(finished_phase, false)
            {
                cx.update_global::<Library, _>(|lib, _| {
                    lib.mark_unread(&finished_root, &finished_topic, kind, &s.db);
                });
            }
            s.refresh_workspace_summaries(cx);
            if s.workspace
                .as_ref()
                .is_none_or(|ws| ws.root != finished_root)
            {
                return;
            }
            let other_session = finished_window != Some(s.window) || s.selected != finished_topic;
            if s.job.is_none() && !s.loading && !s.queue.editing && other_session {
                if s.is_scroll_active() {
                    s.reading.deferred_reload = true;
                } else {
                    s.reload_silent(false, cx);
                }
            }
            s.dock.task_finished(cx);
            cx.notify();
        })
        .detach();
        cx.on_release(|s, cx| {
            s.save_position(true, cx);
            s.flush_draft(cx);
            cx.update_global::<Library, _>(|lib, _| lib.finish_backup(&s.db));
            // Only an owning window has a Job. Observer tasks hold no controls.
            drop(s.job.take());
            s.sessions.drop_all_jobs();
        })
        .detach();
        let input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .placeholder("描述任务，输入 @ 引用项目文件…")
                .auto_grow(2, 6)
                .submit_on_enter(true)
        });
        cx.subscribe_in(
            &input,
            window,
            |s: &mut Self, src, event: &InputEvent, w, cx| {
                use gpui_kit::component::WindowExt as _;
                if let InputEvent::PressEnter {
                    shift: false,
                    secondary,
                } = *event
                    && !src.read(cx).is_composing()
                    && s.transcript_visible()
                    && !w.has_active_dialog(cx)
                {
                    if secondary && s.job.is_some() && !s.queue.in_editor() {
                        if s.profile().is_some_and(|p| p.steer)
                            && s.job.as_ref().is_some_and(|j| j.steering.is_some())
                        {
                            s.steer(w, cx);
                        } else {
                            s.interrupt_send_draft(w, cx);
                        }
                    } else {
                        s.send(w, cx);
                    }
                }
            },
        )
        .detach();
        cx.observe(&input, |s, _, cx| {
            if let Handoff::Submit { text, .. } = &s.handoff
                && s.input.read(cx).value().as_ref() != text.as_str()
            {
                s.handoff = Handoff::Refreshing;
                s.notice = None;
            }
            s.on_input_changed(cx);
            if cx.global::<Library>().drafts.is_some()
                && s.backup.is_none()
                && s.input.read(cx).value().as_ref() != s.draft_base
            {
                s.schedule_draft_backup(Duration::from_millis(500), cx);
            }
        })
        .detach();
        let session_filter =
            cx.new(|cx| InputState::new(window, cx).placeholder("筛选标题或智能体"));
        cx.subscribe(&session_filter, |s, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                s.search_history(cx);
            }
        })
        .detach();
        let commit = cx.new(|cx| InputState::new(window, cx).placeholder("本地提交说明"));
        cx.subscribe(&commit, |s, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                s.confirm_commit = None;
                cx.notify();
            }
        })
        .detach();
        let views = view::Panes::new(cx);
        let mut desk = Self {
            commit,
            confirm_commit: None,
            git_notice: None,
            views,
            sessions: view::SessionCache::default(),
            drafts: Default::default(),
            draft_base: String::new(),
            stashed_bases: Default::default(),
            backup: None,
            rename: None,
            session_filter,
            history: Default::default(),
            last_topics: Default::default(),
            attachment: None,
            mentions: Default::default(),
            db,
            form: None,
            agents: view::Agents::load(),
            queue: Default::default(),
            window: window.window_handle(),
            workspace: None,
            workspace_panel: false,
            environment_page: Default::default(),
            navigation_focus: cx.focus_handle(),
            dock: Default::default(),
            restoring: false,
            window_note: None,
            selected: profiles::default_topic(),
            data: Snapshot::default(),
            input,
            find: None,
            reading: Default::default(),
            task_filter: Default::default(),
            task_watches: Vec::new(),
            transcript_list: Self::transcript_state(cx),
            reply: cx.new(|cx| TextViewState::markdown("", cx)),
            write: false,
            job: None,
            task_serial: None,
            frames: Default::default(),
            closing: Default::default(),
            cancelling: false,
            question: String::new(),
            partial: String::new(),
            status: String::new(),
            turn_bar: Default::default(),
            models: None,
            session_models: Default::default(),
            agent_write: false,
            report: Default::default(),
            report_id: String::new(),
            tool_view: Default::default(),
            notice: None,
            loading: false,
            loading_older: false,
            handoff: Handoff::Idle,
            pending_action: view::PendingAction::Idle,
            recovered_checkpoint: None,
            last_checkpoint: None,
            last_checkpoint_len: 0,
            picking: false,
            editors: Vec::new(),
            changes: None,
            review_base: None,
            loading_changes: false,
            workspace_summaries: Default::default(),
            workspace_summaries_token: Default::default(),
        };
        desk.watch_tasks(cx);
        desk.watch_reply(cx);
        if let Some(path) = initial {
            desk.set_workspace(&path, window, cx);
        } else {
            desk.refresh_workspace_summaries(cx);
        }
        desk
    }

    pub(crate) fn current_session_key(&self) -> Option<view::SessionKey> {
        self.workspace
            .as_ref()
            .map(|ws| (ws.root.clone(), self.selected.clone()))
    }

    pub(crate) fn is_current_session(&self, key: &view::SessionKey) -> bool {
        self.workspace
            .as_ref()
            .is_some_and(|ws| ws.root == key.0 && self.selected == key.1)
    }

    fn nav_blocked(&self) -> bool {
        self.queue.editing
            || self.queue.steering
            || self.picking
            || self.loading_changes
            || self.pending_action.is_resolving()
    }

    pub(crate) fn focus_session(
        &mut self,
        root: &Path,
        topic: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.workspace.as_ref().is_some_and(|ws| ws.root == root) {
            self.select(topic, window, cx);
        } else {
            self.open_workspace(root, Some(topic), window, cx);
        }
    }

    fn set_workspace(&mut self, path: &Path, window: &mut Window, cx: &mut Context<Self>) {
        self.open_workspace(path, None, window, cx);
    }

    fn open_workspace(
        &mut self,
        path: &Path,
        topic: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.nav_blocked() {
            return;
        }
        match Workspace::open(path) {
            Ok(ws) => self.enter_workspace(ws, topic, window, cx),
            Err(e) => {
                self.notice = Some(e.to_string());
                self.workspace_panel = false;
                cx.notify();
            }
        }
    }

    pub(crate) fn refresh_workspace_summaries(&mut self, cx: &mut Context<Self>) {
        let mut roots = cx.global::<Preferences>().recent.clone();
        if let Some(ws) = &self.workspace
            && !roots.contains(&ws.root)
        {
            roots.push(ws.root.clone());
        }
        if roots.is_empty() {
            self.workspace_summaries.clear();
            return;
        }
        let db = self.db.clone();
        self.workspace_summaries_token = std::sync::Arc::new(());
        let token = std::sync::Arc::downgrade(&self.workspace_summaries_token);
        let task = cx.background_spawn(async move { store::load_workspace_summaries(&db, &roots) });
        cx.spawn(async move |this, cx| {
            let loaded = task.await;
            let _ = this.update(cx, |s, cx| {
                if token.strong_count() == 0 {
                    return;
                }
                for (root, mut summary) in loaded {
                    if let Some(existing) = s.workspace_summaries.get(&root) {
                        for (topic, &seq) in &existing.session_seqs {
                            if let Some(cur) = summary.session_seqs.get_mut(topic) {
                                *cur = (*cur).max(seq);
                            }
                        }
                        summary.max_sequence = summary
                            .max_sequence
                            .max(summary.session_seqs.values().copied().max().unwrap_or(0));
                    }
                    s.workspace_summaries.insert(root, summary);
                }
                s.sync_active_workspace_summary();
                s.notify_sidebar(cx);
            });
        })
        .detach();
    }

    pub(crate) fn is_viewed_in_other_window(&self, root: &Path, topic: &str, cx: &App) -> bool {
        view::windows_except::<Desk>(cx, Some(self.window)).any(|(_, view)| {
            let s = view.read(cx);
            s.workspace.as_ref().is_some_and(|ws| ws.root == root) && s.selected == topic
        })
    }

    pub(crate) fn mark_current_session_read(&self, cx: &mut Context<Self>) {
        let Some(ws) = &self.workspace else { return };
        let root = ws.root.clone();
        let topic = self.selected.clone();
        cx.update_global::<Library, _>(|lib, _| {
            lib.mark_read(&root, &topic, &self.db);
        });
    }

    pub(crate) fn sync_active_workspace_summary(&mut self) {
        let Some(ws) = &self.workspace else {
            return;
        };
        let entry = self.workspace_summaries.entry(ws.root.clone()).or_default();
        if !self.data.sessions.is_empty() || entry.sessions.is_empty() {
            entry.sessions = self.data.sessions.clone();
        }
        entry.pending_receipts = self.data.pending_receipts.clone();
        for (topic, &seq) in &self.data.session_seqs {
            entry
                .session_seqs
                .entry(topic.clone())
                .and_modify(|cur| *cur = (*cur).max(seq))
                .or_insert(seq);
        }
        entry.max_sequence = entry
            .session_seqs
            .values()
            .copied()
            .max()
            .unwrap_or(0)
            .max(entry.max_sequence);
    }

    fn next_activity_sequence(&self) -> i64 {
        let from_summaries = self
            .workspace_summaries
            .values()
            .map(|s| s.max_sequence)
            .max()
            .unwrap_or(0);
        let from_active = self.data.session_seqs.values().copied().max().unwrap_or(0);
        from_summaries.max(from_active).saturating_add(1)
    }

    pub(crate) fn record_session_sent(
        &mut self,
        root: &Path,
        topic: &str,
        question: &str,
        cx: &mut Context<Self>,
    ) {
        let now = store::now_ms();
        cx.update_global::<Library, _>(|lib, _| {
            lib.edit(root, topic, |n| {
                n.last_sent_ms = n.last_sent_ms.max(now);
                n.created = false;
                n.unread = None;
            });
            lib.save(&self.db);
        });
        let seq = self.next_activity_sequence();
        let title: String = question
            .trim()
            .lines()
            .next()
            .unwrap_or("新会话")
            .chars()
            .take(45)
            .collect();
        if self.workspace.as_ref().is_some_and(|ws| ws.root == root) {
            self.data.session_seqs.insert(topic.to_owned(), seq);
            if !self.data.sessions.iter().any(|(id, _)| id == topic) {
                self.data
                    .sessions
                    .insert(0, (topic.to_owned(), title.clone()));
            }
        }
        let entry = self.workspace_summaries.entry(root.to_owned()).or_default();
        entry.session_seqs.insert(topic.to_owned(), seq);
        entry.max_sequence = entry.max_sequence.max(seq);
        if !entry.sessions.iter().any(|(id, _)| id == topic) {
            entry.sessions.insert(0, (topic.to_owned(), title));
        }
        self.notify_sidebar(cx);
    }

    fn prune_empty_current_session(
        &mut self,
        next: Option<(&Path, &str)>,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(ws) = self.workspace.as_ref() else {
            return false;
        };
        if next.is_some_and(|(root, topic)| root == ws.root && topic == self.selected) {
            return false;
        }
        if self.loading
            || self.data.total_turns > 0
            || !self.data.turns.is_empty()
            || self
                .data
                .sessions
                .iter()
                .any(|(id, _)| id == &self.selected)
            || self.job.is_some()
            || self.data.background.is_some()
            || self.data.pending
            || self.has_queued()
            || self.agents.approval.is_some()
            || self.form.is_some()
            || !self.input.read(cx).value().trim().is_empty()
            || self.attachment.is_some()
            || !self.drafts.get(&ws.root, &self.selected).trim().is_empty()
            || cx
                .global::<view::Tasks>()
                .active(&ws.root, &self.selected)
                .is_some()
        {
            return false;
        }
        let prunable = cx
            .global::<Library>()
            .labels(&ws.root)
            .and_then(|m| m.get(&self.selected))
            .is_some_and(|n| {
                n.created
                    && n.title.is_empty()
                    && !n.pinned
                    && !n.archived
                    && n.last_sent_ms == 0
                    && n.unread.is_none()
            });
        if !prunable {
            return false;
        }
        let root = ws.root.clone();
        let topic = self.selected.clone();
        let key = ws.key(&topic);
        cx.update_global::<Library, _>(|lib, _| {
            lib.edit(&root, &topic, |n| n.created = false);
            lib.save(&self.db);
        });
        if let Some(pool) = cx.try_global::<AgentPool>() {
            pool.0.evict_key(&key);
        }
        if self.last_topics.get(&root).is_some_and(|t| t == &topic) {
            self.last_topics.remove(&root);
        }
        self.sessions.take(&(root, topic));
        self.pending_action = view::PendingAction::Idle;
        self.loading = false;
        self.loading_older = false;
        true
    }

    fn enter_workspace(
        &mut self,
        ws: Workspace,
        initial: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.update_global::<Preferences, _>(|prefs, _| prefs.opened(&ws.root, &self.db));
        self.stash_draft(cx);
        let same_ws = self
            .workspace
            .as_ref()
            .is_some_and(|old| old.root == ws.root);
        let (carried_sessions, carried_seqs) = if same_ws {
            (self.data.sessions.clone(), self.data.session_seqs.clone())
        } else if let Some(summary) = self.workspace_summaries.get(&ws.root) {
            (summary.sessions.clone(), summary.session_seqs.clone())
        } else {
            (Vec::new(), Default::default())
        };
        let topic = initial.unwrap_or_else(|| {
            self.last_topics
                .get(&ws.root)
                .or_else(|| cx.global::<view::Positions>().last_topic(&ws.root))
                .or_else(|| {
                    self.workspace_summaries
                        .get(&ws.root)
                        .and_then(|s| s.sessions.first().map(|(id, _)| id))
                })
                .filter(|id| !cx.global::<Library>().archived(&ws.root, id))
                .filter(|id| {
                    cx.global::<view::Tasks>()
                        .active(&ws.root, id)
                        .is_none_or(|(win, _)| win == self.window)
                })
                .cloned()
                .unwrap_or_else(|| self.next_topic())
        });
        if same_ws && self.selected == topic {
            self.workspace_panel = false;
            self.close_review(cx);
            self.agents.panel = None;
            cx.notify();
            return;
        }
        let pruned = self.prune_empty_current_session(Some((&ws.root, &topic)), cx);
        if !pruned {
            if let Some(old) = &self.workspace {
                self.last_topics
                    .insert(old.root.clone(), self.selected.clone());
            }
            self.park_current_session(cx);
        }
        if !same_ws {
            self.review_base = None;
            self.dock.change_workspace(cx);
        }
        let mut collapsed_workspaces = std::mem::take(&mut self.history.collapsed_workspaces);
        collapsed_workspaces.remove(&ws.root);
        self.workspace = Some(ws);
        self.window_note = None;
        self.history = Default::default();
        self.history.collapsed_workspaces = collapsed_workspaces;
        self.session_filter.update(cx, |i, cx| {
            i.set_placeholder("筛选标题或智能体", window, cx);
            i.set_value("", window, cx);
        });
        self.show_topic_with_sessions(topic, carried_sessions, carried_seqs, window, cx);
        self.refresh_workspace_summaries(cx);
    }

    fn choose(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.choose_for_session(None, false, window, cx);
    }

    fn choose_for_session(
        &mut self,
        agent: Option<String>,
        separate: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.nav_blocked() {
            return;
        }
        self.picking = true;
        let dialog = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("选择受信任的项目目录".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = dialog.await;
            let _ = this.update_in(cx, |s, w, cx| {
                s.picking = false;
                match result {
                    Ok(Ok(Some(paths))) => {
                        if let Some(path) = paths.first() {
                            match Workspace::open(path) {
                                Ok(ws) => s.new_session(ws.root, agent, separate, w, cx),
                                Err(e) => s.notice = Some(e.to_string()),
                            }
                        }
                    }
                    Ok(Ok(None)) => {}
                    _ => {
                        s.workspace_panel = false;
                        s.notice =
                            Some("无法启动文件选择器。可以用 forge-desk <项目路径> 启动。".into())
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn schedule_draft_backup(&mut self, delay: Duration, cx: &mut Context<Self>) {
        self.backup = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(delay).await;
            let _ = this.update(cx, |s, cx| {
                s.backup = None;
                // Keep disk writes off active scroll frames; retry shortly once scrolling settles.
                if s.is_scroll_active() {
                    s.schedule_draft_backup(Duration::from_millis(200), cx);
                } else {
                    s.flush_draft(cx);
                }
            });
        }));
    }

    pub(crate) fn flush_deferred_after_scroll(&mut self, cx: &mut Context<Self>) {
        if self.reading.deferred_reload
            && !self.is_scroll_active()
            && self.job.is_none()
            && !self.loading
            && !self.queue.editing
        {
            self.reading.deferred_reload = false;
            self.reload_silent(false, cx);
        }
    }

    fn flush_draft(&mut self, cx: &mut App) {
        if cx.global::<Library>().drafts.is_some() {
            self.save_text(self.input.read(cx).value().to_string(), cx);
        }
    }

    fn save_text(&mut self, text: String, cx: &mut App) {
        if self.queue.in_editor() {
            return;
        }
        let Some(ws) = &self.workspace else { return };
        let Some(drafts) = &cx.global::<Library>().drafts else {
            return;
        };
        if text == self.draft_base {
            return;
        }
        let saved = drafts.get(&ws.root, &self.selected);
        if saved != self.draft_base && saved != text {
            self.notice = Some("其他窗口已修改这份草稿，当前文字仅保留在本窗口。".into());
            return;
        }
        self.draft_base = text.clone();
        cx.update_global::<Library, _>(|lib, cx| {
            if let Some(drafts) = &mut lib.drafts {
                drafts.put(&ws.root, &self.selected, text);
                lib.backup(&self.db, cx);
            }
        });
    }

    fn stash_draft(&mut self, cx: &mut App) {
        if let (Some(ws), Some(models)) = (&self.workspace, &self.models) {
            self.session_models.insert(
                (ws.root.clone(), self.selected.clone()),
                models.read(cx).catalog.clone(),
            );
        }
        self.flush_draft(cx);
        if cx.global::<Library>().drafts.is_some()
            && self.input.read(cx).value().as_ref() == self.draft_base
        {
            return;
        }
        if let Some(ws) = &self.workspace {
            let text = self.input.read(cx).value().to_string();
            if !text.is_empty() {
                self.stashed_bases
                    .put(&ws.root, &self.selected, self.draft_base.clone());
            }
            self.drafts.put(&ws.root, &self.selected, text);
        }
    }

    fn park_current_session(&mut self, cx: &mut Context<Self>) {
        let Some(key) = self.current_session_key() else {
            return;
        };
        // Never cache an incomplete cold load as a warm entry.
        if self.loading
            && matches!(self.handoff, Handoff::Idle)
            && self.job.is_none()
            && self.data.turns.is_empty()
            && self.question.is_empty()
        {
            self.reading.load_token = Default::default();
            self.loading = false;
            return;
        }
        if matches!(self.handoff, Handoff::Submit { .. }) {
            self.notice = None;
        }
        let mut pending_completed_reload =
            !matches!(std::mem::take(&mut self.handoff), Handoff::Idle);
        let mut dirty_db = self.loading || self.reading.deferred_reload || pending_completed_reload;
        if let Some(completed) = self.reading.finish_after_drain.take() {
            self.flush_revealed(cx);
            dirty_db = true;
            pending_completed_reload = completed;
        }
        let scroll_anchor = self.transcript_list.logical_scroll_top();
        let follow_tail = self.remember_tail();
        self.save_position(false, cx);
        self.reading.prepare_for_park();
        // Honor the safety invariant: queued follow-ups always pause on session switch,
        // and armed interrupt-sends never auto-fire off-screen.
        self.queue.pause_all();
        self.queue.interrupt = Default::default();
        let agent = self.agents.take_session(self.agent_write, self.write);
        self.agent_write = false;
        self.write = false;
        self.pending_action = view::PendingAction::Idle;
        self.loading = false;
        self.loading_older = false;
        let empty_reply = cx.new(|cx| TextViewState::markdown("", cx));
        let parked = view::ParkedSession {
            data: std::mem::take(&mut self.data),
            reading: std::mem::take(&mut self.reading),
            scroll_anchor,
            follow_tail,
            reply: std::mem::replace(&mut self.reply, empty_reply),
            job: self.job.take(),
            task_serial: self.task_serial.take(),
            cancelling: std::mem::take(&mut self.cancelling),
            question: std::mem::take(&mut self.question),
            partial: std::mem::take(&mut self.partial),
            recovered_checkpoint: self.recovered_checkpoint.take(),
            status: std::mem::take(&mut self.status),
            turn_bar: std::mem::take(&mut self.turn_bar),
            report: std::mem::take(&mut self.report),
            report_id: std::mem::take(&mut self.report_id),
            tool_view: std::mem::take(&mut self.tool_view),
            form: self.form.take(),
            queue: std::mem::take(&mut self.queue),
            agent,
            notice: self.notice.take(),
            dirty_db,
            pending_completed_reload,
            cold_pack: Default::default(),
            last_used: 0,
        };
        let needs_bg_reload = pending_completed_reload && parked.job.is_none();
        self.watch_reply(cx);
        self.sessions.park(key.clone(), parked);
        self.sessions.compact_cold_tier(cx);
        if needs_bg_reload {
            self.reload_parked_after_finish(key, cx);
        }
    }

    fn select(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.nav_blocked() {
            return;
        }
        if self.selected == id {
            self.mark_current_session_read(cx);
            self.workspace_panel = false;
            self.close_review(cx);
            self.agents.panel = None;
            cx.notify();
            return;
        }
        self.stash_draft(cx);
        let carried_sessions = self.data.sessions.clone();
        let carried_seqs = self.data.session_seqs.clone();
        let next_root = self.workspace.as_ref().map(|ws| ws.root.clone());
        let pruned = next_root
            .as_deref()
            .is_some_and(|root| self.prune_empty_current_session(Some((root, &id)), cx));
        if !pruned {
            self.park_current_session(cx);
        }
        self.show_topic_with_sessions(id, carried_sessions, carried_seqs, window, cx);
    }

    fn show_topic(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        self.show_topic_with_sessions(id, Vec::new(), Default::default(), window, cx);
    }

    fn show_topic_with_sessions(
        &mut self,
        id: String,
        carried_sessions: Vec<(String, String)>,
        carried_seqs: std::collections::HashMap<String, i64>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.backup = None;
        self.rename = None;
        self.commit.update(cx, |i, cx| i.set_value("", window, cx));
        let mut draft = String::new();
        self.draft_base.clear();
        let mut conflict = false;
        if let Some(ws) = &self.workspace {
            let saved = cx
                .global::<Library>()
                .drafts
                .as_ref()
                .map_or("", |d| d.get(&ws.root, &id));
            let base = self.stashed_bases.take(&ws.root, &id).unwrap_or_default();
            if let Some(local) = self.drafts.take(&ws.root, &id) {
                // The shared backup may have advanced since this window edited
                // the text. Never treat that newer text as the edit's origin.
                self.draft_base = if local == saved { local.clone() } else { base };
                conflict = saved != self.draft_base;
                draft = local;
            } else {
                self.draft_base = saved.to_owned();
                draft = self.draft_base.clone();
            }
        }
        let had_attachment = self.attachment.is_some();
        self.workspace_panel = false;
        self.pending_action = view::PendingAction::Idle;
        self.recovered_checkpoint = None;
        self.last_checkpoint = None;
        self.last_checkpoint_len = 0;
        self.attachment = None;
        self.mentions = Default::default();
        self.close_review(cx);
        self.history.locate = false;
        self.history.archived = self
            .workspace
            .as_ref()
            .is_some_and(|ws| cx.global::<Library>().archived(&ws.root, &id));
        self.selected = id.clone();
        self.mark_current_session_read(cx);
        view::placement::schedule(&self.db, cx);
        self.find = None;

        let switch_notice = if conflict {
            Some("其他窗口已修改这份草稿，当前文字仅保留在本窗口。".into())
        } else {
            had_attachment.then(|| "切换后，请重新选择需要发送的附件。".into())
        };

        let warm = self.workspace.as_ref().and_then(|ws| {
            let key = (ws.root.clone(), id.clone());
            crate::background_host::BackgroundHost::take(&key, cx)
                .or_else(|| self.sessions.take(&key))
        });
        if let Some(mut parked) = warm {
            if let Some(serial) = parked.task_serial {
                let target_window = self.window;
                let target_desk = cx.weak_entity();
                cx.update_global::<view::Tasks, _>(|tasks, _| {
                    tasks.reassign(serial, target_window, target_desk);
                });
            }
            // Merge any newly discovered session titles from the same workspace so the sidebar never flickers.
            if !carried_sessions.is_empty() {
                let known: std::collections::HashSet<_> = parked
                    .data
                    .sessions
                    .iter()
                    .map(|(id, _)| id.as_str())
                    .collect();
                let unseen: Vec<_> = carried_sessions
                    .into_iter()
                    .filter(|(id, _)| !known.contains(id.as_str()))
                    .collect();
                parked.data.sessions.extend(unseen);
            }
            for (topic, seq) in carried_seqs {
                parked
                    .data
                    .session_seqs
                    .entry(topic)
                    .and_modify(|cur| *cur = (*cur).max(seq))
                    .or_insert(seq);
            }
            self.data = parked.data;
            self.reading = parked.reading;
            self.set_reply(parked.reply, cx);
            self.job = parked.job;
            self.task_serial = parked.task_serial;
            self.cancelling = parked.cancelling;
            self.question = parked.question;
            self.partial = parked.partial;
            self.recovered_checkpoint = parked.recovered_checkpoint;
            self.status = parked.status;
            self.turn_bar = parked.turn_bar;
            self.report = parked.report;
            self.report_id = parked.report_id;
            self.tool_view = parked.tool_view;
            self.form = parked.form;
            self.queue = parked.queue;
            let (agent_write, write) = self.agents.restore_session(parked.agent);
            self.agent_write = agent_write;
            self.write = write;
            self.notice = switch_notice.or(parked.notice);
            self.loading = false;
            self.loading_older = false;
            self.reset_models(window, cx);
            if !view::ParkedSession::restore_cold(
                parked.cold_pack,
                self,
                parked.scroll_anchor,
                parked.follow_tail,
                parked.dirty_db,
                cx,
            ) {
                self.restore_warm_list(parked.scroll_anchor, parked.follow_tail);
                // Catch up any text that streamed into `self.partial` while this session was parked.
                if self.reading.has_uncommitted(self.partial.len()) {
                    self.flush_revealed(cx);
                    if parked.follow_tail {
                        self.transcript_list.set_follow_mode(FollowMode::Tail);
                    }
                }
                if parked.dirty_db && self.job.is_none() {
                    self.reload_silent(parked.pending_completed_reload, cx);
                }
            }
        } else {
            self.queue = Default::default();
            self.agents.reset();
            self.write = false;
            self.agent_write = false;
            self.restore_native_policy(cx);
            self.report = report::Report::default();
            self.report_id = String::new();
            self.tool_view = Default::default();
            self.turn_bar = Default::default();
            self.job = None;
            self.task_serial = None;
            self.cancelling = false;
            self.form = None;
            self.question = String::new();
            self.partial = String::new();
            self.status = String::new();
            self.notice = switch_notice;
            self.data = Snapshot {
                sessions: carried_sessions,
                session_seqs: carried_seqs,
                ..Snapshot::default()
            };
            if let Some(ws) = &self.workspace {
                self.queue.restore_local(&self.db, &ws.root, &self.selected);
            }
            self.reading = Default::default();
            self.loading_older = false;
            self.transcript_list.reset(0);
            self.set_reply(cx.new(|cx| TextViewState::markdown("", cx)), cx);
            self.reset_models(window, cx);
            self.reload(false, cx);
        }
        self.input.update(cx, |i, cx| {
            i.set_value(draft, window, cx);
            i.focus(window, cx);
        });
        cx.notify();
    }

    pub(crate) fn reload_parked_after_finish(
        &mut self,
        key: view::SessionKey,
        cx: &mut Context<Self>,
    ) {
        let Some(parked) = self.sessions.get_mut(&key) else {
            return;
        };
        let db = self.db.clone();
        let previous = parked.data.turns.clone();
        let token = std::sync::Arc::downgrade(&parked.reading.load_token);
        let request = parked.report_id.clone();
        let limit = previous.len().max(store::HOT_TAIL_TURNS) + 1;
        let (root, topic) = key.clone();
        let task = cx.background_spawn(async move {
            let ws = Workspace::open(&root)?;
            ws.load_tail(&db, &topic, limit).map(|data| {
                let keep = view::Reading::unchanged_prefix(&previous, &data.turns);
                let suffix = &data.turns[keep..];
                let references = view::Reading::index_references(suffix);
                let parts = suffix
                    .iter()
                    .map(|turn| view::AnswerParts::from_source(&turn.output))
                    .collect::<Vec<_>>();
                (data, keep, references, parts)
            })
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok((data, keep, references, parts))) = Ok::<_, ()>(task.await) else {
                return;
            };
            let _ = this.update(cx, |s, cx| {
                if let Some(parked) = s.sessions.get_mut(&key)
                    && token.ptr_eq(&std::sync::Arc::downgrade(&parked.reading.load_token))
                    && parked.report_id == request
                    && parked.pending_completed_reload
                    && parked.job.is_none()
                {
                    parked.apply_reloaded(data, keep, references, parts, true, cx);
                    s.sessions.compact_cold_tier(cx);
                    s.notify_sidebar(cx);
                }
            });
        })
        .detach();
    }

    pub(crate) fn load_older_turns(&mut self, limit: usize, cx: &mut Context<Self>) {
        if self.loading || self.loading_older {
            return;
        }
        let Some(before) = self.data.oldest_cursor else {
            return;
        };
        let Some(ws) = self.workspace.clone() else {
            return;
        };
        let db = self.db.clone();
        let id = self.selected.clone();
        self.loading_older = true;
        let token = std::sync::Arc::downgrade(&self.reading.load_token);
        let task = cx.background_spawn(async move {
            ws.load_older_page(&db, &id, before, limit)
                .map(|(page, timeline)| {
                    let references = view::Reading::index_references(&page.turns);
                    let parts = page
                        .turns
                        .iter()
                        .map(|turn| view::AnswerParts::from_source(&turn.output))
                        .collect::<Vec<_>>();
                    (page, timeline, references, parts)
                })
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |s, cx| {
                if token.strong_count() == 0 {
                    return;
                }
                s.loading_older = false;
                match result {
                    Ok((page, timeline, references, parts)) => {
                        std::sync::Arc::make_mut(&mut s.data.timeline).extend(timeline);
                        s.prepend_older_turns(page, references, parts);
                        if s.find.is_some() {
                            let locate = std::mem::take(&mut s.history.locate);
                            s.refresh_find(locate, cx);
                        }
                        s.reveal_task(cx);
                    }
                    Err(e) => {
                        s.notice = Some(format!("无法加载更早记录 · {e}"));
                    }
                }
                s.notify_timeline(cx);
            });
        })
        .detach();
        self.notify_timeline(cx);
    }

    fn reload(&mut self, completed: bool, cx: &mut Context<Self>) {
        self.reload_with_mode(completed, true, cx);
    }

    fn reload_silent(&mut self, completed: bool, cx: &mut Context<Self>) {
        self.reload_with_mode(completed, false, cx);
    }

    fn reload_with_mode(&mut self, completed: bool, show_loading: bool, cx: &mut Context<Self>) {
        let Some(ws) = self.workspace.clone() else {
            return;
        };
        let db = self.db.clone();
        let id = self.selected.clone();
        if completed {
            self.handoff = Handoff::Refreshing;
        } else if !matches!(self.handoff, Handoff::Idle) {
            return;
        }
        if show_loading {
            self.loading = true;
        }
        let owner = self.window;
        let request = self.report_id.clone();
        self.loading_older = false;
        // A stale load must never apply its prefix offsets to another topic.
        self.reading.load_token = Default::default();
        let token = std::sync::Arc::downgrade(&self.reading.load_token);
        let previous = self.data.turns.clone();
        let position = self.position_to_restore(cx);
        let limit = previous.len().max(store::HOT_TAIL_TURNS) + usize::from(completed);
        let task = cx.background_spawn(async move {
            let limit = position
                .as_ref()
                .map_or(limit, |m| limit.max(m.load_limit(0)));
            let mut data = ws.load_tail(&db, &id, limit)?;
            if let Some(mark) = &position
                && data.oldest_cursor.is_some()
                && mark.load_limit(data.total_turns) > limit
            {
                data = ws.load_tail(&db, &id, mark.load_limit(data.total_turns))?;
            }
            let keep = view::Reading::unchanged_prefix(&previous, &data.turns);
            let suffix = &data.turns[keep..];
            let references = view::Reading::index_references(suffix);
            let parts = suffix
                .iter()
                .map(|turn| view::AnswerParts::from_source(&turn.output))
                .collect::<Vec<_>>();
            let recovered_cp = data
                .pending_info
                .as_ref()
                .and_then(|info| checkpoint::load(&db, &ws.root, &id, &info.request));
            Ok::<_, anyhow::Error>((data, keep, references, parts, position, recovered_cp))
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |s, cx| {
                if token.strong_count() == 0 {
                    return;
                }
                s.loading = false;
                let handoff = std::mem::take(&mut s.handoff);
                if matches!(handoff, Handoff::Submit { .. }) {
                    s.notice = None;
                }
                match result {
                    Ok((data, keep, references, parts, position, recovered_cp)) => {
                        // A silent refresh must never clobber a new turn started while it was in flight.
                        if s.job.is_some() || s.report_id != request {
                            s.data.sessions = data.sessions;
                            s.data.pending_receipts = data.pending_receipts;
                            for (topic, seq) in data.session_seqs {
                                s.data
                                    .session_seqs
                                    .entry(topic)
                                    .and_modify(|cur| *cur = (*cur).max(seq))
                                    .or_insert(seq);
                            }
                            s.sync_active_workspace_summary();
                            s.notify_sidebar(cx);
                            return;
                        }
                        let settled =
                            s.data.background.is_some() && s.data.background != data.background;
                        if settled {
                            s.form = None;
                            s.agents.approval = None;
                        }
                        if completed || settled {
                            s.reading.finish_stream(
                                &data.turns,
                                &s.report_id,
                                &s.partial,
                                &s.reply,
                            );
                            // Saved turns now own the text. Do not retain peak
                            // streaming buffer capacity for the window lifetime.
                            s.question = String::new();
                            s.partial = String::new();
                            s.reading.reset_drip_after_reload();
                            s.set_reply(cx.new(|cx| TextViewState::markdown("", cx)), cx);
                        }
                        let attach = data
                            .background
                            .clone()
                            .filter(|t| Some(t) != s.data.background.as_ref());
                        s.data = data;
                        s.recovered_checkpoint = recovered_cp;
                        s.sync_active_workspace_summary();
                        if completed || show_loading {
                            view::placement::schedule(&s.db, cx);
                        }
                        if let Some(active) = attach {
                            s.watch_background(active, cx);
                        }
                        s.reading.references.truncate(keep);
                        s.reading.references.extend(references);
                        s.restore_rows(keep, parts, completed || settled);
                        if let Some(mark) = position {
                            s.restore_position(&mark);
                        }
                        let locate = std::mem::take(&mut s.history.locate);
                        s.refresh_find(locate, cx);
                        if !locate && s.history.full {
                            s.search_history(cx);
                        }
                        s.reveal_task(cx);
                        if completed || show_loading {
                            s.refresh_acp_title(cx);
                        }
                        if show_loading && !completed && !settled {
                            s.restore_session_controls(cx);
                        }
                        if !s.queue.interrupt.is_none() {
                            s.settle_pending_interrupt(cx);
                        } else if completed {
                            s.next(cx);
                            if let Handoff::Submit { text, media } = handoff {
                                let desk = cx.weak_entity();
                                cx.defer(move |cx| {
                                    if token.strong_count() == 0 {
                                        return;
                                    }
                                    let _ = owner.update(cx, |_, window, cx| {
                                        let _ = desk.update(cx, |s, cx| {
                                            use gpui_kit::component::WindowExt as _;
                                            if !window.has_active_dialog(cx)
                                                && s.input.read(cx).value().as_ref()
                                                    == text.as_str()
                                                && s.attachment.as_ref().map(|a| a.receipt(""))
                                                    == media
                                                && !s.input.read(cx).is_composing()
                                                && !s.data.pending
                                            {
                                                s.send(window, cx);
                                            }
                                        });
                                    });
                                });
                            }
                        } else if s.has_queued() {
                            s.queue.pause_all();
                        }
                    }
                    Err(e) => {
                        s.notice = Some(format!("无法读取记录 · {e}"));
                        // A failed refresh cannot certify a previous receipt for restart or resolution.
                        s.data.pending_info = None;
                        s.data.pending = true;
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn close_review(&mut self, cx: &mut Context<Self>) {
        if self.changes.take().is_some() {
            self.input
                .update(cx, |i, cx| i.set_submit_on_enter(true, cx));
        }
    }

    fn preview(&mut self, cx: &mut Context<Self>) {
        self.preview_target(None, cx);
    }
    fn preview_target(&mut self, target: Option<view::Reference>, cx: &mut Context<Self>) {
        if self.loading_changes || self.job.is_some() {
            return;
        }
        let Some(root) = self.workspace.as_ref().map(|s| s.root.clone()) else {
            return;
        };
        self.workspace_panel = false;
        self.confirm_commit = None;
        self.git_notice = None;
        self.loading_changes = true;
        let position = self.changes.as_ref().and_then(view::Review::position);
        let reopen = self
            .changes
            .as_ref()
            .and_then(view::Review::comparison_filter);
        // The review draft shares the composer but Enter edits it without sending.
        self.input
            .update(cx, |i, cx| i.set_submit_on_enter(false, cx));
        self.changes = Some(view::Review::message("正在读取本地变更…".into()));
        let task = cx.background_spawn(async move {
            changes::read(&root).map(|sections| {
                let current =
                    changes::baseline::Baseline::capture(&sections).map(std::sync::Arc::new);
                (sections, current)
            })
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |s, cx| {
                s.loading_changes = false;
                if s.changes.is_some() {
                    s.changes = Some(match result {
                        Ok((sections, current)) => {
                            let mut review = view::Review::new(sections, position, cx);
                            review.compare(current, s.review_base.as_deref(), reopen);
                            if let Some(target) = target && !review.focus_reference(&target, cx) {
                                view::Review::message(format!("当前预览中未找到 {} 对应的变更。请返回对话，查看项目全部变更。", target.path))
                            } else { review }
                        },
                        Err(e) => view::Review::message(e.to_string()),
                    });
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
}

fn main() -> anyhow::Result<()> {
    #[cfg(all(desk_updates, target_os = "linux"))]
    if let Some(arg) = std::env::args_os().nth(1) {
        if arg == "--install-signed-deb" {
            return updates::linux::install_signed_deb();
        }
        if arg == "--update-health" {
            print!("{}", env!("CARGO_PKG_VERSION"));
            return Ok(());
        }
    }
    #[cfg(feature = "frame-profiler")]
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--measure-scroll")) {
        return scroll_bench::run();
    }
    if std::env::args_os()
        .nth(1)
        .is_some_and(|v| v == "--forge-background-turn")
    {
        return worker::run();
    }
    let db = store::database_path()?;
    let mut args = std::env::args_os().skip(1).peekable();
    #[cfg(feature = "dev-reload")]
    let restarting = args.next_if(|s| s == "--dev-restart").is_some();
    #[cfg(not(feature = "dev-reload"))]
    let restarting = false;
    #[cfg(feature = "dev-reload")]
    let watching = restarting || args.next_if(|s| s == "--dev-watch").is_some();
    #[cfg(not(feature = "dev-reload"))]
    let watching = false;
    let updated = !watching && args.next_if(|s| s == "--after-update").is_some();
    let path = args.next().map(PathBuf::from);
    let resume = (watching || updated)
        .then(|| args.next())
        .flatten()
        .and_then(|s| s.into_string().ok());
    let launch = if restarting || updated {
        instance::Launch::Replacement
    } else {
        instance::Launch::Normal
    };
    run_desktop(db, path, resume, launch, watching)?;
    #[cfg(all(desk_updates, windows))]
    updates::install::finish_handoff()?;
    Ok(())
}

fn startup_topic(
    db: &Path,
    prefs: &Preferences,
    positions: &view::Positions,
    library: &Library,
) -> Option<String> {
    prefs.startup_root().and_then(|root| {
        let summaries = store::load_workspace_summaries(db, std::slice::from_ref(root));
        let sessions = &summaries.get(root)?.sessions;
        let visible = |id: &String| !library.archived(root, id);
        positions
            .last_topic(root)
            .filter(|id| {
                visible(id)
                    && (sessions.iter().any(|(t, _)| t == *id)
                        || library
                            .labels(root)
                            .and_then(|l| l.get(*id))
                            .is_some_and(|l| l.created))
            })
            .or_else(|| sessions.iter().map(|(id, _)| id).find(|id| visible(id)))
            .cloned()
    })
}

fn run_desktop(
    db: PathBuf,
    path: Option<PathBuf>,
    resume: Option<String>,
    launch: instance::Launch,
    watching: bool,
) -> anyhow::Result<()> {
    #[cfg(not(any(feature = "dev-reload", desk_updates)))]
    let _ = watching;
    let Some((_host, requests)) = instance::claim(&db, path.as_deref(), launch)? else {
        return Ok(());
    };
    let prefs = Preferences::startup(&db, &turnforge::Harness::open(&db)?);
    let positions = view::Positions::load(&db);
    let library = Library::load(&db);
    let fallback = if path.is_none() && resume.is_none() {
        startup_topic(&db, &prefs, &positions, &library)
    } else {
        None
    };
    gpui_kit::application()
        .with_assets(gpui_kit::assets::Assets)
        .run(move |cx| {
            cx.set_app_identity("TurnForge.ForgeDesk", "ForgeDesk");
            gpui_kit::init(cx);
            cx.set_global(prefs);
            cx.set_global(positions);
            view::theme::install(cx);
            cx.on_window_closed(|cx, _| {
                if cx.windows().is_empty() {
                    if cx
                        .try_global::<background_host::BackgroundHost>()
                        .is_some_and(background_host::BackgroundHost::any_running)
                    {
                        return;
                    }
                    if let Some(pool) = cx.try_global::<AgentPool>() {
                        pool.0.shutdown_and_wait(Duration::from_millis(500));
                    }
                    cx.quit()
                }
            })
            .detach();
            cx.set_global(library);
            cx.set_global(background_host::BackgroundHost::default());
            cx.set_global(view::Tasks::default());
            view::Tasks::watch_detached(db.clone(), cx);
            cx.set_global(AgentPool::default());
            #[cfg(desk_updates)]
            updates::init(cx, watching);
            instance::serve(db, path, resume, fallback, requests, cx);
            #[cfg(feature = "dev-reload")]
            if watching {
                dev::watch(cx);
            }
        });
    Ok(())
}
fn window_options(title: &'static str, cx: &App) -> WindowOptions {
    WindowOptions {
        app_id: Some("forge-desk".into()),
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
            None,
            size(px(1152.), px(768.)),
            cx,
        ))),
        window_min_size: Some(size(px(870.), px(630.))),
        titlebar: Some(TitlebarOptions {
            title: Some(title.into()),
            // Only Desk renders the integrated caption. Auxiliary windows keep their OS frame.
            appears_transparent: cfg!(windows) && title == "ForgeDesk",
            ..Default::default()
        }),
        ..Default::default()
    }
}
fn open_desk(
    db: PathBuf,
    path: Option<PathBuf>,
    resume: Option<String>,
    bounds: Option<WindowBounds>,
    cx: &mut App,
) -> Task<anyhow::Result<(AnyWindowHandle, Entity<Desk>)>> {
    let mut options = window_options("ForgeDesk", cx);
    if bounds.is_some() {
        options.window_bounds = bounds;
    }
    gpui_kit::open_window(options, cx, move |w, cx| {
        cx.new(|cx| {
            let mut desk = Desk::new(db, None, w, cx);
            if let Some(path) = path {
                desk.open_workspace(&path, resume, w, cx);
            }
            desk
        })
    })
}
