//! Windows allows a running image to be renamed, but not overwritten. Keep the
//! original beside the new executable, including if launching the new build fails.
use super::feed::Staged;
use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io,
    os::windows::fs::OpenOptionsExt,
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
    let mut file = File::options().read(true).share_mode(5).open(path)?;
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
    ) -> Result<()> {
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
        Ok(())
    }
}
