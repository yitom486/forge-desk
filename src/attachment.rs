//! Single-use snapshot. Never reinterpret a path or a historical receipt as media.
use anyhow::{Result, ensure};
use std::{fs, io::Read, path::Path};

const LIMIT: u64 = 4 * 1024 * 1024;
#[derive(Clone)]
pub struct Attachment {
    pub name: String,
    pub mime: &'static str,
    pub snapshot: turnforge::Attachment,
}

impl Attachment {
    pub fn read(path: &Path) -> Result<Self> {
        ensure!(path.symlink_metadata()?.is_file(), "请选择普通文件");
        let mut data = Vec::new();
        fs::File::open(path)?
            .take(LIMIT + 1)
            .read_to_end(&mut data)?;
        ensure!(data.len() as u64 <= LIMIT, "附件最大为 4 MiB");
        let mime = match infer::get(&data).map(|kind| kind.mime_type()) {
            Some(m @ ("image/png" | "image/jpeg" | "image/webp" | "audio/mpeg")) => m,
            Some("audio/x-wav") => "audio/wav",
            _ => anyhow::bail!("支持 PNG、JPEG、WebP、WAV 和 MP3"),
        };
        let snapshot = if mime.starts_with("image/") {
            turnforge::Attachment::new(mime, data)?
        } else {
            turnforge::Attachment::audio(mime, data)?
        };
        let name = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .chars()
            .filter(|c| !c.is_control())
            .collect();
        Ok(Self {
            name,
            mime,
            snapshot,
        })
    }

    pub fn receipt(&self, input: &str) -> String {
        let info = self.snapshot.info();
        format!(
            "{input}\n\n[附件 · {} · {} B · {}]",
            info.mime_type, info.bytes, info.sha256
        )
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn file_type_size_and_receipt_are_checked() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("fake.png");
        fs::write(&f, "text").unwrap();
        assert!(Attachment::read(&f).is_err());
        fs::write(&f, b"\x89PNG\r\n\x1a\n").unwrap();
        let a = Attachment::read(&f).unwrap();
        assert!(!a.snapshot.info().is_audio());
        assert_eq!(a.snapshot.bytes(), b"\x89PNG\r\n\x1a\n");
        assert!(
            a.receipt("question")
                .starts_with("question\n\n[附件 · image/png · 8 B · ")
        );
        assert!(!a.receipt("question").contains("fake.png"));
        fs::OpenOptions::new()
            .write(true)
            .open(&f)
            .unwrap()
            .set_len(LIMIT + 1)
            .unwrap();
        assert!(Attachment::read(&f).is_err());
    }
}
