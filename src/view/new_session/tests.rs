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
        w.click("agent-write", cx);
        w.click("ask-permission", cx);
        w.click("confirm-create", cx);
        let s = desk.read(cx);
        assert_ne!(s.selected, original);
        assert_eq!(s.workspace.as_ref().unwrap().root, b);
        assert!(
            s.native()
                && s.agents.access.writes()
                && s.agents.access.asks()
                && !s.write
                && s.job.is_none()
        );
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
        w.click("agent-write", cx);
        w.click("ask-permission", cx);
        w.click("confirm-create", cx);
        let s = desk.read(cx);
        assert_eq!(s.workspace.as_ref().unwrap().root, b);
        assert!(!s.agents.access.writes() && !s.write && !s.agents.access.asks());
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
        // Leaving the previous empty unsent session pruned it, so only the new session remains.
        assert!(w.find(("session", 0usize)).visible());
        assert!(w.try_find(("session", 1usize)).is_none());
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

#[gpui_kit::test]
fn agent_defaults_inherit_into_new_sessions_and_isolate_existing_ones(cx: &mut TestAppContext) {
    use crate::session_settings::{ApprovalMode, SessionSettings};
    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("sessions.sqlite");
    let a = tmp.path().join("alpha");
    let b = tmp.path().join("beta");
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
        view.update(cx, |s, _| {
            s.agents.all = crate::profiles::parse("{}").unwrap();
            for p in &mut s.agents.all {
                p.program =
                    (p.native() || p.id == "opencode").then(|| tmp.path().join("fixture.exe"));
                if p.id == "opencode" {
                    p.builtin = None;
                }
            }
            s.agents.all.sort_by_key(|p| !p.selectable());
        });
        desk = Some(view.clone());
        Root::new(view, w, cx)
    });
    let desk = desk.unwrap();
    cx.run_until_parked();

    // 1. Create an ACP session with auto-approve enabled.
    cx.update_window(handle.into(), |_, w, cx| {
        desk.update(cx, |s, cx| {
            s.new_session(a.clone(), Some("opencode".into()), false, w, cx)
        });
    })
    .unwrap();
    cx.run_until_parked();
    let mut first_acp_topic = String::new();
    cx.update_window(handle.into(), |_, w, cx| {
        w.render_frame(cx);
        w.click("auto", cx);
        w.click("confirm-create", cx);
        let s = desk.read(cx);
        assert_eq!(s.approval_mode(cx), ApprovalMode::Remember);
        first_acp_topic = s.selected.clone();
    })
    .unwrap();
    cx.run_until_parked();

    // 2. Reload settings from disk, then create a second ACP session in a different workspace.
    // It should automatically inherit `Remember` without clicking the checkbox again.
    cx.update_window(handle.into(), |_, w, cx| {
        cx.set_global(SessionSettings::load(&db));
        desk.update(cx, |s, cx| {
            s.new_session(b.clone(), Some("opencode".into()), false, w, cx)
        });
    })
    .unwrap();
    cx.run_until_parked();
    let mut second_acp_topic = String::new();
    cx.update_window(handle.into(), |_, w, cx| {
        w.render_frame(cx);
        w.click("confirm-create", cx);
        let s = desk.read(cx);
        assert_eq!(s.approval_mode(cx), ApprovalMode::Remember);
        second_acp_topic = s.selected.clone();
        assert_ne!(first_acp_topic, second_acp_topic);
    })
    .unwrap();
    cx.run_until_parked();

    // 3. Switch the second session back to `Ask`; after reload, the first session still keeps
    // its own `Remember` setting while new sessions default back to `Ask`.
    cx.update_window(handle.into(), |_, w, cx| {
        desk.update(cx, |s, cx| {
            s.set_approval_mode(ApprovalMode::Ask, cx);
            assert_eq!(s.approval_mode(cx), ApprovalMode::Ask);
        });
        cx.set_global(SessionSettings::load(&db));
        desk.update(cx, |s, cx| {
            s.open_workspace(&a, Some(first_acp_topic.clone()), w, cx);
            assert_eq!(s.approval_mode(cx), ApprovalMode::Remember);
        });
    })
    .unwrap();
    cx.run_until_parked();

    // 4. Create a Codex session with read-only + ask + plan; confirm a subsequent Codex
    // session inherits all three flags across reload.
    cx.update_window(handle.into(), |_, w, cx| {
        desk.update(cx, |s, cx| {
            s.new_session(a.clone(), Some("codex".into()), false, w, cx)
        });
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle.into(), |_, w, cx| {
        w.render_frame(cx);
        w.click("ask-permission", cx);
        w.click("plan-mode", cx);
        w.click("confirm-create", cx);
        let s = desk.read(cx);
        assert!(s.native() && !s.agents.access.writes() && s.agents.access.asks() && s.agents.plan);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle.into(), |_, w, cx| {
        cx.set_global(SessionSettings::load(&db));
        desk.update(cx, |s, cx| {
            s.new_session(a.clone(), Some("codex".into()), false, w, cx)
        });
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle.into(), |_, w, cx| {
        w.render_frame(cx);
        w.click("confirm-create", cx);
        let s = desk.read(cx);
        assert!(s.native() && !s.agents.access.writes() && s.agents.access.asks() && s.agents.plan);
    })
    .unwrap();

    // A second new-session dialog must not restore a grant revoked after it opened.
    use crate::agent::NativeAccess;
    for (root, enable, revoke, expected) in [
        (&a, true, false, NativeAccess::Full),
        (&b, false, false, NativeAccess::ReadOnly),
        (&a, false, false, NativeAccess::Full),
        (&a, false, true, NativeAccess::ReadOnly),
    ] {
        cx.run_until_parked();
        cx.update_window(handle.into(), |_, w, cx| {
            cx.set_global(SessionSettings::load(&db));
            desk.update(cx, |s, cx| {
                s.new_session(root.clone(), Some("codex".into()), false, w, cx)
            });
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(handle.into(), |_, w, cx| {
            w.render_frame(cx);
            if enable {
                w.click("full-access", cx);
                w.render_frame(cx);
            }
            let original = desk.read(cx).selected.clone();
            if revoke {
                desk.update(cx, |s, cx| {
                    s.set_native_access(NativeAccess::ReadOnly, true, cx)
                });
            }
            w.click("confirm-create", cx);
            let s = desk.read(cx);
            assert_eq!(s.selected == original, revoke);
            assert_eq!(s.native_access(cx), expected);
        })
        .unwrap();
    }
}

#[gpui_kit::test]
fn sidebar_orders_stably_by_real_sends_prunes_empty_sessions_and_expands_workspaces(
    cx: &mut TestAppContext,
) {
    use crate::store::Workspace;
    use turnforge::{Harness, Start};

    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("sessions.sqlite");
    let a = tmp.path().join("alpha");
    let b = tmp.path().join("beta");
    for p in [&a, &b] {
        std::fs::create_dir(p).unwrap();
    }
    let ws_a = Workspace::open(&a).unwrap();
    let ws_b = Workspace::open(&b).unwrap();

    let add_turn = |ws: &Workspace, topic: &str, req: &str, input: &str| {
        let mut h = Harness::open(&db).unwrap();
        let Start::Ready { ticket, .. } = h
            .begin(&ws.key(topic), "codex-app-server", req, input)
            .unwrap()
        else {
            panic!("expected ticket")
        };
        h.bind(&ticket, topic).unwrap();
        h.complete(&ticket, "done").unwrap();
    };
    // Sequence: alpha/old (1) < alpha/newer (2) < beta/b1 (3).
    add_turn(&ws_a, "old", "r1", "first in alpha");
    add_turn(&ws_a, "newer", "r2", "second in alpha");
    add_turn(&ws_b, "b1", "r3", "latest in beta");

    cx.update(|cx| {
        gpui_kit::init(cx);
        cx.set_global(Library::load(&db));
        let mut prefs = Preferences::load(&db);
        prefs.opened(&ws_b.root, &db);
        prefs.opened(&ws_a.root, &db);
        cx.set_global(prefs);
        cx.set_global(Tasks::default());
    });
    let mut desk = None;
    let handle = cx.open_window(size(px(1200.), px(760.)), |w, cx| {
        let view = cx.new(|cx| Desk::new(db.clone(), Some(ws_a.root.clone()), w, cx));
        view.update(cx, |s, _| {
            s.agents.all = crate::profiles::parse("{}").unwrap();
            for p in &mut s.agents.all {
                p.program = p.native().then(|| tmp.path().join("fixture.exe"));
            }
        });
        desk = Some(view.clone());
        Root::new(view, w, cx)
    });
    let desk = desk.unwrap();
    cx.run_until_parked();

    // 1. Beta has seq 3 > Alpha seq 2, so Beta stays above Alpha even though Alpha is active.
    // Both workspaces are expanded simultaneously.
    cx.update_window(handle.into(), |_, w, cx| {
        w.render_frame(cx);
        let s = desk.read(cx);
        assert_eq!(
            s.sidebar_projects(cx),
            vec![ws_b.root.clone(), ws_a.root.clone()]
        );
        let rows: Vec<_> = s
            .session_rows_for(&ws_a.root, true, "", cx)
            .into_iter()
            .map(|r| r.id.to_owned())
            .collect();
        assert_eq!(rows, ["newer", "old"]);
        // Inactive workspace beta (index 0) shows its session without switching workspaces.
        assert!(w.find(("ws-session", 10_000usize)).visible());
        // Collapse inactive workspace beta without switching active workspace (still alpha).
        w.click(("toggle-project", 0usize), cx);
        w.render_frame(cx);
        assert_eq!(desk.read(cx).workspace.as_ref().unwrap().root, ws_a.root);
        assert!(w.try_find(("ws-session", 10_000usize)).is_none());
        // Re-expand beta and click its session directly to jump straight into beta/b1.
        w.click(("toggle-project", 0usize), cx);
        w.render_frame(cx);
        w.click(("ws-session", 10_000usize), cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle.into(), |_, w, cx| {
        w.render_frame(cx);
        let s = desk.read(cx);
        assert_eq!(s.workspace.as_ref().unwrap().root, ws_b.root);
        assert_eq!(s.selected, "b1");
        assert_eq!(
            s.sidebar_projects(cx),
            vec![ws_b.root.clone(), ws_a.root.clone()]
        );
        // Click alpha/old directly from the expanded inactive workspace list:
        // switching sessions and typing a draft must NOT reorder alpha or its sessions!
        w.click(("ws-session", 20_001usize), cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle.into(), |_, w, cx| {
        desk.update(cx, |s, cx| {
            assert_eq!(s.workspace.as_ref().unwrap().root, ws_a.root);
            assert_eq!(s.selected, "old");
            s.input
                .update(cx, |i, cx| i.set_value("unsent draft", w, cx));
        });
        w.render_frame(cx);
        let s = desk.read(cx);
        assert_eq!(
            s.sidebar_projects(cx),
            vec![ws_b.root.clone(), ws_a.root.clone()]
        );
        let rows: Vec<_> = s
            .session_rows_for(&ws_a.root, true, "unsent draft", cx)
            .into_iter()
            .map(|r| r.id.to_owned())
            .collect();
        assert_eq!(rows, ["newer", "old"]);
        // Clear draft, create an empty new session in alpha, then leave it -> must be pruned.
        desk.update(cx, |s, cx| {
            s.input.update(cx, |i, cx| i.set_value("", w, cx));
            s.new_session(ws_a.root.clone(), Some("codex".into()), false, w, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();
    let mut empty_topic = String::new();
    cx.update_window(handle.into(), |_, w, cx| {
        w.render_frame(cx);
        w.click("confirm-create", cx);
        empty_topic = desk.read(cx).selected.clone();
        assert!(Library::load(&db).labels(&ws_a.root).unwrap()[&empty_topic].created);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle.into(), |_, w, cx| {
        desk.update(cx, |s, cx| s.focus_session(&ws_a.root, "old".into(), w, cx));
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle.into(), |_, w, cx| {
        assert!(
            Library::load(&db)
                .labels(&ws_a.root)
                .and_then(|m| m.get(&empty_topic))
                .is_none(),
            "leaving an empty unsent new session must prune it"
        );
        // Now record a real send in alpha/old -> promotes BOTH old above newer AND alpha above beta!
        desk.update(cx, |s, cx| {
            s.record_session_sent(&ws_a.root, "old", "real prompt", cx);
        });
        w.render_frame(cx);
        let s = desk.read(cx);
        assert_eq!(
            s.sidebar_projects(cx),
            vec![ws_a.root.clone(), ws_b.root.clone()]
        );
        let rows: Vec<_> = s
            .session_rows_for(&ws_a.root, true, "", cx)
            .into_iter()
            .map(|r| r.id.to_owned())
            .collect();
        assert_eq!(rows, ["old", "newer"]);
    })
    .unwrap();
}

#[gpui_kit::test]
fn sidebar_tracks_unread_failed_and_pending_receipt_states(cx: &mut TestAppContext) {
    use crate::{agent::Phase, library::Unread, store::Workspace, view::Finished};
    use turnforge::{Harness, Start};

    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("sessions.sqlite");
    let root = tmp.path().join("alpha");
    std::fs::create_dir(&root).unwrap();
    let ws = Workspace::open(&root).unwrap();

    // Seed two completed sessions + one session with an unsettled 'opening' receipt.
    {
        let mut h = Harness::open(&db).unwrap();
        for (topic, req, input) in [("one", "r1", "first"), ("two", "r2", "second")] {
            let Start::Ready { ticket, .. } = h
                .begin(&ws.key(topic), "codex-app-server", req, input)
                .unwrap()
            else {
                panic!("expected ticket");
            };
            h.bind(&ticket, topic).unwrap();
            h.complete(&ticket, "done").unwrap();
        }
        let Start::Ready { .. } = h
            .begin(&ws.key("stuck"), "codex-app-server", "r3", "needs check")
            .unwrap()
        else {
            panic!("expected opening ticket");
        };
    }

    cx.update(|cx| {
        gpui_kit::init(cx);
        cx.set_global(Library::load(&db));
        let mut prefs = Preferences::load(&db);
        prefs.opened(&ws.root, &db);
        cx.set_global(prefs);
        cx.set_global(Tasks::default());
    });
    let mut desk = None;
    let handle = cx.open_window(size(px(1200.), px(760.)), |w, cx| {
        let view = cx.new(|cx| Desk::new(db.clone(), Some(ws.root.clone()), w, cx));
        desk = Some(view.clone());
        Root::new(view, w, cx)
    });
    let desk = desk.unwrap();
    cx.run_until_parked();

    // Focus session "one"; verify "stuck" is flagged as a pending receipt in Snapshot,
    // and historical completed sessions do not start unread.
    cx.update_window(handle.into(), |_, w, cx| {
        desk.update(cx, |s, cx| s.focus_session(&ws.root, "one".into(), w, cx));
    })
    .unwrap();
    cx.run_until_parked();
    cx.update(|cx| {
        assert!(desk.read(cx).data.pending_receipts.contains("stuck"));
        let lib = cx.global::<Library>();
        assert_eq!(lib.unread(&ws.root, "one"), None);
        assert_eq!(lib.unread(&ws.root, "two"), None);
    });

    // Background completion on non-active session "two" marks it unread;
    // background completion on currently viewed session "one" does NOT mark it unread.
    cx.update(|cx| {
        cx.set_global(Finished {
            root: ws.root.clone(),
            topic: "two".into(),
            window: None,
            phase: Phase::Completed,
        });
    });
    cx.run_until_parked();
    cx.update(|cx| {
        assert_eq!(
            cx.global::<Library>().unread(&ws.root, "two"),
            Some(Unread::Reply)
        );
        assert_eq!(
            Library::load(&db).unread(&ws.root, "two"),
            Some(Unread::Reply)
        );
        cx.set_global(Finished {
            root: ws.root.clone(),
            topic: "one".into(),
            window: None,
            phase: Phase::Completed,
        });
    });
    cx.run_until_parked();
    cx.update(|cx| {
        assert_eq!(cx.global::<Library>().unread(&ws.root, "one"), None);
    });

    // Opening session "two" automatically clears its unread flag on disk too.
    cx.update_window(handle.into(), |_, w, cx| {
        desk.update(cx, |s, cx| s.focus_session(&ws.root, "two".into(), w, cx));
    })
    .unwrap();
    cx.run_until_parked();
    cx.update(|cx| {
        assert_eq!(cx.global::<Library>().unread(&ws.root, "two"), None);
        assert_eq!(Library::load(&db).unread(&ws.root, "two"), None);
    });

    // Background failure on non-active session "one" marks it Failed.
    cx.update(|cx| {
        cx.set_global(Finished {
            root: ws.root.clone(),
            topic: "one".into(),
            window: None,
            phase: Phase::SetupFailed,
        });
    });
    cx.run_until_parked();
    cx.update(|cx| {
        assert_eq!(
            cx.global::<Library>().unread(&ws.root, "one"),
            Some(Unread::Failed)
        );
    });
}
