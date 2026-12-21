//! Window-local tools. Opening a tab never starts a shell or changes a write grant.
mod explorer;
mod git;
#[cfg(all(test, feature = "ui-tests"))]
mod tests;
use super::*;
use explorer::Explorer;
use git::Git;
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
pub(crate) struct Dock {
    active: Option<Pane>,
    pub(super) bottom: Option<Entity<Terminal>>,
    pub(super) last: Option<Pane>,
    pub(super) sidebar_hidden: bool,
    focus: Option<FocusHandle>,
    explorer: Option<Entity<Explorer>>,
    git: Option<Entity<Git>>,
    terminals: HashMap<PathBuf, Entity<Terminal>>,
}

impl Dock {
    #[cfg(any(feature = "dev-reload", all(windows, target_arch = "x86_64")))]
    pub(crate) fn any_running(&self, cx: &App) -> bool {
        self.terminals.values().any(|t| t.read(cx).running())
    }

    pub(super) fn running(&self, root: &Path, cx: &App) -> bool {
        self.terminals
            .get(root)
            .is_some_and(|t| t.read(cx).running())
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
        self.terminals.retain(|_, t| t.read(cx).running());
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
            let term = self.dock.terminals.entry(root.clone()).or_insert_with(|| {
                let term = Terminal::new(root, cx);
                let owner = cx.weak_entity();
                term.update(cx, |t, _| t.origin = Some((owner, None)));
                cx.subscribe(&term, |_, _, _: &terminal::ShellChanged, cx| cx.notify())
                    .detach();
                term
            });
            self.dock.bottom = Some(term.clone());
            cx.notify();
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

    pub(super) fn tool_buttons(&self, compact: bool, cx: &Context<Self>) -> impl IntoElement {
        let mut row = h_flex().flex_shrink_0().gap_1();
        let host = self.workspace.as_ref();
        if !compact && let Some(ws) = host {
            row = row.child(
                div()
                    .max_w(px(128.))
                    .truncate()
                    .text_size(px(12.))
                    .text_color(rgb(palette().muted))
                    .pr_2()
                    .child(ws.name()),
            );
        }
        for (id, pane, glyph, label) in [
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
            let active = if pane == Target::Terminal {
                self.transcript_visible() && self.dock.bottom.is_some()
            } else {
                self.active_pane().map(Target::Right) == Some(pane)
            };
            let busy = self.loading_changes || self.form.is_some();
            let refreshing = pane == Target::Right(Pane::Changes) && self.changes.is_some();
            let running =
                pane == Target::Terminal && host.is_some_and(|ws| self.dock.running(&ws.root, cx));
            row = row.child(
                Button::new(id)
                    .small()
                    .ghost()
                    .icon(if refreshing { I::RefreshCw } else { glyph })
                    .when(!compact, |b| {
                        b.label(if refreshing { "刷新" } else { label })
                    })
                    .when(
                        pane == Target::Right(Pane::Tools) && !self.report.steps.is_empty(),
                        |b| {
                            b.child(
                                div()
                                    .text_size(px(11.))
                                    .text_color(rgb(if self.report.running_tools().is_some() {
                                        palette().success
                                    } else {
                                        palette().muted
                                    }))
                                    .child(
                                        (self.report.omitted + self.report.steps.len()).to_string(),
                                    ),
                            )
                        },
                    )
                    .when(active, |b| {
                        b.bg(rgb(palette().surface))
                            .text_color(rgb(palette().accent))
                    })
                    .when(running, |b| {
                        b.child(
                            div()
                                .text_size(px(11.))
                                .text_color(rgb(palette().success))
                                .child("运行中"),
                        )
                    })
                    .tooltip(if refreshing {
                        "刷新完整 Git 审查".to_string()
                    } else if pane == Target::Terminal {
                        "切换本机终端 (Ctrl+`)".to_string()
                    } else if pane == Target::Right(Pane::Tools) {
                        "工具调用和 Token 用量".to_string()
                    } else {
                        format!(
                            "{}{}面板{}",
                            if active { "收起" } else { "打开" },
                            label,
                            if active { " (Ctrl+Shift+B)" } else { "" }
                        )
                    })
                    .disabled(busy)
                    .on_click(cx.listener(move |s, _, w, cx| {
                        if refreshing {
                            s.preview(cx)
                        } else {
                            s.toggle_target(pane, w, cx)
                        }
                    })),
            );
        }
        row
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
                        el.child(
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
