#[path = "acp_tests.rs"]
mod acp_tests;
use crate::{
    agent::{Job, Request},
    store::{Workspace, fresh_id},
};
use std::{
    fs, thread,
    time::{Duration, Instant},
};
use tempfile::tempdir;
use turnforge::{Harness, Start};

#[cfg(feature = "ui-tests")]
#[gpui_kit::test]
fn switching_away_and_back_does_not_rebase_a_conflicting_draft(cx: &mut gpui_kit::TestAppContext) {
    use crate::{Desk, Library, Preferences, view::Tasks};
    use gpui_kit::{AppContext, base::Root, px, size};
    let tmp = tempdir().unwrap();
    let db = tmp.path().join("sessions.sqlite");
    let root = tmp.path().canonicalize().unwrap();
    cx.update(|cx| {
        gpui_kit::init(cx);
        let mut library = Library::load(&db);
        library
            .drafts
            .get_or_insert_default()
            .put(&root, "topic", "base".into());
        cx.set_global(library);
        cx.set_global(Preferences::load(&db));
        cx.set_global(Tasks::default());
    });
    let mut windows = vec![];
    for _ in 0..2 {
        let mut desk = None;
        let handle = cx.open_window(size(px(1100.), px(720.)), |w, cx| {
            let view = cx.new(|cx| Desk::new(db.clone(), Some(root.clone()), w, cx));
            view.update(cx, |s, cx| s.select("topic".into(), w, cx));
            desk = Some(view.clone());
            Root::new(view, w, cx)
        });
        windows.push((handle, desk.unwrap()));
    }
    cx.run_until_parked();
    for ((handle, desk), text) in windows.iter().zip(["window A", "window B"]) {
        cx.update_window((*handle).into(), |_, w, cx| {
            desk.update(cx, |s, cx| {
                assert_eq!(s.draft_base, "base");
                s.input.update(cx, |i, cx| i.set_value(text, w, cx));
                s.flush_draft(cx);
                if text == "window B" {
                    for _ in 0..2 {
                        s.select("other".into(), w, cx);
                        s.select("topic".into(), w, cx);
                        assert_eq!(s.input.read(cx).value().as_ref(), "window B");
                        assert_eq!(s.draft_base, "base");
                        assert!(s.notice.as_deref().unwrap().contains("其他窗口"));
                        s.flush_draft(cx);
                    }
                }
            })
        })
        .unwrap();
    }
    cx.run_until_parked();
    assert_eq!(
        Library::load(&db).drafts.unwrap().get(&root, "topic"),
        "window A"
    );
}

// Test fixtures also run under GUI launchers that have no console to inherit.
pub(crate) fn fixture_command(program: &str) -> std::process::Command {
    let mut command = std::process::Command::new(program);
    command.stdin(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    command
}

#[test]
fn pending_is_scoped_to_one_topic_in_one_project() {
    let tmp = tempdir().unwrap();
    let db = tmp.path().join("desk.sqlite");
    let project = Workspace::open(tmp.path()).unwrap();
    let other = tempdir().unwrap();
    let second = Workspace::open(other.path()).unwrap();
    let id = fresh_id();
    {
        let mut h = Harness::open(&db).unwrap();
        let Start::Ready { ticket, .. } = h
            .begin(&project.key(&id), "codex-app-server", "r", "inspect")
            .unwrap()
        else {
            panic!()
        };
        h.bind(&ticket, "thread").unwrap();
    }
    let data = project.load(&db, &id).unwrap();
    assert!(data.pending);
    assert!(data.turns.is_empty());
    assert_eq!(data.sessions.len(), 1);
    assert!(!project.load(&db, &fresh_id()).unwrap().pending);
    let isolated = second.load(&db, &id).unwrap();
    assert!(isolated.sessions.is_empty() && !isolated.pending);
    assert!(Workspace::open(&db).is_err());
}

fn wait_for(mut f: impl FnMut() -> bool) {
    let started = Instant::now();
    while !f() {
        assert!(started.elapsed() < Duration::from_secs(8));
        thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn missing_cli_does_not_leave_a_phantom_receipt() {
    let tmp = tempdir().unwrap();
    let ws = Workspace::open(tmp.path()).unwrap();
    let db = tmp.path().join("sessions.sqlite");
    let profile = crate::profiles::parse("{}")
        .unwrap()
        .into_iter()
        .find(|p| p.native())
        .unwrap();
    let topic = profile.topic();
    let req = Request::for_profile(
        &profile,
        tmp.path().join("missing-codex.exe"),
        db.clone(),
        &ws,
        &topic,
        "request".into(),
        "hello".into(),
    );
    let (job, _) = Job::start(req).unwrap();
    let observer = job.observer();
    wait_for(|| job.done());
    assert!(job.finish().unwrap_err().contains("未发送"));
    assert_eq!(observer.snapshot(), crate::agent::Phase::SetupFailed);
    assert!(
        Harness::open(&db)
            .unwrap()
            .status(&ws.key(&topic), "request")
            .unwrap()
            .is_none()
    );
    assert!(!ws.load(&db, &topic).unwrap().pending);
}

// Reproduce native notifications without contacting a service or using credentials.
#[cfg(target_os = "linux")]
fn retry_request(ws: &Workspace, script: &str) -> Request {
    use std::os::unix::fs::PermissionsExt;
    let program = ws.root.join("mock-codex");
    fs::write(&program,r#"#!/usr/bin/env python3
import json,sys
def send(**kwargs):
    print(json.dumps(kwargs),flush=True)
for line in sys.stdin:
    msg=json.loads(line)
    if "id" not in msg:
        continue
    method=msg["method"]
    if method=="initialize":
        result={"userAgent":"codex-test"}
    elif method=="thread/start":
        result={"thread":{"id":"saved"},"model":"fixture-model","sandbox":{"type":"readOnly"},"approvalPolicy":msg["params"]["approvalPolicy"]}
    elif method=="turn/start":
        with open("submissions","a") as f:
            f.write("1")
        send(id=msg["id"],result={"turn":{"id":"current"}})
__SCENARIO__
        continue
    else:
        result={"data":[]}
    send(id=msg["id"], result=result)
"#.replace("__SCENARIO__",script)).unwrap();
    fs::set_permissions(&program, fs::Permissions::from_mode(0o700)).unwrap();
    let profile = crate::profiles::parse("{}")
        .unwrap()
        .into_iter()
        .find(|p| p.native())
        .unwrap();
    let topic = profile.topic();
    Request::for_profile(
        &profile,
        program,
        ws.root.join("db"),
        ws,
        &topic,
        "one".into(),
        "hello".into(),
    )
}

#[cfg(target_os = "linux")]
#[test]
fn codex_retry_is_scoped_and_routing_failure_does_not_resubmit() {
    use crate::agent::{Activity, SessionPool};
    let tmp = tempdir().unwrap();
    let ws = Workspace::open(tmp.path()).unwrap();
    let req = retry_request(
        &ws,
        r#"        for thread,turn in [("saved","other"),("other","current"),("saved","current"),("saved","current")]:
            send(method="error",params={"threadId":thread,"turnId":turn,"willRetry":True,"error":{"message":"private error"}})
        send(method="turn/completed",params={"threadId":"saved","turn":{"id":"current","status":"failed","error":{"message":"workspace routing discovery failed: private"}}})
"#,
    );
    let db = req.db.clone();
    let topic = req.key.parts()[3].to_owned();
    let pool = SessionPool::new();
    let (job, _) = Job::start_pooled(req, &pool).unwrap();
    wait_for(|| job.done());
    let last = *job.activity.borrow();
    let error = job.finish().unwrap_err();
    assert!(error.contains("路由发现失败"), "{error}");
    assert!(!error.contains("private"));
    assert_eq!(last, Activity::Retrying(2));
    assert_eq!(
        fs::read_to_string(tmp.path().join("submissions")).unwrap(),
        "1"
    );
    assert!(ws.load(&db, &topic).unwrap().pending);
}

#[cfg(target_os = "linux")]
#[test]
fn codex_retry_replaces_a_partly_consumed_long_draft_and_persists_one_answer() {
    use crate::agent::{Activity, SessionPool};
    let tmp = tempdir().unwrap();
    let ws = Workspace::open(tmp.path()).unwrap();
    let req = retry_request(
        &ws,
        r#"        def event(method, **data):
            send(method=method,params=dict(threadId="saved",turnId="current",**data))
        def complete(key,text):
            event("item/completed",item=dict(id=key,type="agentMessage",text=text,phase="commentary" if key=="note" else "final_answer"))
        complete("note","已检查。")
        event("item/agentMessage/delta",itemId="draft",delta="旧稿🙂"*7500)
        import time,os
        for _ in range(500):
            if os.path.exists("resume"): break
            time.sleep(.01)
        event("error",willRetry=True,error={"message":"transient"})
        event("item/agentMessage/delta",itemId="draft",delta="新答复")
        complete("draft","新答复"+"表格🙂"*5000)
        complete("draft","新答复"+"表格🙂"*5000)
        send(method="turn/completed",params={"threadId":"saved","turn":{"id":"current","status":"completed"}})
"#,
    );
    let db = req.db.clone();
    let topic = req.key.parts()[3].to_owned();
    let pool = SessionPool::new();
    let (job, _) = Job::start_pooled(req, &pool).unwrap();
    let mut live = String::new();
    wait_for(|| {
        let (slice, _) = job.take_progress_bounded(true, Some(1024));
        live.push_str(&slice.text);
        live.contains("旧稿")
    });
    fs::write(tmp.path().join("resume"), "").unwrap();
    wait_for(|| job.done());
    let mut resets = 0;
    loop {
        let (slice, more) = job.take_progress_bounded(true, Some(1024));
        if slice.replace_text {
            live.clear();
            resets += 1;
        }
        live.push_str(&slice.text);
        if !more {
            break;
        }
    }
    assert_eq!(resets, 1);
    assert_eq!(*job.activity.borrow(), Activity::Finalizing);
    let expected = format!("新答复{}", "表格🙂".repeat(5000));
    assert_eq!(live.len(), expected.len());
    assert_eq!(live, expected);
    assert_eq!(job.finish().unwrap(), expected);
    drop(pool);
    let snapshot = ws.load(&db, &topic).unwrap();
    assert!(!snapshot.pending);
    assert_eq!(snapshot.turns.len(), 1);
    assert_eq!(snapshot.turns[0].output, expected);
    let parts = turnforge::Harness::open(&db)
        .unwrap()
        .turn_parts(&ws.key(&topic), &["one"])
        .unwrap();
    let part = &parts["one"];
    assert_eq!(part.commentary, "已检查。");
    assert_eq!(part.messages.len(), 1);
    assert_eq!(part.messages[0].0, 0);
    assert_eq!(part.turn_tag.as_deref().unwrap().len(), 64);
    assert!(!serde_json::to_string(part).unwrap().contains("draft"));
    assert_eq!(
        fs::read_to_string(tmp.path().join("submissions")).unwrap(),
        "1"
    );
}

#[test]
#[ignore = "requires FORGEDESK_TEST_CODEX from scripts/build-test-peer.sh"]
fn app_server_resume_replay_cancel_and_crash() {
    let tmp = tempdir().unwrap();
    let db = tmp.path().join("db");
    let project = Workspace::open(tmp.path()).unwrap();
    let id = fresh_id();
    let program = fixture();
    let start = |request: &str, prompt: &str, write: bool| {
        fs::write(
            tmp.path().join("mode"),
            if write { "desk-write" } else { "desk-read" },
        )
        .unwrap();
        Job::start(Request {
            account: None,
            db: db.clone(),
            cwd: project.root.clone(),
            key: project.key(&id),
            program: program.clone(),
            acp: None,
            servers: vec![],
            environment: Default::default(),
            attachment: None,
            plan: false,
            access: crate::agent::NativeAccess::restricted(write, false),
            selection: None,
            input: prompt.into(),
            id: request.into(),
        })
        .unwrap()
        .0
    };
    let finish = |job: Job| {
        wait_for(|| job.done());
        job.finish()
    };
    assert_eq!(finish(start("1", "early", false)).unwrap(), "abc");
    assert_eq!(finish(start("1", "early", false)).unwrap(), "abc");
    assert_eq!(finish(start("2", "second", true)).unwrap(), "second");
    let job = start("3", "hold", false);
    let mut text = String::new();
    wait_for(|| {
        text.push_str(&job.progress().text);
        text == "ready"
    });
    job.cancel();
    assert!(finish(job).unwrap_err().contains("已停止"));
    let data = project.load(&db, &id).unwrap();
    assert_eq!(data.turns.len(), 2);
    assert!(!data.pending);
    let log = fs::read_to_string(tmp.path().join("log")).unwrap();
    assert_eq!(log.matches("thread/start").count(), 1);
    assert_eq!(log.matches("thread/resume").count(), 2);
    assert_eq!(log.matches("turn/start").count(), 3);
    assert_eq!(log.matches("turn/interrupt").count(), 1);
    assert!(finish(start("4", "crash", false)).is_err());
    assert!(project.load(&db, &id).unwrap().pending);
    assert!(finish(start("5", "do not retry", false)).is_err());
    let log = fs::read_to_string(tmp.path().join("log")).unwrap();
    assert_eq!(log.matches("turn/start").count(), 4);
}

#[test]
#[ignore = "requires the local codex-test-server"]
fn codex_approval_requires_opt_in_and_a_fresh_decision_on_resume() {
    let tmp = tempdir().unwrap();
    let ws = Workspace::open(tmp.path()).unwrap();
    let db = tmp.path().join("store");
    for (id, ask, decision, expected) in [
        ("default", false, None, "decline"),
        ("allow", true, Some(true), "accept"),
        ("reject", true, Some(false), "decline"),
        ("dismiss", true, None, "decline"),
        ("reset", false, None, "decline"),
    ] {
        fs::write(
            tmp.path().join("mode"),
            if ask { "desk-ask" } else { "desk-read" },
        )
        .unwrap();
        let (job, _events) = Job::start(Request {
            account: None,
            db: db.clone(),
            cwd: ws.root.clone(),
            key: ws.key("approvals"),
            program: fixture(),
            acp: None,
            servers: vec![],
            environment: Default::default(),
            attachment: None,
            plan: false,
            access: crate::agent::NativeAccess::restricted(false, ask),
            input: "approval".into(),
            id: id.into(),
            selection: None,
        })
        .unwrap();
        let mut shown = false;
        wait_for(|| {
            if let Some(card) = job.progress().approval {
                assert!(ask && !shown);
                assert_eq!(
                    job.observer().snapshot(),
                    crate::agent::Phase::WaitingForApproval
                );
                assert!(card.details.contains("demo") && card.allow == Some(true));
                card.respond.send(decision).unwrap();
                shown = true;
            }
            job.done()
        });
        assert_eq!(job.finish().unwrap(), expected, "{id}");
        assert_eq!(shown, ask);
    }
}

fn fixture() -> std::path::PathBuf {
    let program = std::path::PathBuf::from(std::env::var_os("FORGEDESK_TEST_CODEX").unwrap())
        .canonicalize()
        .unwrap();
    assert_eq!(program.file_stem().unwrap(), "codex-test-server");
    program
}

#[test]
#[ignore = "requires the local codex-test-server"]
fn unconfirmed_interrupt_keeps_receipt_pending() {
    let tmp = tempdir().unwrap();
    let db = tmp.path().join("db");
    let project = Workspace::open(tmp.path()).unwrap();
    let id = fresh_id();
    fs::write(tmp.path().join("mode"), "desk-ignore").unwrap();
    let (job, _events) = Job::start(Request {
        account: None,
        db: db.clone(),
        cwd: project.root.clone(),
        key: project.key(&id),
        program: fixture(),
        acp: None,
        servers: vec![],
        environment: Default::default(),
        attachment: None,
        plan: false,
        access: Default::default(),
        selection: None,
        input: "hold".into(),
        id: "stall".into(),
    })
    .unwrap();
    let mut text = String::new();
    wait_for(|| {
        text.push_str(&job.progress().text);
        text == "ready"
    });
    let observer = job.observer();
    assert_eq!(observer.snapshot(), crate::agent::Phase::Executing);
    job.cancel();
    wait_for(|| job.done());
    assert!(job.finish().unwrap_err().contains("无法确认停止"));
    assert_eq!(observer.snapshot(), crate::agent::Phase::CheckReceipt);
    let snapshot = project.load(&db, &id).unwrap();
    assert!(snapshot.pending && snapshot.turns.is_empty());
}

fn stream_request(workspace: &Workspace) -> Request {
    Request {
        account: None,
        db: workspace.root.join("state"),
        cwd: workspace.root.clone(),
        key: workspace.key("stream"),
        program: fixture(),
        acp: None,
        servers: vec![],
        environment: Default::default(),
        attachment: None,
        plan: false,
        access: Default::default(),
        selection: None,
        input: "stream".into(),
        id: "same-request".into(),
    }
}

#[cfg(feature = "ui-tests")]
#[gpui_kit::test]
#[ignore = "requires the local codex-test-server"]
fn streaming_actions_move_with_follow_mode(cx: &mut gpui_kit::TestAppContext) {
    use crate::{Desk, Library, Preferences, view::Tasks};
    use gpui_kit::{AppContext, base::Root, px, size, test::TestWindowExt};
    let tmp = tempdir().unwrap();
    fs::write(tmp.path().join("mode"), "desk-read").unwrap();
    let workspace = Workspace::open(tmp.path()).unwrap();
    let db = tmp.path().join("sessions.sqlite");
    cx.update(|cx| {
        gpui_kit::init(cx);
        cx.set_global(Library::load(&db));
        cx.set_global(Preferences::load(&db));
        cx.set_global(Tasks::default());
    });
    let mut desk = None;
    let handle = cx.open_window(size(px(870.), px(630.)), |w, cx| {
        let view = cx.new(|cx| Desk::new(db.clone(), Some(workspace.root.clone()), w, cx));
        desk = Some(view.clone());
        Root::new(view, w, cx)
    });
    let desk = desk.unwrap();
    cx.run_until_parked();
    // Hold the local fixture result until the UI has displayed the stream.
    let (job, _events) = Job::start(stream_request(&workspace)).unwrap();
    wait_for(|| job.done());
    let text = job.progress().text;
    assert_eq!(text, "abcdef");
    cx.update_window(handle.into(), |_, w, _| w.activate_window())
        .unwrap();
    cx.run_until_parked();
    cx.update_window(handle.into(), |_, w, cx| {
        desk.update(cx, |s, cx| {
            s.job = Some(job);
            s.question = "stream".into();
            s.report_id = "same-request".into();
            s.status = "正在连接 Codex".into();
            s.start_reply(false);
            assert_eq!(s.progress_label(), "正在收尾");
            // Replay earlier UI states with this already settled fixture.
            s.job.as_mut().unwrap().activity =
                tokio::sync::watch::channel(crate::agent::Activity::Waiting).1;
            assert_eq!(s.progress_label(), "正在连接 Codex");
            cx.notify();
        });
        w.render_frame(cx);
        assert!(w.try_find("stream-follow").is_none());
        assert!(desk.read(cx).follows_reply());
        desk.update(cx, |s, cx| {
            s.append_reply(&text, cx);
            assert_eq!(s.progress_label(), "正在回复");
            s.report.merge(
                "tool".into(),
                "读取".into(),
                crate::report::State::Running,
                None,
            );
            assert!(s.progress_label().contains("读取"));
            cx.notify();
        });
        w.render_frame(cx);
        w.click(("copy", 0usize), cx);
        assert_eq!(cx.read_from_clipboard().unwrap().text().unwrap(), text);
        assert!(w.try_find("stream-follow").is_none());
        w.click("session-actions", cx);
        w.render_frame(cx);
        assert!(w.find("popup-menu").visible());
        w.press("down", cx); // Copy conversation
        w.press("down", cx); // Pause follow
        w.press("enter", cx);
        assert!(!desk.read(cx).follows_reply());
        w.render_frame(cx);
        assert!(w.find("latest").visible());
        assert!(w.try_find("stream-follow").is_none());
        w.click("latest", cx);
        w.render_frame(cx);
        assert!(w.try_find("stream-follow").is_none());
        assert!(desk.read(cx).follows_reply());
        assert!(w.try_find("latest").is_none());

        // Settle a long reply first, then take over during the next wrap.
        cx.set_reduce_motion(true);
        desk.update(cx, |s, cx| {
            s.append_reply(&"\n\n一行滚动测试。".repeat(55), cx);
            s.flush_revealed(cx);
            s.notify_timeline(cx);
        });
        w.render_frame(cx);
        w.simulate_next_frame(cx);
        w.render_frame(cx);
        assert!(desk.read(cx).follows_reply());
        let list = desk.read(cx).transcript_list.clone();
        assert!(list.max_offset_for_scrollbar().y > px(120.));
        cx.set_reduce_motion(false);
        desk.update(cx, |s, cx| {
            s.append_reply("\n\n正在跟随的一行\n\n新的一行\n\n", cx);
            s.flush_revealed(cx);
            s.notify_timeline(cx);
        });
        w.render_frame(cx);
        assert!(w.is_window_active() && desk.read(cx).follows_reply());
        assert!(
            !list.is_following_tail(),
            "the viewport should still be catching up"
        );
        assert!(w.try_find("latest").is_none());
        use gpui_kit::{InputEvent, MouseMoveEvent, ScrollDelta, ScrollEvent, point};
        let position = list.viewport_bounds().center();
        w.dispatch_event(
            MouseMoveEvent {
                position,
                pressed_button: None,
                modifiers: w.modifiers(),
            }
            .to_platform_input(),
            cx,
        );
        w.render_frame(cx);
        w.dispatch_event(
            ScrollEvent {
                position,
                delta: ScrollDelta::Pixels(point(px(0.), px(90.))),
                ..Default::default()
            }
            .to_platform_input(),
            cx,
        );
        w.simulate_next_frame(cx);
        w.render_frame(cx);
        assert!(!desk.read(cx).follows_reply());
        let anchor = list.logical_scroll_top();
        let before = w.find("latest").bounds();
        assert!(w.try_find("stream-resume").is_none());
        desk.update(cx, |s, cx| {
            s.append_reply("\n\n继续输出时不抢回阅读位置", cx);
            s.notify_timeline(cx);
        });
        w.render_frame(cx);
        w.simulate_next_frame(cx);
        w.render_frame(cx);
        assert_eq!(list.logical_scroll_top(), anchor);
        assert_eq!(w.find("latest").bounds(), before);
        desk.update(cx, |s, cx| {
            s.append_reply(&"旧稿🙂\n\n".repeat(3000), cx);
            s.flush_revealed(cx);
            assert!(s.transcript_list.item_count() > 1);
            s.reset_retry_answer(cx);
            assert_eq!(s.transcript_list.item_count(), 1);
            assert_eq!(s.displayed_partial(), "");
            s.append_reply(&"新稿🙂\n\n".repeat(1000), cx);
            s.flush_revealed(cx);
            assert_eq!(s.displayed_partial(), "新稿🙂\n\n".repeat(1000));
            s.notify_timeline(cx);
        });
        w.render_frame(cx);
        assert!(!desk.read(cx).follows_reply());
        cx.set_reduce_motion(true);
        w.click("latest", cx);
        w.render_frame(cx);
        assert!(desk.read(cx).follows_reply());
        assert!(w.try_find("latest").is_none());
    })
    .unwrap();
    cx.run_until_parked();

    // render_frame forces a full refresh. Draw normally to check cached panes.
    let renders = cx.update(|cx| desk.read(cx).views.header.read(cx).renders);
    for dy in [100., -500.] {
        cx.update_window(handle.into(), |_, w, cx| {
            use gpui_kit::{InputEvent, ScrollDelta, ScrollEvent, point};
            let position = desk.read(cx).transcript_list.viewport_bounds().center();
            w.dispatch_event(
                ScrollEvent {
                    position,
                    delta: ScrollDelta::Pixels(point(px(0.), px(dy))),
                    ..Default::default()
                }
                .to_platform_input(),
                cx,
            );
        })
        .unwrap();
        cx.update_window(handle.into(), |_, w, cx| {
            w.draw(cx).clear(cx);
            w.simulate_next_frame(cx);
        })
        .unwrap();
        cx.update_window(handle.into(), |_, w, cx| {
            w.draw(cx).clear(cx);
            assert_eq!(desk.read(cx).follows_reply(), dy < 0.);
            assert_eq!(w.try_find("latest").is_some(), dy > 0.);
            assert_eq!(desk.read(cx).views.header.read(cx).renders, renders);
        })
        .unwrap();
    }
}

#[cfg(feature = "ui-tests")]
#[gpui_kit::test]
#[ignore = "requires the local codex-test-server"]
fn adaptive_drip_paces_markdown_safely_and_flushes_for_handoff(cx: &mut gpui_kit::TestAppContext) {
    use crate::{Desk, Library, Preferences, view::Tasks};
    use gpui_kit::{AppContext, base::Root, px, size, test::TestWindowExt};
    let tmp = tempdir().unwrap();
    fs::write(tmp.path().join("mode"), "desk-read").unwrap();
    let workspace = Workspace::open(tmp.path()).unwrap();
    let db = tmp.path().join("sessions.sqlite");
    cx.update(|cx| {
        gpui_kit::init(cx);
        cx.set_global(Library::load(&db));
        cx.set_global(Preferences::load(&db));
        cx.set_global(Tasks::default());
    });
    let mut desk = None;
    let handle = cx.open_window(size(px(870.), px(630.)), |w, cx| {
        let view = cx.new(|cx| Desk::new(db.clone(), Some(workspace.root.clone()), w, cx));
        desk = Some(view.clone());
        Root::new(view, w, cx)
    });
    let desk = desk.unwrap();
    cx.run_until_parked();
    let (job, _events) = Job::start(stream_request(&workspace)).unwrap();
    wait_for(|| job.done());
    let burst = "第一段正文用于验证平滑流式吐字与安全边界。\n\n| 列1 | 列2";
    cx.update_window(handle.into(), |_, w, _| w.activate_window())
        .unwrap();
    cx.run_until_parked();
    cx.update_window(handle.into(), |_, w, cx| {
        assert!(w.is_visible() && w.is_window_active());
        desk.update(cx, |s, cx| {
            s.job = Some(job);
            s.question = "stream".into();
            s.report_id = "drip-request".into();
            // The mock has already exited. Replay the two phases separately.
            s.job.as_mut().unwrap().activity =
                tokio::sync::watch::channel(crate::agent::Activity::Replying).1;
            s.start_reply(false);
            cx.notify();
        });
        w.render_frame(cx);
        desk.update(cx, |s, cx| {
            s.append_reply(burst, cx);
            let shown = s.displayed_partial();
            assert!(!shown.is_empty());
            assert!(shown.len() < burst.len());
            assert!(!shown.contains("| 列1"));
            cx.notify();
        });
        w.render_frame(cx);
        // Copy always returns full arrived Markdown even while drip is still pacing.
        w.click(("copy", 0usize), cx);
        assert_eq!(cx.read_from_clipboard().unwrap().text().unwrap(), burst);
        // A terminal receipt reveals the tail immediately without an extra frame.
        let tail = " |\n| --- | --- |\n";
        let full = format!("{burst}{tail}");
        desk.update(cx, |s, cx| {
            s.job.as_mut().unwrap().activity =
                tokio::sync::watch::channel(crate::agent::Activity::Finalizing).1;
            s.append_reply(tail, cx);
            assert_eq!(s.displayed_partial(), full);
            let saved = [turnforge::Turn {
                request: "drip-request".into(),
                input: "stream".into(),
                output: full.clone(),
                audio: vec![],
                images: vec![],
            }];
            s.reading
                .finish_stream(&saved, &s.report_id, &s.partial, &s.reply);
            cx.notify();
        });
        w.render_frame(cx);
    })
    .unwrap();
}

#[cfg(feature = "ui-tests")]
#[gpui_kit::test]
#[ignore = "requires the local codex-test-server"]
fn switching_sessions_during_active_job_parks_stream_and_catches_up_on_return(
    cx: &mut gpui_kit::TestAppContext,
) {
    use crate::{Desk, Library, Preferences, view::Tasks};
    use gpui_kit::{AppContext, base::Root, px, size, test::TestWindowExt};
    let tmp = tempdir().unwrap();
    fs::write(tmp.path().join("mode"), "desk-read").unwrap();
    let workspace = Workspace::open(tmp.path()).unwrap();
    let db = tmp.path().join("sessions.sqlite");
    cx.update(|cx| {
        gpui_kit::init(cx);
        cx.set_global(Library::load(&db));
        cx.set_global(Preferences::load(&db));
        cx.set_global(Tasks::default());
    });
    let mut desk = None;
    let handle = cx.open_window(size(px(1100.), px(720.)), |w, cx| {
        let view = cx.new(|cx| Desk::new(db.clone(), Some(workspace.root.clone()), w, cx));
        desk = Some(view.clone());
        Root::new(view, w, cx)
    });
    let desk = desk.unwrap();
    cx.run_until_parked();

    let mut req = stream_request(&workspace);
    req.key = workspace.key("live-topic");
    req.id = "live-req-1".into();
    let (job, _events) = Job::start(req).unwrap();
    wait_for(|| job.done());

    let live_key = (workspace.root.clone(), "live-topic".to_owned());
    cx.update_window(handle.into(), |_, w, cx| {
        desk.update(cx, |s, cx| {
            s.selected = "live-topic".into();
            s.job = Some(job);
            s.question = "后台流式提问".into();
            s.report_id = "live-req-1".into();
            s.task_serial = s.track(cx);
            s.start_reply(false);
            cx.notify();
        });
        w.render_frame(cx);

        // Switch away to another topic WHILE live-topic's job is still active!
        desk.update(cx, |s, cx| {
            s.select("other-topic".into(), w, cx);
            assert_eq!(s.selected, "other-topic");
            assert!(s.job.is_none());
            assert!(s.sessions.contains(&live_key));
            // Drain streaming deltas while live-topic is parked in background.
            let _ = s.apply_progress_slice_for(&live_key, false, cx);
            assert_eq!(s.sessions.get_mut(&live_key).unwrap().partial, "abcdef");
            // Edit a draft in other-topic without disturbing live-topic.
            s.input.update(cx, |i, cx| i.set_value("草稿B", w, cx));
        });
        w.render_frame(cx);

        // Switch back to live-topic: 0 ms warm unpark + instant catch-up of parked deltas!
        desk.update(cx, |s, cx| {
            s.select("live-topic".into(), w, cx);
            assert!(!s.loading);
            assert!(s.job.is_some());
            assert_eq!(s.displayed_partial(), "abcdef");
            assert_eq!(s.question, "后台流式提问");
        });
        w.render_frame(cx);

        // Switch away once more and finish the turn while live-topic is parked.
        desk.update(cx, |s, cx| {
            let serial = s.task_serial;
            s.select("other-topic".into(), w, cx);
            assert_eq!(s.input.read(cx).value().as_ref(), "草稿B");
            s.finish_turn_for(&live_key, serial, cx);
            assert!(
                cx.global::<Tasks>()
                    .active(&workspace.root, "live-topic")
                    .is_none()
            );
        });
        w.render_frame(cx);
    })
    .unwrap();
}

#[test]
#[ignore = "requires the local codex-test-server"]
fn slow_consumer_keeps_all_chunks_and_silent_replay_closes() {
    use tokio::sync::mpsc::error::TryRecvError;
    let tmp = tempdir().unwrap();
    fs::write(tmp.path().join("mode"), "desk-read").unwrap();
    let workspace = Workspace::open(tmp.path()).unwrap();
    let request = || stream_request(&workspace);
    let (job, mut events) = Job::start(request()).unwrap();
    // Let all six deltas accumulate without servicing the single wakeup slot.
    wait_for(|| job.done());
    assert_eq!(events.try_recv(), Ok(()));
    assert_eq!(job.progress().text, "abcdef");
    assert!(job.progress().text.is_empty());
    assert_eq!(events.try_recv(), Err(TryRecvError::Disconnected));
    assert_eq!(job.finish().unwrap(), "abcdef");
    let (job, mut events) = Job::start(request()).unwrap();
    wait_for(|| job.done());
    assert_eq!(events.try_recv(), Err(TryRecvError::Disconnected));
    assert_eq!(job.finish().unwrap(), "abcdef");
    let (job, mut events) = Job::start(Request {
        id: "setup-failure".into(),
        program: tmp.path().join("missing"),
        ..request()
    })
    .unwrap();
    wait_for(|| job.done());
    assert_eq!(events.try_recv(), Err(TryRecvError::Disconnected));
    assert!(job.finish().is_err());
}

#[test]
#[ignore = "requires the local codex-test-server"]
fn codex_setup_reads_models_without_starting_a_conversation() {
    let tmp = tempdir().unwrap();
    fs::write(tmp.path().join("mode"), "desk-read").unwrap();
    let mut entries = crate::profiles::parse("{}").unwrap();
    let codex = entries.iter_mut().find(|p| p.native()).unwrap();
    codex.program = Some(fixture());
    let info = codex.probe(tmp.path(), &Default::default()).unwrap();
    assert!(info.contains("1 个模型") && info.contains("尚未验证登录"));
    let log = fs::read_to_string(tmp.path().join("log")).unwrap();
    assert!(!log.contains("thread/") && !log.contains("turn/"));
}

#[test]
#[ignore = "requires the local codex-test-server"]
fn catalog_and_dispatch_respect_selection_and_usage() {
    use crate::report::{Selection, State};
    let tmp = tempdir().unwrap();
    let path = tmp.path();
    fs::write(path.join("mode"), "desk-read").unwrap();
    let workspace = Workspace::open(path).unwrap();
    let models =
        crate::agent::discover(fixture(), workspace.root.clone(), &Default::default()).unwrap();
    assert_eq!(models.len(), 1);
    assert_eq!(models[0].model, "big");
    assert_eq!(models[0].efforts, ["high"]);
    let log = || fs::read_to_string(path.join("log")).unwrap();
    assert!(!log().contains("thread/"));
    let db = path.join("store");
    let request = |id: &str, level: &str| Request {
        account: None,
        db: db.clone(),
        cwd: workspace.root.clone(),
        // The peer always returns the same native thread. Both successful
        // requests therefore belong to one TurnForge conversation.
        key: workspace.key("models"),
        program: fixture(),
        acp: None,
        servers: vec![],
        environment: Default::default(),
        attachment: None,
        plan: false,
        access: Default::default(),
        input: "inspect".into(),
        id: id.to_string(),
        selection: Some(Selection {
            model: "big".into(),
            effort: Some(level.into()),
        }),
    };
    let (bad, _events) = Job::start(request("invalid", "not-supported")).unwrap();
    wait_for(|| bad.done());
    assert!(bad.finish().is_err());
    assert!(!log().contains("turn/start"));
    assert!(!workspace.load(&db, "models").unwrap().pending);

    for (id, mismatch) in [("valid", false), ("mismatch", true)] {
        if mismatch {
            fs::write(path.join("wrong-selection"), "1").unwrap();
        }
        let (job, _events) = Job::start(request(id, "high")).unwrap();
        wait_for(|| job.done());
        let report = job.progress().report.unwrap();
        assert_eq!(job.finish().unwrap(), "inspect");
        assert_eq!(report.context, Some((25, 200)), "{id}");
        let (scope, usage) = report.usage.unwrap();
        assert_eq!(
            scope,
            if mismatch {
                turnforge::UsageScope::Session
            } else {
                turnforge::UsageScope::Turn
            }
        );
        assert_eq!(usage.total_tokens, Some(500));
        assert_eq!(usage.cached_write_tokens, None);
        assert_eq!(report.model, "big");
        assert_eq!(report.verification_failed, mismatch);
        assert_eq!(report.steps.len(), 2);
        assert_eq!(report.steps[0].state, State::Failed);
        assert_eq!(report.steps[1].state, State::Done);
        assert_eq!(report.steps[1].files, Some(2));
        let saved = workspace.load(&db, "models").unwrap();
        assert_eq!(saved.turns.len(), if mismatch { 2 } else { 1 });
        assert!(!saved.pending);
    }
    assert_eq!(log().matches("thread/resume").count(), 1);
    assert_eq!(log().matches("turn/start").count(), 2);
}

#[test]
fn timeline_drops_raw_output_and_marks_unconfirmed_steps() {
    use crate::report::{Report, State};
    use turnforge::native::ToolEvent;
    let mut report = Report::default();
    let event = |id: usize, files| ToolEvent {
        id: id.to_string(),
        turn_id: Some("turn".into()),
        kind: None,
        name: None,
        server: None,
        state: None,
        details: Default::default(),
        files,
    };
    report.record(event(0, None));
    assert!(report.steps.is_empty());
    for id in 0..70 {
        report.record(event(id, Some(1)));
    }
    report.record(event(69, Some(3)));
    report.finish();
    assert_eq!(report.steps.len(), 64);
    assert_eq!(report.omitted, 6);
    assert_eq!(report.steps.back().unwrap().files, Some(3));
    assert!(report.steps.iter().all(|s| s.state == State::Unconfirmed));
}

#[test]
fn desktop_sources_do_not_import_agent_protocols() {
    let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    for dir in [src.clone(), src.join("agent"), src.join("view")] {
        for file in fs::read_dir(dir).unwrap() {
            let path = file.unwrap().path();
            if path.extension().is_some_and(|ext| ext == "rs") {
                let code = fs::read_to_string(&path).unwrap();
                for dep in ["acp_client", "agent_client_protocol"] {
                    assert!(
                        !code.contains(&format!("{dep}::")),
                        "{} imports {dep}",
                        path.display()
                    );
                }
            }
        }
    }
    // Cargo reports the package name even when a dependency uses an alias.
    let metadata = fixture_command(env!("CARGO"))
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .args(["metadata", "--no-deps", "--format-version", "1", "--frozen"])
        .output()
        .unwrap();
    assert!(
        metadata.status.success(),
        "{}",
        String::from_utf8_lossy(&metadata.stderr)
    );
    let data: serde_json::Value = serde_json::from_slice(&metadata.stdout).unwrap();
    let package = data["packages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == env!("CARGO_PKG_NAME"))
        .unwrap();
    let dependencies = package["dependencies"].as_array().unwrap();
    for dep in dependencies {
        let name = dep["name"].as_str().unwrap();
        assert!(
            !matches!(
                name,
                "acp-client"
                    | "agent-client-protocol"
                    | "agent-client-protocol-schema"
                    | "turnforge-native"
            ),
            "unexpected direct runtime dependency: {name}"
        );
    }
    let runtime = dependencies
        .iter()
        .find(|d| d["name"] == "turnforge")
        .unwrap();
    for feature in ["native", "chord"] {
        assert!(
            runtime["features"]
                .as_array()
                .unwrap()
                .iter()
                .any(|f| f == feature)
        );
    }
}

#[test]
fn task_receipts_are_scoped_read_only_and_do_not_return_message_text() {
    use crate::store::receipt;
    let tmp = tempdir().unwrap();
    let other = tempdir().unwrap();
    let ws = Workspace::open(tmp.path()).unwrap();
    let db = tmp.path().join("test.sqlite");
    let check = |topic, request| receipt(&db, &ws.root, topic, request);
    assert!(check("a", "same").is_err());
    assert!(!db.exists());
    let mut h = Harness::open(&db).unwrap();
    let Start::Ready { ticket, .. } = h
        .begin(&ws.key("a"), "codex-app-server", "same", "private question")
        .unwrap()
    else {
        panic!()
    };
    h.bind(&ticket, "thread").unwrap();
    assert!(check("a", "same").unwrap().contains("请勿直接重发"));
    h.complete(&ticket, "private output").unwrap();
    h.enqueue(&ws.key("b"), "codex-app-server", "same", "queued")
        .unwrap();
    let done = check("a", "same").unwrap();
    assert!(done.contains("已保存"));
    assert!(!done.contains("private"));
    assert!(check("a", "other").unwrap().contains("未找到"));
    assert!(check("b", "same").unwrap().contains("队列"));
    assert!(
        receipt(&db, other.path(), "a", "same")
            .unwrap()
            .contains("未找到")
    );
    assert_eq!(ws.load(&db, "b").unwrap().queued, ["same"]);
    assert_eq!(h.history(&ws.key("a")).unwrap()[0].output, "private output");
}

#[cfg(feature = "ui-tests")]
#[gpui_kit::test]
#[ignore = "requires the local codex-test-server"]
fn explicit_codex_session_opens_before_any_prompt_and_reuses_the_thread(
    cx: &mut gpui_kit::TestAppContext,
) {
    use crate::{AgentPool, Desk, Library, Preferences, view::Tasks};
    use gpui_kit::{AppContext, base::Root, px, size, test::TestWindowExt};
    let tmp = tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let db = root.join("sessions.sqlite");
    fs::write(root.join("mode"), "desk-write").unwrap();
    // Pool state changes wake the GPUI test executor from a real worker thread.
    cx.executor().allow_parking();
    let pool = AgentPool::default();
    let sessions = pool.0.clone();
    cx.update(|cx| {
        gpui_kit::init(cx);
        cx.set_global(Library::load(&db));
        cx.set_global(Preferences::load(&db));
        cx.set_global(Tasks::default());
        cx.set_global(pool);
    });
    let mut desk = None;
    let handle = cx.open_window(size(px(1080.), px(720.)), |w, cx| {
        let view = cx.new(|cx| Desk::new(db.clone(), Some(root.clone()), w, cx));
        desk = Some(view.clone());
        Root::new(view, w, cx)
    });
    let desk = desk.unwrap();
    cx.run_until_parked();
    cx.update_window(handle.into(), |_, w, cx| {
        desk.update(cx, |s, cx| {
            s.agents.all = crate::profiles::parse("{}").unwrap();
            for p in &mut s.agents.all {
                p.program = p.native().then(fixture);
            }
            s.new_session(root.clone(), Some("codex".into()), false, w, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();
    assert!(!root.join("log").exists());
    let key = cx
        .update_window(handle.into(), |_, w, cx| {
            w.render_frame(cx);
            w.click("agent-write", cx);
            w.click("confirm-create", cx);
            let s = desk.read(cx);
            s.workspace.as_ref().unwrap().key(&s.selected)
        })
        .unwrap();
    cx.run_until_parked();
    wait_for(|| sessions.has_warm(&key));
    let log = || fs::read_to_string(root.join("log")).unwrap();
    assert_eq!(log().matches("thread/start").count(), 1);
    assert!(!log().contains("turn/start"));
    let h = Harness::open(&db).unwrap();
    assert!(h.history(&key).unwrap().is_empty() && h.pending(&key).unwrap().is_none());
    cx.update_window(handle.into(), |_, w, cx| {
        desk.update(cx, |s, cx| {
            assert!(s.job.is_none() && s.task_serial.is_none());
            s.input.update(cx, |i, cx| i.set_value("early", w, cx));
            s.send(w, cx);
            assert_eq!(s.status, "正在发送给 Codex");
        });
    })
    .unwrap();
    wait_for(|| {
        cx.run_until_parked();
        cx.update(|cx| desk.read(cx).job.is_none())
    });
    assert_eq!(h.history(&key).unwrap()[0].input, "early");
    assert_eq!(log().matches("initialize\n").count(), 1);
    assert_eq!(log().matches("thread/start").count(), 1);
    assert_eq!(log().matches("turn/start").count(), 1);
    assert_eq!(sessions.stats().hits, 1);
    sessions.shutdown_and_wait(Duration::from_secs(2));
}

#[cfg(feature = "ui-tests")]
#[gpui_kit::test]
#[ignore = "requires the local codex-test-server"]
fn desk_reuses_global_agent_pool_across_turns_and_updates_status(
    cx: &mut gpui_kit::TestAppContext,
) {
    use crate::{
        AgentPool, Desk, Library, Preferences, agent::Activity, turn::launch_status, view::Tasks,
    };
    use gpui_kit::{AppContext, base::Root, px, size};

    let tmp = tempdir().unwrap();
    fs::write(tmp.path().join("mode"), "desk-read").unwrap();
    let workspace = Workspace::open(tmp.path()).unwrap();
    let db = tmp.path().join("sessions.sqlite");
    // Pool state changes wake the GPUI test executor from a real worker thread.
    cx.executor().allow_parking();
    let pool = AgentPool::default();
    let pool_handle = pool.0.clone();

    cx.update(|cx| {
        gpui_kit::init(cx);
        cx.set_global(Library::load(&db));
        cx.set_global(Preferences::load(&db));
        cx.set_global(Tasks::default());
        cx.set_global(pool);
    });

    let mut desk = None;
    let handle = cx.open_window(size(px(1080.), px(720.)), |w, cx| {
        let view = cx.new(|cx| Desk::new(db.clone(), Some(workspace.root.clone()), w, cx));
        desk = Some(view.clone());
        Root::new(view, w, cx)
    });
    let desk = desk.unwrap();
    cx.run_until_parked();

    let topic = cx
        .update_window(handle.into(), |_, _, cx| desk.read(cx).selected.clone())
        .unwrap();
    let key = workspace.key(&topic);
    let make_req = |id: &str, input: &str| Request {
        account: None,
        db: db.clone(),
        cwd: workspace.root.clone(),
        key: key.clone(),
        program: fixture(),
        acp: None,
        servers: vec![],
        environment: Default::default(),
        attachment: None,
        plan: false,
        access: Default::default(),
        selection: None,
        input: input.into(),
        id: id.into(),
    };

    // Before Turn 1: pool is cold -> launch_status displays "正在连接 ...".
    cx.update(|cx| {
        let connection = cx.global::<AgentPool>().0.connection_state(&key);
        assert_eq!(connection, turnforge::native::ConnectionState::Cold);
        assert_eq!(
            launch_status("Codex", Activity::opening(Some(connection))),
            "正在连接 Codex"
        );
        assert_eq!(
            launch_status(
                "Codex",
                Activity::opening(Some(turnforge::native::ConnectionState::Preparing))
            ),
            "等待 Codex 连接就绪"
        );
        assert_eq!(
            launch_status(
                "Codex",
                Activity::opening(Some(turnforge::native::ConnectionState::Sleeping))
            ),
            "正在重新连接 Codex"
        );
    });

    let (job1, _) = Job::start_pooled(make_req("1", "early"), &pool_handle).unwrap();
    wait_for(|| job1.done());
    assert_eq!(job1.finish().unwrap(), "abc");

    // After Turn 1: global AgentPool reports warm for this topic (and cold for siblings).
    cx.update(|cx| {
        let global = &cx.global::<AgentPool>().0;
        assert!(global.has_warm(&key));
        assert!(!global.has_warm(&workspace.key("other-topic")));
        assert_eq!(
            launch_status(
                "Codex",
                Activity::opening(Some(global.connection_state(&key)))
            ),
            "正在发送给 Codex"
        );
        assert_eq!((global.stats().idle, global.stats().misses), (1, 1));
    });

    // Turn 2 hits the warm connection in the same global pool with zero thread/resume.
    let (job2, _) = Job::start_pooled(make_req("2", "second"), &pool_handle).unwrap();
    wait_for(|| job2.done());
    assert_eq!(job2.finish().unwrap(), "second");
    assert_eq!(
        (pool_handle.stats().hits, pool_handle.stats().misses),
        (1, 1)
    );
    let log = fs::read_to_string(tmp.path().join("log")).unwrap();
    assert_eq!(log.matches("initialize\n").count(), 1);
    assert_eq!(log.matches("thread/start").count(), 1);
    assert_eq!(log.matches("thread/resume").count(), 0);
    assert_eq!(log.matches("turn/start").count(), 2);

    pool_handle.shutdown_and_wait(Duration::from_secs(2));
    assert_eq!(pool_handle.stats().idle, 0);
}

#[cfg(feature = "ui-tests")]
#[gpui_kit::test]
fn submit_during_drain_is_scoped_to_the_unchanged_draft(cx: &mut gpui_kit::TestAppContext) {
    use crate::{Desk, Handoff, Library, Preferences, view::Tasks};
    use gpui_kit::{AppContext, base::Root, px, size, test::TestWindowExt};
    let tmp = tempdir().unwrap();
    let db = tmp.path().join("sessions.sqlite");
    let workspace = Workspace::open(tmp.path()).unwrap();
    cx.update(|cx| {
        gpui_kit::init(cx);
        cx.set_global(Library::load(&db));
        cx.set_global(Preferences::load(&db));
        cx.set_global(Tasks::default());
    });
    let mut desk = None;
    let handle = cx.open_window(size(px(890.), px(660.)), |w, cx| {
        let view = cx.new(|cx| Desk::new(db.clone(), Some(workspace.root.clone()), w, cx));
        desk = Some(view.clone());
        Root::new(view, w, cx)
    });
    let desk = desk.unwrap();
    cx.run_until_parked();
    for mode in ["edit", "switch", "unchanged"] {
        cx.update_window(handle.into(), |_, w, cx| {
            desk.update(cx, |s, cx| {
                // No CLI can launch. A forwarded submit opens agent setup.
                s.agents.all.clear();
                s.agents.panel = None;
                s.input.update(cx, |i, cx| i.set_value("继续", w, cx));
                s.reading.finish_after_drain = Some(true);
                s.send(w, cx);
                s.send(w, cx);
                assert!(matches!(s.handoff, Handoff::Submit { .. }));
                match mode {
                    "edit" => s.input.update(cx, |i, cx| i.set_value("继续修改", w, cx)),
                    "switch" => s.select("another-topic".to_owned(), w, cx),
                    _ => {}
                }
            });
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(handle.into(), |_, w, cx| {
            w.render_frame(cx);
            let s = desk.read(cx);
            assert!(matches!(s.handoff, Handoff::Idle), "mode={mode}");
            assert_eq!(s.agents.panel.is_some(), mode == "unchanged");
            if mode == "edit" {
                assert_eq!(s.input.read(cx).value().as_ref(), "继续修改");
            }
        })
        .unwrap();
    }
}

#[cfg(feature = "ui-tests")]
#[gpui_kit::test]
#[ignore = "requires both local test peers"]
fn two_live_sessions_survive_switches_and_reconcile_without_resending(
    cx: &mut gpui_kit::TestAppContext,
) {
    use crate::{Desk, Library, Preferences, view::Tasks};
    use gpui_kit::{AppContext, base::Root, px, size, test::TestWindowExt};
    let tmp = tempdir().unwrap();
    fs::write(tmp.path().join("mode"), "desk-read").unwrap();
    let ws = Workspace::open(tmp.path()).unwrap();
    let db = ws.root.join("sessions.sqlite");
    let pool = crate::agent::SessionPool::new();
    cx.update(|cx| {
        gpui_kit::init(cx);
        cx.set_global(Library::load(&db));
        cx.set_global(Preferences::load(&db));
        cx.set_global(Tasks::default());
    });
    let mut desk = None;
    let handle = cx.open_window(size(px(1050.), px(720.)), |w, cx| {
        let view = cx.new(|cx| Desk::new(db.clone(), Some(ws.root.clone()), w, cx));
        desk = Some(view.clone());
        Root::new(view, w, cx)
    });
    let desk = desk.unwrap();
    cx.run_until_parked();
    // Both peers stay blocked until explicitly interrupted, rather than just
    // simulating a live job by deferring delivery of its completed result.
    // Both test peers lock a file called "alive". Keep their logs separate,
    // but use the same workspace, ledger, pool and Desk window.
    let acp_log = tempdir().unwrap();
    let mut receivers = Vec::new();
    for topic in ["first", "second"] {
        cx.update_window(handle.into(), |_, w, cx| {
            desk.update(cx, |s, cx| s.select(topic.to_owned(), w, cx));
        })
        .unwrap();
        cx.run_until_parked();
        let mut req = if topic == "first" {
            stream_request(&ws)
        } else {
            acp_tests::request(acp_log.path(), topic, "hold", "ok")
        };
        req.cwd = ws.root.clone();
        req.db = db.clone();
        req.key = ws.key(topic);
        req.id = topic.to_owned();
        req.input = "hold".into();
        let (job, events) = Job::start_pooled(req, &pool).unwrap();
        receivers.push(events);
        let mut text = String::new();
        wait_for(|| {
            text.push_str(&job.progress().text);
            text == "ready" || job.done()
        });
        if job.done() {
            panic!("peer {topic} unexpectedly stopped: {:?}", job.finish());
        }
        cx.update_window(handle.into(), |_, w, cx| {
            desk.update(cx, |s, cx| {
                s.job = Some(job);
                s.report_id = topic.to_owned();
                s.question = "hold".into();
                s.task_serial = s.track(cx);
                s.start_reply(false);
                s.append_reply(&text, cx);
                cx.notify();
            });
            w.render_frame(cx);
        })
        .unwrap();
    }
    assert_eq!(pool.stats().active, 2);
    for topic in ["first", "second", "first"] {
        cx.update_window(handle.into(), |_, w, cx| {
            desk.update(cx, |s, cx| {
                s.select(topic.to_owned(), w, cx);
                assert!(!s.loading);
                assert!(!s.job.as_ref().unwrap().done());
                assert_eq!(s.report_id, topic);
                assert_eq!(s.partial, "ready");
            });
            w.render_frame(cx);
        })
        .unwrap();
    }
    for topic in ["first", "second"] {
        cx.update_window(handle.into(), |_, w, cx| {
            desk.update(cx, |s, cx| {
                s.select(topic.to_owned(), w, cx);
                let job = s.job.as_ref().unwrap();
                assert!(!job.done());
                job.cancel();
                wait_for(|| job.done());
                s.finish_turn_for(&(ws.root.clone(), topic.to_owned()), s.task_serial, cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
    }
    let mut ledger = Harness::open(&db).unwrap();
    let Start::Ready { ticket, .. } = ledger
        .begin(
            &ws.key("interrupted"),
            "codex-app-server",
            "interrupted",
            "inspect",
        )
        .unwrap()
    else {
        panic!()
    };
    ledger.bind(&ticket, "thread").unwrap();
    drop(ledger);
    cx.update_window(handle.into(), |_, w, cx| {
        desk.update(cx, |s, cx| s.select("interrupted".into(), w, cx));
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle.into(), |_, w, cx| {
        w.render_frame(cx);
        assert!(desk.read(cx).data.pending);
        assert!(desk.read(cx).job.is_none());
        // A separate owner supplies the final result. Refresh only reads it.
        Harness::open(&db)
            .unwrap()
            .complete(&ticket, "verified")
            .unwrap();
        w.click("refresh-receipt", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update(|cx| {
        let s = desk.read(cx);
        assert!(!s.data.pending);
        assert_eq!(s.data.turns[0].output, "verified");
        assert!(s.job.is_none());
    });
    assert_eq!(
        fs::read_to_string(ws.root.join("log"))
            .unwrap()
            .matches("turn/start")
            .count(),
        1
    );
    assert_eq!(
        fs::read_to_string(acp_log.path().join("events"))
            .unwrap()
            .matches("session/prompt")
            .count(),
        1
    );
}

#[cfg(feature = "ui-tests")]
#[gpui_kit::test]
#[ignore = "requires the local codex-test-server"]
fn desktop_host_exit_preserves_sent_and_queued_without_redelivery(
    cx: &mut gpui_kit::TestAppContext,
) {
    use crate::{Desk, Library, Preferences, view::Tasks};
    use gpui_kit::{AppContext, base::Root, px, size, test::TestWindowExt};
    const CHILD: &str = "FORGEDESK_TEST_EXIT_AFTER_DELIVERY";
    if std::env::var_os(CHILD).is_some() {
        let ws = Workspace::open(&std::env::current_dir().unwrap()).unwrap();
        let mut request = stream_request(&ws);
        request.input = "hold".into();
        let (job, _events) = Job::start(request).unwrap();
        let mut text = String::new();
        wait_for(|| {
            text.push_str(&job.progress().text);
            text == "ready"
        });
        let mut queued = stream_request(&ws);
        queued.id = "next".into();
        queued.input = "queued follow-up".into();
        queued.enqueue().unwrap();
        // Exit the client process with an actual protocol request outstanding.
        // No Job::drop, cancellation or application shutdown handlers run.
        std::process::exit(83);
    }
    let tmp = tempdir().unwrap();
    let ws = Workspace::open(tmp.path()).unwrap();
    let db = ws.root.join("state");
    fs::write(ws.root.join("mode"), "desk-read").unwrap();
    let child = fixture_command(std::env::current_exe().unwrap().to_str().unwrap())
        .current_dir(tmp.path())
        .env(CHILD, "1")
        .env("FORGEDESK_TEST_CODEX", fixture())
        .args([
            "--exact",
            "tests::desktop_host_exit_preserves_sent_and_queued_without_redelivery",
            "--ignored",
        ])
        .output()
        .unwrap();
    assert_eq!(child.status.code(), Some(83), "{child:?}");
    let state = Harness::open(&db)
        .unwrap()
        .status(&ws.key("stream"), "same-request")
        .unwrap();
    assert!(matches!(state, Some(turnforge::State::Sent)));

    cx.update(|cx| {
        gpui_kit::init(cx);
        cx.set_global(Library::load(&db));
        cx.set_global(Preferences::load(&db));
        cx.set_global(Tasks::default());
    });
    let mut desk = None;
    let handle = cx.open_window(size(px(1100.), px(720.)), |w, cx| {
        let view = cx.new(|cx| Desk::new(db.clone(), Some(ws.root.clone()), w, cx));
        desk = Some(view.clone());
        Root::new(view, w, cx)
    });
    let desk = desk.unwrap();
    cx.run_until_parked();
    cx.update_window(handle.into(), |_, w, cx| {
        desk.update(cx, |s, cx| s.select("stream".into(), w, cx));
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle.into(), |_, w, cx| {
        w.render_frame(cx);
        w.click("refresh-receipt", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update(|cx| {
        let s = desk.read(cx);
        assert!(s.data.pending && s.job.is_none() && s.queue.paused);
        assert_eq!(s.data.queued, ["next"]);
        assert!(s.data.turns.is_empty());
    });
    let log = fs::read_to_string(ws.root.join("log")).unwrap();
    assert_eq!(log.matches("turn/start").count(), 1);
    assert!(!log.contains("turn/interrupt"));
}

#[cfg(feature = "ui-tests")]
#[gpui_kit::test]
#[ignore = "requires the local codex-test-server"]
fn detached_turn_survives_client_exit_and_reopened_desk_can_stop(
    cx: &mut gpui_kit::TestAppContext,
) {
    use crate::{Desk, Library, Preferences, view::Tasks, worker};
    use gpui_kit::{AppContext, base::Root, px, size, test::TestWindowExt};
    const CLIENT: &str = "FORGEDESK_TEST_DETACH";
    if let Some(text) = std::env::var_os(CLIENT) {
        let ws = Workspace::open(&std::env::current_dir().unwrap()).unwrap();
        let mut request = stream_request(&ws);
        request.input = text.to_str().unwrap().to_owned();
        request.id = uuid::Uuid::new_v4().to_string();
        let active = worker::launch(request).unwrap();
        assert!(active.running());
        std::process::exit(84);
    }
    let launch = |ws: &Workspace, text: &str| {
        fs::write(ws.root.join("mode"), "desk-read").unwrap();
        let child = fixture_command(std::env::current_exe().unwrap().to_str().unwrap())
            .current_dir(&ws.root)
            .env(CLIENT, text)
            .env("FORGEDESK_TEST_CODEX", fixture())
            .args([
                "--exact",
                "tests::detached_turn_survives_client_exit_and_reopened_desk_can_stop",
                "--ignored",
                "--nocapture",
            ])
            // Wait only for the client. A surviving grandchild can keep
            // captured output handles open on Windows after its parent exits.
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .unwrap();
        assert_eq!(child.code(), Some(84), "{child:?}");
    };
    {
        let tmp = tempdir().unwrap();
        let ws = Workspace::open(tmp.path()).unwrap();
        let db = ws.root.join("state");
        launch(&ws, "stream");
        wait_for(|| worker::Active::find(&db, &ws.root, "stream").is_none());
        let saved = ws.load(&db, "stream").unwrap();
        assert!(!saved.pending);
        assert_eq!(saved.turns.len(), 1);
        assert_eq!(saved.turns[0].output, "abcdef");
        assert_eq!(
            fs::read_to_string(ws.root.join("log"))
                .unwrap()
                .matches("turn/start")
                .count(),
            1
        );
    }
    let tmp = tempdir().unwrap();
    let ws = Workspace::open(tmp.path()).unwrap();
    let db = ws.root.join("state");
    launch(&ws, "hold");
    wait_for(|| fs::read_to_string(ws.root.join("log")).is_ok_and(|s| s.contains("turn/start")));
    let active = worker::Active::find(&db, &ws.root, "stream").unwrap();
    assert!(worker::reserve(&stream_request(&ws)).is_err());
    cx.update(|cx| {
        gpui_kit::init(cx);
        cx.set_global(Library::load(&db));
        cx.set_global(Preferences::load(&db));
        cx.set_global(Tasks::default());
    });
    let mut desk = None;
    let handle = cx.open_window(size(px(1100.), px(720.)), |w, cx| {
        let view = cx.new(|cx| Desk::new(db.clone(), Some(ws.root.clone()), w, cx));
        desk = Some(view.clone());
        Root::new(view, w, cx)
    });
    let desk = desk.unwrap();
    cx.run_until_parked();
    cx.update_window(handle.into(), |_, w, cx| {
        desk.update(cx, |s, cx| s.select("stream".into(), w, cx));
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle.into(), |_, w, cx| {
        w.render_frame(cx);
        assert_eq!(desk.read(cx).data.background.as_ref(), Some(&active));
        assert_eq!(desk.read(cx).partial, "ready");
        assert_eq!(desk.read(cx).question, "hold");
        w.click("stop-background", cx);
        desk.update(cx, |s, cx| {
            s.select("other".into(), w, cx);
            assert!(
                s.sessions
                    .detached_topics(&ws.root)
                    .any(|topic| topic == "stream")
            );
        });
    })
    .unwrap();
    wait_for(|| !active.running());
    cx.dispatcher.advance_clock(Duration::from_secs(1));
    wait_for(|| {
        cx.run_until_parked();
        cx.update(|cx| {
            desk.read(cx)
                .sessions
                .detached_topics(&ws.root)
                .next()
                .is_none()
        })
    });
    cx.update_window(handle.into(), |_, w, cx| {
        desk.update(cx, |s, cx| s.select("stream".into(), w, cx));
    })
    .unwrap();
    cx.run_until_parked();
    cx.update(|cx| assert!(desk.read(cx).data.background.is_none()));
    let log = fs::read_to_string(ws.root.join("log")).unwrap();
    assert_eq!(log.matches("turn/start").count(), 1);
    assert_eq!(log.matches("turn/interrupt").count(), 1);
}

#[test]
fn detached_and_foreground_locks_isolate_sessions_without_blocking_parallel_topics() {
    let tmp = tempdir().unwrap();
    let root = Workspace::open(tmp.path()).unwrap();
    let request = |dir: &str, topic: &str, write: bool| {
        let path = root.root.join(dir);
        fs::create_dir_all(&path).unwrap();
        let ws = Workspace::open(&path).unwrap();
        let mut r = stream_request(&ws);
        r.key = ws.key(topic);
        r.db = root.root.join("state");
        r.access = crate::agent::NativeAccess::restricted(write, false);
        r
    };
    let guard = crate::worker::reserve(&request("project", "topic-a", true)).unwrap();
    // Same workspace + same topic remains exclusively locked.
    assert!(crate::worker::reserve(&request("project", "topic-a", true)).is_err());
    assert!(crate::worker::reserve(&request("project", "topic-a", false)).is_err());
    // Distinct sessions in the same, nested, or parent workspace run freely in parallel.
    assert!(crate::worker::reserve(&request("project", "topic-b", true)).is_ok());
    assert!(crate::worker::reserve(&request("project/src", "topic-a", true)).is_ok());
    assert!(crate::worker::reserve(&request("", "topic-a", true)).is_ok());
    assert!(crate::worker::reserve(&request("other", "topic-a", true)).is_ok());
    drop(guard);
    assert!(crate::worker::reserve(&request("project", "topic-a", true)).is_ok());
}

#[cfg(feature = "ui-tests")]
#[gpui_kit::test]
#[ignore = "requires the local codex-test-server"]
fn background_button_delivers_once_and_automatically_loads_the_receipt(
    cx: &mut gpui_kit::TestAppContext,
) {
    use crate::{Desk, Library, Preferences, view::Tasks};
    use gpui_kit::{AppContext, base::Root, px, size, test::TestWindowExt};
    let tmp = tempdir().unwrap();
    let ws = Workspace::open(tmp.path()).unwrap();
    let db = ws.root.join("state");
    fs::write(ws.root.join("mode"), "desk-read").unwrap();
    cx.update(|cx| {
        gpui_kit::init(cx);
        cx.set_global(Library::load(&db));
        cx.set_global(Preferences::load(&db));
        cx.set_global(Tasks::default());
    });
    let mut desk = None;
    let handle = cx.open_window(size(px(1100.), px(720.)), |w, cx| {
        let view = cx.new(|cx| Desk::new(db.clone(), Some(ws.root.clone()), w, cx));
        desk = Some(view.clone());
        Root::new(view, w, cx)
    });
    let desk = desk.unwrap();
    cx.run_until_parked();
    cx.update_window(handle.into(), |_, w, cx| {
        desk.update(cx, |s, cx| {
            s.agents.all = crate::profiles::parse("{}").unwrap();
            s.agents
                .all
                .iter_mut()
                .find(|p| p.native())
                .unwrap()
                .program = Some(fixture());
            s.select("stream".into(), w, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle.into(), |_, w, cx| {
        desk.update(cx, |s, cx| {
            s.input.update(cx, |i, cx| i.set_value("stream", w, cx));
        });
        w.render_frame(cx);
        w.click("send-background", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update(|cx| {
        let s = desk.read(cx);
        assert!(s.input.read(cx).value().is_empty(), "{:?}", s.notice);
    });
    wait_for(|| {
        cx.dispatcher.advance_clock(Duration::from_millis(500));
        cx.run_until_parked();
        cx.update(|cx| !desk.read(cx).data.turns.is_empty())
    });
    cx.update(|cx| {
        let s = desk.read(cx);
        assert!(!s.data.pending && s.data.background.is_none());
        assert_eq!(s.data.turns.len(), 1);
        assert_eq!(s.data.turns[0].output, "abcdef");
    });
    assert_eq!(
        fs::read_to_string(ws.root.join("log"))
            .unwrap()
            .matches("turn/start")
            .count(),
        1
    );
    let metadata = fs::read_to_string(db.with_file_name("reading.json")).unwrap();
    assert!(
        !metadata.contains("abcdef")
            && !metadata.contains(tmp.path().file_name().unwrap().to_str().unwrap())
    );
}

#[test]
#[ignore = "requires local test peers"]
fn background_reconnect_reads_by_byte_and_never_redelivers() {
    let tmp = tempdir().unwrap();
    let ws = Workspace::open(tmp.path()).unwrap();
    fs::write(ws.root.join("mode"), "desk-read").unwrap();
    let mut request = stream_request(&ws);
    request.id = uuid::Uuid::new_v4().to_string();
    request.input = "hold".into();
    let active = crate::worker::launch(request).unwrap();
    let db = ws.root.join("state");
    wait_for(|| {
        active
            .read(0, true, None)
            .is_ok_and(|v| v.text == "ready" && v.question.as_deref() == Some("hold"))
    });
    let reopened = crate::worker::Active::find(&db, &ws.root, "stream").unwrap();
    assert_eq!(reopened.read(2, false, None).unwrap().text, "ady");
    assert!(reopened.read(5, false, None).unwrap().text.is_empty());
    assert!(reopened.read(6, false, None).is_err());
    assert_eq!(crate::worker::discover(&db).len(), 1);
    reopened.stop().unwrap();
    wait_for(|| !active.running());
    assert_eq!(
        fs::read_to_string(ws.root.join("log"))
            .unwrap()
            .matches("turn/start")
            .count(),
        1
    );
}

#[test]
#[ignore = "requires local test peers"]
fn background_reopened_form_and_competing_approval_are_one_shot() {
    use crate::{
        agent::Card,
        worker::{self, Answer, Status},
    };
    for mode in ["forms", "policy"] {
        let tmp = tempdir().unwrap();
        let text = if mode == "forms" {
            "language?"
        } else {
            r#"{"toolCall":{"toolCallId":"a","title":"run","name":"run","rawInput":{"command":"test"}},"options":[{"name":"Always","optionId":"always","kind":"allow_always"},{"name":"Once","optionId":"yes","kind":"allow_once"},{"name":"No","optionId":"no","kind":"reject_once"}]}"#
        };
        let ws = Workspace::open(tmp.path()).unwrap();
        let request = acp_tests::request(tmp.path(), &uuid::Uuid::new_v4().to_string(), text, mode);
        let db = request.db.clone();
        let original = worker::launch(request).unwrap();
        wait_for(|| original.read(0, true, None).is_ok_and(|u| u.card.is_some()));
        let active = worker::Active::find(&db, &ws.root, "test~peer").unwrap();
        let card = active.read(0, true, None).unwrap().card.unwrap();
        let id = card.id();
        assert!(active.read(0, false, Some(id)).unwrap().card.is_none());
        assert!(
            !active
                .respond(uuid::Uuid::new_v4(), Answer::Permission(true))
                .unwrap()
        );
        let meta = worker::discover(&db);
        assert_eq!(meta.len(), 1);
        assert!(matches!(
            (&card, meta[0].status),
            (Card::Approval(_), Status::Approval) | (Card::Form(_), Status::Form)
        ));
        match card {
            Card::Form(f) => {
                let q = &f.fields[0];
                let values = [(q.id.clone(), q.value("ja".into()).unwrap().unwrap())]
                    .into_iter()
                    .collect();
                assert!(active.respond(id, Answer::Form(Some(values))).unwrap());
            }
            Card::Approval(a) => {
                assert_eq!(a.allow, Some(true));
                let attempts = std::thread::scope(|s| {
                    let one = s.spawn(|| {
                        original
                            .respond(id, Answer::Permission(true))
                            .unwrap_or(false)
                    });
                    let two = active
                        .respond(id, Answer::Permission(true))
                        .unwrap_or(false);
                    usize::from(one.join().unwrap()) + usize::from(two)
                });
                assert_eq!(attempts, 1);
            }
        }
        wait_for(|| !active.running());
        let turns = ws.load(&db, "test~peer").unwrap().turns;
        assert_eq!(turns.len(), 1);
        assert_eq!(
            turns[0].output,
            if mode == "forms" { "accept" } else { "yes" }
        );
        let log = fs::read_to_string(tmp.path().join("events")).unwrap();
        assert_eq!(log.matches("session/prompt").count(), 1);
        assert_eq!(log.matches("answer").count(), 1);
    }
}

#[cfg(feature = "ui-tests")]
#[gpui_kit::test]
#[ignore = "requires local test peers"]
fn background_task_list_discovers_and_approves_after_reopening(cx: &mut gpui_kit::TestAppContext) {
    use crate::{Desk, Library, Preferences, view::Tasks, worker};
    use gpui_kit::{AppContext, base::Root, px, size, test::TestWindowExt};
    let tmp = tempdir().unwrap();
    let ws = Workspace::open(tmp.path()).unwrap();
    let text = r#"{"toolCall":{"toolCallId":"a","title":"run","name":"run","rawInput":{"command":"test"}},"options":[{"name":"Once","optionId":"yes","kind":"allow_once"},{"name":"No","optionId":"no","kind":"reject_once"}]}"#;
    let request = acp_tests::request(
        tmp.path(),
        &uuid::Uuid::new_v4().to_string(),
        text,
        "policy",
    );
    let db = request.db.clone();
    let active = worker::launch(request).unwrap();
    wait_for(|| active.read(0, true, None).is_ok_and(|u| u.card.is_some()));
    cx.update(|cx| {
        gpui_kit::init(cx);
        cx.set_global(Library::load(&db));
        // WinRT can retain an activation sender beyond the lifetime of the GPUI
        // test dispatcher. Test native notifications separately from worker IPC.
        let mut prefs = Preferences::load(&db);
        prefs.mute_notifications = true;
        cx.set_global(prefs);
        cx.set_global(Tasks::default());
        Tasks::watch_detached(db.clone(), cx);
    });
    let mut desk = None;
    let handle = cx.open_window(size(px(1152.), px(768.)), |w, cx| {
        let view = cx.new(|cx| Desk::new(db.clone(), Some(ws.root.clone()), w, cx));
        desk = Some(view.clone());
        Root::new(view, w, cx)
    });
    let desk = desk.unwrap();
    cx.run_until_parked();
    cx.update_window(handle.into(), |_, w, cx| {
        w.render_frame(cx);
        w.click(("running", 1usize), cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle.into(), |_, w, cx| {
        w.render_frame(cx);
        let s = desk.read(cx);
        assert_eq!(s.selected, "test~peer");
        assert_eq!(s.question, text);
        assert!(s.agents.approval.is_some());
        w.click("grant", cx);
    })
    .unwrap();
    cx.run_until_parked();
    wait_for(|| !active.running());
    cx.dispatcher.advance_clock(Duration::from_secs(2));
    cx.run_until_parked();
    cx.update_window(handle.into(), |_, w, cx| {
        w.render_frame(cx);
        assert!(w.try_find("grant").is_none());
        assert!(w.try_find(("running", 1usize)).is_none());
        let s = desk.read(cx);
        assert!(!s.data.pending && s.question.is_empty() && s.partial.is_empty());
        assert_eq!(s.data.turns.len(), 1);
        assert_eq!(s.data.turns[0].output, "yes");
    })
    .unwrap();
    let log = fs::read_to_string(tmp.path().join("events")).unwrap();
    assert_eq!(log.matches("answer").count(), 1);
}

#[cfg(feature = "ui-tests")]
#[gpui_kit::test]
#[ignore = "requires local Codex test peer"]
fn closing_desk_hands_off_live_turn_without_resubmitting(cx: &mut gpui_kit::TestAppContext) {
    use crate::{Desk, Library, Preferences, view::Tasks};
    use gpui_kit::{AppContext, base::Root, px, size, test::TestWindowExt};
    let tmp = tempdir().unwrap();
    fs::write(tmp.path().join("mode"), "desk-read").unwrap();
    let ws = Workspace::open(tmp.path()).unwrap();
    let db = ws.root.join("sessions.sqlite");
    cx.update(|cx| {
        gpui_kit::init(cx);
        cx.set_global(Library::load(&db));
        cx.set_global(Preferences::load(&db));
        cx.set_global(Tasks::default());
    });
    let mut desks = Vec::new();
    for _ in 0..2 {
        let mut desk = None;
        let handle = cx.open_window(size(px(1050.), px(720.)), |w, cx| {
            let view = cx.new(|cx| Desk::new(db.clone(), Some(ws.root.clone()), w, cx));
            desk = Some(view.clone());
            Root::new(view, w, cx)
        });
        desks.push((handle, desk.unwrap()));
        cx.run_until_parked();
    }
    let (source, desk) = desks.remove(0);
    let (target, destination) = desks.remove(0);
    cx.update_window(source.into(), |_, w, cx| {
        desk.update(cx, |s, cx| s.select("live".to_owned(), w, cx));
    })
    .unwrap();
    cx.run_until_parked();
    let mut req = stream_request(&ws);
    req.db = db.clone();
    req.key = ws.key("live");
    req.input = "hold".into();
    let (job, mut events) = Job::start(req).unwrap();
    let mut text = String::new();
    wait_for(|| {
        text.push_str(&job.progress().text);
        text == "ready" || job.done()
    });
    assert!(!job.done());
    // Feed actual notifications from the OS peer on GPUI's deterministic test thread.
    let (tx, rx) = tokio::sync::mpsc::channel(8);
    cx.update_window(source.into(), |_, w, cx| {
        desk.update(cx, |s, cx| {
            s.job = Some(job);
            s.report_id = "same-request".into();
            s.question = "hold".into();
            s.task_serial = s.track(cx);
            s.start_reply(false);
            s.append_reply(&text, cx);
            s.watch_turn(s.current_session_key().unwrap(), s.task_serial, rx, cx);
            s.input
                .update(cx, |i, cx| i.set_value("draft for live", w, cx));
            s.agents.access = crate::agent::NativeAccess::Workspace;
        });
        w.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(source.into(), |_, w, cx| {
        desk.update(cx, |s, cx| {
            assert_eq!(s.prepare_close(cx), crate::view::CloseAction::Close)
        });
        w.remove_window();
    })
    .unwrap();
    drop(desk);
    cx.run_until_parked();
    while events.try_recv().is_ok() {
        tx.try_send(()).unwrap();
    }
    cx.run_until_parked();
    cx.update_window(target.into(), |_, w, cx| {
        assert_eq!(
            cx.global::<Tasks>().active(&ws.root, "live").unwrap().0,
            target.into()
        );
        destination.update(cx, |s, cx| {
            s.select("live".into(), w, cx);
            assert_eq!(s.report_id, "same-request");
            assert_eq!(s.input.read(cx).value().as_ref(), "draft for live");
            assert!(!s.agents.access.writes() && !s.write && s.queue.paused);
            assert!(!s.job.as_ref().unwrap().done());
            assert_eq!(s.partial, "ready");
            // Closing the last window automatically hands off the live turn to BackgroundHost
            // instead of blocking with a stop dialog.
            assert!(s.request_close(w, cx));
        });
        w.remove_window();
    })
    .unwrap();
    drop(destination);
    cx.run_until_parked();
    cx.update(|cx| {
        assert!(cx.windows().is_empty());
        assert!(
            cx.global::<crate::background_host::BackgroundHost>()
                .any_running()
        );
    });
    // Reopening a Desk window re-attaches the live headless session seamlessly.
    let mut reopened = None;
    let handle3 = cx.open_window(size(px(1080.), px(720.)), |w, cx| {
        let view = cx.new(|cx| {
            let mut desk = Desk::new(db.clone(), None, w, cx);
            desk.open_workspace(&ws.root, Some("live".into()), w, cx);
            desk
        });
        reopened = Some(view.clone());
        Root::new(view, w, cx)
    });
    let reopened = reopened.unwrap();
    cx.run_until_parked();
    cx.update_window(handle3.into(), |_, w, cx| {
        reopened.update(cx, |s, cx| {
            assert_eq!(s.report_id, "same-request");
            assert_eq!(s.partial, "ready");
            assert!(s.job.is_some());
            s.cancel_turn(cx);
        });
        wait_for(|| reopened.read(cx).job.as_ref().unwrap().done());
        w.remove_window();
    })
    .unwrap();
    drop(tx);
    cx.run_until_parked();
    cx.update(|cx| {
        assert!(reopened.read(cx).job.is_none());
        assert!(cx.windows().is_empty());
        assert!(cx.global::<Tasks>().active(&ws.root, "live").is_none());
    });
}

// Invoked only by the isolated Windows lifecycle probe. No user data or CLI is opened.
#[cfg(all(windows, feature = "ui-tests"))]
#[test]
fn native_desktop_host() {
    let Some(root) = std::env::var_os("FORGEDESK_PROBE_ROOT") else {
        return;
    };
    let root = std::path::PathBuf::from(root);
    let project = std::env::var_os("FORGEDESK_PROBE_PROJECT").map(std::path::PathBuf::from);
    crate::run_desktop(
        root.join("sessions.sqlite"),
        project,
        None,
        crate::instance::Launch::Normal,
        false,
    )
    .unwrap();
}

#[cfg(all(windows, feature = "ui-tests"))]
#[test]
fn native_approval_preview() {
    use crate::{Desk, Library, Preferences, Workspace, view::Tasks};
    use gpui_kit::AppContext;
    let Some(root) = std::env::var_os("FORGEDESK_PROBE_ROOT") else {
        return;
    };
    let base = std::path::PathBuf::from(root);
    let db = base.join("sessions.sqlite");
    let app = gpui_kit::application().with_assets(gpui_kit::assets::Assets);
    app.run(move |cx| {
        gpui_kit::init(cx);
        cx.set_global(Preferences::load(&db));
        cx.set_global(Library::default());
        cx.set_global(Tasks::default());
        crate::view::theme::install(cx);
        cx.on_window_closed(|cx,_| cx.quit()).detach();
        gpui_kit::open_window(crate::window_options("ForgeDesk", cx),cx,move |w,cx| {
            cx.new(|cx| {
                let mut desk = Desk::new(db,None,w,cx);
                desk.workspace = Some(Workspace::open(&base).unwrap());
                desk.selected = "preview~tf~antigravity".into();
                let details = serde_json::json!({
                    "sessionId":"sample", "toolCall":{"toolCallId":"demo","name":"run_command",
                        "rawInput":{"CommandLine":"Get-ChildItem -Recurse -File -Path Cargo.toml, src, docs, examples | Select-Object FullName, Length",
                            "Cwd":"D:\\rustProject\\forge-desk", "Justification":"查看项目文件列表和大小"}}
                });
                desk.agents.approval = Some(crate::interaction::Approval {
                    id: uuid::Uuid::new_v4(), title:"run_command".into(),
                    details: serde_json::to_string_pretty(&details).unwrap(),
                    allow: Some(true), deny: Some(false),
                    review: Default::default(), respond: Default::default(),
                });
                desk
            })
        }).detach();
    });
}

#[cfg(target_os = "linux")]
#[test]
fn codex_checks_only_the_unresolved_turn_and_never_resubmits() {
    for mode in ["inline", "scoped", "foreign"] {
        let tmp = tempdir().unwrap();
        let ws = Workspace::open(tmp.path()).unwrap();
        let req=retry_request(&ws,&r#"        def event(method,**data):
            send(method=method,params=dict(threadId="saved",turnId="current",**data))
        event("error",willRetry=True,error={"message":"retrying"})
        event("item/agentMessage/delta",itemId="a",delta="临时文本")
        final=dict(id="a",type="agentMessage",text="已校正",phase="final_answer")
        turn=dict(id="current",status="completed")
        if "MODE"=="inline": turn.update(itemsView="full",items=[final])
        send(method="turn/completed",params=dict(threadId="saved",turn=turn))
        continue
    elif method=="thread/items/list":
        assert msg["params"]["turnId"]=="current" and msg["params"]["threadId"]=="saved"
        with open("reads","a") as f: f.write("1")
        send(id=msg["id"],result=dict(data=[dict(turnId="other" if "MODE"=="foreign" else "current",item=final)]))
"#.replace("MODE",mode));
        let db = req.db.clone();
        let topic = req.key.parts()[3].to_owned();
        let job = Job::start(req).unwrap().0;
        wait_for(|| job.done());
        let result = job.finish();
        let snapshot = ws.load(&db, &topic).unwrap();
        if mode == "foreign" {
            assert!(result.is_err());
            assert!(snapshot.pending);
        } else {
            assert_eq!(result.unwrap_or_else(|e| panic!("{mode}: {e}")), "已校正");
            assert_eq!(snapshot.turns[0].output, "已校正");
            assert!(!snapshot.pending);
        }
        assert_eq!(
            fs::read_to_string(tmp.path().join("reads")).unwrap_or_default(),
            if mode == "inline" { "" } else { "1" }
        );
        assert_eq!(
            fs::read_to_string(tmp.path().join("submissions")).unwrap(),
            "1"
        );
    }
}

#[cfg(target_os = "linux")]
#[test]
fn native_access_follows_foreground_and_background_requests() {
    use crate::agent::{NativeAccess, SessionPool};
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempdir().unwrap();
    let ws = Workspace::open(tmp.path()).unwrap();
    let program = tmp.path().join("fake-permissions");
    fs::write(&program,r#"#!/usr/bin/env python3
import json,sys
def send(**data):
    print(json.dumps(data),flush=True)
for line in sys.stdin:
    m=json.loads(line)
    if "id" not in m: continue
    method=m["method"]
    p=m["params"]
    if method=="initialize":
        result={"userAgent":"mock"}
    elif method in ["thread/start","thread/resume"]:
        sandbox=p["sandbox"]
        kind={"read-only":"readOnly","workspace-write":"workspaceWrite","danger-full-access":"dangerFullAccess"}[sandbox]
        policy=p["approvalPolicy"]
        result=dict(thread=dict(id="native"),sandbox=dict(type=kind),model="mock",approvalPolicy=policy)
    elif method=="turn/start":
        assert p["effort"]=="xhigh"
        with open(__file__+".log","a") as log: print(sandbox,policy,file=log)
        send(id=m["id"],result=dict(turn=dict(id="turn")))
        send(method="item/completed",params=dict(threadId="native",turnId="turn",item=dict(type="agentMessage",id="answer",text="ok")))
        send(method="turn/completed",params=dict(threadId="native",turn=dict(id="turn",status="completed")))
        continue
    elif method=="thread/read":result=dict(thread=dict(id="native",model="mock",reasoningEffort="xhigh"))
    elif method=="model/list":
        result=dict(data=[dict(model="mock",supportedReasoningEfforts=[dict(reasoningEffort="xhigh")])])
    else: result=dict(data=[])
    send(id=m["id"],result=result)
"#).unwrap();
    fs::set_permissions(&program, fs::Permissions::from_mode(0o700)).unwrap();
    let profile = crate::profiles::parse("{}")
        .unwrap()
        .into_iter()
        .find(|p| p.native())
        .unwrap();
    let topic = profile.topic();
    let make = |access| {
        let mut r = Request::for_profile(
            &profile,
            program.clone(),
            tmp.path().join("db"),
            &ws,
            &topic,
            uuid::Uuid::new_v4().to_string(),
            "hello".into(),
        );
        r.access = access;
        r.selection = Some(crate::report::Selection {
            model: "mock".into(),
            effort: Some("xhigh".into()),
        });
        r
    };
    let pool = SessionPool::new();
    for access in [
        NativeAccess::Workspace,
        NativeAccess::Full,
        NativeAccess::WorkspaceAsk,
        NativeAccess::ReadOnly,
    ] {
        let (job, _) = Job::start_pooled(make(access), &pool).unwrap();
        wait_for(|| job.done());
        assert_eq!(job.finish().unwrap(), "ok");
    }
    drop(pool);
    let active = crate::worker::launch(make(NativeAccess::Full)).unwrap();
    wait_for(|| !active.running());
    assert_eq!(
        fs::read_to_string(tmp.path().join("fake-permissions.log")).unwrap(),
        "workspace-write never\ndanger-full-access never\nworkspace-write on-request\nread-only never\ndanger-full-access never\n"
    );
}
