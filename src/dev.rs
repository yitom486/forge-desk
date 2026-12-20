//! Opt-in developer process replacement. Never run build commands for the
//! user's selected workspace. Only watch the three build-time source roots.
use super::*;
use gpui_kit::component::WindowExt;
use std::{
    collections::BTreeMap,
    fs, io,
    process::{Command, Stdio},
    time::SystemTime,
};

const ROOT: &str = env!("CARGO_MANIFEST_DIR");
type Stamp = BTreeMap<PathBuf, (SystemTime, u64)>;

fn scan(path: &Path, stamp: &mut Stamp) -> io::Result<()> {
    let meta = path.symlink_metadata()?;
    if meta.is_dir() {
        for item in fs::read_dir(path)? {
            scan(&item?.path(), stamp)?;
        }
    } else if meta.is_file() {
        stamp.insert(path.to_owned(), (meta.modified()?, meta.len()));
    }
    Ok(())
}

fn sources(root: &Path) -> io::Result<Stamp> {
    let mut stamp = Stamp::new();
    let turnforge = root.join("../turnforge");
    for dir in [root, &turnforge, &root.join("../acp-client-rs")] {
        scan(&dir.join("src"), &mut stamp)?;
        for path in [dir.join("Cargo.toml"), dir.join("build.rs")] {
            if path.try_exists()? {
                scan(&path, &mut stamp)?;
            }
        }
    }
    // Cargo uses the root lockfile. Only TurnForge embeds its README as Rust docs.
    for path in [
        root.join("Cargo.lock"),
        root.join("rust-toolchain.toml"),
        turnforge.join("README.md"),
    ] {
        if path.try_exists()? {
            scan(&path, &mut stamp)?;
        }
    }
    Ok(stamp)
}

fn quiet(program: &Path) -> Command {
    let mut cmd = Command::new(program);
    cmd.current_dir(ROOT).stdin(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    cmd
}

fn log(message: &str) {
    let _ = fs::write(
        Path::new(ROOT).join("target/debug/forge-desk-dev.log"),
        message,
    );
}

fn build(next: &Path) -> io::Result<bool> {
    let out = quiet(Path::new(env!("CARGO")))
        .args([
            "rustc",
            "--locked",
            "--features",
            "dev-reload",
            "--bin",
            "forge-desk",
            "--",
        ])
        .arg(format!("--emit=link={}", next.display()))
        .output()?;
    if !out.status.success() || !next.is_file() {
        log(&String::from_utf8_lossy(&out.stderr));
        return Ok(false);
    }
    log("Build passed. Waiting for an idle ForgeDesk window.");
    Ok(true)
}

#[derive(Default)]
struct Watch {
    previous: Option<Stamp>,
    changed: bool,
    ready: bool,
}

impl Watch {
    // Wait for two identical polls. A new edit also invalidates a successful
    // but deferred build. Failed builds retry only after another edit.
    fn poll(&mut self, now: Stamp) -> bool {
        if self.previous.as_ref() != Some(&now) {
            self.changed = self.previous.replace(now).is_some();
            self.ready = false;
            return false;
        }
        std::mem::take(&mut self.changed)
    }
}

#[derive(Debug, PartialEq)]
struct Resume(Option<(PathBuf, String)>);

fn idle(cx: &mut App) -> Option<Resume> {
    if cx.windows().len() != 1 || cx.global::<view::Tasks>().any_running() {
        return None;
    }
    let (handle, desk) = view::windows::<Desk>(cx).next()?;
    if handle.update(cx, |_, w, cx| w.has_active_dialog(cx)).ok()? {
        return None;
    }
    let s = desk.read(cx);
    let library = cx.global::<Library>();
    if s.job.is_some()
        || s.form.is_some()
        || s.agents.approval.is_some()
        || s.agents.panel.is_some()
        || s.workspace_panel
        || s.find.is_some()
        || s.queue.editing
        || s.queue.steering
        || !s.data.queued.is_empty()
        || s.cancelling
        || s.data.pending
        || s.loading
        || s.restoring
        || s.picking
        || s.dock.any_running(cx)
        || s.loading_changes
        || s.changes.is_some()
        || s.confirm_commit.is_some()
        || !s.commit.read(cx).value().is_empty()
        || s.attachment.is_some()
        || s.rename.is_some()
        || s.backup.is_some()
        || !s.drafts.is_empty()
        || !s.question.is_empty()
        || library.error.is_some()
        || s.input.read(cx).is_composing()
    {
        return None;
    }
    let saved = s
        .workspace
        .as_ref()
        .and_then(|ws| {
            library
                .drafts
                .as_ref()
                .map(|d| d.get(&ws.root, &s.selected))
        })
        .unwrap_or_default();
    if s.input.read(cx).value().as_ref() != saved || s.draft_base != saved {
        return None;
    }
    Some(Resume(
        s.workspace
            .as_ref()
            .map(|ws| (ws.root.clone(), s.selected.clone())),
    ))
}

fn restart(next: &Path, resume: Resume) -> io::Result<()> {
    let mut cmd = quiet(next);
    cmd.arg("--dev-watch");
    if let Some((root, topic)) = resume.0 {
        cmd.arg(root).arg(topic);
    }
    cmd.spawn()?;
    Ok(())
}

pub(super) fn watch(cx: &mut App) {
    let root = Path::new(ROOT);
    let slot = if std::env::current_exe()
        .ok()
        .and_then(|p| p.file_stem().map(|s| s.to_owned()))
        .is_some_and(|s| s == "forge-desk-dev-b")
    {
        "a"
    } else {
        "b"
    };
    let next = root.join(format!(
        "target/debug/forge-desk-dev-{slot}{}",
        std::env::consts::EXE_SUFFIX
    ));
    cx.spawn(async move |cx| {
        let mut watcher = Watch::default();
        let mut scan_failed = false;
        loop {
            let sample = cx.background_spawn(async move { sources(root) }).await;
            if let Ok(sample) = sample {
                if scan_failed {
                    log("Source scan recovered.");
                    scan_failed = false;
                }
                if watcher.poll(sample) {
                    let out = next.clone();
                    watcher.ready = cx
                        .background_spawn(async move {
                            build(&out).unwrap_or_else(|e| {
                                log(&e.to_string());
                                false
                            })
                        })
                        .await;
                    // Re-scan after compilation before touching any window.
                    continue;
                }
                if watcher.ready
                    && cx.update(|cx| {
                        let Some(resume) = idle(cx) else { return false };
                        match restart(&next, resume) {
                            Ok(()) => {
                                log("Restarting ForgeDesk with the new build.");
                                cx.quit();
                                true
                            }
                            Err(e) => {
                                log(&e.to_string());
                                watcher.ready = false;
                                false
                            }
                        }
                    })
                {
                    break;
                }
            } else if let Err(err) = sample
                && !scan_failed
            {
                log(&format!("Cannot scan development sources: {err}"));
                scan_failed = true;
            }
            cx.background_executor()
                .timer(Duration::from_millis(850))
                .await;
        }
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use super::{Watch, sources};
    use std::fs;

    #[cfg(feature = "ui-tests")]
    #[gpui_kit::test]
    fn replacement_waits_for_a_clean_single_window(cx: &mut gpui_kit::TestAppContext) {
        use crate::{Desk, Library, Preferences, view::Tasks};
        use gpui_kit::{AppContext, BorrowAppContext, base::Root, px, size};
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("sessions.sqlite");
        let root = dir.path().canonicalize().unwrap();
        cx.update(|cx| {
            gpui_kit::init(cx);
            cx.set_global(Library::load(&db));
            cx.set_global(Preferences::load(&db));
            cx.set_global(Tasks::default());
        });
        let mut desk = None;
        let handle = cx.open_window(size(px(1000.), px(720.)), |w, cx| {
            let view = cx.new(|cx| Desk::new(db.clone(), Some(root.clone()), w, cx));
            desk = Some(view.clone());
            Root::new(view, w, cx)
        });
        let desk = desk.unwrap();
        cx.run_until_parked();
        cx.update(|cx| {
            let topic = desk.read(cx).selected.clone();
            assert_eq!(
                super::idle(cx),
                Some(super::Resume(Some((root.clone(), topic))))
            );
            desk.update(cx, |s, _| s.workspace_panel = true);
            assert!(super::idle(cx).is_none());
            desk.update(cx, |s, _| {
                s.workspace_panel = false;
                s.queue.editing = true;
            });
            assert!(super::idle(cx).is_none());
            desk.update(cx, |s, _| {
                s.queue.editing = false;
                s.data.pending = true;
            });
            assert!(super::idle(cx).is_none());
            desk.update(cx, |s, _| {
                s.data.pending = false;
                s.drafts.put(&root, "other", "unsent".into());
            });
            assert!(super::idle(cx).is_none());
        });
        cx.update_window(handle.into(), |_, w, cx| {
            desk.update(cx, |s, cx| {
                s.drafts.take(&root, "other");
                s.input.update(cx, |i, cx| i.set_value("unsent", w, cx));
            });
        })
        .unwrap();
        cx.update(|cx| {
            assert!(super::idle(cx).is_none());
            cx.update_global::<Library, _>(|lib, _| lib.drafts = Some(Default::default()));
            desk.update(cx, |s, cx| s.flush_draft(cx));
        });
        cx.run_until_parked();
        cx.update(|cx| assert!(super::idle(cx).is_some()));
        cx.open_window(size(px(1000.), px(720.)), |w, cx| {
            let view = cx.new(|cx| Desk::new(db.clone(), None, w, cx));
            Root::new(view, w, cx)
        });
        cx.update(|cx| assert!(super::idle(cx).is_none()));
    }

    #[test]
    fn edits_in_each_repo_invalidate_deferred_builds_and_ignore_target() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("forge-desk");
        let dirs = ["forge-desk", "turnforge", "acp-client-rs"].map(|n| temp.path().join(n));
        for dir in &dirs {
            fs::create_dir_all(dir.join("src")).unwrap();
        }
        let mut w = Watch::default();
        assert!(!w.poll(sources(&root).unwrap()));
        fs::create_dir(root.join("target")).unwrap();
        fs::write(root.join("target/test"), "ignored").unwrap();
        fs::write(root.join("README.md"), "ordinary documentation").unwrap();
        fs::write(dirs[1].join("Cargo.lock"), "dependency lock").unwrap();
        assert!(!w.poll(sources(&root).unwrap()));
        assert!(!w.poll(sources(&root).unwrap()));
        for dir in &dirs {
            fs::write(dir.join("src/test.rs"), "new").unwrap();
            assert!(!w.poll(sources(&root).unwrap()) && !w.ready);
            fs::write(dir.join("src/test.rs"), "changed").unwrap();
            assert!(!w.poll(sources(&root).unwrap()));
            assert!(w.poll(sources(&root).unwrap()));
            assert!(!w.poll(sources(&root).unwrap()));
            w.ready = true;
        }
    }
}
