//! Automatic silent check & download -> user-confirmed restart. Only the last
//! short rename/launch transaction runs on the UI thread after a fresh idle check.
mod feed;
mod install;
use crate::{Preferences, restart};
use gpui_kit::*;
use std::{process::Command, time::Duration};

const STARTUP_CHECK_DELAY: Duration = Duration::from_secs(3);
const RECHECK_INTERVAL: Duration = Duration::from_secs(6 * 3600);

#[derive(Default)]
pub(crate) enum State {
    #[default]
    Idle,
    Checking,
    Current,
    Available(Box<feed::Release>),
    Downloading,
    Ready {
        staged: feed::Staged,
        blocked: bool,
    },
    Verifying,
    Failed(String),
    Disabled,
}
impl Global for State {}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Action {
    Check,
    Download,
    Restart,
}

impl State {
    pub(crate) fn ready_version(&self) -> Option<(&str, bool)> {
        match self {
            Self::Ready { staged, blocked } => Some((&staged.version, *blocked)),
            _ => None,
        }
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
            Self::Downloading => ("正在下载并校验…".into(), None),
            Self::Ready { staged, blocked } => (
                if *blocked {
                    "请保存编辑、结束任务并关闭其他窗口".into()
                } else {
                    format!(
                        "{} 已就绪 · {}",
                        staged.version,
                        if staged.incremental {
                            "增量更新"
                        } else {
                            "完整更新"
                        }
                    )
                },
                Some((Action::Restart, "重启并更新")),
            ),
            Self::Verifying => ("正在核对程序文件…".into(), None),
            Self::Failed(reason) => (reason.clone(), check),
        }
    }
}

fn cleanup_previous_backups() {
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let Some(dir) = exe.parent() else {
        return;
    };
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(text) = name.to_str() else {
            continue;
        };
        if text.starts_with("forge-desk.previous-") && text.ends_with(".exe") {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

pub(crate) fn init(cx: &mut App, watching: bool) {
    if watching || !feed::CONFIGURED {
        cx.set_global(State::Disabled);
        return;
    }
    cx.set_global(State::Idle);
    cx.background_spawn(async { cleanup_previous_backups() })
        .detach();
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
                    check_and_stage(cx, true);
                }
            });
            cx.background_executor().timer(RECHECK_INTERVAL).await;
        }
    })
    .detach();
}

fn check_and_stage(cx: &mut App, silent: bool) {
    cx.set_global(State::Checking);
    cx.spawn(async move |cx| {
        let found = cx.background_spawn(async { feed::check() }).await;
        match found {
            Ok(Some(release)) => {
                let auto_download =
                    cx.update(|cx| !cx.global::<Preferences>().disable_auto_updates);
                if auto_download {
                    cx.update(|cx| cx.set_global(State::Downloading));
                    let staged = cx
                        .background_spawn(async move { feed::download(release) })
                        .await;
                    let next = match staged {
                        Ok(staged) => State::Ready {
                            staged,
                            blocked: false,
                        },
                        Err(_) if silent => State::Idle,
                        Err(e) => State::Failed(e.to_string()),
                    };
                    cx.update(|cx| cx.set_global(next));
                } else {
                    cx.update(|cx| cx.set_global(State::Available(Box::new(release))));
                }
            }
            Ok(None) => {
                cx.update(|cx| cx.set_global(State::Current));
            }
            Err(_) if silent => {
                cx.update(|cx| cx.set_global(State::Idle));
            }
            Err(e) => {
                cx.update(|cx| cx.set_global(State::Failed(e.to_string())));
            }
        }
    })
    .detach();
}

pub(crate) fn run(action: Action, cx: &mut App) {
    // The settings callback is linked even when init disables updates.
    // Keep the download and install code unreachable in builds without a feed.
    if !feed::CONFIGURED {
        return;
    }
    let state = cx.global::<State>();
    if state.label().1.map(|a| a.0) != Some(action) {
        return;
    }
    match action {
        Action::Check => check_and_stage(cx, false),
        Action::Download => {
            let State::Available(release) = state else {
                return;
            };
            let release = release.clone();
            cx.set_global(State::Downloading);
            cx.spawn(async move |cx| {
                let next = match cx
                    .background_spawn(async move { feed::download(*release) })
                    .await
                {
                    Ok(staged) => State::Ready {
                        staged,
                        blocked: false,
                    },
                    Err(e) => State::Failed(e.to_string()),
                };
                cx.update(|cx| cx.set_global(next));
            })
            .detach();
        }
        Action::Restart => {
            // Release the current window/entity borrow before inspecting all windows.
            cx.defer(|cx| {
                if !matches!(cx.global::<State>(), State::Ready { .. }) {
                    return;
                }
                if restart::idle(cx, true).is_none() {
                    cx.update_global::<State, _>(|s, _| {
                        if let State::Ready { blocked, .. } = s {
                            *blocked = true;
                        }
                    });
                    return;
                }
                let State::Ready { staged, .. } =
                    cx.update_global::<State, _>(|s, _| std::mem::replace(s, State::Verifying))
                else {
                    return;
                };
                cx.spawn(async move |cx| {
                    let prepared = cx
                        .background_spawn(async move {
                            let exe = std::env::current_exe()?;
                            install::prepare(staged, &exe).map(|p| (exe, p))
                        })
                        .await;
                    cx.update(|cx| {
                        let result = prepared.and_then(|(exe, prepared)| {
                            let resume = restart::idle(cx, true)
                                .ok_or_else(|| anyhow::anyhow!("窗口状态已更改，已取消重启"))?;
                            prepared.install(&exe, |path| {
                                let mut cmd = Command::new(path);
                                cmd.arg("--after-update");
                                if let Some((root, topic)) = resume.0 {
                                    cmd.arg(root).arg(topic);
                                }
                                cmd.spawn().map(|_| ())
                            })
                        });
                        match result {
                            Ok(()) => cx.quit(),
                            Err(e) => cx.set_global(State::Failed(e.to_string())),
                        }
                    });
                })
                .detach();
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Action, State};
    #[test]
    fn busy_or_disabled_states_decline_repeated_actions() {
        for state in [
            State::Checking,
            State::Downloading,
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
