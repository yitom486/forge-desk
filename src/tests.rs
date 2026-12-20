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

#[test]
#[ignore = "requires the local codex-test-server"]
fn slow_consumer_keeps_all_chunks_and_silent_replay_closes() {
    use tokio::sync::mpsc::error::TryRecvError;
    let tmp = tempdir().unwrap();
    fs::write(tmp.path().join("mode"), "desk-read").unwrap();
    let workspace = Workspace::open(tmp.path()).unwrap();
    let request = || Request {
        account: None,
        db: tmp.path().join("state"),
        cwd: workspace.root.clone(),
        key: workspace.key("stream"),
        program: fixture(),
        acp: None,
        servers: vec![],
        attachment: None,
        plan: false,
        write: false,
        selection: None,
        input: "stream".into(),
        id: "same-request".into(),
    };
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
    let metadata = std::process::Command::new(env!("CARGO"))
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
