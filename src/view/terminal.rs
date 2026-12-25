use super::*;
use crate::shell::{Output, PtySize, Shell};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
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

#[derive(Default)]
enum Startup {
    #[default]
    Idle,
    Starting(Vec<u8>),
}

pub(super) struct Terminal {
    focus: FocusHandle,
    grid: Grid,
    selection: Selection,
    ime: Composition,
    wheel: f32,
    output: Option<Task<()>>,
    cancel_launch: Option<Arc<AtomicBool>>,
    shell: Option<Shell>,
    startup: Startup,
    parser: vt100::Parser<Discarded>,
    pub(super) origin: Option<(WeakEntity<Desk>, Option<String>)>,
    root: PathBuf,
    notice: String,
}
impl Drop for Terminal {
    fn drop(&mut self) {
        self.cancel_launch();
        // Close the output receiver before killing the child so pty-output
        // cannot block on `blocking_send` while the shell is shutting down.
        self.output = None;
        self.shell = None;
    }
}
impl Terminal {
    pub fn open(root: PathBuf, owner: WeakEntity<Desk>, topic: String, cx: &mut App) {
        let options = window_options("ForgeDesk · 本机终端", cx);
        gpui_kit::open_window(options, cx, move |w, cx| {
            crate::view::theme::watch(w);
            let term = Self::new(root, cx);
            term.update(cx, |t, cx| {
                t.origin = Some((owner, Some(topic)));
                t.activate(w, cx);
            });
            term
        })
        .detach_and_log_err(cx);
    }
    pub(super) fn new(root: PathBuf, cx: &mut App) -> Entity<Self> {
        cx.new(|cx| Self {
            focus: cx.focus_handle(),
            origin: None,
            output: None,
            cancel_launch: None,
            shell: None,
            startup: Startup::Idle,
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
        self.shell.is_some() || matches!(self.startup, Startup::Starting(_))
    }
    pub(super) fn focus_input(&self, w: &mut Window, cx: &mut App) {
        self.focus.focus(w, cx);
    }
    fn cancel_launch(&mut self) {
        if let Some(flag) = self.cancel_launch.take() {
            flag.store(true, Ordering::Release);
        }
    }
    pub(super) fn activate(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.focus_input(w, cx);
        if self.running() {
            return;
        }
        self.cancel_launch();
        let cancelled = Arc::new(AtomicBool::new(false));
        self.cancel_launch = Some(Arc::clone(&cancelled));
        self.startup = Startup::Starting(Vec::new());
        self.notice = "正在启动本机 Shell…".into();
        let root = self.root.clone();
        let (rows, cols) = self.parser.screen().size();
        let size = PtySize {
            rows: rows.get(),
            cols: cols.get(),
        };
        let grant = crate::project_env::grant(cx, &root);
        let launch = cx.background_spawn(async move {
            if cancelled.load(Ordering::Acquire) {
                return Ok(None);
            }
            let active = crate::project_env::active(&root, grant.as_ref())?;
            if cancelled.load(Ordering::Acquire) {
                return Ok(None);
            }
            Shell::start(&root, size, &active.env).map(Some)
        });
        self.output = Some(cx.spawn(async move |this, cx| {
            let (shell, mut rx) = match launch.await {
                Ok(Some(pair)) => pair,
                Ok(None) => return,
                Err(e) => {
                    let _ = this.update(cx, |s, cx| s.finish(&format!("无法启动终端 · {e}"), cx));
                    return;
                }
            };
            let mut shell = Some(shell);
            if this
                .update(cx, |s, cx| {
                    let Some(shell) = shell.take() else { return };
                    let (rows, cols) = s.parser.screen().size();
                    if rows.get() != size.rows || cols.get() != size.cols {
                        shell.resize(PtySize {
                            rows: rows.get(),
                            cols: cols.get(),
                        });
                    }
                    s.parser = vt100::Parser::new_with_callbacks(rows, cols, 2000, Discarded(0));
                    s.selection = Selection::Idle;
                    s.cancel_launch = None;
                    s.shell = Some(shell);
                    s.notice.clear();
                    if let Startup::Starting(input) = std::mem::take(&mut s.startup)
                        && !input.is_empty()
                    {
                        s.send(input, cx);
                    }
                    cx.emit(ShellChanged);
                    cx.notify();
                })
                .is_err()
            {
                drop(rx);
                drop(shell);
                return;
            }
            loop {
                #[cfg(not(test))]
                let Some(chunk) = rx.recv().await else { break };
                // Real PTYs run on OS threads. The deterministic GPUI test scheduler
                // must observe their output on its own virtual clock.
                #[cfg(test)]
                let chunk = match rx.try_recv() {
                    Ok(chunk) => chunk,
                    Err(tokio::sync::mpsc::error::TryRecvError::Disconnected) => break,
                    Err(tokio::sync::mpsc::error::TryRecvError::Empty) => {
                        cx.background_executor()
                            .timer(Duration::from_millis(16))
                            .await;
                        continue;
                    }
                };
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
        cx.emit(ShellChanged);
        cx.notify();
    }
    fn finish(&mut self, notice: &str, cx: &mut Context<Self>) {
        self.cancel_launch();
        self.shell = None;
        self.startup = Startup::Idle;
        self.ime = Composition::default();
        self.notice = notice.into();
        cx.emit(ShellChanged);
        cx.notify();
    }
    fn send(&mut self, bytes: Vec<u8>, cx: &mut Context<Self>) {
        if let Startup::Starting(pending) = &mut self.startup {
            if pending.len() + bytes.len() <= 1024 * 1024 {
                pending.extend(bytes);
            } else {
                self.notice = "启动期间输入过长，请等待终端就绪。".into();
                cx.notify();
            }
            return;
        }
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
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let live = self.running();
        let screen = self.parser.screen();
        let (rows, cols) = screen.size();
        let compact = cols.get() < 80;
        let selected = self.selection.range().is_some();
        let detached = matches!(self.origin, Some((_, Some(_))));
        let titlebar = detached
            .then(|| crate::view::client_titlebar("ForgeDesk · 本机终端", window, None))
            .flatten();
        v_flex()
            .size_full()
            .bg(rgb(palette().sidebar))
            .text_color(rgb(palette().text))
            .when_some(titlebar, |el, bar| el.child(bar))
            .child(
                v_flex()
                    .flex_1()
                    .min_h_0()
                    .w_full()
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
                            .when(screen.scrollback() > 0, |el| {
                                el.child(
                                    div()
                                        .text_size(px(12.))
                                        .text_color(rgb(palette().muted))
                                        .child(format!("回滚 {} 行", screen.scrollback())),
                                )
                            })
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
                                        .tooltip("复制 Ctrl+Shift+C · 粘贴 Ctrl+Shift+V")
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
                                            s.cancel_launch();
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
                                        .on_click(cx.listener(|s, _, w, cx| s.activate(w, cx))),
                                )
                            })
                            .when(matches!(self.origin, Some((_, None))), |bar| {
                                bar.child(
                                    Button::new("new-terminal")
                                        .small()
                                        .ghost()
                                        .icon(I::Plus)
                                        .tooltip("新建本机终端 · Ctrl+Shift+`")
                                        .on_click(cx.listener(|s, _, w, cx| {
                                            if let Some((owner, None)) = &s.origin {
                                                let _ = owner.update(cx, |desk, cx| {
                                                    desk.new_terminal(w, cx)
                                                });
                                            }
                                        })),
                                )
                            })
                            .when(self.origin.is_some(), |bar| {
                                bar.child(
                                    Button::new("expand-terminal")
                                        .small()
                                        .ghost()
                                        .icon(I::WindowMaximize)
                                        .tooltip(format!("打开独立终端 · 当前 {cols} × {rows}"))
                                        .on_click(cx.listener(|s, _, _, cx| {
                                            if let Some((owner, original_topic)) = &s.origin
                                                && let Some(desk) = owner.upgrade()
                                            {
                                                let topic =
                                                    original_topic.clone().unwrap_or_else(|| {
                                                        desk.read(cx).selected.clone()
                                                    });
                                                Self::open(
                                                    s.root.clone(),
                                                    owner.clone(),
                                                    topic,
                                                    cx,
                                                );
                                            }
                                        })),
                                )
                            })
                            .when(matches!(self.origin, Some((_, None))), |bar| {
                                bar.child(
                                    Button::new("hide-terminal")
                                        .small()
                                        .ghost()
                                        .icon(I::ChevronDown)
                                        .tooltip("收起终端，保留进程 (Ctrl+`)")
                                        .on_click(cx.listener(|s, _, w, cx| {
                                            if let Some((owner, _)) = &s.origin {
                                                let _ = owner.update(cx, |desk, cx| {
                                                    desk.toggle_terminal(w, cx)
                                                });
                                            }
                                        })),
                                )
                            }),
                    )
                    .child(self.surface(cx))
                    .when(!self.notice.is_empty(), |el| {
                        el.child(
                            div()
                                .text_size(px(12.))
                                .text_color(rgb(palette().muted))
                                .child(self.notice.clone()),
                        )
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
        cx.run_until_parked();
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
