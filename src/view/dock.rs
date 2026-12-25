//! Local terminals start on explicit open and stay bound to their workspace.
mod explorer;
mod git;
#[cfg(all(test, feature = "ui-tests"))]
mod tests;
use super::*;
use explorer::Explorer;
use git::Git;
use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use std::collections::HashMap;
use terminal::Terminal;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Pane {
    Tools,
    Files,
    Changes,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Target {
    Right(Pane),
    Terminal,
}

#[derive(Default)]
struct Terminals {
    tabs: Vec<(usize, Entity<Terminal>)>,
    serial: usize,
    active: usize,
}
impl Terminals {
    fn running(&self, cx: &App) -> bool {
        self.tabs.iter().any(|(_, t)| t.read(cx).running())
    }
}
#[derive(Default)]
pub(crate) struct Dock {
    active: Option<Pane>,
    pub(super) bottom: Option<Entity<Terminal>>,
    pub(super) last: Option<Pane>,
    pub(super) sidebar_hidden: bool,
    focus: Option<FocusHandle>,
    explorer: Option<Entity<Explorer>>,
    git: Option<Entity<Git>>,
    terminals: HashMap<PathBuf, Terminals>,
}

impl Dock {
    #[cfg(any(feature = "dev-reload", all(windows, target_arch = "x86_64")))]
    pub(crate) fn any_running(&self, cx: &App) -> bool {
        self.terminals.values().any(|t| t.running(cx))
    }

    pub(super) fn running(&self, root: &Path, cx: &App) -> bool {
        self.terminals.get(root).is_some_and(|t| t.running(cx))
    }
    pub(crate) fn task_finished(&self, cx: &mut App) {
        if self.active == Some(Pane::Changes)
            && let Some(git) = &self.git
        {
            git.update(cx, |g, cx| g.refresh(cx));
        }
    }
    pub(crate) fn change_workspace(&mut self, cx: &App) {
        self.hide();
        self.bottom = None;
        self.explorer = None;
        self.git = None;
        // Keep live jobs tied to their original root, never redirect input across projects.
        self.terminals.retain(|_, t| t.running(cx));
    }
    pub(super) fn hide(&mut self) {
        self.active = None;
    }
}

impl Desk {
    pub(super) fn active_pane(&self) -> Option<Pane> {
        self.dock
            .active
            .filter(|_| self.workspace.is_some() && self.transcript_visible())
    }
    pub(super) fn terminal_focused(&self, w: &Window, cx: &App) -> bool {
        self.transcript_visible()
            && self
                .dock
                .bottom
                .as_ref()
                .is_some_and(|t| t.read(cx).focused(w))
    }
    pub(super) fn panel_focused(&self, w: &Window, cx: &App) -> bool {
        self.terminal_focused(w, cx)
            || self.active_pane().is_some()
                && self
                    .dock
                    .focus
                    .as_ref()
                    .is_some_and(|f| f.contains_focused(w, cx))
    }
    pub(super) fn toggle_terminal(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.toggle_target(Target::Terminal, w, cx);
    }
    pub(super) fn new_terminal(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.form.is_some() || self.loading_changes || !self.transcript_visible() {
            return;
        }
        if let Some(ws) = &self.workspace {
            self.show_terminal(ws.root.clone(), true, w, cx);
        }
    }

    fn show_terminal(&mut self, root: PathBuf, new: bool, w: &mut Window, cx: &mut Context<Self>) {
        let group = self.dock.terminals.entry(root.clone()).or_default();
        if new || group.tabs.is_empty() {
            let term = Terminal::new(root, cx);
            let owner = cx.weak_entity();
            term.update(cx, |t, _| t.origin = Some((owner, None)));
            cx.subscribe(&term, |_, _, _: &terminal::ShellChanged, cx| cx.notify())
                .detach();
            group.serial += 1;
            group.active = group.tabs.len();
            group.tabs.push((group.serial, term));
        }
        let term = group.tabs[group.active].1.clone();
        self.dock.bottom = Some(term.clone());
        term.update(cx, |t, cx| t.activate(w, cx));
        cx.notify();
    }

    fn select_terminal(&mut self, index: usize, w: &mut Window, cx: &mut Context<Self>) {
        let Some(group) = self
            .workspace
            .as_ref()
            .and_then(|ws| self.dock.terminals.get_mut(&ws.root))
        else {
            return;
        };
        let Some((_, term)) = group.tabs.get(index) else {
            return;
        };
        group.active = index;
        self.dock.bottom = Some(term.clone());
        term.update(cx, |t, cx| t.focus_input(w, cx));
        cx.notify();
    }

    fn close_terminal(&mut self, id: usize, w: &mut Window, cx: &mut Context<Self>) {
        let Some(group) = self
            .workspace
            .as_ref()
            .and_then(|ws| self.dock.terminals.get_mut(&ws.root))
        else {
            return;
        };
        let Some(index) = group.tabs.iter().position(|(n, _)| *n == id) else {
            return;
        };
        group.tabs.remove(index);
        if group.tabs.is_empty() {
            self.dock.bottom = None;
            self.input.update(cx, |i, cx| i.focus(w, cx));
            cx.notify();
            return;
        }
        let active = if index < group.active {
            group.active - 1
        } else {
            group.active.min(group.tabs.len() - 1)
        };
        self.select_terminal(active, w, cx);
    }

    pub(super) fn terminal_stack(
        &self,
        term: &Entity<Terminal>,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        use gpui_kit::component::tab::{Tab, TabBar};
        let group = self
            .workspace
            .as_ref()
            .and_then(|ws| self.dock.terminals.get(&ws.root));
        v_flex()
            .size_full()
            .min_h_0()
            .when_some(group.filter(|g| g.tabs.len() > 1), |el, g| {
                el.child(
                    TabBar::new("shell-tabs")
                        .underline()
                        .small()
                        .menu(true)
                        .max_width(px(154.))
                        .selected_index(g.active)
                        .children(g.tabs.iter().map(|(id, t)| {
                            let id = *id;
                            let suffix = if t.read(cx).running() {
                                ""
                            } else {
                                " · 已结束"
                            };
                            Tab::new().label(format!("终端 {id}{suffix}")).suffix(
                                Button::new(("close-shell-tab", id))
                                    .ghost()
                                    .xsmall()
                                    .icon(I::Close)
                                    .tooltip(format!("关闭终端 {id} 并结束进程"))
                                    .on_click(cx.listener(move |s, _, w, cx| {
                                        cx.stop_propagation();
                                        s.close_terminal(id, w, cx);
                                    })),
                            )
                        }))
                        .on_click(
                            cx.listener(|s, index: &usize, w, cx| s.select_terminal(*index, w, cx)),
                        ),
                )
            })
            .child(div().flex_1().min_h_0().w_full().child(term.clone()))
    }
    pub(super) fn toggle_pane(&mut self, pane: Pane, w: &mut Window, cx: &mut Context<Self>) {
        self.toggle_target(Target::Right(pane), w, cx);
    }
    fn toggle_target(&mut self, target: Target, w: &mut Window, cx: &mut Context<Self>) {
        if target == Target::Terminal && self.dock.bottom.is_some() && self.transcript_visible() {
            self.dock.bottom = None;
            self.input.update(cx, |i, cx| i.focus(w, cx));
            cx.notify();
            return;
        }
        if self.active_pane().map(Target::Right) == Some(target) {
            self.dock.hide();
            self.input.update(cx, |i, cx| i.focus(w, cx));
            cx.notify();
            return;
        }
        if self.form.is_some() || self.loading_changes {
            return;
        }
        let Some(root) = self.workspace.as_ref().map(|ws| ws.root.clone()) else {
            return;
        };
        self.workspace_panel = false;
        self.agents.panel = None;
        self.close_review(cx);
        self.confirm_commit = None;
        let Target::Right(pane) = target else {
            self.show_terminal(root, false, w, cx);
            return;
        };
        self.dock.active = Some(pane);
        self.dock.last = Some(pane);
        self.dock.focus.get_or_insert_with(|| cx.focus_handle());
        match pane {
            Pane::Tools => {}
            Pane::Files => {
                if self.dock.explorer.is_none() {
                    self.dock.explorer = Some(Explorer::new(root, cx.weak_entity(), w, cx));
                }
            }
            Pane::Changes => {
                if let Some(git) = &self.dock.git {
                    git.update(cx, |g, cx| g.refresh(cx));
                } else {
                    self.dock.git = Some(Git::new(root, cx));
                }
            }
        }
        cx.notify();
    }

    pub(super) fn panel_menu(
        &self,
        mut menu: PopupMenu,
        desk: &Entity<Self>,
        cx: &App,
    ) -> PopupMenu {
        let Some(key) = self.current_session_key() else {
            return menu;
        };
        for (id, target, glyph, label) in [
            (
                "tools",
                Target::Right(Pane::Tools),
                I::GalleryVerticalEnd,
                "工具",
            ),
            ("terminal", Target::Terminal, I::SquareTerminal, "终端"),
            ("changes", Target::Right(Pane::Changes), I::FileText, "变更"),
            ("files", Target::Right(Pane::Files), I::FolderOpen, "文件"),
        ] {
            let active = match target {
                Target::Terminal => self.transcript_visible() && self.dock.bottom.is_some(),
                Target::Right(pane) => self.active_pane() == Some(pane),
            };
            let refreshing = target == Target::Right(Pane::Changes) && self.changes.is_some();
            let (label, glyph) = if refreshing {
                ("刷新变更", I::RefreshCw)
            } else {
                (label, glyph)
            };
            let hint = match target {
                Target::Terminal if !active && self.dock.running(&key.0, cx) => "运行中".into(),
                Target::Terminal => "Ctrl+`".into(),
                Target::Right(Pane::Tools) if self.report.running_tools().is_some() => {
                    "执行中".into()
                }
                Target::Right(Pane::Tools) if !self.report.steps.is_empty() => {
                    format!("{} 次", self.report.omitted + self.report.steps.len())
                }
                Target::Right(_) if active => "Ctrl+Shift+B".into(),
                _ => String::new(),
            };
            let owner = desk.downgrade();
            let key = key.clone();
            menu = menu.item(
                PopupMenuItem::element(move |_, _| {
                    h_flex()
                        .id(id)
                        .test_support()
                        .flex_1()
                        .justify_between()
                        .child(label)
                        .when(!hint.is_empty(), |row| {
                            row.child(
                                div()
                                    .text_size(px(12.))
                                    .text_color(rgb(palette().muted))
                                    .child(hint.clone()),
                            )
                        })
                })
                .accessibility_label(label)
                .icon(glyph)
                .checked(active)
                .disabled(self.loading_changes || self.form.is_some())
                .on_click(move |_, w, cx| {
                    let _ = owner.update(cx, |s, cx| {
                        if !s.is_current_session(&key) || s.loading_changes || s.form.is_some() {
                            return;
                        }
                        if refreshing && s.changes.is_some() {
                            s.preview(cx);
                        } else {
                            s.toggle_target(target, w, cx);
                        }
                    });
                }),
            );
        }
        let local = self.write;
        let owner = desk.downgrade();
        let target = key.clone();
        menu = menu.separator().item(
            PopupMenuItem::new("允许本地写入（编辑器与 Git）")
                .checked(local)
                .disabled(self.composer_blocked() || self.job.is_some())
                .on_click(move |_, _, cx| {
                    let _ = owner.update(cx, |s, cx| {
                        if s.is_current_session(&target) && !s.composer_blocked() && s.job.is_none()
                        {
                            s.write = !local;
                            s.confirm_commit = None;
                            cx.notify();
                        }
                    });
                }),
        );
        menu
    }

    pub(super) fn side_panel_width(w: &Window) -> Pixels {
        if w.viewport_size().width < px(1250.) {
            px(320.)
        } else {
            (w.viewport_size().width * 0.28).min(px(512.))
        }
    }

    pub(super) fn side_panel(
        &self,
        pane: Pane,
        _w: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let (label, action) = match pane {
            Pane::Tools => ("工具与用量", ""),
            Pane::Files => ("项目文件", "在独立窗口打开"),
            Pane::Changes => ("Git 变更", "进入完整审查"),
        };
        v_flex()
            .id("side-panel")
            .test_support()
            .size_full()
            .min_h_0()
            .bg(rgb(palette().sidebar))
            .border_l_1()
            .border_color(rgb(palette().border))
            .track_focus(self.dock.focus.as_ref().unwrap())
            .child(
                h_flex()
                    .h(px(40.))
                    .flex_shrink_0()
                    .px_2()
                    .gap_1()
                    .border_b_1()
                    .border_color(rgb(palette().border))
                    .child(
                        div()
                            .pl_1()
                            .flex_1()
                            .text_size(px(13.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(label),
                    )
                    .when(matches!(pane, Pane::Files | Pane::Changes), |el| {
                        let local = self.write;
                        el.child(
                            Button::new("local-write-toggle")
                                .small()
                                .when(local, |b| b.outline())
                                .when(!local, |b| b.ghost())
                                .disabled(self.composer_blocked() || self.job.is_some())
                                .label(if local {
                                    "本地可写"
                                } else {
                                    "本地只读"
                                })
                                .tooltip("切换本地编辑器与 Git 写入权限（与 AI 对话审批独立）")
                                .on_click(cx.listener(|s, _, _, cx| {
                                    if !s.composer_blocked() && s.job.is_none() {
                                        s.write = !s.write;
                                        s.confirm_commit = None;
                                        cx.notify();
                                    }
                                })),
                        )
                        .child(
                            Button::new("refresh-panel")
                                .small()
                                .ghost()
                                .icon(I::RefreshCw)
                                .tooltip("刷新内容")
                                .on_click(cx.listener(move |s, _, w, cx| match pane {
                                    Pane::Files => {
                                        if let Some(e) = &s.dock.explorer {
                                            e.update(cx, |e, cx| e.refresh(w, cx))
                                        }
                                    }
                                    Pane::Changes => {
                                        if let Some(g) = &s.dock.git {
                                            g.update(cx, |g, cx| g.refresh(cx))
                                        }
                                    }
                                    Pane::Tools => {}
                                })),
                        )
                    })
                    .when(pane != Pane::Tools, |el| {
                        el.child(
                            Button::new("expand-panel")
                                .small()
                                .ghost()
                                .icon(if pane == Pane::Changes {
                                    I::Maximize
                                } else {
                                    I::WindowMaximize
                                })
                                .disabled(
                                    pane == Pane::Changes
                                        && (self.job.is_some() || self.loading_changes),
                                )
                                .tooltip(action)
                                .on_click(cx.listener(move |s, _, _, cx| match pane {
                                    Pane::Tools => {}
                                    Pane::Files => {
                                        let explorer = s.dock.explorer.as_ref().map(|e| e.read(cx));
                                        if let Some(reader) =
                                            explorer.and_then(|e| e.reader.clone())
                                        {
                                            reader.update(cx, |reader, cx| reader.expand(cx));
                                        } else {
                                            s.open_project(
                                                explorer.and_then(|e| e.path.clone()),
                                                cx,
                                            );
                                        }
                                    }
                                    Pane::Changes => {
                                        s.dock.hide();
                                        s.preview(cx)
                                    }
                                })),
                        )
                    })
                    .child(
                        Button::new("close-panel")
                            .small()
                            .ghost()
                            .icon(I::PanelRightClose)
                            .tooltip("收起面板")
                            .on_click(cx.listener(move |s, _, w, cx| s.toggle_pane(pane, w, cx))),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_hidden()
                    .child(match pane {
                        Pane::Tools => self.tool_feed(cx).into_any_element(),
                        Pane::Files => self
                            .dock
                            .explorer
                            .as_ref()
                            .unwrap()
                            .clone()
                            .into_any_element(),
                        Pane::Changes => self.dock.git.as_ref().unwrap().clone().into_any_element(),
                    }),
            )
    }
}
