use super::*;
use gpui_kit::component::diff::{Diff, DiffMode, DiffState};

pub(super) struct Git {
    root: PathBuf,
    loading: bool,
    refresh_again: bool,
    tabs: Vec<Tab>,
    selected: usize,
    notice: Option<String>,
}
struct Tab {
    name: &'static str,
    truncated: bool,
    body: Body,
}
enum Body {
    Diff(Entity<DiffState>, String),
    Text(String),
}

impl Git {
    pub(super) fn new(root: PathBuf, cx: &mut App) -> Entity<Self> {
        cx.new(|cx| {
            let mut panel = Self {
                root,
                loading: false,
                refresh_again: false,
                tabs: Vec::new(),
                selected: 0,
                notice: None,
            };
            panel.refresh(cx);
            panel
        })
    }
    pub(super) fn refresh(&mut self, cx: &mut Context<Self>) {
        if self.loading {
            self.refresh_again = true;
            return;
        }
        self.loading = true;
        self.notice = None;
        let root = self.root.clone();
        let job = cx.background_spawn(async move { changes::read(&root) });
        cx.spawn(async move |this, cx| {
            let result = job.await;
            let _ = this.update(cx, |s, cx| {
                let previous = s.tabs.get(s.selected).map(|t| t.name);
                s.loading = false;
                if std::mem::take(&mut s.refresh_again) {
                    s.refresh(cx);
                    return;
                }
                s.tabs.clear();
                match result {
                    Err(e) => s.notice = Some(e.to_string()),
                    Ok(sections) if sections.is_empty() => s.notice = Some("工作区没有变更".into()),
                    Ok(sections) => {
                        for section in sections {
                            let body = match section.content {
                                changes::Body::Files(files) => {
                                    let added: usize = files.iter().map(|f| f.additions()).sum();
                                    let removed: usize = files.iter().map(|f| f.deletions()).sum();
                                    let label =
                                        format!("{} 个文件   +{added}   −{removed}", files.len());
                                    let state = cx.new(|cx| {
                                        DiffState::new(files.into_iter().map(syntax::patch), cx)
                                            .with_mode(DiffMode::Unified)
                                    });
                                    Body::Diff(state, label)
                                }
                                changes::Body::Text(text) => Body::Text(text),
                            };
                            s.tabs.push(Tab {
                                name: section.name,
                                truncated: section.truncated,
                                body,
                            });
                        }
                    }
                }
                s.selected = s
                    .tabs
                    .iter()
                    .position(|t| Some(t.name) == previous)
                    .unwrap_or(0);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
}
impl Render for Git {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let col = v_flex()
            .id("git-preview")
            .test_support()
            .size_full()
            .gap_2()
            .p_2()
            .text_size(px(13.));
        if self.loading {
            return col.child("正在读取本地变更…");
        }
        if let Some(msg) = &self.notice {
            return col.child(msg.clone());
        }
        let Some(tab) = self.tabs.get(self.selected) else {
            return col;
        };
        let col = col
            .child(
                h_flex()
                    .flex_wrap()
                    .gap_1()
                    .children(self.tabs.iter().enumerate().map(|(i, t)| {
                        Button::new(("git-tab", i))
                            .small()
                            .ghost()
                            .label(t.name)
                            .when(i == self.selected, |b| {
                                b.bg(rgb(palette().surface))
                                    .text_color(rgb(palette().accent))
                            })
                            .on_click(cx.listener(move |s, _, _, cx| {
                                s.selected = i;
                                cx.notify()
                            }))
                    })),
            )
            .when(tab.truncated, |el| {
                el.child(
                    div()
                        .text_color(rgb(palette().accent))
                        .child("内容已截断，统计仅含预览部分"),
                )
            })
            .child(
                div()
                    .text_size(px(12.))
                    .text_color(rgb(palette().muted))
                    .child("本地快照 · 含已有修改 · 展开可完整审查"),
            );
        match &tab.body {
            Body::Diff(diff, summary) => col
                .child(
                    div()
                        .text_color(rgb(palette().muted))
                        .child(summary.clone()),
                )
                .child(
                    div().min_h_0().flex_1().w_full().child(
                        Diff::new(diff)
                            .size_full()
                            .syntax_highlight(true)
                            .soft_wrap(true),
                    ),
                ),
            Body::Text(text) => col.child(
                div()
                    .id(("git-text", self.selected))
                    .overflow_y_scroll()
                    .min_h_0()
                    .flex_1()
                    .child(text.clone()),
            ),
        }
    }
}
