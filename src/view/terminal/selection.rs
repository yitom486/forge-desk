use super::*;

#[derive(Copy, Clone, Eq, PartialEq, Ord, PartialOrd, Debug)]
pub(super) struct Position(pub i32, pub u16);

#[derive(Default, Copy, Clone, PartialEq)]
pub(super) enum Selection {
    #[default]
    Idle,
    Drag(Position, Position),
    Selected(Position, Position),
}
pub(super) enum Event {
    Down(Position),
    Move(Position),
    Up,
}
impl Selection {
    pub fn step(&mut self, event: Event) -> bool {
        let next = match (*self, event) {
            (_, Event::Down(p)) => Self::Drag(p, p),
            (Self::Drag(from, _), Event::Move(to)) => Self::Drag(from, to),
            (Self::Drag(from, to), Event::Up) if from != to => Self::Selected(from, to),
            (Self::Drag(..), Event::Up) => Self::Idle,
            _ => return false,
        };
        let changed = next != *self;
        *self = next;
        changed
    }
    pub fn shift(&mut self, lines: i32, history: usize) {
        if let Self::Selected(a, b) | Self::Drag(a, b) = self {
            a.0 -= lines;
            b.0 -= lines;
            if a.0.min(b.0) < -(history as i32) {
                *self = Self::Idle;
            }
        }
    }
    pub fn range(self) -> Option<std::ops::Range<Position>> {
        match self {
            Self::Drag(a, b) | Self::Selected(a, b) if a != b => Some(a.min(b)..a.max(b)),
            _ => None,
        }
    }
    fn text(self, screen: &mut vt100::Screen) -> String {
        let (rows, cols) = screen.size();
        let Some(range) = self.range() else {
            return screen
                .rows(0, cols.get())
                .collect::<Vec<_>>()
                .join("\n")
                .trim_end()
                .to_owned();
        };
        let saved = screen.scrollback();
        let Position(start, left) = range.start;
        let Position(end, right) = range.end;
        let mut text = String::new();
        // Negative row numbers refer to scrollback. Read only on explicit copy
        // and restore the user's viewport before returning.
        for y in start..=end {
            let row = if y < 0 {
                screen.set_scrollback((-y) as usize);
                0
            } else {
                screen.set_scrollback(0);
                (y as u16).min(rows.get() - 1)
            };
            let first = if y == start { left } else { 0 };
            let last = if y == end { right } else { cols.get() };
            text.push_str(&screen.contents_between(row, first, row, last));
            if y < end && !screen.row_wrapped(row) {
                text.push('\n');
            }
        }
        screen.set_scrollback(saved);
        text
    }
}

impl Terminal {
    pub(super) fn quote(&mut self, cx: &mut Context<Self>) {
        let Some((origin, topic)) = self.origin.clone() else {
            return;
        };
        let selected = self.selection.range().is_some();
        let text = self.selection.text(self.parser.screen_mut());
        if text.trim().is_empty() {
            self.notice = "终端暂无可引用的文本".into();
            cx.notify();
            return;
        }
        let Ok(block) = project::code_block(&text, "text") else {
            self.notice = "终端内容超过 32 KiB，请缩小选区".into();
            cx.notify();
            return;
        };
        let root = self.root.clone();
        let label = if selected {
            "终端选区"
        } else {
            "终端当前屏"
        };
        // The dock shares the Desk window. Let the input event finish before refocusing it.
        cx.spawn(async move |term, cx| {
            let status = origin
                .update_in(cx, |desk, w, cx| {
                    if desk.workspace.as_ref().is_none_or(|ws| ws.root != root)
                        || topic.as_ref().is_some_and(|t| t != &desk.selected)
                        || !desk.transcript_visible()
                        || desk.composer_blocked()
                        || desk.rename.is_some()
                    {
                        return "目标会话已切换或暂不可输入";
                    }
                    let newline = if desk.input.read(cx).value().is_empty() {
                        ""
                    } else {
                        "\n"
                    };
                    if let Err(e) =
                        desk.append_to_draft(format!("{newline}{label}\n{block}"), w, cx)
                    {
                        return e;
                    }
                    cx.notify();
                    "已加入草稿，请核对敏感信息"
                })
                .unwrap_or("原会话窗口已关闭");
            let _ = term.update(cx, |s, cx| {
                s.notice = status.into();
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn copy(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let text = self.selection.text(self.parser.screen_mut());
        if !text.is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
            self.notice = "已复制，请留意敏感信息".into();
        }
        self.focus.focus(w, cx);
        cx.notify();
    }
    pub(super) fn scroll(&mut self, lines: i32, cx: &mut Context<Self>) {
        let screen = self.parser.screen_mut();
        let offset = screen.scrollback();
        screen.set_scrollback(offset.saturating_add_signed(lines as isize));
        if screen.scrollback() != offset {
            self.notice.clear();
            cx.notify();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Event, Position, Selection};
    #[test]
    fn backward_drag_across_history_keeps_soft_wraps_and_restores_view() {
        let mut parser = vt100::Parser::new(2.try_into().unwrap(), 5.try_into().unwrap(), 20);
        parser.process("a中文bc\r\nend".as_bytes());
        let screen = parser.screen_mut();
        assert_eq!(screen.scrollback_len(), 1);
        screen.set_scrollback(1);
        let mut selection = Selection::Idle;
        selection.step(Event::Down(Position(1, 2)));
        selection.step(Event::Move(Position(-1, 1)));
        selection.step(Event::Up);
        assert_eq!(selection.text(screen), "中文bc\nen");
        assert_eq!(screen.scrollback(), 1);
    }
}
