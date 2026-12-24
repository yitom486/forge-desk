#![cfg_attr(all(windows, not(test)), windows_subsystem = "windows")]
extern crate gpui_kit as gpui;
mod agent;
mod attachment;
mod changes;
#[cfg(feature = "dev-reload")]
mod dev;
mod drafts;
mod files;
mod instance;
mod interaction;
mod ipc;
mod library;
#[cfg(feature = "frame-profiler")]
mod scroll_bench;
use library::Library;
mod preferences;
mod session_settings;
use preferences::Preferences;
mod profiles;
mod project_env;
mod report;
#[cfg(any(feature = "dev-reload", all(windows, target_arch = "x86_64")))]
mod restart;
mod shell;
mod store;
#[cfg(test)]
mod tests;
mod turn;
#[cfg(all(windows, target_arch = "x86_64"))]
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
    time::Duration,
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
        cx.observe_window_bounds(window, |s, _, cx| view::placement::schedule(&s.db, cx))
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
        #[cfg(all(windows, target_arch = "x86_64"))]
        cx.observe_global::<updates::State>(|s, cx| {
            s.notify_sidebar(cx);
            cx.notify();
        })
        .detach();
        cx.observe_global::<Preferences>(|_, cx| cx.notify())
            .detach();
        cx.observe_global::<view::Tasks>(|s, cx| s.watch_tasks(cx))
            .detach();
        cx.observe_global::<view::Finished>(|s, cx| {
            let finished = cx.global::<view::Finished>();
            let finished_root = finished.root.clone();
            let finished_topic = finished.topic.clone();
            let finished_window = finished.window;
            s.sessions.mark_workspace_dirty(&finished_root);
            if s.workspace
                .as_ref()
                .is_none_or(|ws| ws.root != finished_root)
            {
                return;
            }
            let other_session = s.window != finished_window || s.selected != finished_topic;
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
                if matches!(event, InputEvent::PressEnter { shift: false, .. })
                    && !src.read(cx).is_composing()
                    && s.transcript_visible()
                    && !w.has_active_dialog(cx)
                {
                    s.send(w, cx);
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
            picking: false,
            editors: Vec::new(),
            changes: None,
            review_base: None,
            loading_changes: false,
        };
        desk.watch_tasks(cx);
        desk.watch_reply(cx);
        if let Some(path) = initial {
            desk.set_workspace(&path, window, cx);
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
        self.queue.editing || self.queue.steering || self.picking || self.loading_changes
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
        let carried_sessions = if same_ws {
            self.data.sessions.clone()
        } else {
            Vec::new()
        };
        if let Some(old) = &self.workspace {
            self.last_topics
                .insert(old.root.clone(), self.selected.clone());
        }
        let topic = initial.unwrap_or_else(|| {
            self.last_topics
                .get(&ws.root)
                .or_else(|| cx.global::<view::Positions>().last_topic(&ws.root))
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
        self.park_current_session(cx);
        if !same_ws {
            self.review_base = None;
            self.dock.change_workspace(cx);
        }
        self.workspace = Some(ws);
        self.window_note = None;
        self.history = Default::default();
        self.session_filter.update(cx, |i, cx| {
            i.set_placeholder("筛选标题或智能体", window, cx);
            i.set_value("", window, cx);
        });
        self.show_topic_with_sessions(topic, carried_sessions, window, cx);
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
        // Honor the safety invariant: queued follow-ups always pause on session switch.
        self.queue.paused = true;
        let agent = self.agents.take_session(self.agent_write, self.write);
        self.agent_write = false;
        self.write = false;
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
            self.workspace_panel = false;
            self.close_review(cx);
            self.agents.panel = None;
            cx.notify();
            return;
        }
        self.stash_draft(cx);
        let carried_sessions = self.data.sessions.clone();
        self.park_current_session(cx);
        self.show_topic_with_sessions(id, carried_sessions, window, cx);
    }

    fn show_topic(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        self.show_topic_with_sessions(id, Vec::new(), window, cx);
    }

    fn show_topic_with_sessions(
        &mut self,
        id: String,
        carried_sessions: Vec<(String, String)>,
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
        self.attachment = None;
        self.mentions = Default::default();
        self.close_review(cx);
        self.history.locate = false;
        self.history.archived = self
            .workspace
            .as_ref()
            .is_some_and(|ws| cx.global::<Library>().archived(&ws.root, &id));
        self.selected = id.clone();
        view::placement::schedule(&self.db, cx);
        self.find = None;

        let switch_notice = if conflict {
            Some("其他窗口已修改这份草稿，当前文字仅保留在本窗口。".into())
        } else {
            had_attachment.then(|| "切换后，请重新选择需要发送的附件。".into())
        };

        let warm = self
            .workspace
            .as_ref()
            .and_then(|ws| self.sessions.take(&(ws.root.clone(), id)));
        if let Some(mut parked) = warm {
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
            self.data = parked.data;
            self.reading = parked.reading;
            self.set_reply(parked.reply, cx);
            self.job = parked.job;
            self.task_serial = parked.task_serial;
            self.cancelling = parked.cancelling;
            self.question = parked.question;
            self.partial = parked.partial;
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
                ..Snapshot::default()
            };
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
            Ok::<_, anyhow::Error>((data, keep, references, parts, position))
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
                    Ok((data, keep, references, parts, position)) => {
                        // A silent refresh must never clobber a new turn started while it was in flight.
                        if s.job.is_some() || s.report_id != request {
                            s.data.sessions = data.sessions;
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
                        if completed {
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
                        } else if !s.data.queued.is_empty() {
                            s.queue.paused = true;
                        }
                    }
                    Err(e) => {
                        s.notice = Some(format!("无法读取记录 · {e}"));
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
    run_desktop(db, path, resume, launch, watching)
}

fn run_desktop(
    db: PathBuf,
    path: Option<PathBuf>,
    resume: Option<String>,
    launch: instance::Launch,
    watching: bool,
) -> anyhow::Result<()> {
    #[cfg(not(any(feature = "dev-reload", all(windows, target_arch = "x86_64"))))]
    let _ = watching;
    let Some((_host, requests)) = instance::claim(&db, path.as_deref(), launch)? else {
        return Ok(());
    };
    turnforge::Harness::open(&db)?;
    gpui_kit::application()
        .with_assets(gpui_kit::assets::Assets)
        .run(move |cx| {
            cx.set_app_identity("TurnForge.ForgeDesk", "ForgeDesk");
            gpui_kit::init(cx);
            cx.set_global(Preferences::load(&db));
            view::theme::install(cx);
            cx.on_window_closed(|cx, _| {
                if cx.windows().is_empty() {
                    if let Some(pool) = cx.try_global::<AgentPool>() {
                        pool.0.shutdown_and_wait(Duration::from_millis(500));
                    }
                    cx.quit()
                }
            })
            .detach();
            cx.set_global(Library::load(&db));
            cx.set_global(view::Tasks::default());
            view::Tasks::watch_detached(db.clone(), cx);
            cx.set_global(AgentPool::default());
            #[cfg(all(windows, target_arch = "x86_64"))]
            updates::init(cx, watching);
            instance::serve(db, path, resume, requests, cx);
            #[cfg(feature = "dev-reload")]
            if watching {
                dev::watch(cx);
            }
        });
    Ok(())
}
fn window_options(title: &'static str, cx: &App) -> WindowOptions {
    WindowOptions {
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
