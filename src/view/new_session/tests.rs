use crate::{Desk, Library, Preferences, view::Tasks};
use gpui_kit::{
    AppContext, TestAppContext, base::Root, component::WindowExt, px, size, test::TestWindowExt,
};

#[gpui_kit::test]
fn plus_targets_the_clicked_project_and_cancel_keeps_the_original(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("sessions.sqlite");
    let a = tmp.path().join("first");
    let b = tmp.path().join("second");
    for p in [&a, &b] {
        std::fs::create_dir(p).unwrap();
    }
    let a = a.canonicalize().unwrap();
    let b = b.canonicalize().unwrap();
    cx.update(|cx| {
        gpui_kit::init(cx);
        cx.set_global(Library::load(&db));
        let mut prefs = Preferences::load(&db);
        prefs.opened(&b, &db);
        cx.set_global(prefs);
        cx.set_global(Tasks::default());
    });
    let mut desk = None;
    let handle = cx.open_window(size(px(870.), px(630.)), |w, cx| {
        let view = cx.new(|cx| Desk::new(db.clone(), Some(a.clone()), w, cx));
        view.update(cx, |s, cx| {
            s.agents.all = crate::profiles::parse("{}").unwrap();
            for p in &mut s.agents.all {
                p.program =
                    (p.native() || p.id == "opencode").then(|| tmp.path().join("fixture.exe"));
            }
            s.agents.all.sort_by_key(|p| !p.selectable());
            s.input.update(cx, |i, cx| i.set_value("draft", w, cx));
        });
        desk = Some(view.clone());
        Root::new(view, w, cx)
    });
    let desk = desk.unwrap();
    cx.run_until_parked();
    let original = cx.update(|cx| desk.read(cx).selected.clone());
    cx.update_window(handle.into(), |_, w, cx| {
        w.render_frame(cx);
        w.click(("session-plus", 1usize), cx);
        assert!(w.has_active_dialog(cx));
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle.into(), |_, w, cx| {
        w.render_frame(cx);
        w.click("agent-write", cx);
        w.within("draft-agent").click("input", cx);
        w.press("down", cx);
        w.press("enter", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle.into(), |_, w, cx| {
        w.render_frame(cx);
        assert!(
            w.try_find("auto").is_some_and(|node| node.visible()),
            "selecting OpenCode should expose ACP approval settings"
        );
        assert!(w.try_find("agent-write").is_none());
        w.click("cancel-create", cx);
        let s = desk.read(cx);
        assert_eq!(s.selected, original);
        assert_eq!(s.workspace.as_ref().unwrap().root, a);
        assert_eq!(s.input.read(cx).value().as_ref(), "draft");
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle.into(), |_, w, cx| {
        w.render_frame(cx);
        w.click(("session-plus", 1usize), cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle.into(), |_, w, cx| {
        w.render_frame(cx);
        w.click("agent-write", cx);
        w.within("draft-agent").click("input", cx);
        w.press("down", cx);
        w.press("up", cx);
        w.press("enter", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle.into(), |_, w, cx| {
        w.render_frame(cx);
        assert!(w.has_active_dialog(cx));
        w.click("ask-permission", cx);
        w.click("confirm-create", cx);
        let s = desk.read(cx);
        assert_ne!(s.selected, original);
        assert_eq!(s.workspace.as_ref().unwrap().root, b);
        assert!(s.native() && s.agent_write && s.agents.ask && !s.write && s.job.is_none());
        assert!(Library::load(&db).labels(&b).unwrap()[&s.selected].created);
        assert!(s.data.turns.is_empty());
        assert_eq!(s.drafts.get(&a, &original), "draft");
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle.into(), |_, w, cx| {
        w.render_frame(cx);
        assert!(w.find(("session", 0usize)).visible());
        w.click("new", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle.into(), |_, w, cx| {
        w.render_frame(cx);
        w.click("confirm-create", cx);
        let s = desk.read(cx);
        assert_eq!(s.workspace.as_ref().unwrap().root, b);
        assert!(!s.agent_write && !s.write && !s.agents.ask);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle.into(), |_, w, cx| {
        desk.update(cx, |s, cx| {
            // Sending without any installed runtime should open the setup panel.
            s.agents.all.clear();
            s.input.update(cx, |i, cx| {
                i.set_value("第一行", w, cx);
                i.focus(w, cx);
            });
            cx.notify();
        });
        w.render_frame(cx);
        assert!(w.find(("session", 1usize)).visible());
        w.press("shift-enter", cx);
        assert!(desk.read(cx).input.read(cx).value().contains('\n'));
        assert!(desk.read(cx).agents.panel.is_none());
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle.into(), |_, w, cx| {
        w.render_frame(cx);
        assert!(!desk.read(cx).loading && !w.has_active_dialog(cx));
        assert!(desk.read(cx).agents.panel.is_none());
        w.press("enter", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update(|cx| {
        let s = desk.read(cx);
        assert_eq!(s.input.read(cx).value().matches('\n').count(), 1);
        assert!(s.agents.panel.is_some());
    });
}
