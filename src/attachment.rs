//! Single-use snapshot. Never reinterpret a path or a historical receipt as media.
use anyhow::{Result, ensure};
use std::{fs, io::Read, path::Path};

const LIMIT: u64 = 4 * 1024 * 1024;
#[derive(Clone)]
pub struct Attachment {
    pub name: String,
    pub mime: &'static str,
    pub snapshot: turnforge::Attachment,
    pub preview: Option<std::sync::Arc<gpui_kit::RenderImage>>,
}

impl Attachment {
    pub fn read(path: &Path) -> Result<Self> {
        ensure!(path.symlink_metadata()?.is_file(), "请选择普通文件");
        let mut data = Vec::new();
        fs::File::open(path)?
            .take(LIMIT + 1)
            .read_to_end(&mut data)?;
        Self::from_bytes(path, data)
    }

    pub fn pasted(data: Vec<u8>) -> Result<Self> {
        if data.starts_with(b"BM") {
            let img = decode(&data)?;
            let mut out = std::io::Cursor::new(Vec::new());
            img.write_to(&mut out, image::ImageFormat::Png)?;
            return Self::from_bytes(Path::new("截图.png"), out.into_inner());
        }
        Self::from_bytes(Path::new("剪贴板图片"), data)
    }

    pub(crate) fn from_cached(name: &str, data: Vec<u8>) -> Result<Self> {
        Self::from_bytes(Path::new(name), data)
    }

    fn from_bytes(path: &Path, data: Vec<u8>) -> Result<Self> {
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
        let preview = if mime.starts_with("image/") {
            decode(snapshot.bytes()).ok().map(|img| {
                let mut rgba = img.thumbnail(208, 208).into_rgba8();
                for pixel in rgba.pixels_mut() {
                    pixel.0.swap(0, 2);
                }
                std::sync::Arc::new(gpui_kit::RenderImage::new([image::Frame::new(rgba)]))
            })
        } else {
            None
        };
        Ok(Self {
            preview,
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
fn decode(data: &[u8]) -> Result<image::DynamicImage> {
    let mut reader = image::ImageReader::new(std::io::Cursor::new(data)).with_guessed_format()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(8192);
    limits.max_image_height = Some(8192);
    limits.max_alloc = Some(128 * 1024 * 1024);
    reader.limits(limits);
    Ok(reader.decode()?)
}

#[derive(Clone, Default)]
pub struct Attachments(pub Vec<Attachment>);
impl Attachments {
    pub fn push(&mut self, item: Attachment) -> Result<()> {
        ensure!(self.0.len() < 8, "最多添加 8 个媒体附件");
        let bytes = self
            .0
            .iter()
            .map(|a| a.snapshot.bytes().len())
            .sum::<usize>();
        ensure!(
            bytes + item.snapshot.bytes().len() <= LIMIT as usize,
            "媒体附件总计最多 4 MiB"
        );
        self.0.push(item);
        Ok(())
    }
    pub fn receipt(&self, input: &str) -> String {
        self.0
            .iter()
            .fold(input.to_owned(), |s, item| item.receipt(&s))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bitmap_paste_generates_png_and_ordered_bounded_receipts() {
        let mut data = std::io::Cursor::new(Vec::new());
        image::RgbaImage::new(8, 6)
            .write_to(&mut data, image::ImageFormat::Bmp)
            .unwrap();
        let a = Attachment::pasted(data.into_inner()).unwrap();
        assert_eq!(a.mime, "image/png");
        assert!(a.preview.is_some());
        let mut batch = Attachments::default();
        for _ in 0..8 {
            batch.push(a.clone()).unwrap();
        }
        assert!(batch.push(a).is_err());
        assert_eq!(batch.receipt("review").matches("image/png").count(), 8);
    }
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
