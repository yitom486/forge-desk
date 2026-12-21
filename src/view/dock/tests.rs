use super::{App, AppContext, Desk, Entity, Library, Preferences, Tasks, Window, px, size, syntax};
use gpui_kit::{TestAppContext, base::Root, test::TestWindowExt};

#[gpui_kit::test]
fn long_reply_actions_follow_the_last_page_and_open_usage(cx: &mut TestAppContext) {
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
    let handle = cx.open_window(size(px(870.), px(630.)), |w, cx| {
        let view = cx.new(|cx| Desk::new(db.clone(), Some(tmp.path().to_owned()), w, cx));
        desk = Some(view.clone());
        Root::new(view, w, cx)
    });
    let desk = desk.unwrap();
    cx.run_until_parked();
    let answer = "长回复 **Markdown**\n\n".repeat(52);
    cx.update_window(handle.into(), |_, w, cx| {
        desk.update(cx, |s, cx| {
            s.report_id = "last".into();
            s.data.turns = std::sync::Arc::new(vec![turnforge::Turn {
                request: s.report_id.clone(),
                input: "已发出".into(),
                output: answer.clone(),
                audio: vec![],
                images: vec![],
            }]);
            for index in 0..4 {
                s.report.merge(
                    index.to_string(),
                    "运行命令".into(),
                    if index == 0 {
                        crate::report::State::Failed
                    } else {
                        crate::report::State::Done
                    },
                    None,
                );
            }
            s.report.context = Some((75597, 258400));
            s.report.usage = Some((
                turnforge::UsageScope::Session,
                turnforge::UsageSnapshot {
                    total_tokens: Some(779233),
                    input_tokens: Some(772512),
                    ..Default::default()
                },
            ));
            s.restore_rows(
                0,
                vec![crate::view::AnswerParts::from_source(&answer)],
                true,
            );
            assert!(s.transcript_list.item_count() > 1);
            s.input.update(cx, |i, cx| i.set_value("私密草稿", w, cx));
            cx.notify();
        });
        w.render_frame(cx);
        #[cfg(windows)]
        for button in ["minimize", "maximize", "close"] {
            assert!(w.find(button).visible());
        }
        w.click("latest", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle.into(), |_, w, cx| {
        w.render_frame(cx);
        assert!(w.find(("copy", 0usize)).visible());
        assert!(w.find("usage-details").visible());
        w.click(("copy", 0usize), cx);
        assert_eq!(cx.read_from_clipboard().unwrap().text().unwrap(), answer);
        w.click("copy-conversation", cx);
        let chat = cx.read_from_clipboard().unwrap().text().unwrap();
        assert!(chat.contains("已发出") && !chat.contains("私密草稿") && chat.ends_with(&answer));
        let preview = desk.read(cx).transcript_list.item_count();
        for pages in [answer.lines().count().div_ceil(20), preview] {
            w.click(("toggle-source", 0usize), cx);
            w.render_frame(cx);
            assert_eq!(desk.read(cx).transcript_list.item_count(), pages);
            assert!(w.find(("copy", 0usize)).visible());
        }
        w.click("usage-details", cx);
        w.render_frame(cx);
        assert!(w.find("tool-feed").visible());
        assert!(w.find("usage-breakdown").visible());
        assert!(w.find(("copy", 0usize)).visible());
        w.click("close-panel", cx);
        w.render_frame(cx);
        w.click(("fold-answer", 0usize), cx);
        w.render_frame(cx);
        assert_eq!(desk.read(cx).transcript_list.item_count(), 1);
        assert!(w.try_find(("inline-step", 3usize)).is_none());
        w.click("activity", cx);
        w.render_frame(cx);
        assert!(w.find(("inline-step", 3usize)).visible());
        assert!(w.try_find(("inline-step", 0usize)).is_none());
        w.click("issue-calls", cx);
        w.render_frame(cx);
        assert!(w.find(("tool-step", 0usize)).visible());
        assert!(w.try_find(("tool-step", 1usize)).is_none());
        w.click("close-panel", cx);
        w.render_frame(cx);
        w.click("activity", cx);
        w.render_frame(cx);
        assert!(w.try_find(("inline-step", 3usize)).is_none());
        w.click(("fold-answer", 0usize), cx);
        w.render_frame(cx);
        assert!(desk.read(cx).transcript_list.item_count() > 1);
    })
    .unwrap();
}

#[gpui_kit::test]
fn panels_share_the_workspace_without_changing_the_session(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("sessions.sqlite");
    let root = tmp.path().join("alpha");
    let other = tmp.path().join("beta");
    std::fs::create_dir(&root).unwrap();
    std::fs::create_dir(&other).unwrap();
    let file = root.join("example.rs");
    std::fs::write(&file, "fn main() {}\n").unwrap();
    for args in [["init", "-q"], ["add", "example.rs"]] {
        assert!(
            crate::tests::fixture_command("git")
                .current_dir(&root)
                .args(args)
                .status()
                .unwrap()
                .success()
        );
    }
    std::fs::write(&file, "fn run() {}\n").unwrap();
    cx.update(|cx| {
        gpui_kit::init(cx);
        syntax::install_palette(cx);
        cx.set_global(Library::load(&db));
        let mut prefs = Preferences::load(&db);
        prefs.opened(&other.canonicalize().unwrap(), &db);
        cx.set_global(prefs);
        cx.set_global(Tasks::default());
    });
    let mut desk = None;
    let handle = cx.open_window(size(px(1280.), px(800.)), |w, cx| {
        let view = cx.new(|cx| Desk::new(db.clone(), Some(root.clone()), w, cx));
        desk = Some(view.clone());
        Root::new(view, w, cx)
    });
    let desk = desk.unwrap();
    cx.run_until_parked();
    let original = cx.update(|cx| desk.read(cx).selected.clone());
    let step = |cx: &mut TestAppContext, action: fn(&Entity<Desk>, &mut Window, &mut App)| {
        cx.run_until_parked();
        cx.update_window(handle.into(), |_, w, cx| {
            w.render_frame(cx);
            action(&desk, w, cx);
        })
        .unwrap();
    };
    step(cx, |_, w, cx| w.click("tools", cx));
    step(cx, |desk, w, cx| {
        assert!(w.find("tool-feed").visible());
        assert!(w.try_find("refresh-panel").is_none());
        desk.update(cx, |s, cx| {
            s.report.merge(
                "a".into(),
                "运行命令".into(),
                crate::report::State::Running,
                None,
            );
            cx.notify();
        });
    });
    step(cx, |desk, w, cx| {
        assert!(w.find(("tool-step", 0usize)).visible());
        desk.update(cx, |s, cx| {
            s.report.merge(
                "a".into(),
                "运行命令".into(),
                crate::report::State::Done,
                None,
            );
            cx.notify();
        });
    });
    step(cx, |_, w, cx| {
        assert!(w.find(("tool-step", 0usize)).visible());
        assert!(w.try_find(("tool-step", 1usize)).is_none());
        w.click("files", cx);
    });
    step(cx, |_, w, cx| w.click(("path", 0usize), cx));
    step(cx, |desk, w, cx| {
        assert!(w.find("file-preview").visible());
        w.click("mention-path", cx);
        assert!(desk.read(cx).input.read(cx).value().contains("example.rs"));
        w.click("terminal", cx);
    });
    step(cx, |desk, w, cx| {
        assert!(w.find("launch").visible());
        assert!(w.find("file-preview").visible());
        assert!(w.find("side-panel").bounds().bottom() <= w.find("terminal-dock").bounds().top());
        assert!(
            desk.read(cx)
                .dock
                .terminals
                .values()
                .all(|t| !t.read(cx).running())
        );
        let term = desk
            .read(cx)
            .dock
            .terminals
            .values()
            .next()
            .unwrap()
            .clone();
        term.update(cx, |s, cx| s.display_sample(w, cx));
        w.render_frame(cx);
        w.press("ctrl-shift-l", cx);
    });
    step(cx, |desk, w, cx| {
        assert!(
            desk.read(cx)
                .input
                .read(cx)
                .value()
                .contains("build output")
        );
        assert!(desk.read(cx).job.is_none());
        w.click("changes", cx);
    });
    step(cx, |desk, w, cx| {
        assert!(w.find("git-preview").visible());
        w.click(("git-tab", 1usize), cx);
        assert!(desk.read(cx).changes.is_none());
        w.click("files", cx);
    });
    step(cx, |desk, w, cx| {
        assert!(w.find("file-preview").visible());
        assert!(!desk.read(cx).write && !desk.read(cx).agent_write);
        w.click("tree-back", cx);
        w.click("close-panel", cx);
    });
    cx.update(|cx| assert_eq!(desk.read(cx).selected, original));
    step(cx, |_, w, cx| w.click(("open-project", 1usize), cx));
    cx.run_until_parked();
    cx.update(|cx| {
        let s = desk.read(cx);
        assert_eq!(
            s.workspace.as_ref().unwrap().root,
            other.canonicalize().unwrap()
        );
        assert!(s.active_pane().is_none() && s.dock.explorer.is_none() && s.dock.git.is_none());
        assert!(s.dock.terminals.is_empty());
        assert!(s.input.read(cx).value().is_empty());
    });
}

#[gpui_kit::test]
fn workspace_shortcuts_drag_and_paste(cx: &mut TestAppContext) {
    use gpui_kit::{ClipboardItem, Image, ImageFormat, point};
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
    let handle = cx.open_window(size(px(1280.), px(800.)), |w, cx| {
        let view = cx.new(|cx| Desk::new(db.clone(), Some(tmp.path().to_owned()), w, cx));
        desk = Some(view.clone());
        Root::new(view, w, cx)
    });
    let desk = desk.unwrap();
    cx.run_until_parked();
    cx.update_window(handle.into(), |_, w, cx| {
        w.render_frame(cx);
        w.drag(point(px(241.), px(320.)), point(px(310.), px(320.)), cx);
        w.render_frame(cx);
        assert!(cx.global::<Preferences>().widths[0].is_some_and(|x| x > 270));
        w.press("ctrl-b", cx);
        assert!(!desk.read(cx).sessions_visible(w));
        w.render_frame(cx);
        w.press("ctrl-b", cx);
        assert!(desk.read(cx).sessions_visible(w));
        w.press("ctrl-shift-b", cx);
        assert_eq!(desk.read(cx).active_pane(), Some(super::Pane::Files));
        w.render_frame(cx);
        let edge = w.find("side-panel").bounds().left();
        w.drag(
            point(edge + px(1.), px(355.)),
            point(edge - px(64.), px(355.)),
            cx,
        );
        w.render_frame(cx);
        assert!(w.find("side-panel").bounds().left() < edge - px(30.));
        w.press("ctrl-shift-b", cx);
        assert_eq!(desk.read(cx).active_pane(), None);
        w.render_frame(cx);
        w.click("toggle-sidebar", cx);
        assert!(!desk.read(cx).sessions_visible(w));
        w.render_frame(cx);
        w.click("toggle-sidebar", cx);
        w.render_frame(cx);
        w.press("ctrl-`", cx);
        assert!(desk.read(cx).dock.bottom.is_some());
        assert!(desk.read(cx).active_pane().is_none());
        assert!(
            desk.read(cx)
                .dock
                .terminals
                .values()
                .all(|t| !t.read(cx).running())
        );
        w.render_frame(cx);
        let bounds = w.find("terminal-dock").bounds();
        assert_eq!(bounds.bottom(), px(800.));
        assert!(bounds.top() >= w.find("composer-box").bounds().bottom());
        w.drag(
            point(px(700.), bounds.top() + px(1.)),
            point(px(700.), bounds.top() - px(60.)),
            cx,
        );
        w.render_frame(cx);
        assert!(w.find("terminal-dock").bounds().top() < bounds.top() - px(30.));
        w.press("ctrl-`", cx);
        assert!(desk.read(cx).dock.bottom.is_none());
        assert!(desk.read(cx).active_pane().is_none());
        w.render_frame(cx);
        w.press("ctrl-l", cx);
        w.render_frame(cx);
        cx.write_to_clipboard(ClipboardItem::new_string("保留草稿".into()));
        w.press("ctrl-v", cx);
        assert_eq!(desk.read(cx).input.read(cx).value().to_string(), "保留草稿");
        let mut data = std::io::Cursor::new(Vec::new());
        image::RgbaImage::new(5, 6)
            .write_to(&mut data, image::ImageFormat::Png)
            .unwrap();
        cx.write_to_clipboard(ClipboardItem::new_image(&Image::from_bytes(
            ImageFormat::Png,
            data.into_inner(),
        )));
        w.press("ctrl-v", cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert!(Preferences::load(&db).widths[0].is_some_and(|x| x > 270));
    cx.update_window(handle.into(), |_, w, cx| {
        w.render_frame(cx);
        assert!(desk.read(cx).attachment.is_some());
        w.click(("detach", 0usize), cx);
        assert!(desk.read(cx).attachment.is_none());
        assert_eq!(desk.read(cx).input.read(cx).value().to_string(), "保留草稿");
        desk.update(cx, |s, cx| {
            let output = "a\n\n".repeat(90);
            s.data.turns = std::sync::Arc::new(
                (0..5)
                    .map(|ix| turnforge::Turn {
                        request: format!("turn{ix}"),
                        input: format!("question {ix}"),
                        output: output.clone(),
                        images: vec![],
                        audio: vec![],
                    })
                    .collect(),
            );
            s.restore_rows(
                0,
                (0..5)
                    .map(|_| crate::view::AnswerParts::from_source(&output))
                    .collect(),
                true,
            );
            cx.notify();
        });
        w.render_frame(cx);
        w.click(("turn-marker", 0usize), cx);
        w.render_frame(cx);
        assert_eq!(
            desk.read(cx).transcript_list.logical_scroll_top().item_ix,
            0
        );
        assert!(!desk.read(cx).follows_reply());
        assert!(desk.read(cx).job.is_none());
    })
    .unwrap();
}
