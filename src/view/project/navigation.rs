use super::*;
use crate::library::Place;
use gpui_kit::component::input::{Position, RopeExt};

#[derive(Default)]
pub(super) struct Trail {
    back: Vec<Place>,
    forward: Vec<Place>,
}

impl Trail {
    fn push(stack: &mut Vec<Place>, place: Place) {
        if stack.last() != Some(&place) {
            if stack.len() >= 100 {
                stack.remove(0);
            }
            stack.push(place);
        }
    }

    fn record(&mut self, previous: Place) {
        Self::push(&mut self.back, previous);
        self.forward.clear();
    }
}

impl Buffer {
    pub(super) fn place(&self, cx: &App) -> Place {
        let editor = self.editor.read(cx);
        let pos = editor.cursor_position();
        Place {
            path: self.file.path.clone(),
            line: pos.line,
            column: pos.character,
            scroll: editor.scroll_y_f64(),
        }
    }

    pub(super) fn restore(&self, place: &Place, cx: &mut Context<Project>) {
        self.editor.update(cx, |e, cx| {
            let line = place
                .line
                .min(e.text().lines_len().saturating_sub(1) as u32);
            let offset = e
                .text()
                .position_to_offset(&Position::new(line, place.column));
            editing::reveal(e, offset..offset, cx);
            e.set_scroll_y_f64(place.scroll.min(0.), cx);
        });
    }
}

// A leading colon targets the current file. Paths retain their original case.
pub(super) fn target(query: &str) -> Result<(&str, Option<usize>), &'static str> {
    let query = query.trim();
    let Some((name, line)) = query.rsplit_once(':') else {
        return Ok((query, None));
    };
    let line = line
        .trim()
        .parse::<usize>()
        .ok()
        .filter(|n| *n > 0)
        .ok_or("请输入从 1 开始的行号")?;
    Ok((name.trim(), Some(line)))
}

impl Project {
    pub(super) fn current_place(&self, cx: &App) -> Option<Place> {
        self.buffers.get(self.active).map(|b| b.place(cx))
    }
    pub(super) fn record_jump(&mut self, old: Option<Place>, cx: &App) {
        if let Some(old) = old
            && self.current_place(cx).is_some_and(|new| new != old)
        {
            self.trail.record(old);
        }
    }
    pub(super) fn focus_current(&self, w: &mut Window, cx: &mut Context<Self>) {
        if let Some(b) = self.buffers.get(self.active) {
            b.editor.update(cx, |e, cx| e.focus(w, cx));
        }
    }
    pub(super) fn visit_tab(&mut self, i: usize, w: &mut Window, cx: &mut Context<Self>) {
        let old = self.current_place(cx);
        self.select_tab(i, cx);
        self.record_jump(old, cx);
        self.focus_current(w, cx);
    }
    fn travel(&mut self, forward: bool, w: &mut Window, cx: &mut Context<Self>) {
        let target = if forward {
            self.trail.forward.pop()
        } else {
            self.trail.back.pop()
        };
        let Some(target) = target else { return };
        let old = self.current_place(cx);
        self.load(target.path.clone(), false, w, cx);
        let Some(b) = self
            .buffers
            .get(self.active)
            .filter(|b| b.file.path == target.path)
        else {
            cx.notify();
            return;
        };
        b.restore(&target, cx);
        self.focus_current(w, cx);
        if let Some(old) = old {
            Trail::push(
                if forward {
                    &mut self.trail.back
                } else {
                    &mut self.trail.forward
                },
                old,
            );
        }
        cx.notify();
    }
    pub(super) fn quick(&mut self, line: bool, w: &mut Window, cx: &mut Context<Self>) {
        self.operation = None;
        self.search = None;
        self.filter.update(cx, |i, cx| {
            i.set_value(if line { ":" } else { "" }, w, cx);
            i.focus(w, cx);
        });
        self.filter_tree(cx);
    }
    pub(super) fn open_first(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let value = self.filter.read(cx).value();
        let (query, line) = match target(&value) {
            Ok(("", None)) => return,
            Ok(v) => v,
            Err(e) => {
                self.message = e.into();
                cx.notify();
                return;
            }
        };
        let path = if query.is_empty() {
            self.buffers.get(self.active).map(|b| b.file.path.clone())
        } else {
            visible_items(&self.entries, query)
                .first()
                .map(|i| PathBuf::from(i.id.as_ref()))
        };
        let Some(path) = path else {
            self.message = if query.is_empty() {
                "请先打开文件"
            } else {
                "没有匹配的文件"
            }
            .into();
            cx.notify();
            return;
        };
        self.load_location((path.clone(), line.map(|n| (n, n))), w, cx);
        if self
            .buffers
            .get(self.active)
            .is_some_and(|b| b.file.path == path)
        {
            self.filter.update(cx, |i, cx| i.set_value("", w, cx));
            self.filter_tree(cx);
            self.focus_current(w, cx);
        }
    }

    pub(super) fn navigation_key(
        &mut self,
        key: &Keystroke,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let command = key.modifiers.control || key.modifiers.platform;
        match key.key.as_str() {
            "l" if command && key.modifiers.shift && !self.buffers.is_empty() => {
                self.reference_chat(true, cx)
            }
            "p" if command && !key.modifiers.shift => self.quick(false, w, cx),
            "g" if command && !self.buffers.is_empty() => self.quick(true, w, cx),
            "escape"
                if self.filter.read(cx).focus_handle(cx).is_focused(w)
                    && self.operation.is_none() =>
            {
                self.filter.update(cx, |i, cx| i.set_value("", w, cx));
                self.filter_tree(cx);
                self.focus_current(w, cx);
            }
            "left" | "right" if key.modifiers.alt && !command && !key.modifiers.shift => {
                self.travel(key.key == "right", w, cx)
            }
            "tab" if key.modifiers.control && !self.buffers.is_empty() => {
                let n = self.buffers.len();
                let step = if key.modifiers.shift { n - 1 } else { 1 };
                self.visit_tab((self.active + step) % n, w, cx);
            }
            _ => return false,
        }
        true
    }

    pub(super) fn navigation(&self, cx: &mut Context<Self>) -> impl IntoElement {
        h_flex()
            .w_full()
            .gap_1()
            .px_3()
            .py_1()
            .border_t_1()
            .border_color(rgb(palette().border))
            .children(
                [
                    (false, "后退", "Alt+←", self.trail.back.is_empty()),
                    (true, "前进", "Alt+→", self.trail.forward.is_empty()),
                ]
                .map(|(forward, label, tip, empty)| {
                    Button::new(label)
                        .small()
                        .ghost()
                        .label(label)
                        .tooltip(tip)
                        .disabled(empty)
                        .on_click(cx.listener(move |s, _, w, cx| s.travel(forward, w, cx)))
                }),
            )
            .child(
                Button::new("quick-file")
                    .small()
                    .ghost()
                    .label("快速打开")
                    .tooltip("Ctrl/⌘+P · 文件名:行号")
                    .on_click(cx.listener(|s, _, w, cx| s.quick(false, w, cx))),
            )
            .child(
                Button::new("goto-line")
                    .small()
                    .ghost()
                    .label("跳行")
                    .tooltip("Ctrl/⌘+G")
                    .disabled(self.buffers.is_empty())
                    .on_click(cx.listener(|s, _, w, cx| s.quick(true, w, cx))),
            )
            .when(!self.buffers.is_empty(), |el| {
                el.child(self.compare_menu(cx)).child(
                    Button::new("quote-selection")
                        .small()
                        .ghost()
                        .label("选区到草稿")
                        .tooltip("Ctrl+Shift+L · 引用选区到草稿，包含未保存的编辑，不自动发送")
                        .on_click(cx.listener(|s, _, _, cx| s.reference_chat(true, cx))),
                )
            })
            .child(div().flex_1())
            .when_some(self.buffers.get(self.active), |el, b| {
                el.child(self.editing_menu(b, cx))
            })
            .child(self.tab_controls(cx))
    }
}

#[cfg(test)]
mod tests {
    use super::{Place, Trail, target};
    #[test]
    fn jump_query_keeps_unicode_and_rejects_bad_lines() {
        assert_eq!(target(" 目录/a b.rs:32 "), Ok(("目录/a b.rs", Some(32))));
        assert_eq!(target(":1"), Ok(("", Some(1))));
        assert_eq!(target("lib.rs"), Ok(("lib.rs", None)));
        for invalid in [":0", "a:", ":-1", ":xx", ":999999999999999999999999"] {
            assert!(target(invalid).is_err());
        }
    }
    #[test]
    fn history_is_bounded_and_branching_removes_the_forward_path() {
        let mut history = Trail::default();
        let place = |line| Place {
            path: "a".into(),
            line,
            column: 0,
            scroll: 0.,
        };
        history.forward.push(place(0));
        for n in 0..110 {
            history.record(place(n));
        }
        history.record(place(109));
        assert!(history.forward.is_empty());
        assert_eq!(history.back.len(), 100);
        assert_eq!(history.back[0], place(10));
    }
}
