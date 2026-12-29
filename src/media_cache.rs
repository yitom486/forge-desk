//! Content-addressed local media cache (CAS) and receipt marker parser for user bubbles.
//!
//! TurnForge's SQLite ledger continues to record only `[附件 · mime · bytes B · sha256]`
//! without filenames or raw bytes. ForgeDesk keeps a bounded, LRU-evicted local cache
//! alongside the database so sent/queued image thumbnails and lightbox previews render
//! seamlessly across turns and restarts.

use crate::attachment::{Attachment, Attachments};
use anyhow::{Context, Result, ensure};
use gpui_kit::{Global, RenderImage};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::Arc,
    time::SystemTime,
};

const MAX_CACHE_BYTES: u64 = 200 * 1024 * 1024;
const MAX_ITEM_BYTES: u64 = 4 * 1024 * 1024;
const MAX_MEM_THUMBS: usize = 64;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct AttachmentRef {
    pub(crate) mime: String,
    pub(crate) bytes: u64,
    pub(crate) sha256: String,
}

impl AttachmentRef {
    pub(crate) fn is_image(&self) -> bool {
        self.mime.starts_with("image/")
    }

    pub(crate) fn short_kind(&self) -> &'static str {
        match self.mime.as_str() {
            "image/png" => "PNG",
            "image/jpeg" => "JPEG",
            "image/webp" => "WebP",
            "audio/wav" => "WAV",
            "audio/mpeg" => "MP3",
            _ => "媒体",
        }
    }

    pub(crate) fn size_label(&self) -> String {
        format_bytes(self.bytes)
    }

    pub(crate) fn display_title(&self) -> String {
        format!(
            "{} · {} · {}",
            if self.is_image() { "图片" } else { "音频" },
            self.short_kind(),
            self.size_label()
        )
    }
}

pub(crate) fn format_bytes(bytes: u64) -> String {
    if bytes >= 1024 * 1024 {
        format!("{:.1} MB", bytes as f64 / (1024. * 1024.))
    } else if bytes >= 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.)
    } else {
        format!("{bytes} B")
    }
}

pub(crate) fn is_valid_sha256(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

pub(crate) fn ext_for_mime(mime: &str) -> Option<&'static str> {
    match mime {
        "image/png" => Some("png"),
        "image/jpeg" => Some("jpg"),
        "image/webp" => Some("webp"),
        "audio/wav" => Some("wav"),
        "audio/mpeg" => Some("mp3"),
        _ => None,
    }
}

/// Splits trailing TurnForge receipt lines (`\n\n[附件 · mime · bytes B · sha256]`)
/// from the clean user text, preserving original attachment order.
pub(crate) fn parse_question_attachments(input: &str) -> (&str, Vec<AttachmentRef>) {
    let mut rest = input;
    let mut items = Vec::new();
    while let Some(prefix_and_marker) = rest.strip_suffix(']') {
        let Some((before, inner)) = prefix_and_marker.rsplit_once("\n\n[附件 · ") else {
            break;
        };
        let Some(parsed) = parse_marker_inner(inner) else {
            break;
        };
        items.push(parsed);
        rest = before;
    }
    items.reverse();
    (rest, items)
}

fn parse_marker_inner(inner: &str) -> Option<AttachmentRef> {
    let mut parts = inner.split(" · ");
    let mime = parts.next()?;
    let size = parts.next()?.strip_suffix(" B")?;
    let sha256 = parts.next()?;
    if parts.next().is_some() {
        return None;
    }
    ext_for_mime(mime)?;
    let bytes: u64 = size.parse().ok()?;
    if !is_valid_sha256(sha256) {
        return None;
    }
    Some(AttachmentRef {
        mime: mime.to_owned(),
        bytes,
        sha256: sha256.to_owned(),
    })
}

pub(crate) fn cache_dir(db: &Path) -> PathBuf {
    db.with_file_name("media")
}

pub(crate) fn file_path(db: &Path, sha256: &str, mime: &str) -> Option<PathBuf> {
    if !is_valid_sha256(sha256) {
        return None;
    }
    let ext = ext_for_mime(mime)?;
    Some(cache_dir(db).join(format!("{sha256}.{ext}")))
}

fn ensure_dir(dir: &Path) -> Result<()> {
    fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

pub(crate) fn store_attachment(
    db: &Path,
    item: &Attachment,
    pinned: &HashSet<String>,
) -> Result<PathBuf> {
    store_raw_bytes(
        db,
        &item.snapshot.info().sha256,
        item.mime,
        item.snapshot.bytes(),
        pinned,
    )
}

pub(crate) fn store_raw_bytes(
    db: &Path,
    sha256: &str,
    mime: &str,
    bytes: &[u8],
    pinned: &HashSet<String>,
) -> Result<PathBuf> {
    ensure!(bytes.len() as u64 <= MAX_ITEM_BYTES, "媒体缓存超限");
    let target = file_path(db, sha256, mime).context("无效的媒体类型或摘要")?;
    let dir = cache_dir(db);
    ensure_dir(&dir)?;
    if load_verified_bytes(db, sha256, mime).is_some() {
        return Ok(target);
    }
    let mut tmp = tempfile::NamedTempFile::new_in(&dir)?;
    tmp.write_all(bytes)?;
    tmp.flush()?;
    tmp.persist(&target).map_err(|e| e.error)?;
    let _ = evict_if_needed(db, MAX_CACHE_BYTES, pinned);
    Ok(target)
}

pub(crate) fn store_batch(db: &Path, batch: &Attachments, pinned: &HashSet<String>) {
    for item in &batch.0 {
        let _ = store_attachment(db, item, pinned);
    }
}

pub(crate) fn load_verified_bytes(db: &Path, sha256: &str, mime: &str) -> Option<Vec<u8>> {
    let path = file_path(db, sha256, mime)?;
    let meta = fs::symlink_metadata(&path).ok()?;
    if !meta.is_file() || meta.len() > MAX_ITEM_BYTES {
        return None;
    }
    let mut data = Vec::with_capacity(meta.len() as usize);
    fs::File::open(&path)
        .ok()?
        .take(MAX_ITEM_BYTES + 1)
        .read_to_end(&mut data)
        .ok()?;
    if data.len() as u64 > MAX_ITEM_BYTES {
        return None;
    }
    let actual = format!("{:x}", Sha256::digest(&data));
    (actual == sha256).then_some(data)
}

pub(crate) fn load_attachment(
    db: &Path,
    sha256: &str,
    mime: &str,
    name: &str,
) -> Result<Attachment> {
    let bytes = load_verified_bytes(db, sha256, mime).context("本地媒体缓存已不存在或已损坏")?;
    Attachment::from_cached(name, bytes)
}

fn evict_if_needed(db: &Path, limit: u64, pinned: &HashSet<String>) -> Result<()> {
    let dir = cache_dir(db);
    let mut entries: Vec<(PathBuf, u64, SystemTime, String)> = Vec::new();
    let mut total = 0u64;
    for entry in fs::read_dir(dir)? {
        let Ok(entry) = entry else { continue };
        let path = entry.path();
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or_default()
            .to_owned();
        if !is_valid_sha256(&stem) {
            continue;
        }
        let len = meta.len();
        total = total.saturating_add(len);
        let modified = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
        entries.push((path, len, modified, stem));
    }
    if total <= limit {
        return Ok(());
    }
    let queued = crate::view::persisted_pinned_hashes(db);
    entries.sort_by_key(|(_, _, modified, _)| *modified);
    for (path, len, _, sha) in entries {
        if total <= limit {
            break;
        }
        if pinned.contains(&sha) || queued.contains(&sha) {
            continue;
        }
        if fs::remove_file(&path).is_ok() {
            total = total.saturating_sub(len);
        }
    }
    Ok(())
}

/// Window-shared in-memory LRU cache for freshly-sent image thumbnails so newly submitted
/// bubbles render immediately without waiting for disk round-trip.
#[derive(Default)]
pub(crate) struct Thumbnails {
    order: VecDeque<String>,
    items: HashMap<String, Arc<RenderImage>>,
}

impl Global for Thumbnails {}

impl Thumbnails {
    pub(crate) fn put(&mut self, sha256: String, image: Arc<RenderImage>) {
        if self.items.contains_key(&sha256) {
            self.order.retain(|k| k != &sha256);
        }
        self.order.push_back(sha256.clone());
        self.items.insert(sha256, image);
        while self.order.len() > MAX_MEM_THUMBS {
            if let Some(old) = self.order.pop_front() {
                self.items.remove(&old);
            }
        }
    }

    pub(crate) fn get(&self, sha256: &str) -> Option<Arc<RenderImage>> {
        self.items.get(sha256).cloned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn parses_ordered_trailing_receipts_and_ignores_non_receipts() {
        let sha_a = "a".repeat(64);
        let sha_b = "b".repeat(64);
        let input = format!(
            "请看这两张图 [普通文本]\n\n[附件 · image/png · 1024 B · {sha_a}]\n\n[附件 · audio/wav · 2048 B · {sha_b}]"
        );
        let (body, items) = parse_question_attachments(&input);
        assert_eq!(body, "请看这两张图 [普通文本]");
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].mime, "image/png");
        assert_eq!(items[0].bytes, 1024);
        assert_eq!(items[0].sha256, sha_a);
        assert_eq!(items[1].mime, "audio/wav");
        assert_eq!(items[1].bytes, 2048);
        assert_eq!(items[1].sha256, sha_b);

        // Malformed sha or unsupported mime stays in body untouched.
        let bad = "正文\n\n[附件 · image/png · 10 B · not-a-sha]";
        let (b, parsed) = parse_question_attachments(bad);
        assert_eq!(b, bad);
        assert!(parsed.is_empty());
    }

    #[test]
    fn cas_stores_verifies_and_evicts_unpinned_entries() {
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("sessions.sqlite");
        let mut png1 = Cursor::new(Vec::new());
        image::RgbaImage::from_pixel(4, 4, image::Rgba([255, 0, 0, 255]))
            .write_to(&mut png1, image::ImageFormat::Png)
            .unwrap();
        let mut png2 = Cursor::new(Vec::new());
        image::RgbaImage::from_pixel(4, 4, image::Rgba([0, 255, 0, 255]))
            .write_to(&mut png2, image::ImageFormat::Png)
            .unwrap();
        let a1 = Attachment::pasted(png1.into_inner()).unwrap();
        let a2 = Attachment::pasted(png2.into_inner()).unwrap();
        let sha1 = a1.snapshot.info().sha256.clone();
        let sha2 = a2.snapshot.info().sha256.clone();
        let empty = HashSet::new();
        let path1 = store_attachment(&db, &a1, &empty).unwrap();
        let _path2 = store_attachment(&db, &a2, &empty).unwrap();

        let restored = load_attachment(&db, &sha1, "image/png", "test.png").unwrap();
        assert_eq!(restored.snapshot.info().sha256, sha1);

        // Tampering with file contents invalidates verified load.
        let original = fs::read(&path1).unwrap();
        fs::write(&path1, b"corrupted").unwrap();
        assert!(load_verified_bytes(&db, &sha1, "image/png").is_none());
        fs::write(&path1, &original).unwrap();
        assert!(load_verified_bytes(&db, &sha1, "image/png").is_some());

        // Eviction respects pinned hashes.
        let mut pinned = HashSet::new();
        pinned.insert(sha1.clone());
        evict_if_needed(&db, 1, &pinned).unwrap();
        assert!(load_verified_bytes(&db, &sha1, "image/png").is_some());
        assert!(load_verified_bytes(&db, &sha2, "image/png").is_none());
    }
}
