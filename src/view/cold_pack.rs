//! Offscreen lossless compression for parked idle conversation histories.
//!
//! Keeps recently used sessions hot and uncompressed while deflating older parked
//! sessions in memory (dropping derived `AnswerParts` / `Reference` caches) so many
//! long conversations stay instantly recoverable without SQLite disk reads or
//! unbounded RAM growth.

use anyhow::{Context, Result, bail};
use flate2::{Compression, read::DeflateDecoder, write::DeflateEncoder};
use std::io::{Read, Write};
use turnforge::{ImageRef, Turn};

use crate::store::Timeline;
const FORMAT_VERSION: u8 = 2;

/// Compact deflate-compressed representation of a parked session's completed turns.
pub(crate) struct ColdPack {
    compressed: Vec<u8>,
    raw_bytes: usize,
    #[cfg(test)]
    turn_count: usize,
}

impl ColdPack {
    /// Compresses `turns` using fast deflate. Returns `None` if `turns` is empty.
    pub(crate) fn pack(turns: &[Turn], timeline: &Timeline) -> Option<Self> {
        if turns.is_empty() {
            return None;
        }
        let mut raw = Vec::new();
        raw.push(FORMAT_VERSION);
        push_u32(&mut raw, turns.len());
        for turn in turns {
            push_str(&mut raw, &turn.request);
            push_str(&mut raw, &turn.input);
            push_str(&mut raw, &turn.output);
            push_media(&mut raw, &turn.images);
            push_media(&mut raw, &turn.audio);
        }
        serde_json::to_writer(&mut raw, timeline).ok()?;
        let raw_bytes = raw.len();
        let mut encoder = DeflateEncoder::new(Vec::new(), Compression::fast());
        encoder.write_all(&raw).ok()?;
        let compressed = encoder.finish().ok()?;
        Some(Self {
            compressed,
            raw_bytes,
            #[cfg(test)]
            turn_count: turns.len(),
        })
    }

    /// Restores the original [`Turn`] vector losslessly.
    pub(crate) fn unpack(&self) -> Result<(Vec<Turn>, Timeline)> {
        let mut decoder = DeflateDecoder::new(self.compressed.as_slice());
        let mut raw = Vec::with_capacity(self.raw_bytes);
        decoder.read_to_end(&mut raw).context("冷块解压失败")?;
        let mut cursor = raw.as_slice();
        let version = read_u8(&mut cursor)?;
        if version != FORMAT_VERSION {
            bail!("不支持的冷块版本: {version}");
        }
        let count = read_u32(&mut cursor)? as usize;
        let mut turns = Vec::with_capacity(count);
        for _ in 0..count {
            let request = read_str(&mut cursor)?;
            let input = read_str(&mut cursor)?;
            let output = read_str(&mut cursor)?;
            let images = read_media(&mut cursor)?;
            let audio = read_media(&mut cursor)?;
            turns.push(Turn {
                images,
                audio,
                request,
                input,
                output,
            });
        }
        Ok((turns, serde_json::from_slice(cursor)?))
    }

    #[cfg(test)]
    pub(crate) fn compressed_bytes(&self) -> usize {
        self.compressed.len()
    }

    #[cfg(test)]
    pub(crate) fn raw_bytes(&self) -> usize {
        self.raw_bytes
    }

    #[cfg(test)]
    pub(crate) fn turn_count(&self) -> usize {
        self.turn_count
    }
}

fn push_u32(out: &mut Vec<u8>, value: usize) {
    let v = u32::try_from(value).unwrap_or(u32::MAX);
    out.extend_from_slice(&v.to_le_bytes());
}

fn push_u64(out: &mut Vec<u8>, value: usize) {
    out.extend_from_slice(&(value as u64).to_le_bytes());
}

fn push_str(out: &mut Vec<u8>, s: &str) {
    push_u32(out, s.len());
    out.extend_from_slice(s.as_bytes());
}

fn push_media(out: &mut Vec<u8>, items: &[ImageRef]) {
    push_u32(out, items.len());
    for item in items {
        push_str(out, &item.mime_type);
        push_str(out, &item.sha256);
        push_u64(out, item.bytes);
    }
}

fn read_u8(src: &mut &[u8]) -> Result<u8> {
    let Some((&first, rest)) = src.split_first() else {
        bail!("冷块数据截断");
    };
    *src = rest;
    Ok(first)
}

fn read_u32(src: &mut &[u8]) -> Result<u32> {
    if src.len() < 4 {
        bail!("冷块数据截断");
    }
    let (head, rest) = src.split_at(4);
    *src = rest;
    Ok(u32::from_le_bytes(head.try_into().unwrap()))
}

fn read_u64(src: &mut &[u8]) -> Result<u64> {
    if src.len() < 8 {
        bail!("冷块数据截断");
    }
    let (head, rest) = src.split_at(8);
    *src = rest;
    Ok(u64::from_le_bytes(head.try_into().unwrap()))
}

fn read_str(src: &mut &[u8]) -> Result<String> {
    let len = read_u32(src)? as usize;
    if src.len() < len {
        bail!("冷块字符串截断");
    }
    let (bytes, rest) = src.split_at(len);
    *src = rest;
    Ok(std::str::from_utf8(bytes)?.to_owned())
}

fn read_media(src: &mut &[u8]) -> Result<Vec<ImageRef>> {
    let count = read_u32(src)? as usize;
    let mut items = Vec::with_capacity(count);
    for _ in 0..count {
        let mime_type = read_str(src)?;
        let sha256 = read_str(src)?;
        let bytes = usize::try_from(read_u64(src)?).context("媒体大小超出范围")?;
        items.push(ImageRef {
            mime_type,
            sha256,
            bytes,
        });
    }
    Ok(items)
}

#[cfg(test)]
mod tests {
    use super::ColdPack;
    use turnforge::{ImageRef, Turn};

    #[test]
    fn cold_pack_round_trips_turns_with_media_and_shrinks_markdown_memory() {
        let turns: Vec<Turn> = (0..40)
            .map(|i| Turn {
                request: format!("req-{i}"),
                input: format!("第 {i} 轮：请检查 src/view/conversation.rs 中的虚拟列表实现。"),
                output: format!(
                    "## 分析 #{i}\n\n```rust\nfn render_row(ix: usize) -> usize {{ ix + {i} }}\n```\n\n\
                     这是一段用于测试冷块压缩比的重复 Markdown 说明与代码示例。\n"
                )
                .repeat(4),
                images: if i % 5 == 0 {
                    vec![ImageRef {
                        mime_type: "image/png".into(),
                        sha256: "abc123".into(),
                        bytes: 4096,
                    }]
                } else {
                    vec![]
                },
                audio: if i == 3 {
                    vec![ImageRef {
                        mime_type: "audio/wav".into(),
                        sha256: "def456".into(),
                        bytes: 8192,
                    }]
                } else {
                    vec![]
                },
            })
            .collect();

        let timeline = super::Timeline::from([(
            turns[0].request.clone(),
            turnforge::TurnParts {
                items: vec![turnforge::TurnPart::Summary {
                    text: "示例摘要".into(),
                }],
                ..Default::default()
            },
        )]);
        let pack = ColdPack::pack(&turns, &timeline).expect("non-empty turns must pack");
        assert_eq!(pack.turn_count(), 40);
        assert!(
            pack.compressed_bytes() * 3 < pack.raw_bytes(),
            "expected >3x compression on Markdown turns (raw={}, compressed={})",
            pack.raw_bytes(),
            pack.compressed_bytes()
        );
        let (restored, metadata) = pack.unpack().unwrap();
        assert_eq!(metadata, timeline);
        assert_eq!(restored.len(), turns.len());
        for (orig, dec) in turns.iter().zip(&restored) {
            assert_eq!(orig.request, dec.request);
            assert_eq!(orig.input, dec.input);
            assert_eq!(orig.output, dec.output);
            assert_eq!(orig.images, dec.images);
            assert_eq!(orig.audio, dec.audio);
        }
        assert!(ColdPack::pack(&[], &timeline).is_none());
    }
}
