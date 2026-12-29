//! Only completed tasks may include a bounded preview of their own question.
use super::*;

fn message(phase: Phase) -> Option<&'static str> {
    Some(match phase {
        Phase::WaitingForApproval => "等待你审批工具调用",
        Phase::WaitingForInput => "需要你补充信息",
        Phase::Completed => "任务已完成",
        Phase::SetupFailed => "任务未能启动",
        Phase::CheckReceipt => "执行结果待核对",
        _ => return None,
    })
}

// A stale OS notification must not match a recycled task number after a restart.
static INSTANCE: std::sync::LazyLock<Uuid> = std::sync::LazyLock::new(Uuid::new_v4);

fn tag(number: usize) -> String {
    format!("{}-{number}", *INSTANCE)
}

pub(super) fn install(cx: &mut App) {
    cx.on_system_notification_response(|response, cx| {
        let Some((instance, id)) = response.tag.rsplit_once('-') else {
            return;
        };
        let Ok(number) = id.parse::<usize>() else {
            return;
        };
        if instance != INSTANCE.to_string() || response.action_id.is_some() {
            return;
        }
        let Some((window, view, info)) = target(number, cx) else {
            return;
        };
        let info = info.clone();
        let completed = cx
            .global::<Tasks>()
            .history
            .iter()
            .any(|r| r.info.number == number && r.phase == Phase::Completed);
        let _ = window.update(cx, |_, w, cx| {
            view.update(cx, |desk, cx| {
                desk.focus_session(&info.root, info.topic.clone(), w, cx);
                if completed
                    && desk.selected == info.topic
                    && desk
                        .workspace
                        .as_ref()
                        .is_some_and(|ws| ws.root == info.root)
                {
                    desk.locate_task(number, info.request, cx);
                }
            });
            w.activate_window();
        });
    });
}

fn preview(input: &str) -> Option<String> {
    let (question, _) = crate::media_cache::parse_question_attachments(input);
    let mut text = String::new();
    let mut space = false;
    let mut count = 0;
    for ch in question.chars() {
        if ch.is_whitespace() {
            space = !text.is_empty();
            continue;
        }
        if ch.is_control() || matches!(ch, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}') {
            continue;
        }
        if count + usize::from(space) >= 80 {
            text.push('…');
            break;
        }
        if space {
            text.push(' ');
            count += 1;
            space = false;
        }
        text.push(ch);
        count += 1;
    }
    (!text.is_empty()).then_some(text)
}

fn completed_preview(db: &Path, info: &Info) -> Option<String> {
    if !db.is_file() {
        return None;
    }
    let key = turnforge::Key::new(
        info.root.to_str()?,
        "local",
        turnforge::Channel::Topic,
        &info.topic,
    );
    let input = turnforge::Harness::open(db)
        .ok()?
        .completed_input(&key, &info.request)
        .ok()??;
    preview(&input)
}

fn deliver(number: usize, text: &str, question: Option<String>, cx: &App) {
    let prefs = cx.global::<Preferences>();
    if prefs.mute_notifications {
        return;
    }
    let body = question
        .filter(|_| !prefs.hide_notification_questions)
        .unwrap_or_else(|| format!("任务 #{number} · 点击返回会话"));
    // XDG notification bodies may be interpreted as markup.
    #[cfg(target_os = "linux")]
    let body = body
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    cx.show_system_notification(SystemNotification {
        tag: tag(number).into(),
        title: text.to_owned().into(),
        body: body.into(),
        actions: Vec::new(),
    });
}

// Resolve live ownership again when a toast is clicked. A task can move to
// another window or enter history while its notification is on screen.
fn target(number: usize, cx: &App) -> Option<(AnyWindowHandle, Entity<Desk>, &Info)> {
    let tasks = cx.global::<Tasks>();
    if let Some(task) = tasks.running.iter().find(|r| r.info.number == number) {
        return Some((task.window, task.desk.upgrade()?, &task.info));
    }
    let info = tasks
        .remote
        .iter()
        .map(|r| &r.info)
        .chain(tasks.history.iter().map(|r| &r.info))
        .find(|info| info.number == number)?;
    let (window, view) = windows::<Desk>(cx).max_by_key(|(_, view)| {
        let s = view.read(cx);
        let local = s.workspace.as_ref().is_some_and(|ws| ws.root == info.root);
        (local, local && s.selected == info.topic)
    })?;
    Some((window, view, info))
}

impl Tasks {
    pub(crate) fn alert(number: Option<usize>, phase: Phase, cx: &mut App) {
        let (Some(number), Some(text)) = (number, message(phase)) else {
            return;
        };
        // Wait for the turn and Tasks updates to release their entity borrows.
        cx.defer(move |cx| {
            if cx.global::<Preferences>().mute_notifications {
                return;
            }
            let Some((window, view, info)) = target(number, cx) else {
                return;
            };
            let desk = view.read(cx);
            let source = (phase == Phase::Completed
                && !cx.global::<Preferences>().hide_notification_questions)
                .then(|| (desk.db.clone(), info.clone()));
            let shown = desk
                .workspace
                .as_ref()
                .is_some_and(|ws| ws.root == info.root)
                && desk.selected == info.topic
                && (desk.transcript_visible()
                    || (phase == Phase::WaitingForInput && desk.form.is_some()));
            let visible = window
                .update(cx, |_, w, _| {
                    if !w.is_window_active() || !w.is_visible() {
                        w.request_attention();
                        return false;
                    }
                    shown
                })
                .unwrap_or(true);
            if visible {
                return;
            }
            if let Some((db, info)) = source {
                let work = cx.background_spawn(async move { completed_preview(&db, &info) });
                cx.spawn(async move |cx| {
                    let question = work.await;
                    cx.update(|cx| deliver(number, text, question, cx));
                })
                .detach();
            } else {
                deliver(number, text, None, cx);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::{Phase, message, preview};
    #[test]
    fn preview_is_single_line_bounded_and_excludes_media_receipts() {
        let input = format!(
            "  第一行\r\n\t 第二行\u{202e}🙂\n\n[附件 · image/png · 8 B · {}]",
            "a".repeat(64)
        );
        assert_eq!(preview(&input).as_deref(), Some("第一行 第二行🙂"));
        assert_eq!(
            preview(&"字".repeat(100)).unwrap(),
            format!("{}…", "字".repeat(80))
        );
        assert_eq!(preview(" \n  "), None);
    }

    #[test]
    fn alert_only_for_user_actions_and_terminal_results() {
        for phase in [
            Phase::Connecting,
            Phase::Executing,
            Phase::Stopping,
            Phase::Cancelled,
            Phase::Replayed,
        ] {
            assert!(message(phase).is_none());
        }
        for phase in [
            Phase::WaitingForApproval,
            Phase::WaitingForInput,
            Phase::Completed,
            Phase::SetupFailed,
            Phase::CheckReceipt,
        ] {
            assert!(message(phase).is_some());
        }
    }
    #[cfg(feature = "ui-tests")]
    #[gpui_kit::test]
    fn completion_uses_the_exact_saved_request_and_respects_privacy(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        use super::{
            Desk, Library, Preferences, Tasks, Uuid, Workspace, install, px, size, worker,
        };
        use gpui_kit::{AppContext, BorrowAppContext, base::Root};
        let dir = tempfile::tempdir().unwrap();
        let ws = Workspace::open(dir.path()).unwrap();
        let db = ws.root.join("test.sqlite");
        let topic = "target~tf~codex";
        let key = ws.key(topic);
        let id = Uuid::new_v4();
        cx.update(|cx| {
            cx.set_app_identity("TurnForge.ForgeDesk", "ForgeDesk");
            gpui_kit::init(cx);
            cx.set_global(Library::default());
            cx.set_global(Preferences::load(&db));
            cx.set_global(Tasks::default());
            install(cx);
        });
        let mut desk = None;
        cx.open_window(size(px(980.), px(700.)), |w, cx| {
            let view = cx.new(|cx| Desk::new(db.clone(), Some(ws.root.clone()), w, cx));
            desk = Some(view.clone());
            Root::new(view, w, cx)
        });
        let desk = desk.unwrap();
        cx.run_until_parked();
        let mut h = turnforge::Harness::open(&db).unwrap();
        let second = id.to_string();
        for (request, question) in [
            ("first", "会话标题"),
            (second.as_str(), "第二轮的问题"),
            ("last", "新一轮的问题"),
        ] {
            let turnforge::Start::Ready { ticket, .. } = h
                .begin(&key, "codex-app-server", request, question)
                .unwrap()
            else {
                panic!()
            };
            h.bind(&ticket, "thread").unwrap();
            h.complete(&ticket, "不要出现在通知中的回复").unwrap();
        }
        cx.update(|cx| {
            cx.update_global::<Tasks, _>(|tasks, cx| {
                tasks.register(
                    worker::Summary {
                        id,
                        root: ws.root.clone(),
                        topic: topic.into(),
                        agent: "Codex".into(),
                        write: false,
                        ask: false,
                        full_access: false,
                        started: 0,
                        activity: Default::default(),
                        status: worker::Status::Running,
                    },
                    cx,
                );
                tasks.reconcile(&[], vec![(id.to_string(), Phase::Completed)], cx);
            });
        });
        cx.run_until_parked();
        let notices = cx.shown_system_notifications();
        assert_eq!(notices.len(), 1);
        assert_eq!(notices[0].title.as_ref(), "任务已完成");
        assert_eq!(notices[0].body.as_ref(), "第二轮的问题");
        cx.update(|cx| {
            cx.global_mut::<Preferences>().hide_notification_questions = true;
            Tasks::alert(Some(1), Phase::Completed, cx);
        });
        cx.run_until_parked();
        let notices = cx.shown_system_notifications();
        assert_eq!(notices.len(), 2);
        assert!(notices[1].body.contains("任务 #1"));
        cx.update(|cx| {
            cx.global_mut::<Preferences>().mute_notifications = true;
            Tasks::alert(Some(1), Phase::Completed, cx);
        });
        cx.run_until_parked();
        assert_eq!(cx.shown_system_notifications().len(), 2);
        cx.simulate_system_notification_response(gpui_kit::SystemNotificationResponse {
            tag: notices[0].tag.clone(),
            action_id: None,
        });
        cx.run_until_parked();
        cx.update(|cx| {
            let desk = desk.read(cx);
            assert_eq!(desk.selected, topic);
            assert_eq!(desk.data.turns[1].request, id.to_string());
        });
    }

    #[cfg(feature = "ui-tests")]
    #[gpui_kit::test]
    fn activation_routes_to_the_session_without_approving(cx: &mut gpui_kit::TestAppContext) {
        use super::{Desk, Library, Preferences, Tasks, Uuid, install, px, size, worker};
        use gpui_kit::{AppContext, BorrowAppContext, base::Root};
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let db = root.join("sessions.sqlite");
        cx.update(|cx| {
            gpui_kit::init(cx);
            cx.set_global(Library::default());
            let mut prefs = Preferences::load(&db);
            prefs.mute_notifications = true;
            cx.set_global(prefs);
            cx.set_global(Tasks::default());
            install(cx);
        });
        let mut desk = None;
        cx.open_window(size(px(980.), px(700.)), |w, cx| {
            let view = cx.new(|cx| Desk::new(db, Some(root.clone()), w, cx));
            desk = Some(view.clone());
            Root::new(view, w, cx)
        });
        let desk = desk.unwrap();
        cx.run_until_parked();
        let topic = "target~tf~codex";
        cx.update(|cx| {
            assert_ne!(desk.read(cx).selected, topic);
            cx.update_global::<Tasks, _>(|tasks, cx| {
                let item = worker::Summary {
                    id: Uuid::new_v4(),
                    root,
                    topic: topic.into(),
                    agent: "Codex".into(),
                    write: false,
                    ask: true,
                    full_access: false,
                    started: 0,
                    activity: Default::default(),
                    status: worker::Status::Approval,
                };
                tasks.register(item.clone(), cx);
                tasks.reconcile(&[item], Vec::new(), cx);
                assert_eq!(tasks.remote.len(), 1);
            });
        });
        cx.simulate_system_notification_response(gpui_kit::SystemNotificationResponse {
            tag: super::tag(1).into(),
            action_id: None,
        });
        cx.run_until_parked();
        cx.update(|cx| {
            assert_eq!(desk.read(cx).selected, topic);
            assert!(!desk.read(cx).agents.access.writes() && !desk.read(cx).agents.auto);
            assert_eq!(
                cx.global::<Tasks>().remote[0].phase,
                Phase::WaitingForApproval
            );
        });
    }
}
