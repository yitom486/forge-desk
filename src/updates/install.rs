//! Windows allows a running image to be renamed, but not overwritten. Keep the
//! original beside the new executable, including if launching the new build fails.
use super::feed::Staged;
use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io,
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

pub(super) struct Prepared {
    staged: Staged,
    _current: File,
    _new: File,
}

fn verified(path: &Path, expected: &str) -> Result<File> {
    // FILE_SHARE_READ | FILE_SHARE_DELETE. Deny writes during the final handoff.
    let mut options = File::options();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.share_mode(5);
    }
    let mut file = options.open(path)?;
    let mut hash = Sha256::new();
    io::copy(&mut file, &mut hash)?;
    ensure!(
        hex::encode(hash.finalize()) == expected,
        "文件已变化，请重新检查更新"
    );
    Ok(file)
}

pub(super) fn prepare(staged: Staged, exe: &Path) -> Result<Prepared> {
    ensure!(
        staged.expires > SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs(),
        "发布信息已过期"
    );
    Ok(Prepared {
        _current: verified(exe, &staged.base)?,
        _new: verified(&staged.path, &staged.expected)?,
        staged,
    })
}

impl Prepared {
    pub(super) fn install(
        self,
        exe: &Path,
        launch: impl FnOnce(&Path) -> io::Result<()>,
    ) -> Result<std::path::PathBuf> {
        let dir = exe.parent().context("找不到程序目录")?;
        let backup = dir.join(format!("forge-desk.previous-{}.exe", uuid::Uuid::new_v4()));
        fs::rename(exe, &backup).context("无法移动当前程序，请检查目录权限")?;
        let path = self.staged.path;
        if let Err(error) = fs::rename(&path, exe) {
            fs::rename(&backup, exe)
                .with_context(|| format!("恢复失败，旧版保存在 {}", backup.display()))?;
            return Err(error).context("替换失败，已恢复旧版");
        }
        if let Err(error) = launch(exe) {
            fs::rename(exe, &path)
                .and_then(|_| fs::rename(&backup, exe))
                .with_context(|| format!("启动失败，旧版保存在 {}", backup.display()))?;
            return Err(error).context("启动失败，已恢复旧版");
        }
        Ok(backup)
    }
}

/// Only restore the exact pair from this handoff. Never overwrite a concurrent
/// manual update and never replace a process which may still be running.
pub(super) fn rollback(exe: &Path, backup: &Path, base: &str, expected: &str) -> Result<()> {
    let _old = verified(backup, base)?;
    let _new = verified(exe, expected)?;
    let failed = exe.with_extension(format!("failed-{}.exe", uuid::Uuid::new_v4()));
    fs::rename(exe, &failed)?;
    if let Err(e) = fs::rename(backup, exe) {
        let _ = fs::rename(&failed, exe);
        return Err(e.into());
    }
    let _ = fs::remove_file(failed);
    Ok(())
}

#[cfg(windows)]
impl Prepared {
    pub(super) fn launch(self, exe: &Path, resume: crate::restart::Resume) -> Result<()> {
        let base = self.staged.base.clone();
        let expected = self.staged.expected.clone();
        let id = uuid::Uuid::new_v4();
        let mut child = None;
        let backup = self.install(exe, |path| {
            let mut cmd = std::process::Command::new(path);
            cmd.env("FORGEDESK_HEALTH_TOKEN", id.to_string())
                .arg("--after-update");
            if let Some((root, topic)) = &resume.0 {
                cmd.arg(root).arg(topic);
            }
            child = Some(cmd.spawn()?);
            Ok(())
        })?;
        *WATCH.lock().unwrap_or_else(|e| e.into_inner()) = Some(Watch {
            child: child.context("缺少新版进程")?,
            exe: exe.to_owned(),
            backup,
            base,
            expected,
            id,
            resume,
        });
        Ok(())
    }
}

#[cfg(windows)]
struct Watch {
    child: std::process::Child,
    exe: std::path::PathBuf,
    backup: std::path::PathBuf,
    base: String,
    expected: String,
    id: uuid::Uuid,
    resume: crate::restart::Resume,
}

#[cfg(windows)]
static WATCH: std::sync::Mutex<Option<Watch>> = std::sync::Mutex::new(None);

#[cfg(windows)]
pub(crate) fn signal_ready() {
    let Ok(token) = std::env::var("FORGEDESK_HEALTH_TOKEN") else {
        return;
    };
    if let (Ok(id), Ok(exe)) = (uuid::Uuid::parse_str(&token), std::env::current_exe()) {
        let _ = File::create_new(exe.with_extension(format!("ready-{id}")));
    }
}

// The desktop event loop and instance lock must be gone before waiting for
// the replacement, which needs the same lock to open its first window.
#[cfg(windows)]
pub(crate) fn finish_handoff() -> Result<()> {
    let Some(mut w) = WATCH.lock().unwrap_or_else(|e| e.into_inner()).take() else {
        return Ok(());
    };
    let marker = w.exe.with_extension(format!("ready-{}", w.id));
    let start = std::time::Instant::now();
    loop {
        let exited = w.child.try_wait()?.is_some();
        if marker.is_file() {
            let _ = fs::remove_file(marker);
            let _ = fs::remove_file(w.backup);
            return Ok(());
        }
        if exited {
            rollback(&w.exe, &w.backup, &w.base, &w.expected)?;
            let mut cmd = std::process::Command::new(w.exe);
            cmd.arg("--after-update")
                .env_remove("FORGEDESK_HEALTH_TOKEN");
            if let Some((root, topic)) = w.resume.0 {
                cmd.arg(root).arg(topic);
            }
            cmd.spawn()?;
            return Ok(());
        }
        if start.elapsed().as_secs() >= 45 {
            return Ok(());
        }
        std::thread::sleep(std::time::Duration::from_millis(150));
    }
}
