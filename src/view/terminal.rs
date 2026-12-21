use super::*;
use crate::shell::{Output, Shell};
use portable_pty::PtySize;
mod grid;
mod input;
mod selection;
use grid::{Grid, LINE_HEIGHT};
use input::Composition;
use selection::{Event, Position, Selection};

// Count discarded rows as well as changes in scrollback length. Once the
// history buffer fills, its length alone no longer tracks moving selections.
struct Discarded(usize);
impl vt100::Callbacks for Discarded {
    fn on_scroll(&mut self, _: vt100::capture::RowContents<'_>, _: bool) {
        self.0 += 1;
    }
}

pub(super) struct ShellChanged;
impl EventEmitter<ShellChanged> for Terminal {}

pub(super) struct Terminal {
    focus: FocusHandle,
    grid: Grid,
    selection: Selection,
    ime: Composition,
    wheel: f32,
    shell: Option<Shell>,
    parser: vt100::Parser<Discarded>,
    pub(super) origin: Option<(WeakEntity<Desk>, Option<String>)>,
    root: PathBuf,
    notice: String,
    output: Option<Task<()>>,
}
impl Terminal {
    pub fn open(root: PathBuf, owner: WeakEntity<Desk>, topic: String, cx: &mut App) {
        let options = window_options("ForgeDesk · 本机终端", cx);
        gpui_kit::open_window(options, cx, move |w, cx| {
            crate::view::theme::watch(w);
            let term = Self::new(root, cx);
            term.update(cx, |t, _| t.origin = Some((owner, Some(topic))));
            term
        })
        .detach_and_log_err(cx);
    }
    pub(super) fn new(root: PathBuf, cx: &mut App) -> Entity<Self> {
        cx.new(|cx| Self {
            focus: cx.focus_handle(),
            origin: None,
            shell: None,
            root,
            grid: Grid::default(),
            selection: Selection::Idle,
            ime: Composition::default(),
            wheel: 0.,
            parser: vt100::Parser::new_with_callbacks(
                vt100::Parser::DEFAULT_ROWS,
                vt100::Parser::DEFAULT_COLS,
                0,
                Discarded(0),
            ),
            notice: String::new(),
            output: None,
        })
    }
    #[cfg(all(test, feature = "ui-tests"))]
    pub(super) fn display_sample(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.parser.process("build output".as_bytes());
        self.focus.focus(w, cx);
        cx.notify();
    }
    pub(super) fn focused(&self, w: &Window) -> bool {
        self.focus.is_focused(w)
    }
    pub(super) fn running(&self) -> bool {
        self.shell.is_some()
    }
    fn launch(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.shell.is_some() {
            return;
        }
        self.notice.clear();
        let (rows, cols) = self.parser.screen().size();
        match Shell::start(
            &self.root,
            PtySize {
                rows: rows.get(),
                cols: cols.get(),
                ..Default::default()
            },
        ) {
            Ok((shell, mut rx)) => {
                self.parser = vt100::Parser::new_with_callbacks(rows, cols, 2000, Discarded(0));
                self.selection = Selection::Idle;
                self.shell = Some(shell);
                cx.emit(ShellChanged);
                self.focus.focus(w, cx);
                self.output = Some(cx.spawn(async move |this, cx| {
                    while let Some(chunk) = rx.recv().await {
                        if this
                            .update(cx, |s, cx| {
                                let screen = s.parser.screen();
                                let before = (screen.alternate_screen(), screen.scrollback_len());
                                s.parser.callbacks_mut().0 = 0;
                                for event in std::iter::once(chunk)
                                    .chain(std::iter::from_fn(|| rx.try_recv().ok()).take(12))
                                {
                                    match event {
                                        Output::Bytes(bytes) => s.parser.process(&bytes),
                                        Output::ResizeFailed => {
                                            s.notice = "系统未能调整终端尺寸，请再次缩放窗口".into()
                                        }
                                    }
                                }
                                let screen = s.parser.screen();
                                let history = screen.scrollback_len();
                                if screen.alternate_screen() != before.0 || history < before.1 {
                                    s.selection = Selection::Idle;
                                } else {
                                    s.selection.shift(
                                        (history - before.1 + s.parser.callbacks().0) as i32,
                                        history,
                                    );
                                }
                                cx.notify();
                            })
                            .is_err()
                        {
                            return;
                        }
                        cx.background_executor()
                            .timer(Duration::from_millis(16))
                            .await;
                    }
                    let _ = this.update(cx, |s, cx| s.finish("终端连接已结束", cx));
                }));
            }
            Err(e) => self.notice = format!("无法启动终端 · {e}"),
        }
        cx.notify();
    }
    fn finish(&mut self, notice: &str, cx: &mut Context<Self>) {
        self.shell = None;
        self.ime = Composition::default();
        self.notice = notice.into();
        cx.emit(ShellChanged);
        cx.notify();
    }
    fn send(&mut self, bytes: Vec<u8>, cx: &mut Context<Self>) {
        if let Some(shell) = &self.shell {
            self.parser.screen_mut().set_scrollback(0);
            self.selection = Selection::Idle;
            self.notice = if shell.send(bytes) {
                String::new()
            } else {
                "终端暂时无法接收输入".into()
            };
            cx.notify();
        }
    }

    fn surface(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let view = cx.entity();
        let paint = view.clone();
        div()
            .id("shell-screen")
            .flex_1()
            .min_h_0()
            .overflow_hidden()
            .bg(rgb(palette().background))
            .rounded_lg()
            .p_2()
            .cursor_text()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|s, e: &MouseDownEvent, w, cx| {
                    s.focus.focus(w, cx);
                    s.selection
                        .step(Event::Down(s.grid.hit(e.position, s.parser.screen())));
                    s.notice.clear();
                    cx.notify();
                }),
            )
            .on_mouse_move(cx.listener(|s, e: &MouseMoveEvent, _, cx| {
                if e.pressed_button == Some(MouseButton::Left)
                    && s.selection
                        .step(Event::Move(s.grid.hit(e.position, s.parser.screen())))
                {
                    cx.notify();
                }
            }))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::end_selection))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::end_selection))
            .on_scroll(cx.listener(|s, e: &ScrollEvent, _, cx| {
                s.wheel += e.delta.pixel_delta(px(LINE_HEIGHT)).y / px(LINE_HEIGHT);
                let delta = s.wheel.trunc() as i32;
                s.wheel -= delta as f32;
                s.scroll(delta, cx);
                if matches!(s.selection, Selection::Drag(..)) {
                    s.selection
                        .step(Event::Move(s.grid.hit(e.position, s.parser.screen())));
                }
                cx.stop_propagation();
            }))
            .child(
                canvas(
                    move |bounds, w, cx| view.update(cx, |s, cx| s.layout_grid(bounds, w, cx)),
                    move |_, _, w, cx| paint.update(cx, |s, cx| s.paint_grid(w, cx)),
                )
                .size_full(),
            )
    }
    fn end_selection(&mut self, e: &MouseUpEvent, _: &mut Window, cx: &mut Context<Self>) {
        if matches!(self.selection, Selection::Drag(..)) {
            self.selection
                .step(Event::Move(self.grid.hit(e.position, self.parser.screen())));
            self.selection.step(Event::Up);
            cx.notify();
        }
    }
}
impl Render for Terminal {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let live = self.shell.is_some();
        let screen = self.parser.screen();
        let (rows, cols) = screen.size();
        let compact = cols.get() < 80;
        let selected = self.selection.range().is_some();
        v_flex()
            .size_full()
            .bg(rgb(palette().sidebar))
            .text_color(rgb(palette().text))
            .p_2()
            .gap_2()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::input))
            .child(
                h_flex()
                    .gap_1()
                    .flex_wrap()
                    .child(icon(I::SquareTerminal, palette().accent, 16.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .child(dunce::simplified(&self.root).display().to_string()),
                    )
                    .when(live || !screen.contents().is_empty(), |el| {
                        el.child(
                            Button::new("terminal-quote")
                                .small()
                                .ghost()
                                .icon(I::ArrowLeft)
                                .when(!compact, |b| {
                                    b.label(if selected {
                                        "引用选区"
                                    } else {
                                        "引用当前屏"
                                    })
                                })
                                .tooltip(if selected {
                                    "引用选区到草稿 · Ctrl+Shift+L"
                                } else {
                                    "引用当前屏到草稿 · Ctrl+Shift+L，发送前请核对敏感信息"
                                })
                                .on_click(cx.listener(|s, _, _, cx| s.quote(cx))),
                        )
                        .child(
                            Button::new("copy-screen")
                                .small()
                                .ghost()
                                .icon(I::Copy)
                                .when(!compact, |b| {
                                    b.label(if selected {
                                        "复制选区"
                                    } else {
                                        "复制当前屏"
                                    })
                                })
                                .tooltip("复制选区或可见文本 · Ctrl+Shift+C")
                                .on_click(cx.listener(|s, _, w, cx| s.copy(w, cx))),
                        )
                    })
                    .when(live, |el| {
                        el.child(
                            Button::new("interrupt")
                                .small()
                                .outline()
                                .label("中断")
                                .tooltip("发送 Ctrl+C")
                                .on_click(cx.listener(|s, _, w, cx| {
                                    s.send(vec![3], cx);
                                    s.focus.focus(w, cx);
                                })),
                        )
                        .child(
                            Button::new("quit-shell")
                                .small()
                                .outline()
                                .label("结束终端")
                                .on_click(cx.listener(|s, _, _, cx| {
                                    s.output = None;
                                    s.finish("已结束终端", cx);
                                })),
                        )
                    })
                    .when(!live, |el| {
                        el.child(
                            Button::new("launch")
                                .small()
                                .outline()
                                .icon(I::Play)
                                .label("启动本机 Shell")
                                .on_click(cx.listener(|s, _, w, cx| s.launch(w, cx))),
                        )
                    })
                    .when(matches!(self.origin, Some((_, None))), |bar| {
                        bar.child(
                            Button::new("expand-terminal")
                                .small()
                                .ghost()
                                .icon(I::WindowMaximize)
                                .tooltip("打开新的独立终端")
                                .on_click(cx.listener(|s, _, _, cx| {
                                    if let Some((owner, _)) = &s.origin
                                        && let Some(desk) = owner.upgrade()
                                    {
                                        let topic = desk.read(cx).selected.clone();
                                        Self::open(s.root.clone(), owner.clone(), topic, cx);
                                    }
                                })),
                        )
                        .child(
                            Button::new("hide-terminal")
                                .small()
                                .ghost()
                                .icon(I::ChevronDown)
                                .tooltip("收起终端，保留进程 (Ctrl+`)")
                                .on_click(cx.listener(|s, _, w, cx| {
                                    if let Some((owner, _)) = &s.origin {
                                        let _ = owner
                                            .update(cx, |desk, cx| desk.toggle_terminal(w, cx));
                                    }
                                })),
                        )
                    }),
            )
            .child(
                div()
                    .text_color(rgb(palette().accent))
                    .text_size(px(12.))
                    .child("本机权限 · 不受智能体沙箱限制。隐藏面板不会结束终端。"),
            )
            .child(self.surface(cx))
            .child(
                div()
                    .text_size(px(12.))
                    .text_color(rgb(palette().muted))
                    .child(if self.notice.is_empty() {
                        let hint = if selected {
                            "Ctrl+Shift+C 复制选区"
                        } else {
                            "Ctrl+Shift+V 粘贴"
                        };
                        format!("{cols} × {rows} · 回滚 {} 行 · {hint}", screen.scrollback())
                    } else {
                        self.notice.clone()
                    }),
            )
    }
}
#[cfg(all(test, feature = "ui-tests"))]
mod tests {
    use super::{
        AppContext, ClipboardItem, Duration, EntityInputHandler, Terminal, TestAppContext, point,
        px, size,
    };
    use gpui_kit::{base::Root, component::WindowExt as _, test::TestWindowExt};

    #[gpui_kit::test]
    fn terminal_grid_drag_copy_and_paste_confirmation(cx: &mut TestAppContext) {
        let tmp = tempfile::tempdir().unwrap();
        cx.update(|cx| {
            gpui_kit::init(cx);
        });
        let mut term = None;
        let handle = cx.open_window(size(px(870.), px(630.)), |w, cx| {
            let view = Terminal::new(tmp.path().canonicalize().unwrap(), cx);
            term = Some(view.clone());
            Root::new(view, w, cx)
        });
        let term = term.unwrap();
        cx.run_until_parked();
        cx.update_window(handle.into(), |_, w, cx| {
            term.update(cx, |s, cx| {
                s.parser.process("x中文z".as_bytes());
                cx.notify();
            });
            w.render_frame(cx);
            let grid = term.read(cx).grid;
            assert!(grid.size().rows > 1);
            w.drag(
                grid.origin(0, 4) + point(px(1.), px(2.)),
                grid.origin(0, 1) + point(px(1.), px(2.)),
                cx,
            );
            w.render_frame(cx);
            w.press("ctrl-shift-c", cx);
            assert_eq!(cx.read_from_clipboard().unwrap().text().unwrap(), "中文");
            w.click("launch", cx);
            w.render_frame(cx);
            assert!(term.read(cx).running());
            term.update(cx, |s, cx| {
                s.replace_and_mark_text_in_range(None, "zhong", Some(5..5), w, cx);
                assert_eq!(s.marked_text_range(w, cx), Some(0..5));
                s.replace_text_in_range(None, "", w, cx);
                assert_eq!(s.marked_text_range(w, cx), None);
            });
            cx.write_to_clipboard(ClipboardItem::new_string(
                "echo NO > rejected.txt\n".to_string(),
            ));
            w.press("ctrl-shift-v", cx);
            w.render_frame(cx);
            assert!(w.has_active_dialog(cx));
            w.click("paste-cancel", cx);
            w.render_frame(cx);
            assert!(!w.has_active_dialog(cx));
            w.input("echo ", cx);
            term.update(cx, |s, cx| {
                s.replace_and_mark_text_in_range(None, "pending", Some(7..7), w, cx);
                s.replace_text_in_range(None, "OK", w, cx);
            });
            w.input(">ime.txt", cx);
            w.press("enter", cx);
            cx.write_to_clipboard(ClipboardItem::new_string(
                "echo YES> accepted.txt\r\n".to_owned(),
            ));
            w.press("ctrl-shift-v", cx);
            w.render_frame(cx);
            w.click("paste-confirm", cx);
            w.render_frame(cx);
            assert!(!w.has_active_dialog(cx));
        })
        .unwrap();
        let start = std::time::Instant::now();
        while !std::fs::read_to_string(tmp.path().join("accepted.txt"))
            .is_ok_and(|s| s.trim() == "YES")
        {
            assert!(
                start.elapsed() < Duration::from_secs(8),
                "confirmed input was not delivered"
            );
            std::thread::sleep(Duration::from_millis(25));
        }
        assert_eq!(
            std::fs::read_to_string(tmp.path().join("ime.txt"))
                .unwrap()
                .trim(),
            "OK"
        );
        assert!(!tmp.path().join("rejected.txt").exists());
        cx.update_window(handle.into(), |_, w, cx| {
            w.click("quit-shell", cx);
            assert!(!term.read(cx).running());
        })
        .unwrap();
    }
}
