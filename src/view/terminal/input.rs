use super::*;
use gpui_kit::component::WindowExt as _;
use std::ops::Range;

#[derive(Default)]
pub(super) struct Composition {
    pub text: String,
    selected: Range<usize>,
}

enum Paste {
    Direct(String),
    Confirm(String),
    Reject(&'static str),
}

impl Paste {
    fn prepare(text: &str) -> Self {
        if text.len() > 64 * 1024 {
            return Self::Reject("粘贴内容超过 64 KiB，已取消");
        }
        if text
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\r' | '\n' | '\t'))
        {
            return Self::Reject("含终端控制字符，已取消粘贴");
        }
        if text.contains(['\r', '\n', '\t']) {
            Self::Confirm(text.replace("\r\n", "\n").replace('\r', "\n"))
        } else {
            Self::Direct(text.into())
        }
    }
    fn encode(text: &str, bracketed: bool) -> Vec<u8> {
        if bracketed {
            format!("\x1b[200~{text}\x1b[201~").into_bytes()
        } else {
            text.replace('\n', "\r").into_bytes()
        }
    }
}

impl Terminal {
    fn paste_text(&mut self, text: &str, w: &mut Window, cx: &mut Context<Self>) {
        if !self.running() || w.has_active_dialog(cx) {
            return;
        }
        match Paste::prepare(text) {
            Paste::Reject(reason) => {
                self.notice = reason.into();
                cx.notify();
            }
            Paste::Direct(text) => self.send(
                Paste::encode(&text, self.parser.screen().bracketed_paste()),
                cx,
            ),
            Paste::Confirm(text) => {
                let owner = cx.weak_entity();
                let lines = text.split('\n').count();
                let preview = text.replace('\t', "⇥").replace('\n', "↵\n");
                let preview = SharedString::from(preview);
                let text = std::rc::Rc::new(text);
                w.open_dialog(cx, move |dialog, _, _| {
                    let owner = owner.clone();
                    let text = text.clone();
                    dialog
                        .title(format!("粘贴到本机终端 · {lines} 行"))
                        .w(px(480.))
                        .child(
                            "换行可能直接执行命令，制表符可能触发自动补全。请核对来源和末尾换行。",
                        )
                        .child(
                            div()
                                .bg(rgb(palette().background))
                                .text_color(rgb(palette().text))
                                .rounded_md()
                                .p_2()
                                .id("terminal-paste-preview")
                                .max_h(px(190.))
                                .overflow_scroll()
                                .child(preview.clone()),
                        )
                        .footer(
                            h_flex()
                                .justify_end()
                                .gap_2()
                                .child(
                                    Button::new("paste-cancel")
                                        .ghost()
                                        .label("取消")
                                        .on_click(|_, w, cx| w.close_dialog(cx)),
                                )
                                .child(
                                    Button::new("paste-confirm")
                                        .primary()
                                        .label("确认粘贴")
                                        .on_click(move |_, w, cx| {
                                            w.close_dialog(cx);
                                            let _ = owner.update(cx, |s, cx| {
                                                s.focus.focus(w, cx);
                                                s.send(
                                                    Paste::encode(
                                                        &text,
                                                        s.parser.screen().bracketed_paste(),
                                                    ),
                                                    cx,
                                                );
                                            });
                                        }),
                                ),
                        )
                        .on_ok(|_, _, _| false)
                });
            }
        }
    }

    pub(super) fn input(&mut self, e: &KeyDownEvent, w: &mut Window, cx: &mut Context<Self>) {
        let key = e.keystroke.key.as_str();
        let mods = e.keystroke.modifiers;
        let shortcut = mods.platform || (mods.control && mods.shift);
        let screen = self.parser.screen();
        if !self.ime.text.is_empty() {
            return;
        }
        if shortcut && mods.shift && !mods.alt && key == "l" {
            cx.stop_propagation();
            w.prevent_default();
            self.quote(cx);
            return;
        }
        if shortcut && key == "c" {
            self.copy(w, cx);
        } else if shortcut && key == "v" {
            if let Some(item) = cx.read_from_clipboard() {
                self.paste(item, w, cx);
            }
        } else if matches!(key, "pageup" | "pagedown") && (!screen.alternate_screen() || mods.shift)
        {
            let page = i32::from(screen.size().0.get().saturating_sub(1).max(1));
            self.scroll(if key == "pageup" { page } else { -page }, cx);
        } else if !self.running() || mods.platform {
            return;
        } else {
            let bytes = if mods.control
                && !mods.alt
                && key.len() == 1
                && key.as_bytes()[0].is_ascii_alphabetic()
            {
                vec![key.as_bytes()[0] & 31]
            } else {
                let app = screen.application_cursor();
                match key {
                    "enter" => "\r",
                    "backspace" => "\x7f",
                    "tab" if mods.shift => "\x1b[Z",
                    "tab" => "\t",
                    "escape" => "\x1b",
                    "up" if app => "\x1bOA",
                    "down" if app => "\x1bOB",
                    "right" if app => "\x1bOC",
                    "left" if app => "\x1bOD",
                    "up" => "\x1b[A",
                    "down" => "\x1b[B",
                    "right" => "\x1b[C",
                    "left" => "\x1b[D",
                    "home" if app => "\x1bOH",
                    "end" if app => "\x1bOF",
                    "home" => "\x1b[H",
                    "end" => "\x1b[F",
                    "insert" => "\x1b[2~",
                    "delete" => "\x1b[3~",
                    "pageup" => "\x1b[5~",
                    "pagedown" => "\x1b[6~",
                    // Printable characters arrive via the platform text service, including IME commits.
                    _ => return,
                }
                .as_bytes()
                .to_vec()
            };
            self.send(bytes, cx);
        }
        w.prevent_default();
        cx.stop_propagation();
    }
}

// The shell owns committed text. Native input services see only the pending
// composition, never prompt history or password input.
impl EntityInputHandler for Terminal {
    fn text_for_range(
        &mut self,
        range: Range<usize>,
        adjusted: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let utf16: Vec<_> = self.ime.text.encode_utf16().collect();
        let range = range.start.min(utf16.len())..range.end.min(utf16.len());
        let text = String::from_utf16(utf16.get(range.clone())?).ok()?;
        *adjusted = Some(range);
        Some(text)
    }
    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: self.ime.selected.clone(),
            reversed: false,
        })
    }
    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        (!self.ime.text.is_empty()).then(|| 0..self.ime.text.encode_utf16().count())
    }
    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.ime = Composition::default();
        cx.notify();
    }
    fn paste(&mut self, item: ClipboardItem, w: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = item.text() {
            self.paste_text(&text, w, cx);
        }
    }
    fn replace_text_in_range(
        &mut self,
        _: Option<Range<usize>>,
        text: &str,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.ime = Composition::default();
        if text.is_empty() {
            cx.notify();
            return;
        }
        if text.chars().any(char::is_control) {
            if text.len() > 1 {
                self.paste_text(text, w, cx);
            }
            return;
        }
        self.send(text.as_bytes().to_vec(), cx);
    }
    fn replace_and_mark_text_in_range(
        &mut self,
        _: Option<Range<usize>>,
        text: &str,
        selected: Option<Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let text: String = text.chars().filter(|c| !c.is_control()).collect();
        let end = text.encode_utf16().count();
        self.ime = Composition {
            text,
            selected: selected.unwrap_or(end..end),
        };
        cx.notify();
    }
    fn bounds_for_range(
        &mut self,
        _: Range<usize>,
        _: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let screen = self.parser.screen();
        let (row, col) = screen.cursor_position();
        Some(Bounds::new(
            self.grid.origin(row, col.min(screen.size().1.get() - 1)),
            size(self.grid.cell, px(LINE_HEIGHT)),
        ))
    }
    fn character_index_for_point(
        &mut self,
        _: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::Paste;
    #[test]
    fn paste_checks_controls_and_preserves_explicit_trailing_newlines() {
        for unsafe_text in ["\x1b[201~run", "\x00", "\u{9b}31m", &"a".repeat(65537)] {
            assert!(matches!(Paste::prepare(unsafe_text), Paste::Reject(_)));
        }
        assert!(matches!(Paste::prepare("中文"), Paste::Direct(_)));
        assert!(matches!(Paste::prepare("a\tb"), Paste::Confirm(_)));
        let Paste::Confirm(text) = Paste::prepare("first\r\nsecond\r") else {
            panic!()
        };
        assert_eq!(Paste::encode(&text, false), b"first\rsecond\r");
        assert_eq!(
            Paste::encode(&text, true),
            b"\x1b[200~first\nsecond\n\x1b[201~"
        );
    }
}
