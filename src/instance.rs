//! One UI host per local data directory. Detached turns never enter this path.
use crate::{Desk, ipc, open_desk, view};
use anyhow::{Result, ensure};
use gpui_kit::{AnyWindowHandle, App, Context, Global, TaskExt, Window};
use std::{
    fs::{self, File, TryLockError},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use tokio::sync::mpsc;
use uuid::Uuid;

pub(super) enum Launch {
    Normal,
    // The old version starts its replacement just before quitting.
    Replacement,
}

// Drop the endpoint before releasing the lock, so an exiting host cannot
// remove the next host's link. The OS also releases the lock after a crash.
pub(super) struct Host {
    _listener: ipc::Listener,
    _runtime: tokio::runtime::Runtime,
    _lock: File,
}

type Requests = mpsc::Receiver<Option<PathBuf>>;

pub(super) fn claim(
    db: &Path,
    path: Option<&Path>,
    launch: Launch,
) -> Result<Option<(Host, Requests)>> {
    let lock = File::options()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(db.with_extension("desktop.lock"))?;
    let link = db.with_extension("desktop.link");
    let start = Instant::now();
    loop {
        match lock.try_lock() {
            Ok(()) => break,
            Err(TryLockError::Error(e)) => return Err(e.into()),
            Err(TryLockError::WouldBlock) => {}
        }
        if matches!(launch, Launch::Normal)
            && let Ok(data) = fs::read(&link)
            && let Ok(ep) = serde_json::from_slice::<ipc::Endpoint>(&data)
        {
            // Interpret relative paths in the launching process, not the existing host.
            let root = path
                .map(|p| p.canonicalize().or_else(|_| std::path::absolute(p)))
                .transpose()?;
            if ipc::query::<()>(ep, root).is_ok() {
                return Ok(None);
            }
        }
        // Allow for simultaneous cold starts and for an exiting version to release the lock.
        ensure!(
            start.elapsed() < Duration::from_secs(6),
            "已有 ForgeDesk 窗口未响应，请稍后重试"
        );
        std::thread::sleep(Duration::from_millis(40));
    }
    let (tx, rx) = mpsc::channel(32);
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()?;
    let listener = {
        let _entered = runtime.enter();
        ipc::Listener::bind(link, Uuid::new_v4(), move |root: Option<PathBuf>| {
            tx.try_send(root)?;
            Ok(serde_json::to_vec(&())?)
        })?
    };
    Ok(Some((
        Host {
            _listener: listener,
            _runtime: runtime,
            _lock: lock,
        },
        rx,
    )))
}

struct LastDesk(AnyWindowHandle);
impl Global for LastDesk {}

pub(super) fn track(window: &mut Window, cx: &mut Context<Desk>) {
    cx.observe_window_activation(window, |_, w, cx| {
        if w.is_window_active() {
            cx.set_global(LastDesk(w.window_handle()));
        }
    })
    .detach();
}

fn activate(root: Option<&Path>, cx: &mut App) -> bool {
    let last = cx.try_global::<LastDesk>().map(|d| d.0);
    let target = view::windows::<Desk>(cx)
        .filter(|(_, view)| {
            root.is_none_or(|p| {
                view.read(cx)
                    .workspace
                    .as_ref()
                    .is_some_and(|ws| ws.root == p)
            })
        })
        .max_by_key(|(handle, _)| Some(*handle) == last)
        .map(|(handle, _)| handle);
    target.is_some_and(|h| h.update(cx, |_, w, _| w.activate_window()).is_ok())
}

pub(super) fn serve(
    db: PathBuf,
    path: Option<PathBuf>,
    resume: Option<String>,
    fallback: Option<String>,
    mut requests: Requests,
    cx: &mut App,
) {
    let mut layout = if path.is_none() && resume.is_none() {
        view::placement::restore(cx)
    } else {
        vec![]
    };
    let mut opening = Vec::new();
    if layout.is_empty() {
        let path = path.or_else(|| cx.global::<crate::Preferences>().startup_root().cloned());
        opening.push(open_desk(db.clone(), path, resume.or(fallback), None, cx));
    } else {
        // The last focused window is stored first and should open on top.
        while let Some((root, topic, bounds)) = layout.pop() {
            opening.push(open_desk(db.clone(), Some(root), topic, bounds, cx));
        }
    }
    cx.spawn(async move |cx| {
        for job in opening {
            job.await?;
        }
        #[cfg(all(desk_updates, windows))]
        crate::updates::install::signal_ready();
        while let Some(root) = requests.recv().await {
            let opening = cx.update(|cx| {
                if activate(root.as_deref(), cx) {
                    return None;
                }
                let (path, resume) = match root {
                    Some(r) => (Some(r), None),
                    None => match cx
                        .try_global::<crate::background_host::BackgroundHost>()
                        .and_then(|h| h.first_key())
                    {
                        Some((r, t)) => (Some(r), Some(t)),
                        None => (None, None),
                    },
                };
                Some(open_desk(db.clone(), path, resume, None, cx))
            });
            if let Some(job) = opening {
                // Finish registering a new workspace before routing the next launch.
                if let Err(e) = job.await {
                    eprintln!("打开 ForgeDesk 窗口失败: {e}");
                }
            }
        }
        Ok::<(), anyhow::Error>(())
    })
    .detach_and_log_err(cx);
}

#[cfg(test)]
mod tests {
    use super::{Launch, claim};
    use std::path::Path;

    #[test]
    fn another_process_forwards_launch() {
        const PROBE: &str = "FORGEDESK_TEST_DESKTOP_DB";
        if let Some(db) = std::env::var_os(PROBE) {
            let relative = std::env::var_os("FORGEDESK_TEST_ROOT");
            let result = claim(
                Path::new(&db),
                relative.as_deref().map(Path::new),
                Launch::Normal,
            )
            .unwrap();
            assert!(result.is_none(), "a second process claimed the desktop");
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("sessions.sqlite");
        let (host, mut requests) = claim(&db, None, Launch::Normal).unwrap().unwrap();
        let mut children = Vec::new();
        for path in [None, Some("."), Some(".")] {
            let mut cmd = std::process::Command::new(std::env::current_exe().unwrap());
            cmd.args([
                "--exact",
                "instance::tests::another_process_forwards_launch",
            ])
            .stdout(std::process::Stdio::null())
            .current_dir(tmp.path())
            .env(PROBE, &db)
            .env_remove("FORGEDESK_TEST_ROOT");
            if let Some(path) = path {
                cmd.env("FORGEDESK_TEST_ROOT", path);
            }
            children.push(cmd.spawn().unwrap());
        }
        for mut child in children {
            assert!(child.wait().unwrap().success());
        }
        let mut roots: Vec<_> = std::iter::from_fn(|| requests.try_recv().ok()).collect();
        roots.sort();
        let expected = Some(tmp.path().canonicalize().unwrap());
        assert_eq!(roots, [None, expected.clone(), expected]);
        drop(host);
        assert!(!db.with_extension("desktop.link").exists());
        std::fs::write(db.with_extension("desktop.link"), b"stale").unwrap();
        assert!(claim(&db, None, Launch::Normal).unwrap().is_some());
    }

    #[test]
    fn replacement_waits_for_exit_instead_of_waking_old_version() {
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("sessions.sqlite");
        let (host, mut requests) = claim(&db, None, Launch::Normal).unwrap().unwrap();
        let child = std::thread::spawn(move || claim(&db, None, Launch::Replacement).unwrap());
        std::thread::sleep(std::time::Duration::from_millis(100));
        assert!(requests.try_recv().is_err());
        drop(host);
        assert!(child.join().unwrap().is_some());
    }

    #[cfg(feature = "ui-tests")]
    #[gpui_kit::test]
    fn welcome_recovers_legacy_opt_out_only_on_click(cx: &mut gpui_kit::TestAppContext) {
        use crate::{Library, Preferences, view};
        use gpui_kit::{AppContext, test::TestWindowExt};
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let db = root.join("sessions.sqlite");
        let mut ledger = turnforge::Harness::open(&db).unwrap();
        let topic = crate::store::fresh_id();
        let key = crate::store::Workspace::open(&root).unwrap().key(&topic);
        ledger
            .enqueue(&key, "agent", "queued", "do not send")
            .unwrap();
        let mut p = Preferences::load(&db);
        p.remember = false;
        p.save(&db);
        let prefs = Preferences::startup(&db, &ledger);
        assert!(prefs.recent.is_empty());
        let (_tx, rx) = tokio::sync::mpsc::channel(8);
        cx.update(|cx| {
            gpui_kit::init(cx);
            cx.set_global(Library::load(&db));
            cx.set_global(prefs);
            cx.set_global(view::Tasks::default());
            super::serve(db.clone(), None, None, None, rx, cx);
        });
        cx.run_until_parked();
        let handle = cx.update(|cx| view::windows::<crate::Desk>(cx).next().unwrap().0);
        cx.update_window(handle, |_, w, cx| {
            w.render_frame(cx);
            w.click("recover-workspaces", cx);
        })
        .unwrap();
        cx.run_until_parked();
        assert_eq!(
            Preferences::startup(&db, &ledger).startup_root(),
            Some(&root)
        );
        assert!(ledger.queued_text(&key, "queued").unwrap().is_some());
    }

    #[cfg(feature = "ui-tests")]
    #[gpui_kit::test]
    fn recovered_startup_shows_previous_topic_without_dispatch(cx: &mut gpui_kit::TestAppContext) {
        use crate::{Desk, Library, Preferences, view};
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let db = root.join("sessions.sqlite");
        let mut ledger = turnforge::Harness::open(&db).unwrap();
        let topic = crate::store::fresh_id();
        let key = crate::store::Workspace::open(&root).unwrap().key(&topic);
        ledger
            .enqueue(&key, "agent", "queued", "do not send")
            .unwrap();
        let prefs = Preferences::startup(&db, &ledger);
        let positions = view::Positions::load(&db);
        let library = Library::load(&db);
        let fallback = crate::startup_topic(&db, &prefs, &positions, &library);
        assert_eq!(fallback, Some(topic.clone()));
        let (_tx, rx) = tokio::sync::mpsc::channel(8);
        cx.update(|cx| {
            gpui_kit::init(cx);
            cx.set_global(library);
            cx.set_global(positions);
            cx.set_global(prefs);
            cx.set_global(view::Tasks::default());
            super::serve(db, None, None, fallback, rx, cx);
        });
        cx.run_until_parked();
        cx.update(|cx| {
            let (_, desk) = view::windows::<Desk>(cx).next().unwrap();
            let s = desk.read(cx);
            assert_eq!(s.workspace.as_ref().unwrap().root, root);
            assert_eq!(s.selected, topic);
            assert_eq!(s.data.queued, ["queued"]);
            assert!(s.job.is_none());
            assert!(!s.agents.access.writes());
        });
        assert!(ledger.queued_text(&key, "queued").unwrap().is_some());
    }

    #[cfg(feature = "ui-tests")]
    #[gpui_kit::test]
    fn launches_reuse_desks_and_keep_the_open_conversation(cx: &mut gpui_kit::TestAppContext) {
        use crate::{Desk, Library, Preferences, view};
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("sessions.sqlite");
        let first = tmp.path().canonicalize().unwrap();
        let other = first.join("other");
        std::fs::create_dir(&other).unwrap();
        let (tx, rx) = tokio::sync::mpsc::channel(8);
        cx.update(|cx| {
            gpui_kit::init(cx);
            cx.set_global(Library::load(&db));
            cx.set_global(Preferences::load(&db));
            cx.set_global(view::Tasks::default());
            super::serve(db, Some(first.clone()), None, None, rx, cx);
        });
        cx.run_until_parked();
        let (original, topic) = cx.update(|cx| {
            let (handle, desk) = view::windows::<Desk>(cx).next().unwrap();
            (handle, desk.read(cx).selected.clone())
        });
        for root in [
            None,
            Some(first.clone()),
            Some(other.clone()),
            Some(other.clone()),
            Some(first.clone()),
        ] {
            tx.try_send(root).unwrap();
        }
        cx.run_until_parked();
        cx.update(|cx| {
            let windows: Vec<_> = view::windows::<Desk>(cx).collect();
            assert_eq!(windows.len(), 2);
            let (_, desk) = windows.iter().find(|(h, _)| *h == original).unwrap();
            assert_eq!(desk.read(cx).selected, topic);
            assert_eq!(desk.read(cx).workspace.as_ref().unwrap().root, first);
            assert!(
                windows
                    .iter()
                    .any(|(_, d)| d.read(cx).workspace.as_ref().unwrap().root == other)
            );
        });
    }
}
