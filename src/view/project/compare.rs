use super::*;
use gpui_kit::component::{
    h_resizable,
    input::RopeExt,
    menu::{DropdownMenu, PopupMenuItem},
    resizable_panel,
};

// The snapshot has no save path or change subscription. Only the tab on the
// left participates in file operations, draft references and tab restoration.
pub(super) struct Snapshot {
    title: String,
    editor: Entity<EditorState>,
    align: Option<(EntityId, usize)>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Source {
    Editor,
    Disk,
    FirstChange,
}

// Both inputs use the editor's normalized LF representation. Counting LF in
// the common prefix works even if the first differing byte is mid-character.
fn first_change(left: &str, right: &str) -> Option<usize> {
    if left == right {
        return None;
    }
    Some(
        left.bytes()
            .zip(right.bytes())
            .take_while(|(a, b)| a == b)
            .filter(|(a, _)| *a == b'\n')
            .count(),
    )
}

impl Project {
    pub(super) fn pin(&mut self, source: Source, w: &mut Window, cx: &mut Context<Self>) {
        let Some(b) = self.buffers.get(self.active) else {
            return;
        };
        let path = &b.file.path;
        let (label, text) = if source != Source::Editor {
            match Document::open(&self.root, path) {
                Ok(doc) => ("磁盘快照", doc.original),
                Err(e) => {
                    self.message = format!("无法读取磁盘快照 · {e}");
                    cx.notify();
                    return;
                }
            }
        } else {
            ("编辑器快照", b.editor.read(cx).value().to_string())
        };
        let target = if source == Source::FirstChange {
            first_change(&b.editor.read(cx).value(), &text)
        } else {
            None
        };
        let language = b
            .language
            .map(str::to_owned)
            .unwrap_or_else(|| syntax::editor(path, &text));
        let editor = cx.new(|cx| {
            EditorState::new(w, cx)
                .language(language)
                .tab_size(b.tab_size())
                .show_whitespaces(b.options.whitespace)
                .searchable(true)
                .replaceable(false)
                .line_number(true)
                .default_value(text)
        });
        let old = self.current_place(cx);
        self.message.clear();
        self.discard_armed = None;
        if let Some(line) = target {
            for pane in [&b.editor, &editor] {
                pane.update(cx, |e, cx| {
                    let range = e.text().line_start_offset(line)..e.text().line_end_offset(line);
                    editing::reveal(e, range, cx);
                });
            }
            self.message = format!("与磁盘快照的首处差异在第 {} 行。", line + 1);
        } else {
            if source == Source::FirstChange {
                self.message = "编辑器与磁盘快照的文本一致，未比较换行格式。".into();
            }
            let scroll = b.editor.read(cx).scroll_y_f64();
            editor.update(cx, |e, cx| e.set_scroll_y_f64(scroll, cx));
        }
        self.comparison = Some(Snapshot {
            title: format!("{label} · {}", path.display()),
            editor,
            align: target.map(|line| (b.editor.entity_id(), line)),
        });
        if target.is_some() {
            self.record_jump(old, cx);
        }
        cx.notify();
    }

    // Schedule from render so the new split has been laid out. Each pane
    // has its own wrapped/folded display rows and may have a different height.
    pub(super) fn align_comparison(&mut self, w: &mut Window, cx: &Context<Self>) {
        let Some(snapshot) = &mut self.comparison else {
            return;
        };
        let Some((left, line)) = snapshot.align.take() else {
            return;
        };
        let right = snapshot.editor.entity_id();
        cx.on_next_frame(w, move |s, _, cx| {
            let Some(b) = s
                .buffers
                .get(s.active)
                .filter(|b| b.editor.entity_id() == left)
            else {
                return;
            };
            let Some(p) = s
                .comparison
                .as_ref()
                .filter(|p| p.editor.entity_id() == right)
            else {
                return;
            };
            for pane in [&b.editor, &p.editor] {
                pane.update(cx, |e, cx| {
                    let Some(height) = e.line_height() else {
                        return;
                    };
                    if e.cursor_position().line as usize != line {
                        return;
                    }
                    let row = e
                        .display_map()
                        .offset_to_display_row(e.selected_range().start, false);
                    e.set_scroll_y_f64(
                        -(row.saturating_sub(4) as f64) * f64::from(f32::from(height)),
                        cx,
                    );
                });
            }
        });
    }

    pub(super) fn compare_menu(&self, cx: &Context<Self>) -> impl IntoElement {
        let owner = cx.weak_entity();
        Button::new("compare")
            .small()
            .ghost()
            .label("分屏")
            .tooltip("固定一份只读快照，切换标签时保留")
            .dropdown_caret(true)
            .dropdown_menu(move |mut menu, _, _| {
                for (source, title) in [
                    (Source::Editor, "固定当前内容"),
                    (Source::Disk, "对照磁盘版本"),
                    (Source::FirstChange, "定位与磁盘的首处差异"),
                ] {
                    let owner = owner.clone();
                    menu = menu.item(PopupMenuItem::new(title).on_click(move |_, w, cx| {
                        let _ = owner.update(cx, |s, cx| s.pin(source, w, cx));
                    }));
                }
                menu
            })
    }

    pub(super) fn editor_body(&self, b: &Buffer, cx: &mut Context<Self>) -> AnyElement {
        let left = Editor::new(&b.editor)
            .readonly(!self.writable)
            .h(relative(1.))
            .appearance(false)
            .aria_label("代码编辑器");
        let Some(snapshot) = &self.comparison else {
            return left.into_any_element();
        };
        let header = || {
            h_flex()
                .h(px(30.))
                .flex_shrink_0()
                .w_full()
                .px_2()
                .gap_2()
                .bg(rgb(palette().surface))
                .text_size(px(13.))
                .text_color(rgb(palette().muted))
        };
        let pane = || resizable_panel().size_range(px(180.)..Pixels::MAX);
        let body = || div().flex_1().min_h_0().w_full().overflow_hidden();
        h_resizable("compare-panes")
            .child(
                pane().child(
                    v_flex()
                        .size_full()
                        .pr_1()
                        .child(
                            header().child(
                                div()
                                    .truncate()
                                    .child(format!("当前标签 · {}", b.file.path.display())),
                            ),
                        )
                        .child(body().child(left)),
                ),
            )
            .child(
                pane().child(
                    v_flex()
                        .size_full()
                        .pl_1()
                        .child(
                            header()
                                .child(div().flex_1().truncate().child(snapshot.title.clone()))
                                .child("只读")
                                .child(
                                    Button::new("close-comparison")
                                        .ghost()
                                        .xsmall()
                                        .icon(I::Close)
                                        .tooltip("关闭对照")
                                        .on_click(cx.listener(|s, _, w, cx| {
                                            s.comparison = None;
                                            s.focus_current(w, cx);
                                            cx.notify();
                                        })),
                                ),
                        )
                        .child(
                            body().child(
                                Editor::new(&snapshot.editor)
                                    .readonly(true)
                                    .h(relative(1.))
                                    .appearance(false)
                                    .aria_label("只读对照快照"),
                            ),
                        ),
                ),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::first_change;

    #[test]
    fn first_difference_is_a_line_in_both_buffers() {
        for (a, b, line) in [
            ("", "", None),
            ("a\n", "a\n", None),
            ("", "新", Some(0)),
            ("a", "a\n", Some(0)),
            ("a\n", "a\nb", Some(1)),
            ("a\n\n🙂", "a\n\n🙃", Some(2)),
            ("a\nb\nc", "a\n新增\nb\nc", Some(1)),
        ] {
            assert_eq!(first_change(a, b), line);
            assert_eq!(first_change(b, a), line);
        }
    }
}
