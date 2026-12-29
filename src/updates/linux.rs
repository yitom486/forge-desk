//! The unprivileged client streams bytes, never a user-controlled pathname.
//! The installed helper re-verifies the signed manifest before invoking dpkg.
use super::feed;
use anyhow::{Context, Result, ensure};
use std::{
    fs::File,
    io::{self, Write},
    path::Path,
    process::{Command, Stdio},
    time::{SystemTime, UNIX_EPOCH},
};
const BIN: &str = "/usr/bin/forge-desk";

pub(crate) fn install_signed_deb() -> Result<()> {
    ensure!(
        std::env::current_exe()? == Path::new(BIN) && feed::CONFIGURED,
        "需要正式安装版"
    );
    let key = hex::decode(option_env!("FORGEDESK_UPDATE_PUBLIC_KEY").context("缺少验签公钥")?)?;
    let dir = tempfile::Builder::new()
        .prefix("forgedesk-")
        .tempdir_in("/var/tmp")?;
    let path = dir.path().join("forge-desk.deb");
    let mut package = File::create_new(&path)?;
    feed::receive_deb(io::stdin().lock(), &mut package, &key)?;
    package.sync_all()?;
    drop(package);
    let status = Command::new("/usr/bin/dpkg")
        .env_clear()
        .env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin")
        .env("HOME", "/root")
        .args(["--refuse-downgrade", "--install"])
        .arg(path)
        .stdin(Stdio::null())
        .status()?;
    ensure!(status.success(), "系统安装未完成");
    Ok(())
}

pub(super) enum Outcome {
    Installed,
    Cancelled,
}
pub(super) fn install(staged: &feed::Staged) -> Result<Outcome> {
    ensure!(
        std::env::current_exe()? == Path::new(BIN),
        "请使用系统安装的 ForgeDesk，其他构建需手动升级"
    );
    ensure!(
        staged.expires > SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs(),
        "更新已过期，请重新检查"
    );
    let mut package = File::open(&staged.path)?;
    let mut helper = Command::new("/usr/bin/pkexec")
        .args(["--disable-internal-agent", BIN, "--install-signed-deb"])
        .stdin(Stdio::piped())
        .spawn()
        .context("无法启动系统授权，请检查 polkit 或手动安装")?;
    let sent = (|| -> Result<()> {
        let mut pipe = helper.stdin.take().context("无法连接安装程序")?;
        pipe.write_all(&staged.proof)?;
        io::copy(&mut package, &mut pipe)?;
        Ok(())
    })();
    let status = helper.wait()?;
    match status.code() {
        Some(126) => return Ok(Outcome::Cancelled),
        Some(127) => anyhow::bail!("未获得安装权限，请检查系统授权服务"),
        _ => ensure!(status.success(), "验签或系统安装失败，请检查软件包管理器"),
    }
    sent?;
    let mut hash = sha2::Sha256::default();
    io::copy(&mut File::open(BIN)?, &mut hash)?;
    use sha2::Digest as _;
    ensure!(
        hex::encode(hash.finalize()) == staged.expected,
        "系统安装的程序与签名版本不符，请手动检查"
    );
    let probe = Command::new(BIN).arg("--update-health").output()?;
    ensure!(
        probe.status.success() && probe.stdout == staged.version.as_bytes(),
        "新版启动自检失败，已保留当前运行窗口，请手动检查安装包"
    );
    Ok(Outcome::Installed)
}

pub(super) fn restart(resume: crate::restart::Resume) -> Result<()> {
    let mut cmd = Command::new(BIN);
    cmd.arg("--after-update");
    if let Some((root, topic)) = resume.0 {
        cmd.arg(root).arg(topic);
    }
    cmd.spawn().context("重启失败，请手动重新打开 ForgeDesk")?;
    Ok(())
}
