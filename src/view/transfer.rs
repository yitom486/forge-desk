//! Move the existing session and its stream between desks without resubmitting.
use super::*;

#[derive(Debug, PartialEq)]
pub(crate) enum CloseAction {
    Close,
    Confirm(usize),
}

#[derive(Default, PartialEq, Eq)]
pub(crate) enum Closing {
    #[default]
    Idle,
    Choosing,
    Draining,
}

impl Desk {
    fn movable(&self, key: &SessionKey) -> bool {
        if self.closing != Closing::Idle {
            return false;
        }
        if self.is_current_session(key) {
            !self.nav_blocked()
                && !self.loading
                && !self.loading_older
                && self.data.background.is_none()
                && self.form.is_none()
                && self.agents.approval.is_none()
                && self.attachment.is_none()
                && matches!(self.handoff, Handoff::Idle)
        } else {
            self.sessions.can_move(key)
        }
    }

    fn accepts(&self, key: &SessionKey) -> bool {
        self.closing == Closing::Idle
            && !self.is_current_session(key)
            && self.sessions.can_receive(key)
            && self.drafts.get(&key.0, &key.1).is_empty()
    }

    fn give_session(&mut self, key: SessionKey, other: &Entity<Desk>, cx: &mut Context<Self>) {
        self.frames.relinquish(&key);
        let parked = self.sessions.take(&key);
        let text = self.drafts.take(&key.0, &key.1);
        let base = self.stashed_bases.take(&key.0, &key.1);
        let models = self.session_models.remove(&key);
        other.update(cx, |target, cx| {
            if let Some(text) = text {
                target.drafts.put(&key.0, &key.1, text);
                target
                    .stashed_bases
                    .put(&key.0, &key.1, base.unwrap_or_default());
            }
            if let Some(models) = models {
                target.session_models.insert(key.clone(), models);
            }
            if let Some(mut session) = parked {
                session.change_window();
                if let Some(serial) = session.task_serial {
                    let weak = cx.weak_entity();
                    cx.update_global::<Tasks, _>(|tasks, _| {
                        tasks.reassign(serial, target.window, weak)
                    });
                }
                target.sessions.park(key.clone(), session);
                target.apply_progress_slice_for(&key, false, cx);
            }
            target.notify_sidebar(cx);
            cx.notify();
        });
    }

    pub(crate) fn request_close(&mut self, w: &mut Window, cx: &mut Context<Self>) -> bool {
        use gpui_kit::component::WindowExt as _;
        if self.closing != Closing::Idle {
            return false;
        }
        let CloseAction::Confirm(count) = self.prepare_close(cx) else {
            return true;
        };
        self.closing = Closing::Choosing;
        let owner = cx.weak_entity();
        w.open_dialog(cx, move |dialog, _, cx| {
            let stop = owner.clone();
            let stay = owner.clone();
            let minimize = owner.clone();
            let dismissed = owner.clone();
            let draining = owner.upgrade().is_some_and(|desk| desk.read(cx).closing == Closing::Draining);
            let message = if draining {
                "正在等待任务结束。你可以留在窗口中核对结果，已发出的停止请求仍然有效。".to_owned()
            } else {
                format!("此窗口还有 {count} 个普通任务，暂时无法移交。最小化可继续运行。停止并关闭会中断这些任务，已执行的操作不会撤销。")
            };
            dialog.title(if draining { "正在停止任务" } else { "关闭窗口前如何处理任务？" })
                .w(px(500.))
                .child(message)
                .footer(h_flex().justify_end().gap_2()
                    .child(Button::new("close-stay").ghost().label("留在窗口")
                        .on_click(move |_, w, cx| {
                            let _ = stay.update(cx, |s,cx| { s.closing = Closing::Idle; cx.notify(); });
                            w.close_dialog(cx);
                        }))
                    .when(!draining, |row| row
                        .child(Button::new("close-minimize").outline().label("最小化并继续")
                            .on_click(move |_, w, cx| {
                                let _ = minimize.update(cx, |s,_| s.closing = Closing::Idle);
                                w.close_dialog(cx);
                                w.minimize_window();
                            }))
                        .child(Button::new("close-stop").outline().label("停止任务并关闭")
                            .on_click(move |_, w, cx| {
                                let _ = stop.update(cx, |s,cx| s.stop_for_close(cx));
                                w.refresh();
                            }))))
                .on_ok(|_,_,_| false)
                .on_close(move |_,_,cx| {
                    let _ = dismissed.update(cx, |s,_| s.closing = Closing::Idle);
                })
        });
        false
    }

    fn stop_for_close(&mut self, cx: &mut Context<Self>) {
        if self.closing != Closing::Choosing {
            return;
        }
        self.closing = Closing::Draining;
        self.cancel_turn(cx);
        for key in self.sessions.live_keys() {
            if let Some(session) = self.sessions.get_mut(&key)
                && let Some(job) = &session.job
            {
                session.queue.paused = true;
                session.cancelling = true;
                job.cancel();
            }
        }
        self.finish_close(cx);
        cx.notify();
    }

    pub(crate) fn finish_close(&self, cx: &mut Context<Self>) {
        if self.closing != Closing::Draining
            || self.job.is_some()
            || !self.sessions.live_keys().is_empty()
        {
            return;
        }
        // Allow the final receipt and task registry updates to finish before teardown.
        let window = self.window;
        let owner = cx.weak_entity();
        cx.defer(move |cx| {
            let _ = window.update(cx, |_, w, cx| {
                if let Some(desk) = owner.upgrade()
                    && desk.read(cx).closing == Closing::Draining
                {
                    w.remove_window();
                }
            });
        });
    }

    pub(crate) fn prepare_close(&mut self, cx: &mut Context<Self>) -> CloseAction {
        let mut keys = self.sessions.live_keys();
        if self.job.is_some()
            && let Some(key) = self.current_session_key()
        {
            keys.push(key);
        }
        if keys.is_empty() {
            return CloseAction::Close;
        }
        if self.nav_blocked() {
            return CloseAction::Confirm(keys.len());
        }
        // GPUI is already updating the closing window. Exclude it before reading a root.
        let recipient = if keys.iter().any(|k| !self.movable(k)) {
            None
        } else {
            windows_except::<Desk>(cx, Some(self.window))
                .filter(|(_, desk)| keys.iter().all(|key| desk.read(cx).accepts(key)))
                .max_by_key(|(_, desk)| {
                    desk.read(cx)
                        .workspace
                        .as_ref()
                        .is_some_and(|ws| keys.iter().any(|k| k.0 == ws.root))
                })
                .map(|(_, desk)| desk)
        };
        if let Some(other) = recipient {
            if self.job.is_some() {
                self.stash_draft(cx);
                self.park_current_session(cx);
                // This view is closing. Do not save the now-empty reading state over the moved one.
                self.workspace = None;
            }
            for key in keys {
                self.give_session(key, &other, cx);
            }
            return CloseAction::Close;
        }
        // Closing the last window automatically hands live turns to BackgroundHost
        // so work continues invisibly without prompting or cancelling.
        if self.job.is_some() {
            self.stash_draft(cx);
            self.park_current_session(cx);
            self.workspace = None;
        }
        for key in keys {
            self.frames.relinquish(&key);
            if let Some(parked) = self.sessions.take(&key) {
                let auto_approve = self.auto_once_for_parked(&key, &parked, cx);
                crate::background_host::BackgroundHost::insert(
                    key,
                    parked,
                    auto_approve,
                    self.db.clone(),
                    cx,
                );
            }
        }
        CloseAction::Close
    }
}

// The payload stays in this GPUI app. It contains no message contents or permissions.
#[derive(Clone)]
pub(super) struct SessionDrag {
    source: WeakEntity<Desk>,
    key: SessionKey,
}
struct Preview(SessionDrag);
struct Dragging(WeakEntity<Preview>);
impl Global for Dragging {}

impl Render for Preview {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        Button::new("move-session-preview")
            .small()
            .icon(I::WindowMaximize)
            .label("拖到其他窗口，或拖到新窗口按钮")
    }
}

pub(super) fn draggable(
    row: Button,
    ix: usize,
    key: SessionKey,
    cx: &Context<Desk>,
) -> impl IntoElement + use<> {
    div()
        .id(("drag-session", ix))
        .w_full()
        .flex_shrink_0()
        .on_drag(
            SessionDrag {
                source: cx.weak_entity(),
                key,
            },
            |drag, _, _, cx| {
                let preview = cx.new(|_| Preview(drag.clone()));
                cx.set_global(Dragging(preview.downgrade()));
                preview
            },
        )
        .child(row)
}

impl SessionDrag {
    fn move_to(&self, target: Entity<Desk>, cx: &mut App) {
        let Some(source) = self.source.upgrade() else {
            return;
        };
        if source == target {
            return;
        }
        let key = self.key.clone();
        let from = source.read(cx).window;
        let to = target.read(cx).window;
        let can_move = source
            .read(cx)
            .workspace
            .as_ref()
            .is_some_and(|ws| ws.root == key.0)
            && source.read(cx).movable(&key)
            && cx
                .global::<Tasks>()
                .active(&key.0, &key.1)
                .is_none_or(|(h, _)| h == from);
        let accepts = target.read(cx).accepts(&key)
            && !target.read(cx).nav_blocked()
            && target.read(cx).attachment.is_none()
            && target.read(cx).form.is_none()
            && target.read(cx).agents.approval.is_none();
        if !can_move || !accepts || !key.0.is_dir() {
            source.update(cx, |s, cx| {
                s.notice = Some(
                    "会话暂不能移动，请检查目标窗口中的同名会话、草稿、附件或待处理交互。".into(),
                );
                cx.notify();
            });
            return;
        }
        let _ = to.update(cx, |_, w, cx| {
            use gpui_kit::component::WindowExt as _;
            if w.has_active_dialog(cx) {
                return;
            }
            let moved = from.update(cx, |_, old, cx| {
                source.update(cx, |s, cx| {
                    if s.is_current_session(&key) {
                        s.select(s.next_topic(), old, cx);
                    }
                    s.give_session(key.clone(), &target, cx);
                    cx.notify();
                });
            });
            if moved.is_ok() {
                target.update(cx, |s, cx| s.focus_session(&key.0, key.1, w, cx));
                w.activate_window();
            }
        });
    }

    pub(super) fn receive(&self, target: Entity<Desk>, cx: &mut App) {
        let drag = self.clone();
        cx.defer(move |cx| drag.move_to(target, cx));
    }

    pub(super) fn split(&self, cx: &mut App) {
        let Some(source) = self.source.upgrade() else {
            return;
        };
        let desk = source.read(cx);
        if !desk.movable(&self.key)
            || cx
                .global::<Tasks>()
                .active(&self.key.0, &self.key.1)
                .is_some_and(|(h, _)| h != desk.window)
        {
            source.update(cx, |s, cx| {
                s.notice = Some("暂时无法拆分，请在任务所属窗口处理完交互后再试。".into());
                cx.notify();
            });
            return;
        }
        let db = desk.db.clone();
        let drag = self.clone();
        let open = open_desk(db, None, None, None, cx);
        cx.spawn(async move |cx| {
            let (_, target) = open.await?;
            cx.update(|cx| drag.move_to(target, cx));
            Ok::<_, anyhow::Error>(())
        })
        .detach_and_log_err(cx);
    }
}

// Windows keeps mouse capture on the source during a drag. Route the release
// by screen position when the target does not receive a GPUI drop event.
pub(super) fn release_outside(e: &MouseUpEvent, w: &mut Window, cx: &mut App) {
    let Some(preview) = cx.try_global::<Dragging>().and_then(|d| d.0.upgrade()) else {
        return;
    };
    let drag = preview.read(cx).0.clone();
    let source = w.window_handle();
    if !cx.has_active_drag()
        || !drag
            .source
            .upgrade()
            .is_some_and(|s| s.read(cx).window == source)
    {
        return;
    }
    let position = w.bounds().origin + e.position;
    if w.bounds().contains(&position) {
        return;
    }
    cx.defer(move |cx| {
        let windows: Vec<_> = windows::<Desk>(cx).filter(|(h, _)| *h != source).collect();
        let mut candidates = windows.into_iter().filter(|(handle, _)| {
            handle
                .update(cx, |_, w, _| {
                    w.is_visible() && w.bounds().contains(&position)
                })
                .unwrap_or(false)
        });
        let Some((_, target)) = candidates.next() else {
            return;
        };
        if candidates.next().is_some() {
            let _ = drag.source.update(cx, |s, cx| {
                s.notice = Some("多个目标窗口重叠，请拖到目标窗口单独露出的区域。".into());
                cx.notify();
            });
            return;
        }
        drag.move_to(target, cx);
    });
}

#[cfg(all(test, feature = "ui-tests"))]
mod tests {
    use crate::{
        Desk, Library, Preferences,
        view::{Tasks, windows},
    };
    use gpui_kit::{AppContext, base::Root, px, size, test::TestWindowExt};

    #[gpui_kit::test]
    fn drag_session_to_new_window_preserves_draft_and_layout(cx: &mut gpui_kit::TestAppContext) {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let db = root.join("sessions.sqlite");
        cx.update(|cx| {
            gpui_kit::init(cx);
            let mut lib = Library::load(&db);
            lib.edit(&root, "source", |label| label.created = true);
            cx.set_global(lib);
            let mut prefs = Preferences::load(&db);
            prefs.remember = true;
            prefs.restore_windows = true;
            cx.set_global(prefs);
            cx.set_global(Tasks::default());
        });
        let mut desk = None;
        let handle = cx.open_window(size(px(1360.), px(910.)), |w, cx| {
            let view = cx.new(|cx| Desk::new(db.clone(), Some(root.clone()), w, cx));
            desk = Some(view.clone());
            Root::new(view, w, cx)
        });
        let desk = desk.unwrap();
        cx.run_until_parked();
        cx.update_window(handle.into(), |_, w, cx| {
            desk.update(cx, |s, cx| s.select("source".into(), w, cx));
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(handle.into(), |_, w, cx| {
            desk.update(cx, |s, cx| {
                s.input.update(cx, |i, cx| i.set_value("my draft", w, cx))
            });
            w.render_frame(cx);
            let from = w.find(("session", 0usize)).bounds().center();
            let to = w.find("parallel").bounds().center();
            w.drag(from, to, cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update(|cx| {
            let views: Vec<_> = windows::<Desk>(cx).collect();
            assert_eq!(views.len(), 2);
            let (_, other) = views.iter().find(|(h, _)| *h != handle.into()).unwrap();
            assert_eq!(other.read(cx).selected, "source");
            assert_eq!(other.read(cx).input.read(cx).value().as_ref(), "my draft");
            assert_ne!(desk.read(cx).selected, "source");
            assert!(desk.read(cx).input.read(cx).value().is_empty());
            // An existing local draft in the receiving window must not be overwritten.
            desk.update(cx, |d, _| d.drafts.put(&root, "source", "keep me".into()));
            let drag = super::SessionDrag {
                source: other.downgrade(),
                key: (root.clone(), "source".into()),
            };
            drag.move_to(desk.clone(), cx);
            assert_eq!(desk.read(cx).drafts.get(&root, "source"), "keep me");
            assert_eq!(other.read(cx).input.read(cx).value().as_ref(), "my draft");
            desk.update(cx, |d, _| {
                d.drafts.take(&root, "source");
            });
            super::super::placement::save_layout(&db, cx);
            let saved = Preferences::load(&db);
            assert_eq!(saved.layout.len(), 2);
            assert!(
                saved
                    .layout
                    .iter()
                    .any(|p| p.topic.as_deref() == Some("source"))
            );
            assert!(
                !std::fs::read_to_string(db.with_file_name("desktop.json"))
                    .unwrap()
                    .contains("my draft")
            );
            cx.set_global(saved);
            assert_eq!(super::super::placement::restore(cx).len(), 2);
        });
        let (moved, _) = cx.update(|cx| {
            windows::<Desk>(cx)
                .find(|(h, _)| *h != handle.into())
                .unwrap()
        });
        let target = cx
            .update_window(handle.into(), |_, w, _| w.bounds())
            .unwrap();
        cx.update_window(moved, |_, w, cx| {
            w.render_frame(cx);
            let from = w.find(("session", 0usize)).bounds().center();
            let position = target.origin + gpui_kit::point(px(70.), px(310.));
            assert!(
                !w.bounds().contains(&position),
                "target={target:?} source={:?}",
                w.bounds()
            );
            w.drag(from, position - w.bounds().origin, cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update(|cx| {
            assert_eq!(desk.read(cx).selected, "source");
            assert_eq!(desk.read(cx).input.read(cx).value().as_ref(), "my draft");
        });
        cx.update_window(moved, |_, w, _| w.remove_window())
            .unwrap();
        cx.update_window(handle.into(), |_, w, _| w.remove_window())
            .unwrap();
        drop(desk);
        cx.run_until_parked();
        let (_tx, rx) = tokio::sync::mpsc::channel(1);
        cx.update(|cx| crate::instance::serve(db.clone(), None, None, None, rx, cx));
        cx.run_until_parked();
        cx.update(|cx| {
            let restored: Vec<_> = windows::<Desk>(cx).collect();
            assert_eq!(restored.len(), 2);
            assert!(
                restored
                    .iter()
                    .any(|(_, v)| v.read(cx).selected == "source")
            );
            assert!(
                restored
                    .iter()
                    .all(|(_, v)| !v.read(cx).agents.access.writes() && v.read(cx).job.is_none())
            );
        });
    }
}
