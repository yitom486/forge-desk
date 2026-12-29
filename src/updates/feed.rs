//! One signed manifest per channel. All object names are derived locally from
//! signed digests. Never accept a URL, executable name, or arguments from a feed.
use anyhow::{Context, Result, ensure};
use reqwest::blocking::Client;
use ring::signature;
use semver::Version;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    io::{Read, Write},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use url::Url;

#[cfg(any(windows, test))]
use std::path::Path;
const MAX_BYTES: u64 = 128 * 1024 * 1024;
const MANIFEST_LIMIT: u64 = 32 * 1024;
#[cfg(windows)]
const TARGET: &str = "windows-x64";
#[cfg(target_os = "linux")]
const TARGET: &str = "linux-x64";
const VERSION: &str = env!("CARGO_PKG_VERSION");

pub(super) fn channel() -> &'static str {
    if env!("CARGO_PKG_VERSION_PRE").is_empty() {
        "stable"
    } else {
        "preview"
    }
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Object {
    size: u64,
    sha256: String,
}

impl Object {
    fn validate(&self) -> Result<()> {
        ensure!(
            (1..=MAX_BYTES).contains(&self.size)
                && self.sha256.len() == 64
                && self.sha256.bytes().all(|b| b.is_ascii_hexdigit()),
            "更新文件信息无效"
        );
        Ok(())
    }
    fn check(&self, bytes: &[u8]) -> Result<()> {
        ensure!(
            bytes.len() as u64 == self.size && digest(bytes) == self.sha256,
            "更新文件长度或校验值不匹配"
        );
        Ok(())
    }
}

fn digest(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Delta {
    base: String,
    patch: Object,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Release {
    product: String,
    channel: String,
    target: String,
    schema: u32,
    pub(super) version: String,
    expires: u64,
    exe: Object,
    full: Object,
    delta: Option<Delta>,
    #[cfg(target_os = "linux")]
    #[serde(skip)]
    proof: Vec<u8>,
}

fn verify(data: &[u8], sig: &[u8], key: &[u8], current: &str) -> Result<Option<Release>> {
    signature::UnparsedPublicKey::new(&signature::ED25519, key)
        .verify(data, sig)
        .map_err(|_| anyhow::anyhow!("更新签名不可信"))?;
    let release: Release = serde_json::from_slice(data).context("无法读取发布信息")?;
    ensure!(
        release.product == "forge-desk" && release.target == TARGET && release.channel == channel(),
        "更新通道或平台不匹配"
    );
    ensure!(
        release.expires > SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs(),
        "发布信息已过期"
    );
    let version = Version::parse(&release.version).context("版本号无效")?;
    ensure!(
        channel() != "stable" || version.pre.is_empty(),
        "稳定版不接受预览版本"
    );
    if !version.cmp_precedence(&Version::parse(current)?).is_gt() {
        return Ok(None);
    }
    ensure!(release.schema == 11, "数据库版本变更，请先备份并手动升级");
    release.exe.validate()?;
    release.full.validate()?;
    if let Some(delta) = &release.delta {
        ensure!(
            delta.base.len() == 64 && delta.base.bytes().all(|b| b.is_ascii_hexdigit()),
            "增量基准无效"
        );
        delta.patch.validate()?;
    }
    #[cfg(target_os = "linux")]
    let release = Release {
        proof: [&(data.len() as u32).to_le_bytes()[..], data, sig].concat(),
        ..release
    };
    Ok(Some(release))
}

struct Feed {
    root: Url,
    key: Vec<u8>,
    client: Client,
}

pub(super) const CONFIGURED: bool = matches!(option_env!("FORGEDESK_UPDATE_URL"), Some(s) if !s.is_empty())
    && matches!(option_env!("FORGEDESK_UPDATE_PUBLIC_KEY"), Some(s) if !s.is_empty());

fn is_github_releases_root(url: &Url) -> bool {
    url.host_str()
        .is_some_and(|h| h.eq_ignore_ascii_case("github.com"))
        && url
            .path()
            .trim_end_matches('/')
            .ends_with("/releases/latest/download")
}

fn allowed_github_redirect(url: &Url) -> bool {
    url.scheme() == "https"
        && url.username().is_empty()
        && url.password().is_none()
        && url.host_str().is_some_and(|host| {
            matches!(
                host.to_ascii_lowercase().as_str(),
                "github.com"
                    | "objects.githubusercontent.com"
                    | "release-assets.githubusercontent.com"
                    | "github-releases.githubusercontent.com"
            )
        })
}

fn normalize_feed_root(raw: &str) -> Result<(Url, bool)> {
    let mut root = Url::parse(raw)?;
    ensure!(
        root.scheme() == "https"
            && root.host().is_some()
            && root.username().is_empty()
            && root.password().is_none()
            && root.query().is_none()
            && root.fragment().is_none(),
        "更新地址无效"
    );
    let github = is_github_releases_root(&root);
    let mut segs = root
        .path_segments_mut()
        .map_err(|_| anyhow::anyhow!("更新地址无效"))?;
    segs.pop_if_empty();
    if !github {
        segs.push(channel());
    }
    segs.push("");
    drop(segs);
    Ok((root, github))
}

impl Feed {
    fn open() -> Result<Self> {
        let (root, github) =
            normalize_feed_root(option_env!("FORGEDESK_UPDATE_URL").context("未配置更新源")?)?;
        let key =
            hex::decode(option_env!("FORGEDESK_UPDATE_PUBLIC_KEY").context("未配置验签公钥")?)?;
        ensure!(key.len() == 32, "验签公钥长度无效");
        let redirect = if github {
            reqwest::redirect::Policy::custom(|attempt| {
                if attempt.previous().len() >= 3 || !allowed_github_redirect(attempt.url()) {
                    attempt.stop()
                } else {
                    attempt.follow()
                }
            })
        } else {
            reqwest::redirect::Policy::none()
        };
        let client = Client::builder()
            .https_only(true)
            .redirect(redirect)
            .connect_timeout(Duration::from_secs(8))
            .timeout(Duration::from_secs(120))
            .build()?;
        Ok(Self { root, key, client })
    }

    fn get(&self, name: &str, max: u64) -> Result<Vec<u8>> {
        self.transfer(name, max, |_, _| {})
    }

    fn transfer(&self, name: &str, max: u64, mut progress: impl FnMut(u64, u8)) -> Result<Vec<u8>> {
        retry(|attempt| {
            progress(0, attempt);
            let response = self
                .client
                .get(self.root.join(name)?)
                .send()
                .context("无法连接更新源")?;
            let status = response.status();
            if status.is_server_error() || status.as_u16() == 429 || status.as_u16() == 408 {
                return Err(Temporary(format!("更新源返回 {status}")).into());
            }
            ensure!(
                response.status() == reqwest::StatusCode::OK,
                "更新源返回 {}",
                response.status()
            );
            ensure!(
                response.content_length().is_none_or(|n| n <= max),
                "下载文件过大"
            );
            let mut read = response.take(max + 1);
            let mut bytes = Vec::new();
            let mut buf = [0; 64 * 1024];
            loop {
                let n = read
                    .read(&mut buf)
                    .map_err(|_| Temporary("下载中断".into()))?;
                if n == 0 {
                    break;
                }
                bytes.extend_from_slice(&buf[..n]);
                ensure!(bytes.len() as u64 <= max, "下载文件超过限制");
                progress(bytes.len() as u64, attempt);
            }
            Ok(bytes)
        })
    }
}

#[derive(Debug)]
struct Temporary(String);
impl std::fmt::Display for Temporary {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for Temporary {}

fn retry<T>(mut request: impl FnMut(u8) -> Result<T>) -> Result<T> {
    for attempt in 1..=3 {
        match request(attempt) {
            Err(e)
                if attempt < 3
                    && (e.is::<Temporary>()
                        || e.downcast_ref::<reqwest::Error>()
                            .is_some_and(|err| err.is_timeout() || err.is_connect())) =>
            {
                #[cfg(not(test))]
                std::thread::sleep(Duration::from_secs(u64::from(attempt)));
            }
            result => return result,
        }
    }
    unreachable!()
}

pub(super) fn check() -> Result<Option<Release>> {
    let feed = Feed::open()?;
    let data = feed.get(&format!("{TARGET}.json"), MANIFEST_LIMIT)?;
    let sig = feed.get(&format!("{TARGET}.sig"), 64)?;
    verify(&data, &sig, &feed.key, VERSION)
}

pub(crate) struct Staged {
    pub(super) version: String,
    pub(super) incremental: bool,
    pub(super) path: tempfile::TempPath,
    #[cfg(any(windows, test))]
    pub(super) base: String,
    #[cfg(target_os = "linux")]
    pub(super) proof: Vec<u8>,
    pub(super) expected: String,
    pub(super) expires: u64,
}

pub(super) fn download(
    release: Release,
    mut progress: impl FnMut(u64, u64, u8, bool),
) -> Result<Staged> {
    let feed = Feed::open()?;
    #[cfg(windows)]
    return stage(&release, &std::env::current_exe()?, |object| {
        feed.transfer(&format!("{}.zst", object.sha256), object.size, |n, i| {
            progress(n, object.size, i, object.sha256 != release.full.sha256)
        })
    });
    #[cfg(target_os = "linux")]
    {
        let name = format!("forge-desk_{}_amd64.deb", release.version);
        let bytes = feed.transfer(&name, release.full.size, |n, i| {
            progress(n, release.full.size, i, false)
        })?;
        stage_deb(release, &bytes)
    }
}

#[cfg(target_os = "linux")]
fn stage_deb(release: Release, bytes: &[u8]) -> Result<Staged> {
    release.full.check(bytes)?;
    ensure!(bytes.starts_with(b"!<arch>\n"), "更新包格式无效");
    let mut file = tempfile::Builder::new()
        .prefix("forgedesk-")
        .suffix(".deb")
        .tempfile()?;
    file.write_all(bytes)?;
    file.as_file().sync_all()?;
    Ok(Staged {
        version: release.version,
        incremental: false,
        path: file.into_temp_path(),
        #[cfg(test)]
        base: String::new(),
        proof: release.proof,
        expected: release.exe.sha256,
        expires: release.expires,
    })
}

#[cfg(target_os = "linux")]
pub(super) fn receive_deb(mut input: impl Read, mut file: impl Write, key: &[u8]) -> Result<()> {
    let mut length = [0; 4];
    input.read_exact(&mut length)?;
    let size = u32::from_le_bytes(length);
    ensure!(u64::from(size) <= MANIFEST_LIMIT, "发布信息过大");
    let mut data = vec![0; size as usize];
    input.read_exact(&mut data)?;
    let mut sig = [0; 64];
    input.read_exact(&mut sig)?;
    let release = verify(&data, &sig, key, VERSION)?.context("安装版本必须高于当前版本")?;
    let mut payload = vec![0; release.full.size as usize];
    input.read_exact(&mut payload)?;
    release.full.check(&payload)?;
    ensure!(payload.starts_with(b"!<arch>\n"), "更新包格式无效");
    file.write_all(&payload)?;
    Ok(())
}

#[cfg(any(windows, test))]
fn stage(
    release: &Release,
    exe: &Path,
    mut get: impl FnMut(&Object) -> Result<Vec<u8>>,
) -> Result<Staged> {
    ensure!(
        release.expires > SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs(),
        "发布信息已过期"
    );
    let mut original = Vec::new();
    std::fs::File::open(exe)?
        .take(MAX_BYTES + 1)
        .read_to_end(&mut original)?;
    ensure!(original.len() as u64 <= MAX_BYTES, "当前程序过大");
    let base = digest(&original);
    let delta = release
        .delta
        .as_ref()
        .filter(|d| d.base == base && d.patch.size < release.full.size);
    if let Some(delta) = delta
        && let Ok(staged) = restore(release, exe, &base, Some(&original), &delta.patch, &mut get)
    {
        return Ok(staged);
    }
    restore(release, exe, &base, None, &release.full, &mut get)
}

#[cfg(any(windows, test))]
fn restore(
    release: &Release,
    exe: &Path,
    base: &str,
    delta: Option<&[u8]>,
    object: &Object,
    get: &mut impl FnMut(&Object) -> Result<Vec<u8>>,
) -> Result<Staged> {
    let bytes = get(object)?;
    object.check(&bytes)?;
    let mut decoder = if let Some(original) = delta {
        zstd::stream::read::Decoder::with_ref_prefix(&bytes[..], original)?
    } else {
        zstd::stream::read::Decoder::with_buffer(&bytes[..])?
    };
    decoder.window_log_max(28)?;
    let mut file = tempfile::Builder::new()
        .prefix(".forge-update-")
        .suffix(".tmp")
        .tempfile_in(exe.parent().context("找不到程序目录")?)
        .context("无法在程序目录暂存更新")?;
    let mut bounded = decoder.take(release.exe.size + 1);
    let mut buf = [0u8; 64 * 1024];
    let mut sum = Sha256::new();
    let mut total = 0;
    loop {
        let n = bounded.read(&mut buf).context("解压更新失败")?;
        if n == 0 {
            break;
        }
        total += n as u64;
        sum.update(&buf[..n]);
        file.write_all(&buf[..n])
            .context("写入更新失败，请检查磁盘空间")?;
    }
    ensure!(
        total == release.exe.size && hex::encode(sum.finalize()) == release.exe.sha256,
        "还原的程序校验失败"
    );
    file.as_file().sync_all()?;
    Ok(Staged {
        path: file.into_temp_path(),
        version: release.version.clone(),
        incremental: delta.is_some(),
        base: base.to_owned(),
        #[cfg(target_os = "linux")]
        proof: Vec::new(),
        expected: release.exe.sha256.clone(),
        expires: release.expires,
    })
}

#[cfg(test)]
mod tests;
