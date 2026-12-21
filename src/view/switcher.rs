//! Workspace switcher. GPUI Command owns focus, keyboard navigation and selection.
use super::*;
use gpui_kit::component::{
    WindowExt as _,
    command::{Command, CommandGroup, CommandItem, CommandState},
};
use std::{collections::HashMap, sync::Arc};

#[derive(Clone)]
enum Target {
    Session(String, Option<String>),
    File(PathBuf),
    Slash(String),
    New,
    Project,
    TextSearch,
    History,
}

struct Entry {
    label: String,
    key: String,
    target: Target,
}

impl Entry {
    fn new(label: String, target: Target) -> Self {
        let key = label.to_lowercase().replace('\\', "/");
        Self { label, key, target }
    }
}

#[derive(Default)]
enum Lookup {
    #[default]
    Idle,
    Pending(Arc<()>),
    Ready(HashMap<String, String>),
    Failed,
}

#[derive(Default)]
enum FileIndex {
    #[default]
    Idle,
    Loading,
    Ready(Vec<Entry>, bool),
    Failed,
}

struct Switcher {
    owner: WeakEntity<Desk>,
    workspace: Workspace,
    db: PathBuf,
    command: Entity<CommandState>,
    query: String,
    sessions: Vec<Entry>,
    files: FileIndex,
    slash: Vec<Entry>,
    actions: Vec<Entry>,
    history: Lookup,
}

fn scope(raw: &str) -> (Option<char>, &str) {
    let raw = raw.trim();
    match raw.chars().next() {
        Some(c @ ('@' | '/' | '>' | '#' | '?')) => (Some(c), raw[1..].trim()),
        _ => (None, raw),
    }
}

// Prefer contiguous prefixes, then substrings, then ordered abbreviations.
fn score(key: &str, needle: &str) -> Option<(usize, usize)> {
    if let Some(pos) = key.find(needle) {
        return Some((usize::from(pos != 0), pos));
    }
    let mut rest = key;
    for ch in needle.chars() {
        let (_, tail) = rest.split_once(ch)?;
        rest = tail;
    }
    Some((2, key.len() - rest.len()))
}

fn ranked(items: &[Entry], needle: &str, limit: usize) -> Vec<(String, Target)> {
    let mut matches = items
        .iter()
        .filter_map(|item| Some((score(&item.key, needle)?, item)))
        .take(if needle.is_empty() { limit } else { usize::MAX })
        .collect::<Vec<_>>();
    matches.sort_by_key(|(score, _)| *score);
    matches
        .into_iter()
        .take(limit)
        .map(|(_, e)| (e.label.clone(), e.target.clone()))
        .collect()
}

impl Desk {
    pub(super) fn open_switcher(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(ws) = self.workspace.clone() else {
            return;
        };
        if self.nav_blocked() || w.has_active_dialog(cx) || self.input.read(cx).is_composing() {
            return;
        }
        let current = self.input.read(cx).value();
        let labels = cx.global::<Library>().labels(&ws.root);
        let sessions = self
            .session_rows(&current, cx)
            .into_iter()
            .map(|row| {
                let title: String = row.title.chars().take(65).collect();
                let status = if labels
                    .and_then(|m| m.get(row.id))
                    .is_some_and(|l| l.archived)
                {
                    " · 已归档"
                } else if row.draft {
                    " · 草稿"
                } else {
                    ""
                };
                let agent = crate::profiles::Profile::for_topic(&self.agents.all, row.id)
                    .map_or("", |p| p.label.as_str());
                Entry::new(
                    format!("{title}{status}  {agent}"),
                    Target::Session(row.id.into(), None),
                )
            })
            .collect();
        let slash = self
            .agents
            .controls
            .commands
            .iter()
            .map(|(name, desc)| {
                Entry::new(format!("/{name}    {desc}"), Target::Slash(name.clone()))
            })
            .collect();
        let actions = [
            ("新建会话", Target::New),
            ("打开项目文件", Target::Project),
            ("搜索项目内容", Target::TextSearch),
            ("查找会话正文", Target::History),
        ]
        .into_iter()
        .map(|(name, action)| Entry::new(name.into(), action))
        .collect();
        let command = cx.new(|cx| CommandState::new(w, cx));
        let owner = cx.weak_entity();
        let db = self.db.clone();
        let palette = cx.new(|_| Switcher {
            owner,
            db,
            workspace: ws,
            command: command.clone(),
            sessions,
            slash,
            actions,
            files: FileIndex::Idle,
            query: String::new(),
            history: Lookup::Idle,
        });
        w.open_dialog(cx, move |d, w, _| {
            d.title("快速切换")
                .w(px(600.).min(w.viewport_size().width - px(36.)))
                .child(palette.clone())
        });
        command.update(cx, |command, cx| command.focus(w, cx));
    }

    fn switch_to(&mut self, target: Target, w: &mut Window, cx: &mut Context<Self>) {
        if self.nav_blocked() {
            return;
        }
        match target {
            Target::Session(topic, query) => {
                let Some(ws) = &self.workspace else { return };
                if let Some((window, _)) = cx.global::<Tasks>().active(&ws.root, &topic)
                    && window != self.window
                {
                    Tasks::activate_session(window, ws.root.clone(), topic, w, cx);
                    return;
                }
                self.select(topic, w, cx);
                if let Some(query) = query {
                    self.locate_history(query, w, cx);
                }
            }
            Target::File(path) => self.open_project(Some(path), cx),
            Target::Slash(name) => {
                if self.loading
                    || self.form.is_some()
                    || !self
                        .agents
                        .controls
                        .commands
                        .iter()
                        .any(|(n, _)| n == &name)
                {
                    return;
                }
                let text = format!("/{name} {}", self.input.read(cx).value());
                self.close_review(cx);
                self.agents.panel = None;
                self.workspace_panel = false;
                self.input.update(cx, |i, cx| {
                    i.set_value(text, w, cx);
                    i.focus(w, cx);
                });
                cx.notify();
            }
            Target::New => self.start_session(false, w, cx),
            Target::Project => self.open_project(None, cx),
            Target::TextSearch => self.show_project(None, true, cx),
            Target::History => {
                if w.viewport_size().width < px(1110.) {
                    self.dock.hide();
                }
                self.history_mode(true, w, cx);
            }
        }
    }
}

impl Switcher {
    fn scan_files(&mut self, cx: &mut Context<Self>) {
        self.files = FileIndex::Loading;
        let root = self.workspace.root.clone();
        let scan = cx.background_spawn(async move {
            files::scan(&root).map(|(files, partial)| {
                let entries = files
                    .into_iter()
                    .filter(|e| !e.folder)
                    .map(|e| {
                        Entry::new(
                            e.path.to_string_lossy().replace('\\', "/"),
                            Target::File(e.path),
                        )
                    })
                    .collect();
                (entries, partial)
            })
        });
        cx.spawn(async move |this, cx| {
            let result = scan.await;
            let _ = this.update(cx, |s: &mut Switcher, cx| {
                s.files = match result {
                    Ok((files, partial)) => FileIndex::Ready(files, partial),
                    Err(_) => FileIndex::Failed,
                };
                cx.notify();
            });
        })
        .detach();
    }

    fn change(&mut self, raw: &str, cx: &mut Context<Self>) {
        self.query = raw.into();
        self.history = Lookup::Idle;
        cx.notify();
        let (mode, query) = scope(raw);
        if matches!(self.files, FileIndex::Idle)
            && (mode == Some('@') || (mode.is_none() && !query.is_empty()))
        {
            self.scan_files(cx);
        }
        if !matches!(mode, None | Some('?'))
            || query.is_empty()
            || query.len() > conversation::MAX_QUERY_BYTES
        {
            return;
        }
        let token = Arc::new(());
        let weak = Arc::downgrade(&token);
        self.history = Lookup::Pending(token);
        let ws = self.workspace.clone();
        let db = self.db.clone();
        let query = query.to_owned();
        let delay = cx.background_executor().timer(Duration::from_millis(65));
        let job = cx.background_spawn(async move {
            delay.await;
            let hits = history::scan(&db, &ws, &query, || weak.strong_count() == 0);
            (weak, hits)
        });
        cx.spawn(async move |this, cx| {
            let (weak, result) = job.await;
            let _ = this.update(cx, |s, cx| {
                if let Lookup::Pending(current) = &s.history
                    && weak.ptr_eq(&Arc::downgrade(current))
                {
                    s.history = match result {
                        Ok(hits) => Lookup::Ready(hits),
                        Err(_) => Lookup::Failed,
                    };
                    cx.notify();
                }
            });
        })
        .detach();
    }
}

impl Render for Switcher {
    fn render(&mut self, w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (mode, query) = scope(&self.query);
        let needle = query.to_lowercase().replace('\\', "/");
        let mut command = Command::new(&self.command)
            .filterable(false)
            .bordered(false)
            .aria_label("快速切换")
            .placeholder("会话、文件、命令或操作")
            .max_h(px(355.).min((w.viewport_size().height - px(245.)).max(px(90.))));
        let mut groups = Vec::new();
        let mut group = |label: &'static str, rows: Vec<(String, Target)>| {
            if rows.is_empty() {
                return;
            }
            let items = rows
                .iter()
                .map(|(name, _)| CommandItem::new().label(name.clone()));
            groups.push((CommandGroup::new().label(label).items(items), rows));
        };
        let files = match &self.files {
            FileIndex::Ready(rows, _) => rows.as_slice(),
            _ => &[],
        };
        for (prefix, label, items) in [
            ('#', "会话", self.sessions.as_slice()),
            ('>', "快捷操作", &self.actions),
            ('/', "智能体命令", &self.slash),
            ('@', "项目文件", files),
        ] {
            if mode.is_none() && query.is_empty() {
                if matches!(prefix, '#' | '>') {
                    group(label, ranked(items, "", 4));
                }
            } else if mode.is_none() || mode == Some(prefix) {
                group(
                    label,
                    ranked(items, &needle, if mode.is_some() { 60 } else { 6 }),
                );
            }
        }
        if let Lookup::Ready(hits) = &self.history {
            let rows = self
                .sessions
                .iter()
                .filter_map(|item| {
                    let Target::Session(id, _) = &item.target else {
                        return None;
                    };
                    let excerpt = hits.get(id)?;
                    let label = item.label.split("  ").next().unwrap_or(&item.label);
                    let mut title: String = label.chars().take(14).collect();
                    if title.len() < label.len() {
                        title.push('…');
                    }
                    Some((
                        format!("{title} · {excerpt}"),
                        Target::Session(id.clone(), Some(query.into())),
                    ))
                })
                .take(60)
                .collect();
            group("会话正文", rows);
        }
        let mut targets = Vec::new();
        for (group, rows) in groups {
            command = command.group(group);
            targets.push(rows);
        }
        let hint = match &self.history {
            _ if query.len() > conversation::MAX_QUERY_BYTES => Some("查找内容过长"),
            Lookup::Failed => Some("读取会话正文失败，请重试"),
            Lookup::Pending(_) => Some("正在查找会话正文…"),
            _ if mode == Some('@') || (mode.is_none() && !query.is_empty()) => match &self.files {
                FileIndex::Loading => Some("正在读取项目文件…"),
                FileIndex::Failed => Some("无法读取项目文件"),
                FileIndex::Ready(_, true) => Some("仅显示已扫描文件"),
                _ => None,
            },
            _ => None,
        };
        let owner = self.owner.clone();
        let root = self.workspace.root.clone();
        let this = cx.weak_entity();
        let confirm = this.clone();
        let raw = self.query.clone();
        command
            .on_query(move |query, _, cx| {
                let _ = this.update(cx, |s, cx| s.change(query, cx));
            })
            .on_confirm(move |path, w, cx| {
                let Some((_, target)) = targets
                    .get(path.section)
                    .and_then(|rows| rows.get(path.row))
                else {
                    return;
                };
                if !confirm
                    .read_with(cx, |s, cx| s.command.read(cx).query(cx).as_ref() == raw)
                    .unwrap_or(false)
                {
                    return;
                }
                w.close_dialog(cx);
                let _ = owner.update(cx, |s, cx| {
                    if s.workspace.as_ref().is_some_and(|ws| ws.root == root) {
                        s.switch_to(target.clone(), w, cx);
                    }
                });
            })
            .empty(move |_, _, _| {
                div()
                    .p_3()
                    .child(hint.unwrap_or("没有匹配项，试试更短的关键词"))
            })
            .footer(move |_, _, _| {
                div()
                    .text_color(rgb(palette().muted))
                    .text_size(px(12.))
                    .p_2()
                    .child(hint.unwrap_or("# 会话    @ 文件    / 命令    > 操作    ? 正文"))
            })
    }
}

#[cfg(test)]
mod tests {
    use super::{scope, score};
    #[test]
    fn abbreviations_prefer_prefix_and_preserve_path_order() {
        assert!(score("src/main.rs", "smrs").is_some());
        assert!(score("src/main.rs", "zm").is_none());
        assert!(score("main.rs", "ma") < score("src/main.rs", "ma"));
        assert!(score("会话历史", "会历").is_some());
        assert_eq!(scope(" ? 查找内容 "), (Some('?'), "查找内容"));
    }

    #[cfg(feature = "ui-tests")]
    #[gpui_kit::test]
    async fn palette_filters_without_sending_and_opens_body_match(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        use crate::{
            Desk, Library, Preferences,
            store::Workspace,
            view::{Tasks, syntax},
        };
        use gpui_kit::{
            AppContext, base::Root, component::WindowExt, px, size, test::TestWindowExt,
        };
        use turnforge::{Harness, Start};
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("sessions.sqlite");
        let ws = Workspace::open(tmp.path()).unwrap();
        std::fs::write(ws.root.join("switch_fixture.txt"), "example").unwrap();
        let mut h = Harness::open(&db).unwrap();
        let Start::Ready { ticket, .. } = h
            .begin(&ws.key("arch"), "agent", "r", "project plans")
            .unwrap()
        else {
            panic!()
        };
        h.bind(&ticket, "thread").unwrap();
        h.complete(&ticket, "only in the needle answer").unwrap();
        cx.update(|cx| {
            gpui_kit::init(cx);
            syntax::install_palette(cx);
            cx.set_global(Library::load(&db));
            cx.set_global(Preferences::load(&db));
            cx.set_global(Tasks::default());
        });
        let mut desk = None;
        let handle = cx.open_window(size(px(870.), px(630.)), |w, cx| {
            let view = cx.new(|cx| Desk::new(db.clone(), Some(ws.root.clone()), w, cx));
            desk = Some(view.clone());
            Root::new(view, w, cx)
        });
        let desk = desk.unwrap();
        cx.run_until_parked();
        cx.update_window(handle.into(), |_, w, cx| {
            desk.update(cx, |s, cx| {
                s.agents.controls.commands = vec![("review".into(), "检查".into())];
                s.input.update(cx, |i, cx| {
                    i.set_value("draft", w, cx);
                    i.focus(w, cx)
                });
            });
            w.render_frame(cx);
            w.press("ctrl-shift-p", cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(handle.into(), |_, w, cx| {
            w.render_frame(cx);
            assert!(w.has_active_dialog(cx));
            w.input("wrong", cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(handle.into(), |_, w, cx| {
            w.render_frame(cx);
            w.press("escape", cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(handle.into(), |_, w, cx| {
            w.render_frame(cx);
            assert!(w.has_active_dialog(cx));
            w.input("/rvw", cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(handle.into(), |_, w, cx| {
            w.render_frame(cx);
            w.press("enter", cx);
        })
        .unwrap();
        cx.executor()
            .timer(std::time::Duration::from_millis(300))
            .await;
        cx.update_window(handle.into(), |_, w, cx| {
            w.render_frame(cx);
            assert!(!w.has_active_dialog(cx));
            let s = desk.read(cx);
            assert_eq!(s.input.read(cx).value().as_ref(), "/review draft");
            assert!(s.job.is_none());
            w.click("switcher", cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(handle.into(), |_, w, cx| {
            w.render_frame(cx);
            w.input("?needle", cx);
        })
        .unwrap();
        cx.executor()
            .timer(std::time::Duration::from_millis(140))
            .await;
        cx.update_window(handle.into(), |_, w, cx| {
            w.render_frame(cx);
            w.press("enter", cx);
        })
        .unwrap();
        cx.executor()
            .timer(std::time::Duration::from_millis(300))
            .await;
        cx.update_window(handle.into(), |_, w, cx| {
            w.render_frame(cx);
            assert!(!w.has_active_dialog(cx));
            let s = desk.read(cx);
            assert_eq!(s.selected, "arch");
            assert!(s.find.is_some());
            assert!(s.job.is_none());
            w.click("switcher", cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(handle.into(), |_, w, cx| {
            w.render_frame(cx);
            w.input("@swftxt", cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(handle.into(), |_, w, cx| {
            w.render_frame(cx);
            w.press("enter", cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update(|cx| assert_eq!(desk.read(cx).editors.len(), 1));
    }
}
