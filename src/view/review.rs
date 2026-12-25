mod comments;
pub(super) use comments::{parse_range, range_label};
mod comparison;
use super::*;
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::diff::{
    Diff, DiffDecoration, DiffFile, DiffFileStatus, DiffLineRange, DiffMode, DiffState,
};
use gpui_kit::component::input::Input;
use std::sync::Arc;

pub(crate) struct Review {
    comparison: comparison::Comparison,
    tabs: Vec<Tab>,
    index: usize,
    split: bool,
    draft_open: bool,
}
// Keep navigation only. Never carry a previous patch, selection range, Git
// fingerprint or reviewed marker into a newly read diff.
pub(crate) struct ReviewPosition {
    group: changes::Group,
    file: Option<SharedString>,
    split: bool,
    draft_open: bool,
}

struct Tab {
    group: Option<changes::Group>,
    fingerprint: Option<[u8; 32]>,
    untracked: Vec<String>,
    name: String,
    content: Body,
    truncated: bool,
}
enum Body {
    Patch(Patch),
    Text(String),
}

enum LineFocus {
    Found { range: DiffLineRange, pending: bool },
    Missing,
}

struct Patch {
    focus: Option<LineFocus>,
    state: Entity<DiffState>,
    files: Vec<DiffFile>,
    selected: Option<usize>,
    reviewed: Vec<bool>,
    scroll: UniformListScrollHandle,
}

// A patch can describe a removed file or an index snapshot. The editor
// always resolves the modified path against the actual working directory.
fn working_path(file: &DiffFile) -> Option<PathBuf> {
    if file.is_binary() {
        return None;
    }
    let name = file.modified_path()?.as_str();
    safe_path(name).then(|| PathBuf::from(name))
}

pub(super) fn safe_path(name: &str) -> bool {
    let path = Path::new(name);
    !name.is_empty()
        && !name.contains(char::REPLACEMENT_CHARACTER)
        && !name.chars().any(char::is_control)
        && path
            .components()
            .all(|part| matches!(part, std::path::Component::Normal(_)))
}

fn next_pending(files: &[DiffFile], reviewed: &[bool], selected: Option<usize>) -> Option<usize> {
    let start = selected.map_or(0, |i| i + 1);
    (start..files.len()).chain(0..start).find(|&i| {
        Some(i) != selected && !reviewed[i] && !files[i].is_binary() && !files[i].is_truncated()
    })
}

impl Patch {
    fn select(&mut self, index: Option<usize>, cx: &mut App) {
        if let Some(i) = index {
            self.scroll.scroll_to_item(i, ScrollStrategy::Center);
        }
        if self.selected == index {
            return;
        }
        self.focus = None;
        let visible = match index {
            Some(i) => std::slice::from_ref(&self.files[i]),
            None => &self.files[..],
        };
        self.state
            .update(cx, |state, cx| state.set_files(visible.iter().cloned(), cx));
        self.selected = index;
    }
}

impl Review {
    pub fn message(text: String) -> Self {
        Self {
            comparison: Default::default(),
            tabs: vec![Tab {
                group: None,
                fingerprint: None,
                untracked: Vec::new(),
                name: "提示".into(),
                content: Body::Text(text),
                truncated: false,
            }],
            index: 0,
            draft_open: false,
            split: false,
        }
    }
    pub(crate) fn focus_reference(&mut self, target: &Reference, cx: &mut App) -> bool {
        for group in [changes::Group::Working, changes::Group::Staged] {
            if target.group.is_some_and(|g| g != group) {
                continue;
            }
            if self.focus_patch(group, &target.path, cx) {
                if let Some(range) = target.patch_range(group) {
                    self.tabs[self.index].reveal_range(range, cx);
                }
                return true;
            }
        }
        false
    }

    pub fn position(&self) -> Option<ReviewPosition> {
        let tab = &self.tabs[self.index];
        Some(ReviewPosition {
            group: tab.group?,
            file: match &tab.content {
                Body::Patch(patch) => patch.selected.map(|i| patch.files[i].path().clone()),
                Body::Text(_) => None,
            },
            split: self.split,
            draft_open: self.draft_open,
        })
    }

    pub fn new(
        sections: Vec<changes::Section>,
        previous: Option<ReviewPosition>,
        cx: &mut Context<Desk>,
    ) -> Self {
        if sections.is_empty() {
            return Self::message("当前目录没有可显示的变更。".into());
        }
        let split = previous
            .as_ref()
            .map_or_else(|| cx.global::<Preferences>().split_diff, |p| p.split);
        let tabs = sections
            .into_iter()
            .map(|section| {
                let name = match &section.content {
                    changes::Body::Files(files) if !section.truncated => {
                        let added: usize = files.iter().map(|file| file.additions()).sum();
                        let removed: usize = files.iter().map(|file| file.deletions()).sum();
                        format!(
                            "{}  ·  {} 文件  +{added}  −{removed}",
                            section.name,
                            files.len()
                        )
                    }
                    _ => section.name.to_owned(),
                };
                let content = match section.content {
                    changes::Body::Files(files) => {
                        let files = files.into_iter().map(syntax::patch).collect::<Vec<_>>();
                        let state = cx.new(|cx| {
                            let mode = if split {
                                DiffMode::Split
                            } else {
                                DiffMode::Unified
                            };
                            DiffState::new(files.iter().cloned(), cx).with_mode(mode)
                        });
                        Body::Patch(Patch {
                            focus: None,
                            state,
                            reviewed: vec![false; files.len()],
                            scroll: UniformListScrollHandle::new(),
                            files,
                            selected: None,
                        })
                    }
                    changes::Body::Text(text) => Body::Text(text),
                };
                Tab {
                    group: Some(section.group),
                    fingerprint: section.fingerprint,
                    untracked: section.untracked,
                    name,
                    content,
                    truncated: section.truncated,
                }
            })
            .collect();
        let mut review = Self {
            comparison: Default::default(),
            tabs,
            index: 0,
            draft_open: previous.as_ref().is_some_and(|p| p.draft_open),
            split,
        };
        if let Some(position) = previous
            && let Some(i) = review
                .tabs
                .iter()
                .position(|t| t.group == Some(position.group))
        {
            review.index = i;
            if let Some(path) = position.file
                && let Body::Patch(patch) = &mut review.tabs[i].content
                && let Some(file) = patch.files.iter().position(|f| f.path() == &path)
            {
                patch.select(Some(file), cx);
            }
        }
        review
    }
}

impl Desk {
    fn current_patch(&mut self) -> Option<&mut Patch> {
        let review = self.changes.as_mut()?;
        match &mut review.tabs[review.index].content {
            Body::Patch(patch) => Some(patch),
            Body::Text(_) => None,
        }
    }

    fn review_files(
        &self,
        patch: &Patch,
        index: usize,
        truncated: bool,
        width: Pixels,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let count = patch.reviewed.iter().filter(|v| **v).count();
        let next = next_pending(&patch.files, &patch.reviewed, patch.selected);
        let files = uniform_list(
            ("review-files", index),
            patch.files.len(),
            cx.processor(move |s, range: std::ops::Range<usize>, _, cx| {
                let Some(patch) = s.current_patch() else {
                    return vec![];
                };
                range
                    .map(|i| {
                        let file = &patch.files[i];
                        let path = file.path().to_string();
                        let reviewed = patch.reviewed[i];
                        let detail = if file.is_binary() {
                            "二进制".into()
                        } else if file.is_truncated() {
                            "已截断".into()
                        } else {
                            format!("+{}  −{}", file.additions(), file.deletions())
                        };
                        h_flex()
                            .w_full()
                            .h(px(52.))
                            .rounded_md()
                            .when(patch.selected == Some(i), |el| {
                                el.bg(rgb(palette().surface))
                            })
                            .child(
                                Button::new(("patch-file", i))
                                    .ghost()
                                    .min_w_0()
                                    .flex_1()
                                    .h_full()
                                    .tooltip(path.clone())
                                    .child(
                                        v_flex()
                                            .min_w_0()
                                            .flex_1()
                                            .child(div().truncate().child(path))
                                            .child(
                                                div()
                                                    .text_size(px(11.))
                                                    .text_color(rgb(palette().muted))
                                                    .child(detail),
                                            ),
                                    )
                                    .on_click(cx.listener(move |s, _, _, cx| {
                                        if let Some(p) = s.current_patch() {
                                            p.select(Some(i), cx);
                                            s.confirm_commit = None;
                                            cx.notify();
                                        }
                                    })),
                            )
                            .when(
                                !truncated && !file.is_binary() && !file.is_truncated(),
                                |el| {
                                    el.child(
                                        Checkbox::new(("mark-reviewed", i))
                                            .mr_2()
                                            .checked(reviewed)
                                            .accessibility_label(format!("已审 {}", file.path()))
                                            .tooltip(if reviewed {
                                                "取消已审标记"
                                            } else {
                                                "标为已审，仅本次预览有效"
                                            })
                                            .on_change(cx.listener(
                                                move |s, checked: &bool, _, cx| {
                                                    if let Some(p) = s.current_patch() {
                                                        p.reviewed[i] = *checked;
                                                        cx.notify();
                                                    }
                                                },
                                            )),
                                    )
                                },
                            )
                    })
                    .collect::<Vec<_>>()
            }),
        );
        v_flex()
            .w(width)
            .h_full()
            .flex_shrink_0()
            .gap_2()
            .child(
                h_flex()
                    .w_full()
                    .justify_between()
                    .children(
                        [(false, "上一处"), (true, "下一处")].map(|(forward, label)| {
                            Button::new(label)
                                .small()
                                .ghost()
                                .label(label)
                                .tooltip("在当前显示的补丁中跳转变更位置")
                                .on_click(cx.listener(move |s, _, _, cx| {
                                    if let Some(p) = s.current_patch() {
                                        p.state.update(cx, |state, cx| {
                                            if forward {
                                                state.next_change(cx)
                                            } else {
                                                state.previous_change(cx)
                                            }
                                        });
                                    }
                                }))
                        }),
                    )
                    .when(!truncated, |el| {
                        el.child(
                            Button::new("next-pending")
                                .small()
                                .ghost()
                                .label("待审")
                                .tooltip("跳到下一个未勾选的文本文件，不自动标记已审")
                                .disabled(next.is_none())
                                .on_click(cx.listener(|s, _, _, cx| {
                                    if let Some(p) = s.current_patch()
                                        && let Some(i) =
                                            next_pending(&p.files, &p.reviewed, p.selected)
                                    {
                                        p.select(Some(i), cx);
                                        s.confirm_commit = None;
                                        cx.notify();
                                    }
                                })),
                        )
                    }),
            )
            .child(
                Button::new("all-patches")
                    .small()
                    .ghost()
                    .w_full()
                    .when(patch.selected.is_none(), |b| b.bg(rgb(palette().surface)))
                    .label(if truncated {
                        "全部可见文件".into()
                    } else {
                        format!("全部文件  ·  {count} 已审")
                    })
                    .on_click(cx.listener(|s, _, _, cx| {
                        if let Some(p) = s.current_patch() {
                            p.select(None, cx);
                            s.confirm_commit = None;
                            cx.notify();
                        }
                    })),
            )
            .child(
                files
                    .track_scroll(&patch.scroll)
                    .flex_1()
                    .min_h_0()
                    .w_full(),
            )
    }

    fn run_git(&mut self, action: changes::Action, w: &mut Window, cx: &mut Context<Self>) {
        if !self.write || self.job.is_some() || self.loading_changes || self.changes.is_none() {
            return;
        }
        let Some(root) = self.workspace.as_ref().map(|w| w.root.clone()) else {
            return;
        };
        self.confirm_commit = None;
        if let Err(msg) = cx.global::<Tasks>().check(&root, &self.selected, true) {
            self.git_notice = Some(msg.into());
            cx.notify();
            return;
        }
        let commit = matches!(action, changes::Action::Commit { .. });
        self.loading_changes = true;
        self.git_notice = Some("正在执行 Git 操作…".into());
        cx.notify();
        let task = cx.background_spawn(async move { changes::apply(&root, action) });
        cx.spawn_in(w, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |s, w, cx| {
                s.loading_changes = false;
                if commit && result.is_ok() {
                    s.commit.update(cx, |i, cx| i.set_value("", w, cx));
                }
                s.preview(cx);
                s.git_notice = Some(result.unwrap_or_else(|e| e.to_string()));
                cx.notify();
            });
        })
        .detach();
    }

    fn git_bar(
        &self,
        group: changes::Group,
        patch: &Patch,
        proof: [u8; 32],
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        use changes::{Action, Group};
        let count = patch.files.len();
        let selected = patch.selected.or_else(|| (count == 1).then_some(0));
        let mut row = h_flex().w_full().gap_2();
        if let Some(i) = selected {
            let file = &patch.files[i];
            let path = file.path().to_string();
            let (label, tooltip, action) = if group == Group::Staged {
                let mut paths = vec![path];
                if file.status() == DiffFileStatus::Renamed
                    && let Some(old) = file.original_path()
                {
                    paths.push(old.to_string());
                }
                (
                    "取消暂存",
                    "保留磁盘文件，仅移出暂存区",
                    Action::Unstage {
                        paths,
                        index: proof,
                    },
                )
            } else {
                (
                    "暂存整个文件",
                    "暂存磁盘上的全部修改，包括该文件尚未暂存的部分",
                    Action::Stage {
                        path,
                        preview: Some(proof),
                    },
                )
            };
            row = row.child(
                Button::new("git-file")
                    .outline()
                    .small()
                    .label(label)
                    .tooltip(tooltip)
                    .disabled(self.loading_changes || self.confirm_commit.is_some())
                    .on_click(cx.listener(move |s, _, w, cx| s.run_git(action.clone(), w, cx))),
            );
        } else {
            row = row.child(div().text_color(rgb(palette().muted)).child(
                if group == Group::Staged {
                    "选择文件可取消暂存"
                } else {
                    "选择文件可暂存全部修改"
                },
            ));
        }
        if group != Group::Staged {
            return row;
        }
        if patch.selected.is_some() && count > 1 {
            return row.child(
                div()
                    .text_color(rgb(palette().muted))
                    .child("回到「全部文件」后可提交整个暂存区"),
            );
        }
        let message = self.commit.read(cx).value().trim().to_owned();
        let confirming = self.confirm_commit.as_ref() == Some(&message);
        row.child(
            div().flex_1().min_w_0().child(
                Input::new(&self.commit)
                    .disabled(self.loading_changes)
                    .aria_label("提交说明"),
            ),
        )
        .child(
            Button::new("prepare-commit")
                .outline()
                .small()
                .label(if confirming {
                    "取消提交".to_string()
                } else {
                    format!("提交全部暂存 ({count})")
                })
                .disabled(self.loading_changes || message.is_empty())
                .on_click(cx.listener(move |s, _, _, cx| {
                    if s.commit.read(cx).value().trim() == message {
                        s.confirm_commit = (!confirming).then(|| message.clone());
                        cx.notify();
                    }
                })),
        )
    }

    fn untracked_rows(&self, tab: &Tab, cx: &mut Context<Self>) -> impl IntoElement {
        uniform_list(
            "untracked",
            tab.untracked.len(),
            cx.processor(|s, range: std::ops::Range<usize>, _, cx| {
                let Some(review) = s.changes.as_ref() else {
                    return vec![];
                };
                let paths = &review.tabs[review.index].untracked;
                range
                    .filter_map(|i| {
                        let path = paths.get(i)?.clone();
                        Some(
                            h_flex()
                                .h(px(40.))
                                .gap_3()
                                .w_full()
                                .child(div().min_w_0().flex_1().truncate().child(path.clone()))
                                .when(safe_path(&path), |el| {
                                    let open = PathBuf::from(&path);
                                    el.child(
                                        Button::new(("open-new", i))
                                            .small()
                                            .ghost()
                                            .label("打开文件")
                                            .on_click(cx.listener(move |s, _, _, cx| {
                                                s.open_project(Some(open.clone()), cx)
                                            })),
                                    )
                                })
                                .child(
                                    Button::new(("reference-new", i))
                                        .small()
                                        .ghost()
                                        .icon(I::Plus)
                                        .label("引用文件")
                                        .disabled(s.loading_changes || s.composer_blocked())
                                        .on_click(cx.listener(move |s, _, w, cx| {
                                            s.reference_untracked(i, w, cx)
                                        })),
                                )
                                .when(s.write, |row| {
                                    row.child(
                                        Button::new(("stage-new", i))
                                            .small()
                                            .outline()
                                            .label("暂存")
                                            .tooltip(format!("暂存当前磁盘内容 · {path}"))
                                            .disabled(s.loading_changes)
                                            .on_click(cx.listener(move |s, _, w, cx| {
                                                s.run_git(
                                                    changes::Action::Stage {
                                                        path: path.clone(),
                                                        preview: None,
                                                    },
                                                    w,
                                                    cx,
                                                )
                                            })),
                                    )
                                }),
                        )
                    })
                    .collect::<Vec<_>>()
            }),
        )
        .flex_1()
        .min_h_0()
        .w_full()
    }

    pub(super) fn diff_view(
        &self,
        review: &Review,
        w: &Window,
        left: Pixels,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let width = PanelSize::Review.extent(w, cx, 202., left);
        let tab = &review.tabs[review.index];
        let target = match &tab.content {
            Body::Patch(patch) if patch.selected.is_some() || patch.files.len() == 1 => patch
                .files
                .get(patch.selected.unwrap_or_default())
                .and_then(working_path),
            _ => None,
        };
        let mut panel = v_flex()
            .w_full()
            .min_h_0()
            .flex_1()
            .p_4()
            .gap_3()
            .child(
                h_flex()
                    .gap_3()
                    .child(
                        Button::new("back")
                            .disabled(self.loading_changes)
                            .ghost()
                            .icon(I::ArrowLeft)
                            .label("返回对话")
                            .on_click(cx.listener(|s, _, w, cx| {
                                s.return_to_chat(w, cx);
                            })),
                    )
                    .child(
                        div()
                            .text_color(rgb(palette().muted))
                            .child("本地 Git 变更 · 包含已有修改"),
                    )
                    .child(div().flex_1())
                    .when_some(target.filter(|_| !review.comparison.open), |el, path| {
                        el.child(
                            Button::new("open-working-file")
                                .small()
                                .outline()
                                .icon(I::FileText)
                                .label("打开工作区文件")
                                .tooltip(format!(
                                    "{} · 使用编辑器中的已有内容或当前磁盘文件，不读取暂存快照",
                                    path.display()
                                ))
                                .on_click(cx.listener(move |s, _, _, cx| {
                                    s.open_project(Some(path.clone()), cx)
                                })),
                        )
                    })
                    .when(
                        !review.comparison.open && matches!(tab.content, Body::Patch(_)),
                        |el| {
                            el.child(
                                Button::new("layout")
                                    .small()
                                    .outline()
                                    .icon(I::PanelRight)
                                    .label(if review.split {
                                        "统一视图"
                                    } else {
                                        "并排对比"
                                    })
                                    .on_click(cx.listener(|s, _, _, cx| {
                                        if let Some(review) = &mut s.changes {
                                            review.split = !review.split;
                                            let mode = if review.split {
                                                DiffMode::Split
                                            } else {
                                                DiffMode::Unified
                                            };
                                            for tab in &review.tabs {
                                                if let Body::Patch(patch) = &tab.content {
                                                    patch.state.update(cx, |state, cx| {
                                                        state.set_mode(mode, cx)
                                                    });
                                                }
                                            }
                                            cx.notify();
                                        }
                                    })),
                            )
                        },
                    ),
            )
            .when(
                review.comparison.current.is_some() || tab.group.is_some(),
                |el| el.child(self.baseline_bar(review, cx)),
            );
        if review.comparison.open {
            return panel.child(self.comparison_rows(review, cx));
        }
        panel =
            panel
                .when(tab.group.is_some(), |el| {
                    el.child(h_flex().gap_2().flex_wrap().children(
                        review.tabs.iter().enumerate().map(|(i, t)| {
                            Button::new(("group", i))
                                .small()
                                .ghost()
                                .label(t.name.clone())
                                .when(i == review.index, |b| b.bg(rgb(palette().border)))
                                .on_click(cx.listener(move |s, _, _, cx| {
                                    if let Some(review) = &mut s.changes {
                                        review.index = i;
                                        s.confirm_commit = None;
                                        cx.notify();
                                    }
                                }))
                        }),
                    ))
                })
                .when(tab.truncated, |el| {
                    el.child(
                        div()
                            .text_color(rgb(palette().accent))
                            .child("仅预览前 128 KiB，完整变更请在 Git 中查看。"),
                    )
                });
        if let Body::Patch(patch) = &tab.content
            && let Some(focus) = &patch.focus
            && let Some(group) = tab.group
        {
            let hint = match focus {
                LineFocus::Found { range: r, .. } => format!(
                    "已按引用标记{} · 当前补丁内容可能已变化",
                    range_label(group, r)
                ),
                LineFocus::Missing => "当前补丁无法核对引用行，已打开对应文件。".to_owned(),
            };
            panel = panel.child(
                h_flex()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(13.))
                            .text_color(rgb(palette().accent))
                            .child(hint),
                    )
                    .when(matches!(focus, LineFocus::Found { .. }), |el| {
                        el.child(
                            Button::new("review-return-reference")
                                .small()
                                .ghost()
                                .label("回到引用")
                                .on_click(cx.listener(|s, _, _, cx| {
                                    if let Some(patch) = s.current_patch() {
                                        patch.scroll_to_focus(cx);
                                    }
                                })),
                        )
                    })
                    .child(
                        Button::new("review-clear-reference")
                            .small()
                            .ghost()
                            .label(if matches!(focus, LineFocus::Missing) {
                                "关闭提示"
                            } else {
                                "清除标记"
                            })
                            .on_click(cx.listener(|s, _, _, cx| {
                                if let Some(patch) = s.current_patch() {
                                    patch.focus = None;
                                    cx.notify();
                                }
                            })),
                    ),
            );
        }
        if let Some(msg) = &self.git_notice {
            panel = panel.child(div().text_color(rgb(palette().accent)).child(msg.clone()));
        }
        if !self.write && tab.group.is_some() {
            panel = panel.child(
                h_flex()
                    .gap_2()
                    .child(
                        div()
                            .text_color(rgb(palette().muted))
                            .child("只读预览 · 开启本地写入后可暂存和提交"),
                    )
                    .child(
                        Button::new("enable-local-write")
                            .small()
                            .outline()
                            .label("开启本地写入")
                            .disabled(self.composer_blocked() || self.job.is_some())
                            .on_click(cx.listener(|s, _, _, cx| {
                                if !s.composer_blocked() && s.job.is_none() {
                                    s.write = true;
                                    s.confirm_commit = None;
                                    cx.notify();
                                }
                            })),
                    ),
            );
        } else if self.write
            && !tab.truncated
            && let (Some(group), Body::Patch(patch)) = (tab.group, &tab.content)
        {
            if let Some(proof) = tab.fingerprint {
                panel = panel.child(self.git_bar(group, patch, proof, cx));
                if group == changes::Group::Staged
                    && let Some(message) = self.confirm_commit.clone()
                {
                    // A second control on a separate row prevents a double-click from committing.
                    panel = panel.child(
                        h_flex()
                            .gap_3()
                            .child(div().flex_1().min_w_0().text_color(rgb(palette().accent)).child(
                                "将提交整个暂存区，包括已有修改。可能运行 Git 钩子，仅本地提交。",
                            ))
                            .child(
                                Button::new("confirm-commit")
                                    .outline()
                                    .small()
                                    .label(format!("确认提交 {} 项", patch.files.len()))
                                    .on_click(cx.listener(move |s, _, w, cx| {
                                        if s.confirm_commit.as_ref() == Some(&message)
                                            && s.commit.read(cx).value().trim() == message
                                        {
                                            s.run_git(
                                                changes::Action::Commit {
                                                    message: message.clone(),
                                                    index: proof,
                                                },
                                                w,
                                                cx,
                                            );
                                        }
                                    })),
                            ),
                    );
                }
            } else {
                panel = panel.child(
                    div()
                        .text_color(rgb(palette().accent))
                        .child("无法完整核对变更，请在终端处理。"),
                );
            }
        }
        panel = match &tab.content {
            Body::Patch(patch) => panel.child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .gap_3()
                    .child(
                        div()
                            .relative()
                            .w(width)
                            .h_full()
                            .flex_shrink_0()
                            .child(self.review_files(patch, review.index, tab.truncated, width, cx))
                            .child(PanelSize::Review.handle(width, left, &self.db, cx)),
                    )
                    .child(
                        div().min_w_0().flex_1().h_full().child(
                            Diff::new(&patch.state)
                                .map(|diff| match &patch.focus {
                                    Some(LineFocus::Found { range, .. }) => {
                                        diff.decorations([DiffDecoration::new(range.clone())])
                                    }
                                    _ => diff,
                                })
                                .size_full()
                                .syntax_highlight(true)
                                .soft_wrap(true)
                                .when(
                                    tab.can_reference()
                                        && !self.loading_changes
                                        && !self.composer_blocked(),
                                    |diff| {
                                        diff.on_add_annotation(cx.listener(|s, r, w, cx| {
                                            s.add_review_location(Some(r), w, cx)
                                        }))
                                    },
                                ),
                        ),
                    ),
            ),
            Body::Text(_) if tab.group == Some(changes::Group::Untracked) && !tab.truncated => {
                panel.child(self.untracked_rows(tab, cx))
            }
            Body::Text(text) => panel.child(
                div()
                    .id(("raw", review.index))
                    .overflow_y_scroll()
                    .flex_1()
                    .min_h_0()
                    .rounded_lg()
                    .bg(rgb(palette().sidebar))
                    .p_3()
                    .text_size(px(13.))
                    .child(text.clone()),
            ),
        };
        panel.when(tab.group.is_some(), |panel| {
            panel.child(self.review_draft(review, cx))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{DiffFile, PathBuf, working_path};

    #[test]
    fn pending_review_wraps_but_never_marks_files_or_stops_at_binary() {
        let mut files =
            DiffFile::parse("diff --git a/a b/a\n--- a/a\n+++ b/a\n@@ -1 +1 @@\n-a\n+b\n").unwrap();
        files.extend(
            DiffFile::parse("diff --git a/img b/img\nBinary files a/img and b/img differ\n")
                .unwrap(),
        );
        files.push(files[0].clone());
        let next = |reviewed: &[bool], current| super::next_pending(&files, reviewed, current);
        assert_eq!(next(&[false; 3], None), Some(0));
        assert_eq!(next(&[false; 3], Some(0)), Some(2));
        assert_eq!(next(&[false; 3], Some(2)), Some(0));
        assert_eq!(next(&[true, false, false], Some(2)), None);
        assert_eq!(next(&[true, false, true], None), None);
    }

    #[test]
    fn review_opens_only_workspace_targets_and_uses_the_new_name() {
        let diff = "diff --git a/old.rs b/src/new.rs\nsimilarity index 100%\nrename from old.rs\nrename to src/new.rs\n";
        let files = DiffFile::parse(diff).unwrap();
        assert_eq!(working_path(&files[0]), Some(PathBuf::from("src/new.rs")));
        for to in ["/dev/null", "b/../outside", "b//absolute"] {
            let text =
                format!("diff --git a/test b/test\n--- a/test\n+++ {to}\n@@ -1 +0,0 @@\n-old\n");
            let files = DiffFile::parse(&text).unwrap();
            assert_eq!(working_path(&files[0]), None, "{to}");
        }
    }
}
