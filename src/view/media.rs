use super::*;
impl Desk {
    pub(super) fn pick_attachment(&mut self, cx: &mut Context<Self>) {
        if self.picking || self.job.is_some() || !self.data.queued.is_empty() || self.loading {
            return;
        }
        self.picking = true;
        let dialog = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("选择要发送的图片或音频".into()),
        });
        cx.spawn(async move |this, cx| {
            let result = match dialog.await {
                Ok(Ok(Some(paths))) => {
                    cx.background_spawn(async move {
                        paths
                            .first()
                            .map(|p| attachment::Attachment::read(p))
                            .transpose()
                    })
                    .await
                }
                Ok(Ok(None)) => Ok(None),
                _ => Err(anyhow::anyhow!("无法打开系统文件选择器")),
            };
            let _ = this.update(cx, |s, cx| {
                s.picking = false;
                match result {
                    Ok(Some(media)) => {
                        s.attachment = Some(media);
                        s.notice = None;
                    }
                    Err(e) => s.notice = Some(format!("附件读取失败 · {e}")),
                    Ok(None) => {}
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
    pub(super) fn attachment_row(
        &self,
        media: &attachment::Attachment,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        h_flex()
            .gap_2()
            .text_size(px(12.))
            .child(div().flex_1().min_w_0().truncate().child(format!(
                "将原文件发送给当前智能体 · {} · {}",
                media.mime, media.name
            )))
            .child(
                Button::new("detach")
                    .small()
                    .outline()
                    .label("移除附件")
                    .on_click(cx.listener(|s, _, _, cx| {
                        s.attachment = None;
                        cx.notify()
                    })),
            )
    }
}
