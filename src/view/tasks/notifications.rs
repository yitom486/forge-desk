//! Only the task number and a fixed message leave the app.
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

#[cfg(windows)]
struct Activations(tokio::sync::mpsc::UnboundedSender<usize>);
#[cfg(windows)]
impl Global for Activations {}

#[cfg(windows)]
pub(super) fn install(cx: &mut App) {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    cx.set_global(Activations(tx));
    cx.spawn(async move |cx| {
        while let Some(number) = rx.recv().await {
            cx.update(|cx| {
                let Some((window, view, info)) = target(number, cx) else {
                    return;
                };
                let root = info.root.clone();
                let topic = info.topic.clone();
                let _ = window.update(cx, |_, w, cx| {
                    view.update(cx, |desk, cx| desk.focus_session(&root, topic, w, cx));
                    w.activate_window();
                });
            });
        }
    })
    .detach();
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
            #[cfg(windows)]
            if let Some(channel) = cx.try_global::<Activations>() {
                let tx = channel.0.clone();
                cx.background_spawn(async move {
                    if let Err(e) = show(number, text, tx) {
                        eprintln!("ForgeDesk notification failed: {e}");
                    }
                })
                .detach();
            }
            #[cfg(not(windows))]
            let _ = text;
        });
    }
}

#[cfg(windows)]
fn show(
    number: usize,
    text: &'static str,
    tx: tokio::sync::mpsc::UnboundedSender<usize>,
) -> winrt_toast_reborn::Result<()> {
    use winrt_toast_reborn::{Toast, ToastManager, register};
    const APP: &str = "TurnForge.ForgeDesk";
    static REGISTERED: std::sync::OnceLock<()> = std::sync::OnceLock::new();
    if REGISTERED.get().is_none() {
        register(APP, "ForgeDesk", None)?;
        let _ = REGISTERED.set(());
    }
    let mut toast = Toast::new();
    toast
        .text1(text)
        .text2(format!("任务 #{number} · 点击返回会话"))
        .group("tasks")
        .tag(format!("{number:x}"));
    ToastManager::new(APP)
        .on_activated(None, move |_| {
            let _ = tx.send(number);
        })
        .show(&toast)
}

#[cfg(test)]
mod tests {
    #[cfg(windows)]
    use super::show;
    use super::{Phase, message};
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
    #[cfg(windows)]
    #[test]
    fn native_notification_smoke() {
        if std::env::var_os("FORGEDESK_TEST_TOAST").is_none() {
            return;
        }
        let (tx, _) = tokio::sync::mpsc::unbounded_channel();
        show(0, "ForgeDesk 系统通知测试", tx).unwrap();
    }

    #[cfg(all(windows, feature = "ui-tests"))]
    #[gpui_kit::test]
    fn activation_routes_to_the_session_without_approving(cx: &mut gpui_kit::TestAppContext) {
        use super::{
            Activations, Desk, Library, Preferences, Tasks, Uuid, install, px, size, worker,
        };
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
                    started: 0,
                    status: worker::Status::Approval,
                };
                tasks.register(item.clone(), cx);
                tasks.reconcile(&[item], Vec::new(), cx);
                assert_eq!(tasks.remote.len(), 1);
            });
            cx.global::<Activations>().0.send(1).unwrap();
        });
        cx.run_until_parked();
        cx.update(|cx| {
            assert_eq!(desk.read(cx).selected, topic);
            assert!(!desk.read(cx).agent_write && !desk.read(cx).agents.auto);
            assert_eq!(
                cx.global::<Tasks>().remote[0].phase,
                Phase::WaitingForApproval
            );
        });
    }
}
