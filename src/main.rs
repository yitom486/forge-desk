#![cfg_attr(all(windows, not(test)), windows_subsystem = "windows")]
extern crate gpui_kit as gpui;
mod agent;
mod attachment;
mod changes;
#[cfg(feature = "dev-reload")]
mod dev;
mod drafts;
mod files;
mod interaction;
mod library;
use library::Library;
mod preferences;
use preferences::Preferences;
mod profiles;
mod report;
mod shell;
mod store;
#[cfg(test)]
mod tests;
mod turn;
mod view;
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

struct Desk {
    attachment: Option<attachment::Attachment>,
    db: PathBuf,
    form: Option<view::FormView>,
    mentions: view::Mentions,
    agents: view::Agents,
    queue: view::Queue,
    window: AnyWindowHandle,
    workspace: Option<Workspace>,
    workspace_panel: bool,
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
    picking: bool,
    editors: Vec<WeakEntity<view::Project>>,
    changes: Option<view::Review>,
    review_base: Option<std::sync::Arc<changes::baseline::Baseline>>,
    loading_changes: bool,
    commit: Entity<InputState>,
    confirm_commit: Option<String>,
    git_notice: Option<String>,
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

        cx.observe_global::<Library>(|s, cx| {
            if cx.global::<Library>().drafts.is_none() {
                s.draft_base.clear();
                s.stashed_bases = Default::default();
            }
            cx.notify();
        })
        .detach();
        cx.observe_global::<Preferences>(|_, cx| cx.notify())
            .detach();
        cx.observe_global::<view::Tasks>(|s, cx| s.watch_tasks(cx))
            .detach();
        cx.observe_global::<view::Finished>(|s, cx| {
            let finished = cx.global::<view::Finished>();
            if s.workspace
                .as_ref()
                .is_none_or(|ws| ws.root != finished.root)
            {
                return;
            }
            if s.job.is_none() && !s.loading && !s.queue.editing && s.window != finished.window {
                s.reload(false, cx);
            }
            s.dock.task_finished(cx);
            cx.notify();
        })
        .detach();
        cx.on_release(|s, cx| {
            s.flush_draft(cx);
            // Only an owning window has a Job. Observer tasks hold no controls.
            drop(s.job.take());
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
            s.suggestions_changed(cx);
            if cx.global::<Library>().drafts.is_some()
                && s.backup.is_none()
                && s.input.read(cx).value().as_ref() != s.draft_base
            {
                s.backup = Some(cx.spawn(async move |this, cx| {
                    cx.background_executor()
                        .timer(Duration::from_millis(500))
                        .await;
                    let _ = this.update(cx, |s, cx| {
                        s.backup = None;
                        s.flush_draft(cx);
                    });
                }));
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
        let mut desk = Self {
            commit,
            confirm_commit: None,
            git_notice: None,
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
            picking: false,
            editors: Vec::new(),
            changes: None,
            review_base: None,
            loading_changes: false,
        };
        desk.watch_tasks(cx);
        if let Some(path) = initial {
            desk.set_workspace(&path, window, cx);
        }
        desk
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
        if self.job.is_some() {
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
        if let Some(old) = &self.workspace {
            self.last_topics
                .insert(old.root.clone(), self.selected.clone());
        }
        let topic = initial.unwrap_or_else(|| {
            self.last_topics
                .get(&ws.root)
                .filter(|id| !cx.global::<Library>().archived(&ws.root, id))
                .filter(|id| cx.global::<view::Tasks>().active(&ws.root, id).is_none())
                .cloned()
                .unwrap_or_else(|| self.next_topic())
        });
        if self
            .workspace
            .as_ref()
            .is_none_or(|old| old.root != ws.root)
        {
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
        self.show_topic(topic, window, cx);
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
        if self.job.is_some() || self.picking || self.loading {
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
        cx.update_global::<Library, _>(|lib, _| {
            if let Some(drafts) = &mut lib.drafts {
                drafts.put(&ws.root, &self.selected, text);
                lib.save(&self.db);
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

    fn select(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.job.is_some() {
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
        self.show_topic(id, window, cx);
    }

    fn show_topic(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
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
        self.queue = Default::default();
        self.agents.reset();
        self.close_review(cx);
        self.write = false;
        self.history.locate = false;
        self.history.archived = self
            .workspace
            .as_ref()
            .is_some_and(|ws| cx.global::<Library>().archived(&ws.root, &id));
        self.selected = id;
        self.report = report::Report::default();
        self.tool_view = Default::default();
        self.agent_write = false;
        self.reset_models(window, cx);
        self.turn_bar = Default::default();
        self.question = String::new();
        self.partial = String::new();
        self.notice = if conflict {
            Some("其他窗口已修改这份草稿，当前文字仅保留在本窗口。".into())
        } else {
            had_attachment.then(|| "切换后，请重新选择需要发送的附件。".into())
        };
        self.data = Snapshot::default();
        self.find = None;
        self.reading = Default::default();
        self.transcript_list.reset(0);
        self.reply = cx.new(|cx| TextViewState::markdown("", cx));
        self.reload(false, cx);
        self.input.update(cx, |i, cx| {
            i.set_value(draft, window, cx);
            i.focus(window, cx);
        });
        cx.notify();
    }

    fn reload(&mut self, completed: bool, cx: &mut Context<Self>) {
        let Some(ws) = self.workspace.clone() else {
            return;
        };
        let db = self.db.clone();
        let id = self.selected.clone();
        self.loading = true;
        // A stale load must never apply its prefix offsets to another topic.
        self.reading.load_token = Default::default();
        let token = std::sync::Arc::downgrade(&self.reading.load_token);
        let previous = self.data.turns.clone();
        let task = cx.background_spawn(async move {
            ws.load(&db, &id).map(|data| {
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
            let result = task.await;
            let _ = this.update(cx, |s, cx| {
                if token.strong_count() == 0 {
                    return;
                }
                s.loading = false;
                match result {
                    Ok((data, keep, references, parts)) => {
                        if completed {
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
                            s.reply = cx.new(|cx| TextViewState::markdown("", cx));
                        }
                        s.data = data;
                        s.reading.references.truncate(keep);
                        s.reading.references.extend(references);
                        s.restore_rows(keep, parts, completed);
                        let locate = std::mem::take(&mut s.history.locate);
                        s.refresh_find(locate, cx);
                        if !locate && s.history.full {
                            s.search_history(cx);
                        }
                        s.reveal_task(cx);
                        if completed {
                            s.next(cx);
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
    let db = store::database()?;
    let mut args = std::env::args_os().skip(1).peekable();
    #[cfg(feature = "dev-reload")]
    let watching = args.next_if(|s| s == "--dev-watch").is_some();
    let path = args.next().map(PathBuf::from);
    #[cfg(feature = "dev-reload")]
    let resume = watching
        .then(|| args.next())
        .flatten()
        .and_then(|s| s.into_string().ok());
    #[cfg(not(feature = "dev-reload"))]
    let resume: Option<String> = None;
    gpui_kit::application()
        .with_assets(gpui_kit::assets::Assets)
        .run(move |cx| {
            gpui_kit::init(cx);
            Theme::change(ThemeMode::Dark, None, cx);
            view::syntax::install_palette(cx);
            cx.on_window_closed(|cx, _| {
                if cx.windows().is_empty() {
                    cx.quit()
                }
            })
            .detach();
            cx.set_global(Library::load(&db));
            cx.set_global(Preferences::load(&db));
            cx.set_global(view::Tasks::default());
            open_desk(db, path, resume, cx);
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
            ..Default::default()
        }),
        ..Default::default()
    }
}
fn open_desk(db: PathBuf, path: Option<PathBuf>, resume: Option<String>, cx: &mut App) {
    let options = window_options("ForgeDesk", cx);
    gpui_kit::open_window(options, cx, move |w, cx| {
        cx.new(|cx| {
            let mut desk = Desk::new(db, None, w, cx);
            if let Some(path) = path {
                desk.open_workspace(&path, resume, w, cx);
            }
            desk
        })
    })
    .detach_and_log_err(cx);
}
