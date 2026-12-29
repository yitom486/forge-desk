//! Independent GPUI [`Entity`] subviews for [`Desk`].
//!
//! Splits the monolithic window view into five focused reactive boundaries:
//! - [`SidebarView`]: fixed-width cached left navigation rail (`242 px`).
//! - [`HeaderView`]: fixed-height cached top toolbar (`52 px`).
//! - [`TimelineView`]: flex-sized cached conversation list / welcome canvas. Because
//!   `list(self.transcript_list, ...)` lives inside [`TimelineView`], GPUI's internal
//!   wheel-scroll invalidation dirties only the timeline instead of the entire window.
//! - [`SidePanelView`]: definite-width cached right dock (`Tools` / `Files` / `Terminal` / `Changes`).
//! - [`ComposerView`]: uncached content-measured composer boundary (`Textarea::auto_grow` + banners).
//!
//! Structural [`Desk`] mutations that call `cx.notify()` automatically fan out to all five
//! subviews via `Desk::observe_self`, guaranteeing zero stale UI. High-frequency hot paths
//! (streaming deltas, adaptive drip, spring disclosures, scroll follow sync, composer typing,
//! sidebar search) bypass `Desk::notify()` and invalidate only the affected subviews based on
//! compact O(1) state digests.

use super::*;
use gpui_kit::Empty;

pub(crate) struct SidebarView {
    desk: WeakEntity<Desk>,
    #[cfg(test)]
    pub(crate) renders: usize,
}

impl SidebarView {
    fn new(desk: WeakEntity<Desk>) -> Self {
        Self {
            desk,
            #[cfg(test)]
            renders: 0,
        }
    }
}

impl Render for SidebarView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(test)]
        {
            self.renders += 1;
        }
        let Some(desk) = self.desk.upgrade() else {
            return Empty.into_any_element();
        };
        desk.update(cx, |s, cx| s.sidebar(cx).into_any_element())
    }
}

pub(crate) struct HeaderView {
    desk: WeakEntity<Desk>,
    #[cfg(test)]
    pub(crate) renders: usize,
}

impl HeaderView {
    fn new(desk: WeakEntity<Desk>) -> Self {
        Self {
            desk,
            #[cfg(test)]
            renders: 0,
        }
    }
}

impl Render for HeaderView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(test)]
        {
            self.renders += 1;
        }
        let Some(desk) = self.desk.upgrade() else {
            return Empty.into_any_element();
        };
        desk.update(cx, |s, cx| s.header_bar(window, cx).into_any_element())
    }
}

pub(crate) struct TimelineView {
    desk: WeakEntity<Desk>,
    #[cfg(test)]
    pub(crate) renders: usize,
}

impl TimelineView {
    fn new(desk: WeakEntity<Desk>) -> Self {
        Self {
            desk,
            #[cfg(test)]
            renders: 0,
        }
    }
}

impl Render for TimelineView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(test)]
        {
            self.renders += 1;
        }
        let Some(desk) = self.desk.upgrade() else {
            return Empty.into_any_element();
        };
        desk.update(cx, |s, cx| {
            // Stream deltas invalidate only this cached entity. Arm animation even
            // when the surrounding Desk has no reason to render again.
            s.sync_tail(window, cx);
            s.sync_drip(window, cx);
            s.sync_disclosures(window, cx);
            if s.data.turns.is_empty() && s.question.is_empty() {
                s.welcome(cx).into_any_element()
            } else {
                s.transcript(cx).into_any_element()
            }
        })
    }
}

pub(crate) struct SidePanelView {
    desk: WeakEntity<Desk>,
    #[cfg(test)]
    pub(crate) renders: usize,
}

impl SidePanelView {
    fn new(desk: WeakEntity<Desk>) -> Self {
        Self {
            desk,
            #[cfg(test)]
            renders: 0,
        }
    }
}

impl Render for SidePanelView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(test)]
        {
            self.renders += 1;
        }
        let Some(desk) = self.desk.upgrade() else {
            return Empty.into_any_element();
        };
        desk.update(cx, |s, cx| {
            let Some(pane) = s.active_pane() else {
                return Empty.into_any_element();
            };
            s.side_panel(pane, window, cx).into_any_element()
        })
    }
}

pub(crate) struct ComposerView {
    desk: WeakEntity<Desk>,
    #[cfg(test)]
    pub(crate) renders: usize,
}

impl ComposerView {
    fn new(desk: WeakEntity<Desk>) -> Self {
        Self {
            desk,
            #[cfg(test)]
            renders: 0,
        }
    }
}

impl Render for ComposerView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(test)]
        {
            self.renders += 1;
        }
        let Some(desk) = self.desk.upgrade() else {
            return Empty.into_any_element();
        };
        desk.update(cx, |s, cx| s.composer(window, cx).into_any_element())
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct HeaderDigest {
    transcript_visible: bool,
    has_content: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ComposerDigest {
    active_surface: ActiveSurface,
    has_approval: bool,
    has_model: bool,
    turn_status_visible: bool,
    turn_status_label: String,
    has_stop_note: bool,
    finalizing: bool,
    cancelling: bool,
    busy: bool,
    queued_count: usize,
    interrupt_send: bool,
}

impl Default for ComposerDigest {
    fn default() -> Self {
        Self {
            active_surface: ActiveSurface::Transcript,
            has_approval: false,
            has_model: false,
            turn_status_visible: false,
            turn_status_label: String::new(),
            has_stop_note: false,
            finalizing: false,
            cancelling: false,
            busy: false,
            queued_count: 0,
            interrupt_send: false,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct SidebarDraftDigest {
    has_draft: bool,
    unsaved_title: Option<String>,
}

pub(crate) struct Panes {
    pub(crate) sidebar: Entity<SidebarView>,
    pub(crate) header: Entity<HeaderView>,
    pub(crate) timeline: Entity<TimelineView>,
    pub(crate) side_panel: Entity<SidePanelView>,
    pub(crate) composer: Entity<ComposerView>,
    last_header: HeaderDigest,
    last_composer: ComposerDigest,
    last_sidebar_draft: SidebarDraftDigest,
    report_revision: u64,
    last_tools_revision: u64,
    last_input_non_empty: bool,
}

impl Panes {
    pub(crate) fn new(cx: &mut Context<Desk>) -> Self {
        let desk = cx.weak_entity();
        Self {
            sidebar: cx.new(|_| SidebarView::new(desk.clone())),
            header: cx.new(|_| HeaderView::new(desk.clone())),
            timeline: cx.new(|_| TimelineView::new(desk.clone())),
            side_panel: cx.new(|_| SidePanelView::new(desk.clone())),
            composer: cx.new(|_| ComposerView::new(desk)),
            last_header: HeaderDigest::default(),
            last_composer: ComposerDigest::default(),
            last_sidebar_draft: SidebarDraftDigest::default(),
            report_revision: 0,
            last_tools_revision: 0,
            last_input_non_empty: false,
        }
    }

    pub(crate) fn note_report_changed(&mut self) {
        self.report_revision = self.report_revision.wrapping_add(1);
    }
}

fn notify_view<V: 'static>(view: &Entity<V>, cx: &mut App) {
    cx.notify(view.entity_id());
}

impl Desk {
    fn header_digest(&self) -> HeaderDigest {
        HeaderDigest {
            transcript_visible: self.transcript_visible(),
            has_content: !self.data.turns.is_empty() || !self.question.is_empty(),
        }
    }

    fn composer_digest(&self) -> ComposerDigest {
        let turn_status_visible = self.show_turn_status();
        ComposerDigest {
            active_surface: self.active_surface(),
            has_approval: self.agents.approval.is_some(),
            has_model: !self.report.model.is_empty(),
            turn_status_visible,
            turn_status_label: if turn_status_visible {
                self.progress_label()
            } else {
                String::new()
            },
            has_stop_note: self.agents.stop_note.is_some(),
            finalizing: self.finalizing(),
            cancelling: self.cancelling,
            busy: self.job.is_some(),
            queued_count: self.total_queued(),
            interrupt_send: self.queue.interrupt.is_send(),
        }
    }

    fn sidebar_draft_digest(&self, cx: &App) -> SidebarDraftDigest {
        if self.workspace.is_none() || self.job.is_some() || self.loading {
            return SidebarDraftDigest::default();
        }
        let current = self.input.read(cx).value();
        if current.is_empty() {
            return SidebarDraftDigest::default();
        }
        let saved = self
            .data
            .sessions
            .iter()
            .any(|(id, _)| id == &self.selected)
            || self.session_note(cx).is_some_and(|n| !n.title.is_empty());
        let unsaved_title =
            (!saved).then(|| current.trim().lines().next().unwrap_or("新对话").to_owned());
        SidebarDraftDigest {
            has_draft: true,
            unsaved_title,
        }
    }

    /// Fans out a broad [`Desk`] notification to all cached subviews and refreshes digests
    /// so subsequent hot-path frames see an accurate baseline.
    pub(crate) fn notify_all_panes(&mut self, cx: &mut Context<Self>) {
        self.views.last_header = self.header_digest();
        self.views.last_composer = self.composer_digest();
        self.views.last_sidebar_draft = self.sidebar_draft_digest(cx);
        self.views.last_tools_revision = self.views.report_revision;
        self.views.last_input_non_empty = !self.input.read(cx).value().is_empty();
        notify_view(&self.views.sidebar, cx);
        notify_view(&self.views.header, cx);
        notify_view(&self.views.timeline, cx);
        notify_view(&self.views.side_panel, cx);
        notify_view(&self.views.composer, cx);
    }

    pub(crate) fn notify_sidebar(&self, cx: &mut Context<Self>) {
        notify_view(&self.views.sidebar, cx);
    }

    pub(crate) fn notify_header(&mut self, cx: &mut Context<Self>) {
        self.views.last_header = self.header_digest();
        notify_view(&self.views.header, cx);
    }

    pub(crate) fn notify_composer(&mut self, cx: &mut Context<Self>) {
        self.views.last_composer = self.composer_digest();
        notify_view(&self.views.composer, cx);
    }

    /// Hot-path notification for timeline mutations (drip, disclosures, scroll follow, folds).
    /// Only invalidates [`HeaderView`] or [`ComposerView`] when their compact digests actually flip,
    /// leaving [`SidebarView`] and [`SidePanelView`] cached.
    pub(crate) fn notify_timeline(&mut self, cx: &mut Context<Self>) {
        notify_view(&self.views.timeline, cx);
        let next_header = self.header_digest();
        if next_header != self.views.last_header {
            self.views.last_header = next_header;
            notify_view(&self.views.header, cx);
        }
        let next_composer = self.composer_digest();
        if next_composer != self.views.last_composer {
            let surface_changed =
                next_composer.active_surface != self.views.last_composer.active_surface;
            self.views.last_composer = next_composer;
            if surface_changed {
                cx.notify();
            } else {
                notify_view(&self.views.composer, cx);
            }
        }
    }

    /// Hot-path notification for a streaming progress slice (`apply_progress_slice`).
    /// Keeps [`SidebarView`] and non-Tools [`SidePanelView`] cached on every delta.
    pub(crate) fn notify_stream_progress(
        &mut self,
        controls_changed: bool,
        cx: &mut Context<Self>,
    ) {
        self.notify_timeline(cx);
        if controls_changed {
            notify_view(&self.views.composer, cx);
        }
        if self.active_pane() == Some(dock::Pane::Tools)
            && self.views.report_revision != self.views.last_tools_revision
        {
            self.views.last_tools_revision = self.views.report_revision;
            notify_view(&self.views.side_panel, cx);
        }
    }

    /// Targeted invalidation when the composer textarea changes.
    /// Avoids re-rendering the transcript, header, or side panel on every keystroke.
    pub(crate) fn on_input_changed(&mut self, cx: &mut Context<Self>) {
        self.suggestions_changed(cx);
        let next_sidebar = self.sidebar_draft_digest(cx);
        if next_sidebar != self.views.last_sidebar_draft {
            self.views.last_sidebar_draft = next_sidebar;
            notify_view(&self.views.sidebar, cx);
        }
        let non_empty = !self.input.read(cx).value().is_empty();
        if non_empty != self.views.last_input_non_empty {
            self.views.last_input_non_empty = non_empty;
            if self.data.turns.is_empty() && self.question.is_empty() {
                notify_view(&self.views.timeline, cx);
            }
        }
    }
}

#[cfg(all(test, feature = "ui-tests"))]
mod tests {
    use super::{AnswerParts, App, Desk, Entity, Library, Preferences, Tasks, dock, px, syntax};
    use gpui_kit::{AppContext, TestAppContext, base::Root, size};

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    struct Counts {
        sidebar: usize,
        header: usize,
        timeline: usize,
        side_panel: usize,
    }

    fn counts(desk: &Entity<Desk>, cx: &App) -> Counts {
        let views = &desk.read(cx).views;
        Counts {
            sidebar: views.sidebar.read(cx).renders,
            header: views.header.read(cx).renders,
            timeline: views.timeline.read(cx).renders,
            side_panel: views.side_panel.read(cx).renders,
        }
    }

    fn draw_frame(handle: gpui_kit::WindowHandle<Root>, cx: &mut TestAppContext) {
        cx.update_window(handle.into(), |_, w, cx| {
            w.draw(cx).clear(cx);
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn split_desk_entities_isolate_hot_path_renders_and_release_cleanly(cx: &mut TestAppContext) {
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("sessions.sqlite");
        cx.update(|cx| {
            gpui_kit::init(cx);
            syntax::install_palette(cx);
            cx.set_global(Library::load(&db));
            cx.set_global(Preferences::load(&db));
            cx.set_global(Tasks::default());
        });
        let mut desk = None;
        let handle = cx.open_window(size(px(1360.), px(780.)), |w, cx| {
            let view = cx.new(|cx| Desk::new(db.clone(), Some(tmp.path().to_owned()), w, cx));
            desk = Some(view.clone());
            Root::new(view, w, cx)
        });
        let desk = desk.unwrap();
        let weak_desk = desk.downgrade();
        cx.run_until_parked();

        // Populate one saved turn, mark session as saved, and open the Files dock pane.
        let long_q = "第一行提问\n".repeat(12);
        cx.update_window(handle.into(), |_, w, cx| {
            desk.update(cx, |s, cx| {
                s.data.sessions = vec![(s.selected.clone(), "已保存会话".into())];
                s.data.turns = std::sync::Arc::new(vec![turnforge::Turn {
                    request: "req-1".into(),
                    input: long_q.clone(),
                    output: "已有回复正文".into(),
                    audio: vec![],
                    images: vec![],
                }]);
                s.restore_rows(0, vec![AnswerParts::from_source("已有回复正文")], true);
                s.question = "流式问题".into();
                s.report_id = "req-live".into();
                s.start_reply(false);
                s.toggle_pane(dock::Pane::Files, w, cx);
                cx.notify();
            });
        })
        .unwrap();
        cx.run_until_parked();
        draw_frame(handle, cx);
        // Settle any post-first-frame layout effects.
        draw_frame(handle, cx);
        let c0 = cx.update(|cx| counts(&desk, cx));
        assert!(c0.sidebar > 0 && c0.header > 0 && c0.timeline > 0 && c0.side_panel > 0);

        // 1. Streaming text delta: only TimelineView re-renders; Sidebar/Header/Files stay cached.
        cx.update_window(handle.into(), |_, _, cx| {
            desk.update(cx, |s, cx| {
                s.append_reply("增量正文片段。", cx);
                s.notify_stream_progress(false, cx);
            });
        })
        .unwrap();
        draw_frame(handle, cx);
        let c1 = cx.update(|cx| counts(&desk, cx));
        assert_eq!(c1.timeline, c0.timeline + 1);
        assert_eq!(c1.sidebar, c0.sidebar);
        assert_eq!(c1.header, c0.header);
        assert_eq!(c1.side_panel, c0.side_panel);

        // 2. Disclosure toggle in transcript: only TimelineView re-renders.
        cx.update_window(handle.into(), |_, _, cx| {
            desk.update(cx, |s, cx| {
                s.toggle_question_disclosure(0, "req-1".into(), cx);
            });
        })
        .unwrap();
        draw_frame(handle, cx);
        let c2 = cx.update(|cx| counts(&desk, cx));
        assert_eq!(c2.timeline, c1.timeline + 1);
        assert_eq!(c2.sidebar, c1.sidebar);
        assert_eq!(c2.header, c1.header);
        assert_eq!(c2.side_panel, c1.side_panel);

        // 3. Typing in Composer on a saved session: first char updates draft badge once,
        //    subsequent keystrokes keep Timeline, Sidebar, Header, and Files 100% cached.
        cx.update_window(handle.into(), |_, w, cx| {
            desk.update(cx, |s, cx| {
                s.input.update(cx, |i, cx| i.set_value("a", w, cx));
            });
        })
        .unwrap();
        draw_frame(handle, cx);
        let c3_first = cx.update(|cx| counts(&desk, cx));
        assert_eq!(c3_first.timeline, c2.timeline);
        assert_eq!(c3_first.header, c2.header);
        assert_eq!(c3_first.side_panel, c2.side_panel);
        assert_eq!(c3_first.sidebar, c2.sidebar + 1);

        cx.update_window(handle.into(), |_, w, cx| {
            desk.update(cx, |s, cx| {
                s.input.update(cx, |i, cx| i.set_value("abcde", w, cx));
            });
        })
        .unwrap();
        draw_frame(handle, cx);
        let c3_next = cx.update(|cx| counts(&desk, cx));
        assert_eq!(c3_next, c3_first);

        // 4. Filtering in Sidebar: opening history_mode transfers focus once;
        //    subsequent filter edits re-render only SidebarView.
        cx.update_window(handle.into(), |_, w, cx| {
            desk.update(cx, |s, cx| s.history_mode(false, w, cx));
        })
        .unwrap();
        draw_frame(handle, cx);
        let c4_open = cx.update(|cx| counts(&desk, cx));
        cx.update_window(handle.into(), |_, w, cx| {
            desk.update(cx, |s, cx| {
                s.session_filter
                    .update(cx, |i, cx| i.set_value("已保存", w, cx));
            });
        })
        .unwrap();
        draw_frame(handle, cx);
        let c4 = cx.update(|cx| counts(&desk, cx));
        assert!(c4.sidebar > c4_open.sidebar);
        assert_eq!(c4.timeline, c4_open.timeline);
        assert_eq!(c4.header, c4_open.header);
        assert_eq!(c4.side_panel, c4_open.side_panel);

        // Tool counts are read on menu open. Only the timeline changes here.
        cx.update_window(handle.into(), |_, _, cx| {
            desk.update(cx, |s, cx| {
                s.report.merge(
                    "t1".into(),
                    "读取文件".into(),
                    crate::report::State::Running,
                    None,
                );
                s.views.note_report_changed();
                s.notify_stream_progress(false, cx);
            });
        })
        .unwrap();
        draw_frame(handle, cx);
        let c5 = cx.update(|cx| counts(&desk, cx));
        assert_eq!(c5.timeline, c4.timeline + 1);
        assert_eq!(c5.header, c4.header);
        assert_eq!(c5.sidebar, c4.sidebar);
        assert_eq!(c5.side_panel, c4.side_panel);

        // 6. Switch dock to Tools; a new report update now invalidates SidePanel too,
        //    still leaving Sidebar cached.
        cx.update_window(handle.into(), |_, w, cx| {
            desk.update(cx, |s, cx| s.toggle_pane(dock::Pane::Tools, w, cx));
        })
        .unwrap();
        draw_frame(handle, cx);
        let c6_base = cx.update(|cx| counts(&desk, cx));
        cx.update_window(handle.into(), |_, _, cx| {
            desk.update(cx, |s, cx| {
                s.report.merge(
                    "t1".into(),
                    "读取文件".into(),
                    crate::report::State::Done,
                    None,
                );
                s.views.note_report_changed();
                s.notify_stream_progress(false, cx);
            });
        })
        .unwrap();
        draw_frame(handle, cx);
        let c6 = cx.update(|cx| counts(&desk, cx));
        assert_eq!(c6.timeline, c6_base.timeline + 1);
        assert_eq!(c6.header, c6_base.header);
        assert_eq!(c6.side_panel, c6_base.side_panel + 1);
        assert_eq!(c6.sidebar, c6_base.sidebar);

        // 7. Closing the window drops Desk cleanly (no Entity reference cycles).
        drop(desk);
        cx.update_window(handle.into(), |_, w, _| w.remove_window())
            .unwrap();
        cx.run_until_parked();
        assert!(weak_desk.upgrade().is_none());
    }

    #[gpui_kit::test]
    fn streaming_inplace_append_waits_for_parse_and_hands_off_frozen_segment(
        cx: &mut TestAppContext,
    ) {
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("sessions.sqlite");
        cx.update(|cx| {
            gpui_kit::init(cx);
            syntax::install_palette(cx);
            cx.set_global(Library::load(&db));
            cx.set_global(Preferences::load(&db));
            cx.set_global(Tasks::default());
        });
        let mut desk = None;
        let handle = cx.open_window(size(px(1080.), px(720.)), |w, cx| {
            let view = cx.new(|cx| Desk::new(db.clone(), Some(tmp.path().to_owned()), w, cx));
            desk = Some(view.clone());
            Root::new(view, w, cx)
        });
        let desk = desk.unwrap();
        let weak_desk = desk.downgrade();
        cx.run_until_parked();

        // Mount an active reply and settle its initial text parse.
        cx.update_window(handle.into(), |_, _, cx| {
            desk.update(cx, |s, cx| {
                s.question = "流式优化验证".into();
                s.report_id = "req-stream-opt".into();
                s.start_reply(false);
                assert!(s.append_reply("第一段正文", cx));
                s.notify_timeline(cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
        draw_frame(handle, cx);
        draw_frame(handle, cx);
        let before = cx.update(|cx| counts(&desk, cx));
        let original_reply = cx.update(|cx| desk.read(cx).reply.clone());

        // 1. Steady-state in-place append does not ask for an immediate premature timeline
        //    re-render; once TextViewState commits the parse, watch_reply triggers one render.
        cx.update_window(handle.into(), |_, _, cx| {
            desk.update(cx, |s, cx| {
                assert!(!s.append_reply("继续追加内容", cx));
            });
        })
        .unwrap();
        cx.run_until_parked();
        draw_frame(handle, cx);
        let after_append = cx.update(|cx| counts(&desk, cx));
        assert_eq!(after_append.timeline, before.timeline + 1);
        assert_eq!(after_append.sidebar, before.sidebar);
        assert_eq!(after_append.header, before.header);
        assert_eq!(after_append.side_panel, before.side_panel);

        // 2. A fade-only notification on `reply` (no parsed source length change) does not
        //    re-trigger `watch_reply`'s remeasure path or disturb sibling panes.
        let rendered_len = cx.update(|cx| desk.read(cx).reading.reply_rendered_len);
        cx.update_window(handle.into(), |_, _, cx| {
            App::notify(cx, original_reply.entity_id());
        })
        .unwrap();
        draw_frame(handle, cx);
        let after_fade = cx.update(|cx| counts(&desk, cx));
        assert_eq!(
            cx.update(|cx| desk.read(cx).reading.reply_rendered_len),
            rendered_len
        );
        assert_eq!(after_fade.sidebar, after_append.sidebar);
        assert_eq!(after_fade.header, after_append.header);
        assert_eq!(after_fade.side_panel, after_append.side_panel);

        // 3. Crossing a page boundary hands the parsed live entity directly into
        //    `reading.segments` instead of dropping it and reparsing the frozen row.
        let filler = "。".repeat(360);
        cx.update_window(handle.into(), |_, _, cx| {
            desk.update(cx, |s, cx| {
                assert!(!s.append_reply(&filler, cx));
            });
        })
        .unwrap();
        cx.run_until_parked();
        let expected_frozen = format!("第一段正文继续追加内容{filler}\n\n");
        cx.update_window(handle.into(), |_, _, cx| {
            desk.update(cx, |s, cx| {
                assert!(s.append_reply("\n\n第二段正文\n续", cx));
                assert_ne!(s.reply, original_reply);
                let cached = s
                    .reading
                    .segments
                    .get("req-stream-opt", 0, &expected_frozen, cx)
                    .expect("frozen segment should be adopted into cache");
                assert_eq!(cached, original_reply);
            });
        })
        .unwrap();
        cx.run_until_parked();
        draw_frame(handle, cx);

        // 4. Closing the window releases Desk cleanly despite the reply observer subscription.
        drop(desk);
        cx.update_window(handle.into(), |_, w, _| w.remove_window())
            .unwrap();
        cx.run_until_parked();
        assert!(weak_desk.upgrade().is_none());
    }
}
