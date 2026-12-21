use super::*;
use crate::attachment::{Attachment, Attachments};
use anyhow::{Context as _, Result, ensure};

pub(super) enum Import {
    Paths(Vec<PathBuf>),
    Picture(Vec<u8>),
    Picker,
}

fn prepare(
    root: &Path,
    source: Import,
    mut batch: Attachments,
) -> Result<(Attachments, Vec<String>)> {
    let mut refs = Vec::new();
    match source {
        Import::Paths(paths) => {
            ensure!(paths.len() <= 32, "一次最多引用 32 个文件或目录");
            for path in paths {
                let ext = path
                    .extension()
                    .and_then(|e| e.to_str())
                    .unwrap_or_default()
                    .to_ascii_lowercase();
                if matches!(
                    ext.as_str(),
                    "png" | "jpg" | "jpeg" | "webp" | "mp3" | "wav"
                ) && !path.is_dir()
                {
                    batch.push(Attachment::read(&path)?)?;
                    continue;
                }
                let relative = dunce::simplified(&path)
                    .strip_prefix(dunce::simplified(root))
                    .context("普通文件和目录只能引用当前工作区内的路径")?;
                refs.push(crate::files::mention(root, relative)?);
            }
        }
        Import::Picture(data) => batch.push(Attachment::pasted(data)?)?,
        Import::Picker => unreachable!(),
    }
    Ok((batch, refs))
}

impl Desk {
    pub(super) fn import(&mut self, source: Import, w: &mut Window, cx: &mut Context<Self>) {
        if self.composer_blocked() || !self.transcript_visible() {
            return;
        }
        let Some(ws) = &self.workspace else { return };
        let root = ws.root.clone();
        let topic = self.selected.clone();
        let batch = self.attachment.clone().unwrap_or_default();
        let old = batch.0.len();
        let picker = matches!(source, Import::Picker).then(|| {
            cx.prompt_for_paths(PathPromptOptions {
                files: true,
                directories: false,
                multiple: true,
                prompt: Some("添加图片、音频或工作区文件".into()),
            })
        });
        self.picking = true;
        cx.spawn_in(w, async move |this, cx| {
            let source = if let Some(picker) = picker {
                match picker.await {
                    Ok(Ok(paths)) => Ok(paths.map(Import::Paths)),
                    _ => Err(anyhow::anyhow!("无法打开系统文件选择器")),
                }
            } else {
                Ok(Some(source))
            };
            let dir = root.clone();
            let result = cx
                .background_spawn(async move {
                    source?
                        .map(|source| prepare(&dir, source, batch))
                        .transpose()
                })
                .await;
            let _ = this.update_in(cx, |s, w, cx| {
                s.picking = false;
                cx.notify();
                if s.selected != topic || s.workspace.as_ref().is_none_or(|ws| ws.root != root) {
                    return;
                }
                let (batch, refs) = match result {
                    Ok(Some(prepared)) => prepared,
                    Ok(None) => return,
                    Err(err) => {
                        s.notice = Some(format!("未添加 · {err}"));
                        return;
                    }
                };
                if s.composer_blocked()
                    || !s.transcript_visible()
                    || s.attachment.as_ref().map_or(0, |a| a.0.len()) != old
                {
                    s.notice = Some("草稿状态已变化，请重新添加。".into());
                    return;
                }
                if batch.0.len() > old && (s.job.is_some() || !s.data.queued.is_empty()) {
                    s.notice = Some("媒体附件需等当前任务和队列完成后再添加。".into());
                    return;
                }
                if !refs.is_empty() {
                    let value = s.input.read(cx).value();
                    let space = if value.is_empty() || value.ends_with(char::is_whitespace) {
                        ""
                    } else {
                        " "
                    };
                    if let Err(err) =
                        s.append_to_draft(format!("{space}{} ", refs.join(" ")), w, cx)
                    {
                        s.notice = Some(err.into());
                        return;
                    }
                }
                s.attachment = (!batch.0.is_empty()).then_some(batch);
                s.notice = None;
                s.input.update(cx, |i, cx| i.focus(w, cx));
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn attachment_row(
        &self,
        media: &Attachments,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        h_flex()
            .w_full()
            .flex_wrap()
            .gap_1()
            .text_size(px(12.))
            .children(media.0.iter().enumerate().map(|(ix, item)| {
                let info = item.snapshot.info();
                let label = format!(
                    "{} · {} · {} B · 将发送原文件，点击移除",
                    item.name, item.mime, info.bytes
                );
                Button::new(("detach", ix))
                    .small()
                    .outline()
                    .h(px(36.))
                    .disabled(self.picking)
                    .when_some(item.preview.clone(), |b, image| {
                        b.child(img(image).size(px(26.)).object_fit(ObjectFit::Contain))
                    })
                    .child(div().max_w(px(106.)).truncate().child(item.name.clone()))
                    .child(icon(I::Close, palette().muted, 12.))
                    .tooltip(label.clone())
                    .accessibility_label(label)
                    .on_click(cx.listener(move |s, _, _, cx| {
                        if !s.picking
                            && let Some(media) = s.attachment.as_mut()
                            && ix < media.0.len()
                        {
                            media.0.remove(ix);
                            if media.0.is_empty() {
                                s.attachment = None;
                            }
                            cx.notify();
                        }
                    }))
            }))
    }
}

#[cfg(test)]
mod tests {
    use super::{Attachments, Import, prepare};
    #[test]
    fn dragged_files_and_directories_stay_in_the_active_workspace() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let file = root.join("a b.md");
        let folder = root.join("src");
        std::fs::create_dir(&folder).unwrap();
        std::fs::write(&file, "do not inline").unwrap();
        let (batch, refs) = prepare(
            &root,
            Import::Paths(vec![file.clone(), folder.clone()]),
            Attachments::default(),
        )
        .unwrap();
        assert!(batch.0.is_empty());
        assert_eq!(refs, [r#"@"a b.md""#, r#"@"src""#]);
        assert!(prepare(&folder, Import::Paths(vec![file]), Attachments::default()).is_err());
    }
}
