//! Automatic silent check & download -> user-confirmed restart. Only the last
//! short rename/launch transaction runs on the UI thread after a fresh idle check.
mod feed;
#[cfg(any(windows, test))]
pub(crate) mod install;
#[cfg(target_os = "linux")]
pub(crate) mod linux;
use crate::{Preferences, restart};
use gpui_kit::*;
use std::time::{Duration, Instant};
use uuid::Uuid;

const STARTUP_CHECK_DELAY: Duration = Duration::from_secs(3);
const RECHECK_INTERVAL: Duration = Duration::from_secs(6 * 3600);

#[derive(Default)]
pub(crate) enum State {
    #[default]
    Idle,
    Checking,
    Current,
    Available(Box<feed::Release>),
    Downloading(String),
    Ready {
        staged: feed::Staged,
        blocked: Option<String>,
        schedule: Option<Uuid>,
    },
    Verifying,
    #[cfg(target_os = "linux")]
    Installed {
        version: String,
        reason: &'static str,
    },
    Failed(String),
    Disabled,
}
impl Global for State {}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Action {
    Check,
    Download,
    Restart,
    Schedule,
    CancelSchedule,
}

impl State {
    pub(crate) fn version(&self) -> Option<&str> {
        match self {
            Self::Ready { staged, .. } => Some(&staged.version),
            Self::Available(release) => Some(&release.version),
            #[cfg(target_os = "linux")]
            Self::Installed { version: v, .. } => Some(v),
            _ => None,
        }
    }

    pub(crate) fn schedule_button(&self) -> Option<(Action, &'static str)> {
        match self {
            Self::Ready { schedule: None, .. } => Some((Action::Schedule, "空闲后更新")),
            Self::Ready {
                schedule: Some(_), ..
            } => Some((Action::CancelSchedule, "取消预约")),
            _ => None,
        }
    }

    pub(crate) fn sidebar(&self) -> Option<(String, Option<Action>, String)> {
        let (status, action) = self.label();
        let title = match self {
            Self::Ready {
                schedule: Some(_), ..
            } => "已预约 · 取消更新预约".into(),
            Self::Ready {
                staged, blocked, ..
            } => format!(
                "{} {}",
                if blocked.is_some() {
                    "待更新"
                } else {
                    "更新至"
                },
                staged.version
            ),
            Self::Downloading(_) | Self::Verifying => status.clone(),
            Self::Available(r) => format!("下载 {}", r.version),
            #[cfg(target_os = "linux")]
            Self::Installed { version: v, .. } => format!("重启至 {v}"),
            Self::Failed(_) => "更新失败 · 重试".into(),
            _ => return None,
        };
        Some((title, action.map(|a| a.0), status))
    }

    pub(crate) fn label(&self) -> (String, Option<(Action, &'static str)>) {
        let check = Some((Action::Check, "检查更新"));
        match self {
            Self::Disabled => ("本地构建 · 未启用在线更新".into(), None),
            Self::Idle => (
                if feed::channel() == "preview" {
                    "预览通道"
                } else {
                    "稳定通道"
                }
                .into(),
                check,
            ),
            Self::Checking => ("正在检查更新…".into(), None),
            Self::Current => ("已是最新版本".into(), check),
            Self::Available(release) => (
                format!("发现新版本 {}", release.version),
                Some((Action::Download, "下载更新")),
            ),
            Self::Downloading(progress) => (progress.clone(), None),
            Self::Ready {
                staged,
                blocked,
                schedule,
            } => {
                let scheduled = schedule.is_some();
                let label = if scheduled {
                    "已预约更新"
                } else if staged.incremental {
                    "增量已就绪"
                } else {
                    "完整包已就绪"
                };
                let mut status = format!("{} · {label}", staged.version);
                if let Some(reason) = blocked {
                    status.push_str(if scheduled {
                        " · "
                    } else {
                        " · 上次未重启，"
                    });
                    status.push_str(reason);
                }
                (
                    status,
                    Some(if scheduled {
                        (Action::CancelSchedule, "取消预约")
                    } else {
                        (Action::Restart, "重启并更新")
                    }),
                )
            }
            Self::Verifying => (
                if cfg!(windows) {
                    "正在核对程序文件…"
                } else {
                    "正在校验安装包，请在系统中授权安装…"
                }
                .into(),
                None,
            ),
            #[cfg(target_os = "linux")]
            Self::Installed { version: v, reason } => (
                format!("{v} 已安装 · {reason}"),
                Some((Action::Restart, "重启应用")),
            ),
            Self::Failed(reason) => (reason.clone(), check),
        }
    }
}

pub(crate) fn init(cx: &mut App, watching: bool) {
    if watching || !feed::CONFIGURED {
        cx.set_global(State::Disabled);
        return;
    }
    cx.set_global(State::Idle);

    cx.spawn(async |cx| {
        cx.background_executor().timer(STARTUP_CHECK_DELAY).await;
        loop {
            cx.update(|cx| {
                if !cx.global::<Preferences>().disable_auto_updates
                    && matches!(
                        cx.global::<State>(),
                        State::Idle | State::Current | State::Failed(_)
                    )
                {
                    check_and_stage(cx);
                }
            });
            cx.background_executor().timer(RECHECK_INTERVAL).await;
        }
    })
    .detach();
}

fn check_and_stage(cx: &mut App) {
    cx.set_global(State::Checking);
    cx.spawn(async |cx| {
        let found = cx.background_spawn(async { feed::check() }).await;
        cx.update(|cx| match found {
            Ok(Some(release)) if !cx.global::<Preferences>().disable_auto_updates => {
                download(release, cx)
            }
            Ok(Some(release)) => cx.set_global(State::Available(Box::new(release))),
            Ok(None) => cx.set_global(State::Current),
            Err(e) => cx.set_global(State::Failed(e.to_string())),
        });
    })
    .detach();
}

fn progress_label(n: u64, total: u64, attempt: u8, delta: bool, time: Duration) -> String {
    let kind = if delta { "增量" } else { "完整包" };
    let mut text = format!("{kind} {}%", 100 * n / total.max(1));
    if attempt > 1 {
        text.push_str(&format!(" · 第 {attempt} 次尝试"));
    }
    if n >= total {
        text.push_str(" · 校验中");
    } else if n > 0 && time.as_millis() >= 200 {
        let speed = n as f64 / time.as_secs_f64();
        let eta = ((total - n) as f64 / speed).ceil() as u64;
        text.push_str(&format!(" · {:.1} MiB/s · 约 {eta}s", speed / 1048576.));
    }
    text
}

fn download(release: feed::Release, cx: &mut App) {
    cx.set_global(State::Downloading(format!("正在下载 {}…", release.version)));
    let (send, mut events) = tokio::sync::watch::channel(String::new());
    let task = cx.background_spawn(async move {
        let mut start = Instant::now();
        let mut last = start;
        feed::download(release, |n, total, attempt, delta| {
            if n == 0 {
                start = Instant::now();
            }
            if n == 0 || n == total || last.elapsed() >= Duration::from_millis(350) {
                last = Instant::now();
                send.send_replace(progress_label(n, total, attempt, delta, start.elapsed()));
            }
        })
    });
    cx.spawn(async move |cx| {
        while events.changed().await.is_ok() {
            let text = events.borrow_and_update().clone();
            cx.update(|cx| cx.set_global(State::Downloading(text)));
        }
        let result = task.await;
        cx.update(|cx| {
            cx.set_global(match result {
                Ok(staged) => State::Ready {
                    staged,
                    blocked: None,
                    schedule: None,
                },
                Err(e) => State::Failed(e.to_string()),
            })
        });
    })
    .detach();
}

pub(crate) fn run(action: Action, window: &Window, cx: &mut App) {
    if !feed::CONFIGURED {
        return;
    }
    let state = cx.global::<State>();
    if state.label().1.map(|a| a.0) != Some(action)
        && state.schedule_button().map(|a| a.0) != Some(action)
    {
        return;
    }
    match action {
        Action::Check => check_and_stage(cx),
        Action::Download => {
            if let State::Available(release) = state {
                download(*release.clone(), cx);
            }
        }
        Action::Restart => {
            let window = window.window_handle();
            cx.defer(move |cx| {
                try_restart(None, cx);
                show_restart_blocker(window, cx);
            });
        }
        Action::CancelSchedule | Action::Schedule => {
            let id = (action == Action::Schedule).then(Uuid::new_v4);
            cx.update_global::<State, _>(|state, _| {
                if let State::Ready {
                    schedule, blocked, ..
                } = state
                {
                    *schedule = id;
                    *blocked = None;
                }
            });
            if let Some(token) = id {
                cx.spawn(async move |cx| {
                    loop {
                        cx.background_executor().timer(Duration::from_secs(3)).await;
                        if !cx.update(|cx| try_restart(Some(token), cx)) {
                            break;
                        }
                    }
                })
                .detach();
            }
        }
    }
}

// Manual clicks always get feedback, even when the reason hasn't changed.
// Scheduled probes only update the persistent status.
fn show_restart_blocker(window: AnyWindowHandle, cx: &mut App) {
    use gpui_kit::component::{
        WindowExt as _,
        notification::{Notification, NotificationDelivery},
    };
    let reason = match cx.global::<State>() {
        State::Ready {
            blocked: Some(reason),
            ..
        } => reason.clone(),
        #[cfg(target_os = "linux")]
        State::Installed { reason, .. } => reason.to_string(),
        _ => return,
    };
    let _ = window.update(cx, |_, w, cx| {
        w.push_notification(
            Notification::warning(reason)
                .title("暂时无法重启")
                .delivery(NotificationDelivery::InApp)
                .id::<State>(),
            cx,
        );
    });
}

// Return true only while the exact same user-requested schedule is waiting.
fn try_restart(token: Option<Uuid>, cx: &mut App) -> bool {
    match cx.global::<State>() {
        State::Ready { schedule, .. } if *schedule == token => {}
        #[cfg(target_os = "linux")]
        State::Installed { .. } if token.is_none() => {
            match restart::check(cx, true) {
                Ok(resume) => match linux::restart(resume) {
                    Ok(()) => cx.quit(),
                    Err(e) => cx.set_global(State::Failed(e.to_string())),
                },
                Err(reason) => cx.set_global(State::Installed {
                    version: cx.global::<State>().version().unwrap().to_owned(),
                    reason,
                }),
            }
            return false;
        }
        _ => return false,
    }
    if let Err(reason) = restart::check(cx, true) {
        if matches!(cx.global::<State>(),State::Ready{blocked,..} if blocked.as_deref()!=Some(reason))
        {
            cx.update_global::<State, _>(|s, _| {
                if let State::Ready { blocked, .. } = s {
                    *blocked = Some(reason.to_owned());
                }
            });
        }
        return token.is_some();
    }
    let State::Ready { staged, .. } =
        cx.update_global::<State, _>(|s, _| std::mem::replace(s, State::Verifying))
    else {
        return false;
    };
    cx.spawn(async move |cx| {
        #[cfg(target_os = "linux")]
        {
            let (result, staged) = cx
                .background_spawn(async move { (linux::install(&staged), staged) })
                .await;
            cx.update(|cx| match result {
                Err(e) => cx.set_global(State::Failed(e.to_string())),
                Ok(linux::Outcome::Cancelled) => cx.set_global(State::Ready {
                    staged,
                    blocked: Some("已取消授权，可重新安装".into()),
                    schedule: None,
                }),
                Ok(linux::Outcome::Installed) => match restart::check(cx, true) {
                    Ok(resume) => match linux::restart(resume) {
                        Ok(()) => cx.quit(),
                        Err(e) => cx.set_global(State::Failed(e.to_string())),
                    },
                    Err(reason) => cx.set_global(State::Installed {
                        version: staged.version,
                        reason,
                    }),
                },
            });
        }
        #[cfg(windows)]
        {
            let prepared = cx
                .background_spawn(async move {
                    let exe = std::env::current_exe()?;
                    install::prepare(staged, &exe).map(|p| (exe, p))
                })
                .await;
            cx.update(|cx| {
                let result = prepared.and_then(|(exe, prepared)| {
                    let resume = restart::check(cx, true).map_err(anyhow::Error::msg)?;
                    prepared.launch(&exe, resume)
                });
                match result {
                    Ok(()) => cx.quit(),
                    Err(e) => cx.set_global(State::Failed(e.to_string())),
                }
            });
        }
    })
    .detach();
    false
}

#[cfg(test)]
mod tests {
    use super::{Action, State};
    #[cfg(feature = "ui-tests")]
    fn test_package() -> super::feed::Staged {
        super::feed::Staged {
            version: "99.0.0".into(),
            incremental: false,
            path: tempfile::NamedTempFile::new().unwrap().into_temp_path(),
            base: String::new(),
            expected: String::new(),
            expires: u64::MAX,
            #[cfg(target_os = "linux")]
            proof: Vec::new(),
        }
    }

    #[cfg(feature = "ui-tests")]
    #[gpui_kit::test]
    fn restart_keeps_sent_receipt_and_review_never_redispatches(cx: &mut gpui_kit::TestAppContext) {
        use crate::{
            Desk, Library, Preferences, Workspace, restart,
            view::{PendingAction, Tasks},
        };
        use gpui_kit::{AppContext, base::Root, px, size, test::TestWindowExt};
        use turnforge::{Harness, Start};
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("sessions.sqlite");
        let ws = Workspace::open(dir.path()).unwrap();
        let key = ws.key("stuck");
        {
            let mut ledger = Harness::open(&db).unwrap();
            let Start::Ready { ticket, .. } = ledger
                .begin(&key, "codex-app-server", "req", "why")
                .unwrap()
            else {
                panic!()
            };
            ledger.bind(&ticket, "thread").unwrap();
        }
        cx.update(|cx| {
            gpui_kit::init(cx);
            cx.set_global(Library::load(&db));
            cx.set_global(Preferences::load(&db));
            cx.set_global(Tasks::default());
            cx.set_global(State::Ready {
                staged: test_package(),
                blocked: None,
                schedule: None,
            });
        });
        let mut desk = None;
        let handle = cx.open_window(size(px(880.), px(630.)), |w, cx| {
            let view = cx.new(|cx| Desk::new(db.clone(), Some(ws.root.clone()), w, cx));
            desk = Some(view.clone());
            Root::new(view, w, cx)
        });
        let desk = desk.unwrap();
        cx.run_until_parked();
        cx.update_window(handle.into(), |_, w, cx| {
            desk.update(cx, |s, cx| s.select("stuck".into(), w, cx));
        })
        .unwrap();
        cx.run_until_parked();
        cx.update(|cx| {
            let expected = restart::Resume(Some((ws.root.clone(), "stuck".into())));
            assert_eq!(restart::check(cx, true), Ok(expected));
            assert!(restart::check(cx, false).is_err());
            desk.update(cx, |s, cx| {
                s.workspace_panel = true;
                s.report_id = "req".into();
                s.question = "why".into();
                cx.notify();
            });
            assert!(restart::check(cx, true).is_ok());
            desk.update(cx, |s, _| s.pending_action = PendingAction::Resolving);
            assert!(restart::check(cx, true).is_err());
            desk.update(cx, |s, _| {
                s.pending_action = PendingAction::ConfirmAbandon("req".into())
            });
            assert!(restart::check(cx, true).is_err());
            desk.update(cx, |s, _| {
                s.pending_action = PendingAction::Idle;
                s.data.pending_info.as_mut().unwrap().dispatched = false;
            });
            assert!(restart::check(cx, true).is_err());
            desk.update(cx, |s, _| {
                s.data.pending_info.as_mut().unwrap().dispatched = true;
                s.report_id = "other".into();
            });
            assert!(restart::check(cx, true).is_err());
            desk.update(cx, |s, _| {
                s.report_id = "req".into();
                s.partial = "not yet saved".into();
            });
            assert!(!super::try_restart(None, cx));
            assert!(cx.global::<State>().label().0.contains("未保存的回复"));
            for _ in 0..2 {
                super::show_restart_blocker(handle.into(), cx);
                cx.update_window(handle.into(), |_, w, cx| {
                    use gpui_kit::component::WindowExt as _;
                    assert_eq!(w.notifications(cx).len(), 1);
                    w.clear_notifications(cx);
                })
                .unwrap();
            }
        });
        cx.update_window(handle.into(), |_, w, cx| {
            w.render_frame(cx);
            let status = w.find("update-status").bounds();
            for id in ["update-review-receipt", "update-action", "schedule-update"] {
                let node = w.find(id);
                assert!(
                    node.visible()
                        && node.bounds().top() >= status.bottom()
                        && node.bounds().bottom() <= px(630.)
                        && node.bounds().right() <= px(880.),
                    "{id} {:?} {status:?}",
                    node.bounds()
                );
            }
            w.click("update-review-receipt", cx);
            w.render_frame(cx);
            assert!(w.find("refresh-receipt").visible());
            assert!(!desk.read(cx).workspace_panel);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(handle.into(), |_, w, cx| {
            desk.update(cx, |s, cx| s.select("idle".into(), w, cx));
        })
        .unwrap();
        cx.run_until_parked();
        cx.update(|cx| {
            assert!(restart::check(cx, true).unwrap_err().contains("其他会话"));
        });
        cx.update_window(handle.into(), |_, w, cx| {
            w.render_frame(cx);
            w.click("preferences", cx);
            w.render_frame(cx);
            w.click("update-review-receipt", cx);
            w.render_frame(cx);
            assert_eq!(desk.read(cx).selected, "stuck");
            assert!(w.find("refresh-receipt").visible());
        })
        .unwrap();
        crate::checkpoint::save(
            &db,
            &ws.root,
            "stuck",
            crate::checkpoint::LiveCheckpoint {
                request_id: "req".into(),
                partial: "not yet saved".into(),
                ..Default::default()
            },
        );
        cx.update_window(handle.into(), |_, w, cx| {
            w.click("refresh-receipt", cx);
        })
        .unwrap();
        cx.run_until_parked();
        for topic in ["idle", "stuck"] {
            cx.update_window(handle.into(), |_, w, cx| {
                desk.update(cx, |s, cx| s.select(topic.into(), w, cx));
            })
            .unwrap();
            cx.run_until_parked();
            cx.update(|cx| {
                assert_eq!(desk.read(cx).selected, topic);
                assert!(restart::check(cx, true).is_ok());
            });
        }
        cx.update(|cx| assert!(desk.read(cx).recovered_checkpoint.is_some()));
        let reopened = ws.load(&db, "stuck").unwrap();
        assert!(reopened.pending);
        assert_eq!(reopened.pending_info.unwrap().request, "req");
        assert!(reopened.queued.is_empty() && reopened.turns.is_empty());
        assert_eq!(
            Harness::open(&db).unwrap().status(&key, "req").unwrap(),
            Some(turnforge::State::Sent)
        );
    }

    #[cfg(feature = "ui-tests")]
    #[gpui_kit::test]
    fn scheduled_restart_stays_blocked_and_cancellation_invalidates_timer(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        use gpui_kit::BorrowAppContext;
        let token = uuid::Uuid::new_v4();
        cx.update(|cx| {
            cx.set_global(State::Ready {
                staged: test_package(),
                blocked: None,
                schedule: Some(token),
            });
            assert!(super::try_restart(Some(token), cx));
            assert_eq!(
                cx.global::<State>().label().1.unwrap().0,
                Action::CancelSchedule
            );
            assert!(matches!(
                cx.global::<State>(),
                State::Ready {
                    blocked: Some(_),
                    ..
                }
            ));
            cx.update_global::<State, _>(|state, _| {
                if let State::Ready { schedule, .. } = state {
                    *schedule = None;
                }
            });
            assert!(!super::try_restart(Some(token), cx));
            assert_eq!(cx.global::<State>().label().1.unwrap().0, Action::Restart);
        });
    }

    #[test]
    fn progress_includes_stage_and_estimate() {
        use std::time::Duration;
        let label = super::progress_label(1048576, 4194304, 2, false, Duration::from_secs(1));
        assert!(label.contains("25%") && label.contains("1.0 MiB/s") && label.contains("约 3s"));
        assert!(super::progress_label(32, 32, 1, true, Duration::ZERO).contains("校验中"));
    }

    #[test]
    fn busy_or_disabled_states_decline_repeated_actions() {
        for state in [
            State::Checking,
            State::Downloading(String::new()),
            State::Verifying,
            State::Disabled,
        ] {
            assert!(state.label().1.is_none());
        }
        assert_eq!(State::Idle.label().1.unwrap().0, Action::Check);
        assert_eq!(
            State::Failed("离线".into()).label().1.unwrap().0,
            Action::Check
        );
    }
}
