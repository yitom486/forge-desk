use super::{fixture, wait_for};
use crate::{
    agent::{Job, Phase, Request},
    store::Workspace,
};
use std::{fs, path::Path};

pub(super) fn request(path: &Path, id: &str, input: &str, mode: &str) -> Request {
    let program =
        fixture().with_file_name(format!("acp-test-agent{}", std::env::consts::EXE_SUFFIX));
    assert!(program.is_file(), "build both test peers");
    let ws = Workspace::open(path).unwrap();
    let acp = Some(crate::agent::acp::Launch {
        agent: "peer".into(),
        args: vec![ws.scope.clone(), mode.into()],
        ..Default::default()
    });
    Request {
        account: None,
        db: path.join("store"),
        cwd: ws.root.clone(),
        key: ws.key("test~peer"),
        program,
        acp,
        servers: vec![],
        attachment: None,
        plan: false,
        write: false,
        ask: false,
        selection: None,
        input: input.into(),
        id: id.into(),
    }
}
fn start(r: Request) -> Job {
    Job::start(r).unwrap().0
}
fn done(job: Job) -> Result<String, String> {
    wait_for(|| job.done());
    job.finish()
}
#[test]
#[ignore = "requires both local test peers"]
fn acp_stream_restore_replay_and_cancel() {
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path();
    let run = |id, input| start(request(p, id, input, "ok"));
    assert_eq!(done(run("a", "stream")).unwrap(), "abcdef");
    assert_eq!(done(run("a", "stream")).unwrap(), "abcdef");
    assert_eq!(done(run("b", "again")).unwrap(), "你好again");
    let job = run("c", "hold");
    let mut received = String::new();
    wait_for(|| {
        received.push_str(&job.progress().text);
        received == "ready"
    });
    job.cancel();
    assert!(done(job).unwrap_err().contains("已停止"));
    let log = fs::read_to_string(p.join("events")).unwrap();
    assert_eq!(log.matches("session/new").count(), 1);
    assert_eq!(log.matches("session/load").count(), 2);
    assert_eq!(log.matches("session/prompt").count(), 3);
    assert_eq!(log.matches("session/cancel").count(), 1);
    let snap = Workspace::open(p)
        .unwrap()
        .load(&p.join("store"), "test~peer")
        .unwrap();
    assert_eq!(snap.turns.len(), 2);
    assert!(!snap.pending);
}

#[test]
#[ignore = "requires both local test peers"]
fn capability_check_does_not_open_a_conversation() {
    let dir = tempfile::tempdir().unwrap();
    let req = request(dir.path(), "a", "x", "ok");
    assert!(
        crate::agent::acp::probe(req.program, "peer", req.acp.unwrap().args, None, &req.cwd)
            .unwrap()
            .contains("历史加载")
    );
    assert_eq!(
        fs::read_to_string(dir.path().join("events"))
            .unwrap()
            .lines()
            .collect::<Vec<_>>(),
        ["initialize", "eof"]
    );
}
#[test]
#[ignore = "requires both local test peers"]
fn permission_replies_are_scoped_and_never_choose_always() {
    for (auto, confirm, expected) in [
        (true, false, "yes"),
        (false, true, "yes"),
        (false, false, "no"),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let mut r = request(
            dir.path(),
            "1",
            r#"{"toolCall":{"toolCallId":"a","title":"run","name":"run","rawInput":{"command":"test"}},"options":[{"name":"Always","optionId":"always","kind":"allow_always"},{"name":"Once","optionId":"yes","kind":"allow_once"},{"name":"No","optionId":"no","kind":"reject_once"}]}"#,
            "policy",
        );
        r.acp.as_mut().unwrap().auto = auto;
        let j = start(r);
        if !auto {
            let mut card = None;
            wait_for(|| {
                card = j.progress().approval;
                card.is_some()
            });
            let card = card.unwrap();
            assert_eq!(card.title, "run");
            assert!(card.details.contains("command"));
            card.respond
                .send(if confirm { card.allow } else { card.deny })
                .unwrap();
        }
        assert_eq!(done(j).unwrap(), expected);
    }
}
#[test]
#[ignore = "requires both local test peers"]
fn changing_the_agent_cannot_reuse_a_bound_thread() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path();
    done(start(request(p, "first", "a", "ok"))).unwrap();
    assert!(done(start(request(p, "second", "b", "legacy"))).is_err());
    assert_eq!(
        fs::read_to_string(p.join("events"))
            .unwrap()
            .matches("session/prompt")
            .count(),
        1
    );
}
#[test]
#[ignore = "requires both local test peers"]
fn configuration_and_tool_events_are_confirmed() {
    use crate::{agent::acp::Choice, report::State};
    let dir = tempfile::tempdir().unwrap();
    let mut req = request(dir.path(), "req", "x", "controls");
    req.acp.as_mut().unwrap().selection = vec![
        Choice::Select("llm".into(), "big".into()),
        Choice::Select("depth".into(), "high".into()),
    ];
    let job = start(req);
    wait_for(|| job.done());
    let p = job.progress();
    let report = p.report.unwrap();
    assert_eq!(report.context, Some((20, 128)));
    assert_eq!(report.steps.len(), 1);
    assert_eq!(report.steps[0].state, State::Done);
    assert_eq!(p.controls.unwrap().groups[0].label, "Model");
    done(job).unwrap();
    let mut req = request(dir.path(), "bad", "y", "controls");
    req.acp.as_mut().unwrap().selection = vec![Choice::Select("llm".into(), "big".into())];
    assert!(done(start(req)).is_err());
    let log = fs::read_to_string(dir.path().join("events")).unwrap();
    assert_eq!(log.matches("session/prompt").count(), 1);
    assert_eq!(log.matches("session/set_config_option").count(), 3);
}
#[test]
#[ignore = "requires both local test peers"]
fn mode_and_mcp_servers_are_negotiated() {
    use crate::agent::acp::Choice;
    use turnforge::native::mcp::{McpServer, McpServerStdio};
    for (mode, method) in [
        ("legacy", "session/set_mode"),
        ("dual", "session/set_config_option"),
        ("life-mcp", "session/new"),
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let mut r = request(tmp.path(), "1", "hello", mode);
        if mode == "life-mcp" {
            r.servers.push(McpServer::Stdio(McpServerStdio::new(
                "math",
                r.program.clone(),
            )));
        } else {
            r.acp
                .as_mut()
                .unwrap()
                .selection
                .push(Choice::Mode("plan".into()));
        }
        done(start(r)).unwrap();
        let log = fs::read_to_string(tmp.path().join("events")).unwrap();
        assert!(log.contains(method));
    }
}

#[test]
#[ignore = "requires both local test peers"]
fn refusal_is_distinct_from_interrupted_delivery() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path();
    let refusal = done(start(request(p, "1", "refuse", "ok"))).unwrap();
    assert!(refusal.contains("TurnForge") && refusal.contains("拒绝"));
    assert_eq!(
        done(start(request(p, "2", "next", "ok"))).unwrap(),
        "你好next"
    );
    assert!(done(start(request(p, "3", "disconnect", "ok"))).is_err());
    assert!(done(start(request(p, "4", "retry", "ok"))).is_err());
    assert_eq!(
        fs::read_to_string(p.join("events"))
            .unwrap()
            .matches("session/prompt")
            .count(),
        3
    );
}
#[test]
#[ignore = "requires both local test peers"]
fn cancelling_during_review_closes_the_prompt() {
    for (mode, input, confirmed) in [
        (
            "review-cancel",
            r#"{"toolCall":{"toolCallId":"a","title":"test"},"options":[{"name":"Once","optionId":"yes","kind":"allow_once"}]}"#,
            true,
        ),
        // This peer answers refusal before acknowledging cancellation.
        ("ok", "permission", false),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let j = start(request(dir.path(), "1", input, mode));
        let mut card = None;
        wait_for(|| {
            card = j.progress().approval;
            card.is_some()
        });
        let observer = j.observer();
        assert_eq!(observer.snapshot(), Phase::WaitingForApproval);
        j.cancel();
        let message = done(j).unwrap_err();
        assert_eq!(
            observer.snapshot(),
            if confirmed {
                Phase::Cancelled
            } else {
                Phase::CheckReceipt
            }
        );
        assert_eq!(message.contains("已停止"), confirmed, "{message}");
        assert_eq!(
            Workspace::open(dir.path())
                .unwrap()
                .load(&dir.path().join("store"), "test~peer")
                .unwrap()
                .pending,
            !confirmed
        );
        assert!(card.unwrap().respond.send(Some(true)).is_err());
    }
}

#[test]
#[ignore = "requires both local test peers"]
fn durable_fifo_survives_restart_and_never_dispatches_the_wrong_head() {
    use crate::agent::dispatch::{enqueue, identity};
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path();
    let entry = |id| request(p, id, "", "ok");
    let r = entry("a");
    let runtime = identity(&r.program, "peer", &r.acp.as_ref().unwrap().args);
    for id in ["a", "b", "b", "c"] {
        enqueue(&r.db, &r.key, &runtime, id, id).unwrap();
    }
    let snapshot = || {
        Workspace::open(p)
            .unwrap()
            .load(&r.db, "test~peer")
            .unwrap()
    };
    assert_eq!(snapshot().queued, ["a", "b", "c"]);
    assert!(!snapshot().pending);
    let next = |id| Job::launch(entry(id), true).unwrap().0;
    assert!(done(next("b")).is_err());
    assert!(!p.join("events").exists());
    assert_eq!(done(next("a")).unwrap(), "你好a");
    turnforge::Harness::open(&r.db)
        .unwrap()
        .cancel_queued(&r.key, "b")
        .unwrap();
    assert!(done(next("b")).is_err());
    assert_eq!(snapshot().queued, ["c"]);
    assert_eq!(done(next("c")).unwrap(), "你好c");
    assert!(snapshot().queued.is_empty());
    assert_eq!(snapshot().turns.len(), 2);
    assert_eq!(
        fs::read_to_string(p.join("events"))
            .unwrap()
            .matches("session/prompt")
            .count(),
        2
    );
}
#[test]
#[ignore = "requires both local test peers"]
fn codex_steering_stays_in_one_turn() {
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path();
    let mut r = request(p, "one", "hold", "ok");
    r.acp = None;
    r.program = fixture();
    fs::write(p.join("mode"), "desk-read").unwrap();
    let j = start(r);
    let mut text = String::new();
    wait_for(|| {
        text.push_str(&j.progress().text);
        text == "ready"
    });
    let s = j.steering.clone().unwrap();
    let io = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    io.block_on(s.steer("clarify")).unwrap();
    assert_eq!(done(j).unwrap(), "readycontinued");
    assert!(io.block_on(s.steer("late")).is_err());
    let log = fs::read_to_string(p.join("log")).unwrap();
    assert_eq!(log.matches("turn/steer").count(), 1);
    assert_eq!(log.matches("turn/start").count(), 1);
}

#[cfg(feature = "ui-tests")]
#[gpui_kit::test]
#[ignore = "requires both local test peers"]
fn acp_controls_and_cards_round_trip_in_the_window(cx: &mut gpui_kit::TestAppContext) {
    use crate::{Desk, Library, Preferences, interaction::Choice, view::Tasks};
    use gpui_kit::{AppContext, base::Root, px, size, test::TestWindowExt};

    let dir = tempfile::tempdir().unwrap();
    let config = request(dir.path(), "options", "x", "controls");
    let db = dir.path().join("sessions.sqlite");
    cx.update(|cx| {
        gpui_kit::init(cx);
        cx.set_global(Library::load(&db));
        cx.set_global(Preferences::load(&db));
        cx.set_global(Tasks::default());
    });
    let mut desk = None;
    let handle = cx.open_window(size(px(870.), px(630.)), |w, cx| {
        let view = cx.new(|cx| Desk::new(db, Some(config.cwd.clone()), w, cx));
        desk = Some(view.clone());
        Root::new(view, w, cx)
    });
    let desk = desk.unwrap();
    cx.run_until_parked();
    let program = config.program.clone();
    let job = start(config);
    wait_for(|| job.done());
    cx.update_window(handle.into(), |_, w, cx| {
        desk.update(cx, |s, cx| {
            s.agents.all = crate::profiles::parse("{}").unwrap();
            let profile = s
                .agents
                .all
                .iter_mut()
                .find(|p| p.id == "opencode")
                .unwrap();
            profile.program = Some(program);
            s.selected = profile.topic();
            s.agents.controls = job.progress().controls.unwrap();
            cx.notify();
        });
        w.render_frame(cx);
        w.click("acp-settings", cx);
        w.render_frame(cx);
        w.click(("opt", 2usize), cx);
        assert!(desk.read(cx).agents.choices == [Choice::Select("llm".into(), "big".into())]);
        w.click("back", cx);
    })
    .unwrap();
    done(job).unwrap();

    let permission = r#"{"toolCall":{"toolCallId":"a","title":"run"},"options":[{"name":"Once","optionId":"yes","kind":"allow_once"},{"name":"No","optionId":"no","kind":"reject_once"}]}"#;
    for (mode, prompt, expected) in [
        ("policy", permission, "yes"),
        ("forms", "language?", "decline"),
    ] {
        let workspace = tempfile::tempdir().unwrap();
        let job = start(request(workspace.path(), "one", prompt, mode));
        cx.update_window(handle.into(), |_, w, cx| {
            desk.update(cx, |s, cx| {
                s.job = Some(job);
                wait_for(|| {
                    s.apply_progress(cx);
                    s.form.is_some() || s.agents.approval.is_some()
                });
            });
            w.render_frame(cx);
            if mode == "policy" {
                assert!(w.find("deny").visible());
                w.click("grant", cx);
            } else {
                w.click("submit-form", cx);
                w.render_frame(cx);
                assert!(
                    desk.read(cx).form.is_some(),
                    "required field must block empty submission"
                );
                w.click("decline-form", cx);
            }
            let job = desk.update(cx, |s, _| s.job.take().unwrap());
            assert_eq!(done(job).unwrap(), expected);
        })
        .unwrap();
    }
}

#[test]
#[ignore = "requires both local test peers"]
fn even_auto_mode_requires_explicit_form_answers() {
    for (allow, expected) in [(true, "accept"), (false, "decline")] {
        let dir = tempfile::tempdir().unwrap();
        let mut r = request(dir.path(), "f", "language?", "forms");
        r.acp.as_mut().unwrap().auto = true;
        let j = start(r);
        let mut form = None;
        wait_for(|| {
            form = j.progress().form;
            form.is_some()
        });
        let f = form.unwrap();
        assert_eq!(f.fields.len(), 1);
        let q = &f.fields[0];
        assert!(q.value("".into()).is_err());
        let response = allow.then(|| {
            [(q.id.clone(), q.value("ja".into()).unwrap().unwrap())]
                .into_iter()
                .collect()
        });
        assert!(f.reply.send(response).is_ok());
        assert_eq!(done(j).unwrap(), expected);
    }
}

#[test]
#[ignore = "requires both local test peers"]
fn media_is_a_typed_snapshot_and_unsupported_agents_get_no_prompt() {
    use crate::attachment::Attachment;
    use serde_json::Value;
    for mode in ["media", "links", "codex"] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path();
        let file = path.join("sample.wav");
        fs::write(&file, b"RIFF\x04\0\0\0WAVE").unwrap();
        let mut req = request(path, "one", "listen", mode);
        req.attachment = Some(crate::attachment::Attachments(vec![
            Attachment::read(&file).unwrap(),
        ]));
        if mode == "media" {
            let img = path.join("other.png");
            fs::write(&img, b"\x89PNG\r\n\x1a\n").unwrap();
            req.attachment
                .as_mut()
                .unwrap()
                .push(Attachment::read(&img).unwrap())
                .unwrap();
        }
        fs::write(&file, "overwritten").unwrap();
        if mode == "codex" {
            req.acp = None;
            req.program = fixture();
            fs::write(path.join("mode"), "desk-read").unwrap();
        }
        let result = done(start(req));
        let ws = Workspace::open(path).unwrap();
        let snapshot = ws.load(&path.join("store"), "test~peer").unwrap();
        assert!(!snapshot.pending);
        if mode == "codex" {
            assert!(result.unwrap_err().contains("附件"));
            assert!(snapshot.turns.is_empty());
            assert!(
                !fs::read_to_string(path.join("log"))
                    .unwrap()
                    .contains("turn/start")
            );
            continue;
        }
        if mode == "links" {
            assert!(result.unwrap_err().contains("附件"));
            assert!(snapshot.turns.is_empty());
            assert!(
                !fs::read_to_string(path.join("events"))
                    .unwrap()
                    .contains("session/prompt")
            );
            continue;
        }
        let raw = result.unwrap();
        let data: Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(data.as_array().unwrap().len(), 3);
        assert_eq!(data[2]["type"], "image");
        assert_eq!(data[2]["mimeType"], "image/png");
        assert!(snapshot.turns[0].input.contains("image/png"));
        assert_eq!(data[0]["text"], "listen");
        assert_eq!(data[1]["type"], "audio");
        assert_eq!(data[1]["data"], "UklGRgQAAABXQVZF");
        assert_eq!(data[1]["mimeType"], "audio/wav");
        assert!(snapshot.turns[0].input.contains("audio/wav"));
        assert!(!snapshot.turns[0].input.contains("UklGRg"));
        assert!(!snapshot.turns[0].input.contains("sample.wav"));
    }
}

#[test]
#[ignore = "requires the local codex-test-server"]
fn codex_converts_ordered_blocks_to_native_image_input() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path();
    let file = path.join("screen.png");
    fs::write(path.join("mode"), "media").unwrap();
    fs::write(&file, b"\x89PNG\r\n\x1a\n").unwrap();
    let media = crate::attachment::Attachment::read(&file).unwrap();
    // The locked peer's media mode asserts the default on-request policy.
    // Keep the real desktop policy at Never (covered by desk-read/desk-write).
    use turnforge::{
        Harness,
        native::{Agent, Scope, Submission, codex},
    };
    let mut config = codex::Config::default();
    config.program = fixture();
    let key = Workspace::open(path).unwrap().key("image");
    let db = path.join("test.sqlite");
    let job = Agent::codex(Scope::Account("fixture"), config)
        .unwrap()
        .start(
            move || Harness::open(db),
            key,
            "screen".into(),
            Submission::Attachments {
                text: "read".into(),
                attachments: vec![media.snapshot.clone(), media.snapshot],
            },
            |_| {},
        )
        .unwrap();
    assert!(job.steering.is_none());
    let out = job.wait().unwrap().output;
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&out).unwrap(),
        serde_json::json!([
            {"type":"text","text":"read"},
            {"type":"image","url":"data:image/png;base64,iVBORw0KGgo="},
            {"type":"image","url":"data:image/png;base64,iVBORw0KGgo="}
        ])
    );
}

#[test]
#[ignore = "requires both local test peers"]
fn turnforge_isolated_interactions() {
    use turnforge::{Harness, State};
    // Both peers return the same native session ID and get the same request ID.
    let root = tempfile::tempdir().unwrap();
    let db = root.path().join("shared.sqlite");
    let workspace_a = tempfile::tempdir().unwrap();
    let workspace_b = tempfile::tempdir().unwrap();
    let mut a = request(
        workspace_a.path(),
        "shared",
        r#"{"toolCall":{"toolCallId":"x","title":"test"},"options":[{"name":"Once","optionId":"yes","kind":"allow_once"}]}"#,
        "review-cancel",
    );
    let mut b = request(workspace_b.path(), "shared", "language?", "forms");
    a.db = db.clone();
    b.db = db.clone();
    let (key_a, key_b) = (a.key.clone(), b.key.clone());
    let review = start(a);
    let mut card = None;
    wait_for(|| {
        card = review.progress().approval;
        card.is_some()
    });
    let answer = start(b);
    let mut form = None;
    wait_for(|| {
        form = answer.progress().form;
        form.is_some()
    });
    let form = form.unwrap();
    review.cancel();
    assert!(done(review).unwrap_err().contains("已停止"));
    assert!(card.unwrap().respond.send(Some(true)).is_err());
    let q = &form.fields[0];
    let value = q.value("ja".into()).unwrap().unwrap();
    assert!(
        form.reply
            .send(Some([(q.id.clone(), value)].into_iter().collect()))
            .is_ok()
    );
    assert_eq!(done(answer).unwrap(), "accept");
    let h = Harness::open(&db).unwrap();
    assert_eq!(h.status(&key_a, "shared").unwrap(), Some(State::Cancelled));
    assert!(h.history(&key_a).unwrap().is_empty());
    let history = h.history(&key_b).unwrap();
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].input, "language?");
    assert_eq!(history[0].output, "accept");
    for path in [workspace_a.path(), workspace_b.path()] {
        assert_eq!(
            fs::read_to_string(path.join("events"))
                .unwrap()
                .matches("session/prompt")
                .count(),
            1
        );
    }
}

#[test]
#[ignore = "requires both local test peers"]
fn account_scoped_queue_and_replay_use_the_same_native_identity() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path();
    let make = |account: &str, id: &str, input: &str| {
        let mut req = request(path, id, input, "ok");
        req.account = Some(account.into());
        req.key = Workspace::open(path).unwrap().key("example~tf~peer");
        req
    };
    let first = make("alice/store", "one", "hello");
    first.enqueue().unwrap();
    let wrong = make("bob/store", "one", "");
    assert!(done(Job::launch(wrong, true).unwrap().0).is_err());
    assert!(!path.join("events").exists());
    let correct = make("alice/store", "one", "");
    assert_eq!(
        done(Job::launch(correct, true).unwrap().0).unwrap(),
        "你好hello"
    );
    let before = fs::read(path.join("events")).unwrap();
    assert!(done(start(make("bob/store", "one", "hello"))).is_err());
    let replay = start(make("alice/store", "one", "hello"));
    wait_for(|| replay.done());
    assert!(replay.progress().report.is_none());
    assert_eq!(done(replay).unwrap(), "你好hello");
    assert_eq!(fs::read(path.join("events")).unwrap(), before);
}

#[test]
#[ignore = "requires both local test peers"]
fn closing_a_view_still_drains_cancellation_and_expires_its_reply() {
    let tmp = tempfile::tempdir().unwrap();
    let req = request(
        tmp.path(),
        "drop",
        r#"{"toolCall":{"toolCallId":"a","title":"run"},"options":[{"name":"Once","optionId":"yes","kind":"allow_once"}]}"#,
        "review-cancel",
    );
    let db = req.db.clone();
    let key = req.key.clone();
    let (job, mut events) = Job::start(req).unwrap();
    let mut card = None;
    wait_for(|| {
        card = job.progress().approval;
        card.is_some()
    });
    let observer = job.observer();
    drop(job);
    wait_for(|| {
        matches!(
            events.try_recv(),
            Err(tokio::sync::mpsc::error::TryRecvError::Disconnected)
        )
    });
    assert!(card.unwrap().respond.send(Some(true)).is_err());
    assert_eq!(observer.snapshot(), Phase::Cancelled);
    let h = turnforge::Harness::open(&db).unwrap();
    assert_eq!(
        h.status(&key, "drop").unwrap(),
        Some(turnforge::State::Cancelled)
    );
    assert!(h.history(&key).unwrap().is_empty());
}

#[tokio::test]
#[ignore = "requires both local test peers"]
async fn chord_windows_can_leave_lag_and_observe_silent_replay() {
    use std::time::Duration;
    use tokio::time::timeout;
    let tmp = tempfile::tempdir().unwrap();
    let run = || start(request(tmp.path(), "one", "language?", "forms"));
    let job = run();
    let mut live = job.observer();
    let mut slow = live.clone();
    let mut form = None;
    wait_for(|| {
        form = job.progress().form;
        form.is_some()
    });
    let limit = Duration::from_secs(2);
    assert_eq!(live.snapshot(), Phase::WaitingForInput);
    assert_eq!(
        timeout(limit, live.changed()).await.unwrap().unwrap(),
        Phase::WaitingForInput
    );
    drop(live);
    assert!(form.unwrap().reply.send(None).is_ok());
    assert_eq!(done(job).unwrap(), "decline");
    assert_eq!(
        timeout(limit, slow.changed()).await.unwrap().unwrap(),
        Phase::Completed
    );
    assert!(timeout(limit, slow.changed()).await.unwrap().is_err());
    assert_eq!(slow.snapshot(), Phase::Completed);

    let events = || fs::read(tmp.path().join("events")).unwrap();
    let before = events();
    let replay = run();
    let observer = replay.observer();
    assert_eq!(done(replay).unwrap(), "decline");
    assert_eq!(observer.snapshot(), Phase::Replayed);
    assert_eq!(events(), before);
}

#[test]
#[ignore = "requires both local test peers"]
fn pooled_codex_and_acp_skip_cold_start_and_preserve_safety() {
    use crate::agent::{PoolConfig, SessionPool};
    use std::time::Duration;

    // 1. Codex multi-turn warm reuse + steering + replay + config switch.
    let codex_dir = tempfile::tempdir().unwrap();
    let cp = codex_dir.path();
    fs::write(cp.join("mode"), "desk-read").unwrap();
    let pool = SessionPool::new();
    let codex_req = |id: &str, input: &str, write: bool| {
        let mut r = request(cp, id, input, "ok");
        r.acp = None;
        r.program = fixture();
        r.write = write;
        r
    };
    assert_eq!(
        done(
            Job::start_pooled(codex_req("1", "early", false), &pool)
                .unwrap()
                .0
        )
        .unwrap(),
        "abc"
    );
    // Silent replay leaves the warm connection intact.
    assert_eq!(
        done(
            Job::start_pooled(codex_req("1", "early", false), &pool)
                .unwrap()
                .0
        )
        .unwrap(),
        "abc"
    );
    // Turn 2 reuses the warm process and supports in-turn steering.
    let j = Job::start_pooled(codex_req("2", "hold", false), &pool)
        .unwrap()
        .0;
    let mut text = String::new();
    wait_for(|| {
        text.push_str(&j.progress().text);
        text == "ready"
    });
    let s = j.steering.clone().unwrap();
    let io = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    io.block_on(s.steer("clarify")).unwrap();
    assert_eq!(done(j).unwrap(), "readycontinued");
    // Turn 3 reuses the warm process again.
    assert_eq!(
        done(
            Job::start_pooled(codex_req("3", "third", false), &pool)
                .unwrap()
                .0
        )
        .unwrap(),
        "third"
    );
    let log = fs::read_to_string(cp.join("log")).unwrap();
    assert_eq!(log.matches("initialize\n").count(), 1);
    assert_eq!(log.matches("thread/start").count(), 1);
    assert_eq!(log.matches("thread/resume").count(), 0);
    assert_eq!(log.matches("turn/start").count(), 3);
    assert_eq!(pool.stats().hits, 2);

    // Changing write permission cleanly disconnects the warm process before reopening.
    fs::write(cp.join("mode"), "desk-write").unwrap();
    assert_eq!(
        done(
            Job::start_pooled(codex_req("4", "write-ok", true), &pool)
                .unwrap()
                .0
        )
        .unwrap(),
        "write-ok"
    );
    let log = fs::read_to_string(cp.join("log")).unwrap();
    assert_eq!(log.matches("initialize\n").count(), 2);
    assert_eq!(log.matches("thread/resume").count(), 1);
    pool.shutdown_and_wait(Duration::from_secs(2));

    // 2. ACP multi-turn warm reuse with consecutive per-turn approvals + idle TTL expiry.
    let acp_dir = tempfile::tempdir().unwrap();
    let ap = acp_dir.path();
    let acp_pool = SessionPool::with_config(PoolConfig {
        idle_timeout: Duration::from_millis(200),
        max_idle: 4,
    });
    let prompt = r#"{"toolCall":{"toolCallId":"a","title":"run","name":"run","rawInput":{"command":"test"}},"options":[{"name":"Always","optionId":"always","kind":"allow_always"},{"name":"Once","optionId":"yes","kind":"allow_once"},{"name":"No","optionId":"no","kind":"reject_once"}]}"#;
    for (id, confirm, expected) in [("1", true, "yes"), ("2", false, "no")] {
        let j = Job::start_pooled(request(ap, id, prompt, "policy"), &acp_pool)
            .unwrap()
            .0;
        let mut card = None;
        wait_for(|| {
            card = j.progress().approval;
            card.is_some()
        });
        let card = card.unwrap();
        card.respond
            .send(if confirm { card.allow } else { card.deny })
            .unwrap();
        assert_eq!(done(j).unwrap(), expected);
    }
    let log = fs::read_to_string(ap.join("events")).unwrap();
    assert_eq!(log.matches("initialize").count(), 1);
    assert_eq!(log.matches("session/new").count(), 1);
    assert_eq!(log.matches("session/load").count(), 0);
    assert_eq!(log.matches("session/prompt").count(), 2);
    assert_eq!(acp_pool.stats().hits, 1);

    // Wait for automatic idle reclamation and confirm clean shutdown.
    wait_for(|| acp_pool.stats().idle == 0);
    assert!(acp_pool.stats().evictions >= 1);
    acp_pool.shutdown_and_wait(Duration::from_secs(2));
}
