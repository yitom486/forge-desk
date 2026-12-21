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
            attachment: None,
            plan: false,
            write,
            ask: false,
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
            attachment: None,
            plan: false,
            write: false,
            ask,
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
        attachment: None,
        plan: false,
        write: false,
        ask: false,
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
        attachment: None,
        plan: false,
        write: false,
        ask: false,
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
    cx.update_window(handle.into(), |_, w, cx| {
        desk.update(cx, |s, cx| {
            s.job = Some(job);
            s.question = "stream".into();
            s.report_id = "same-request".into();
            s.status = "正在连接 Codex".into();
            s.start_reply(false);
            assert_eq!(s.progress_label(), "正在连接 Codex");
            cx.notify();
        });
        w.render_frame(cx);
        assert!(w.find("stream-follow").visible());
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
        w.click("stream-follow", cx);
        w.render_frame(cx);
        assert!(w.find("stream-resume").visible());
        assert!(w.try_find("stream-follow").is_none());
        w.click("stream-resume", cx);
        w.render_frame(cx);
        assert!(w.find("stream-follow").visible());
        assert!(w.try_find("stream-resume").is_none());
    })
    .unwrap();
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
        // Closing the table row and flushing commits the complete byte-identical reply.
        let tail = " |\n| --- | --- |\n";
        let full = format!("{burst}{tail}");
        desk.update(cx, |s, cx| {
            s.append_reply(tail, cx);
            s.flush_revealed(cx);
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
    let info = codex.probe(tmp.path()).unwrap();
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
    let models = crate::agent::discover(fixture(), workspace.root.clone()).unwrap();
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
        attachment: None,
        plan: false,
        write: false,
        ask: false,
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
fn desk_reuses_global_agent_pool_across_turns_and_updates_status(
    cx: &mut gpui_kit::TestAppContext,
) {
    use crate::{AgentPool, Desk, Library, Preferences, turn::launch_status, view::Tasks};
    use gpui_kit::{AppContext, base::Root, px, size};

    let tmp = tempdir().unwrap();
    fs::write(tmp.path().join("mode"), "desk-read").unwrap();
    let workspace = Workspace::open(tmp.path()).unwrap();
    let db = tmp.path().join("sessions.sqlite");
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
        attachment: None,
        plan: false,
        write: false,
        ask: false,
        selection: None,
        input: input.into(),
        id: id.into(),
    };

    // Before Turn 1: pool is cold -> launch_status displays "正在连接 ...".
    cx.update(|cx| {
        let warm = cx.global::<AgentPool>().0.has_warm(&key);
        assert!(!warm);
        assert_eq!(launch_status("Codex", warm), "正在连接 Codex");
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
            launch_status("Codex", global.has_warm(&key)),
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
