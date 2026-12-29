//! Read-only document views for the Files panel and detached reader.
use super::*;
use anyhow::{Context as _, Result, ensure};
use gpui_kit::{base::ScrollBounce, component::scroll::ScrollableElement as _};
use hayro::{
    PixmapSettings, RenderCache, hayro_syntax::Pdf, vello_cpu::color::palette::css::WHITE,
};
use std::{io::Read, rc::Rc, sync::Arc};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Format {
    Markdown,
    Html,
    Pdf,
    Image,
    Svg,
}

impl Format {
    pub(super) fn detect(path: &Path) -> Option<Self> {
        match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
            "md" | "markdown" | "mdown" => Some(Self::Markdown),
            "htm" | "html" => Some(Self::Html),
            "pdf" => Some(Self::Pdf),
            "png" | "jpg" | "jpeg" | "webp" | "gif" => Some(Self::Image),
            "svg" => Some(Self::Svg),
            _ => None,
        }
    }
}

fn open_pdf(root: &Path, path: &Path) -> Result<Pdf> {
    const LIMIT: u64 = 32 * 1024 * 1024;
    let file = std::fs::File::open(files::resolve(root, path)?)?;
    ensure!(file.metadata()?.len() <= LIMIT, "PDF 预览上限为 32 MiB");
    let mut bytes = vec![];
    file.take(LIMIT + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= LIMIT as usize, "PDF 预览上限为 32 MiB");
    let pdf = Pdf::new(bytes).map_err(|_| anyhow::anyhow!("无法打开 PDF，请检查文件或密码保护"))?;
    ensure!(!pdf.pages().is_empty(), "PDF 没有可预览的页面");
    Ok(pdf)
}

fn raster(pdf: &Pdf, index: usize) -> Result<Arc<RenderImage>> {
    let page = pdf.pages().get(index).context("页码超出范围")?;
    let (width, height) = page.render_dimensions();
    let scale = (2048. / width.max(height)).min(3.);
    ensure!(
        [width, height]
            .iter()
            .all(|d| (1.0..=2049.).contains(&(d * scale))),
        "不支持该 PDF 页面尺寸"
    );
    let image = hayro::render(
        page,
        &RenderCache::new(),
        &Default::default(),
        &Default::default(),
        &PixmapSettings {
            x_scale: scale,
            y_scale: scale,
            bg_color: WHITE,
        },
    );
    let mut rgba = image::RgbaImage::from_raw(
        image.width().into(),
        image.height().into(),
        image.data_as_u8_slice().to_vec(),
    )
    .context("页面像素无效")?;
    for pixel in rgba.pixels_mut() {
        pixel.0.swap(0, 2);
    }
    Ok(Arc::new(RenderImage::new([image::Frame::new(rgba)])))
}

enum Loaded {
    Markdown {
        source: String,
        parts: Box<conversation::AnswerParts>,
    },
    Html(String),
    Page(Arc<Pdf>, Result<Arc<RenderImage>>),
    Picture {
        image: Arc<RenderImage>,
        width: u32,
        height: u32,
        kind: &'static str,
    },
}

enum Content {
    Loading,
    Error(String),
    Markdown {
        source: Rc<String>,
        parts: Rc<conversation::AnswerParts>,
        list: ListState,
        segments: Rc<conversation::segment_cache::Segments>,
    },
    Html(Entity<TextViewState>),
    Page {
        pdf: Arc<Pdf>,
        index: usize,
        image: Result<Arc<RenderImage>>,
    },
    Picture {
        image: Arc<RenderImage>,
        width: u32,
        height: u32,
        kind: &'static str,
    },
}

pub(super) struct Reader {
    root: PathBuf,
    path: PathBuf,
    format: Format,
    content: Content,
    task: Option<Task<()>>,
    detached: bool,
}

impl Reader {
    pub(super) fn window(root: PathBuf, path: PathBuf, format: Format, index: usize, cx: &mut App) {
        gpui_kit::open_window(
            window_options("ForgeDesk · 文档预览", cx),
            cx,
            move |w, cx| {
                theme::watch(w);
                Self::open(root, path, format, index, true, cx)
            },
        )
        .detach_and_log_err(cx);
    }

    pub(super) fn open(
        root: PathBuf,
        path: PathBuf,
        format: Format,
        index: usize,
        detached: bool,
        cx: &mut App,
    ) -> Entity<Self> {
        cx.new(|cx| {
            cx.on_release(|s: &mut Self, cx| s.release_page(cx))
                .detach();
            let mut reader = Self {
                root,
                path,
                format,
                detached,
                content: Content::Loading,
                task: None,
            };
            reader.load(None, index, cx);
            reader
        })
    }

    pub(super) fn expand(&self, cx: &mut App) {
        let index = match &self.content {
            Content::Page { index, .. } => *index,
            _ => 0,
        };
        Self::window(self.root.clone(), self.path.clone(), self.format, index, cx);
    }

    fn release_page(&mut self, cx: &mut App) {
        match &self.content {
            Content::Page {
                image: Ok(image), ..
            }
            | Content::Picture { image, .. } => {
                cx.drop_image(image.clone(), None);
            }
            Content::Markdown { segments, .. } => {
                segments.trim(0);
            }
            _ => {}
        }
    }

    fn load(&mut self, book: Option<Arc<Pdf>>, index: usize, cx: &mut Context<Self>) {
        let (root, path, format) = (self.root.clone(), self.path.clone(), self.format);
        // Keep one page in the atlas. A closed or replaced reader owns no pending UI update.
        self.release_page(cx);
        self.content = Content::Loading;
        self.task = Some(cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| -> Result<_> {
                        if format == Format::Pdf {
                            let pdf = match book {
                                Some(pdf) => pdf,
                                None => Arc::new(open_pdf(&root, &path)?),
                            };
                            let image = raster(&pdf, index);
                            return Ok(Loaded::Page(pdf, image));
                        }
                        if matches!(format, Format::Image | Format::Svg) {
                            let (image, width, height, kind) =
                                conversation::rich::load_workspace_image(&root, &path)?;
                            return Ok(Loaded::Picture {
                                image,
                                width,
                                height,
                                kind,
                            });
                        }
                        let text = files::Document::open(&root, &path)?.original;
                        if format == Format::Markdown {
                            let parts = conversation::AnswerParts::from_source(&text);
                            return Ok(Loaded::Markdown {
                                source: text,
                                parts: Box::new(parts),
                            });
                        }
                        Ok(Loaded::Html(text))
                    }))
                    .unwrap_or_else(|_| Err(anyhow::anyhow!("文档无法渲染")))
                })
                .await;
            let _ = this.update(cx, |s, cx| {
                s.content = match result {
                    Ok(Loaded::Page(pdf, image)) => Content::Page { pdf, index, image },
                    Ok(Loaded::Picture {
                        image,
                        width,
                        height,
                        kind,
                    }) => Content::Picture {
                        image,
                        width,
                        height,
                        kind,
                    },
                    Ok(Loaded::Markdown { source, parts }) => {
                        let list = ListState::new(parts.page_count(), ListAlignment::Top, px(600.))
                            .with_uniform_item_height(px(180.));
                        Content::Markdown {
                            source: Rc::new(source),
                            parts: Rc::from(parts),
                            list,
                            segments: Rc::new(conversation::segment_cache::Segments::default()),
                        }
                    }
                    Ok(Loaded::Html(text)) => {
                        Content::Html(cx.new(|cx| TextViewState::html(&text, cx)))
                    }
                    Err(e) => Content::Error(e.to_string()),
                };
                cx.notify();
            });
        }));
        cx.notify();
    }
}

impl Render for Reader {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut bar = h_flex().gap_1().flex_shrink_0();
        if self.detached {
            bar = bar.child(
                div()
                    .min_w_0()
                    .truncate()
                    .child(self.path.display().to_string()),
            );
        }
        let content = match &self.content {
            Content::Loading => div().child("正在渲染文档…").into_any_element(),
            Content::Error(error) => div().child(error.clone()).into_any_element(),
            Content::Markdown {
                source,
                parts,
                list,
                segments,
            } => {
                bar = bar.child("Markdown");
                let root = self.root.clone();
                let source = source.clone();
                let parts = parts.clone();
                let segments = segments.clone();
                let total = parts.page_count();
                let rows = gpui_kit::list(list.clone(), move |row, _, cx| {
                    let (start, end) = parts.page_bounds(row);
                    let (continuation, more) = parts.code_page(start, end);
                    let slice = parts.display(&source, start, end);
                    let slice_media =
                        parts.has_media && conversation::rich::slice_has_media(&slice);
                    let slice_rich =
                        parts.has_rich && conversation::rich::slice_has_rich(&slice, false);
                    let text = if let Some(state) = segments.get("reader", start, &slice, cx) {
                        TextView::new(&state)
                    } else {
                        TextView::markdown(
                            SharedString::from(format!("reader-{row}-{start}")),
                            slice.into_owned(),
                        )
                    };
                    let mut code_style = StyleRefinement::default();
                    if continuation {
                        code_style = code_style.pt_0().rounded_t_none().border_t_0();
                    }
                    if more {
                        code_style = code_style.pb_0().rounded_b_none().border_b_0();
                    }
                    div()
                        .w_full()
                        .min_w_0()
                        .pr_3()
                        .when(row + 1 < total && !more, |el| el.pb_3())
                        .child(
                            conversation::rich::attach(
                                text,
                                conversation::rich::RichContext {
                                    root: slice_media.then(|| root.clone()),
                                    media: slice_media,
                                    streaming: false,
                                    rich: slice_rich,
                                    desk: None,
                                    row,
                                },
                            )
                            .selectable(true)
                            .scrollable(false)
                            .style(conversation::markdown_style(code_style)),
                        )
                        .into_any_element()
                })
                .size_full();
                div()
                    .relative()
                    .size_full()
                    .child(
                        ScrollBounce::new("reader-markdown-bounce", list, rows)
                            .enabled(ScrollBounce::enabled_by_default() && !cx.reduce_motion()),
                    )
                    .vertical_scrollbar(list)
                    .into_any_element()
            }
            Content::Html(state) => {
                bar = bar.child("静态 HTML");
                conversation::rich::attach(
                    TextView::new(state),
                    conversation::rich::RichContext {
                        root: Some(self.root.clone()),
                        media: false,
                        streaming: false,
                        rich: false,
                        desk: None,
                        row: 0,
                    },
                )
                .selectable(true)
                .scrollable(true)
                .size_full()
                .into_any_element()
            }
            Content::Picture {
                image,
                width,
                height,
                kind,
            } => {
                bar = bar.child(
                    div()
                        .text_size(px(12.))
                        .text_color(rgb(palette().muted))
                        .child(format!("{kind} · {width} × {height}")),
                );
                div()
                    .size_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .p_2()
                    .rounded_md()
                    .bg(rgb(palette().surface))
                    .border_1()
                    .border_color(rgb(palette().border))
                    .child(
                        img(image.clone())
                            .size_full()
                            .object_fit(ObjectFit::Contain),
                    )
                    .into_any_element()
            }
            Content::Page {
                pdf,
                index: page,
                image,
            } => {
                let index = *page;
                let len = pdf.pages().len();
                let turn = |id: &'static str, label: &'static str, to: Option<usize>| {
                    let pdf = pdf.clone();
                    Button::new(id)
                        .small()
                        .ghost()
                        .label(label)
                        .disabled(to.is_none())
                        .on_click(cx.listener(move |s, _, _, cx| {
                            if let Some(to) = to {
                                s.load(Some(pdf.clone()), to, cx);
                            }
                        }))
                };
                bar = bar
                    .child(turn("prev-page", "上页", index.checked_sub(1)))
                    .child(format!("{} / {len}", index + 1))
                    .child(turn(
                        "next-page",
                        "下页",
                        (index + 1 < len).then_some(index + 1),
                    ));
                match image {
                    Ok(image) => img(image.clone())
                        .size_full()
                        .object_fit(ObjectFit::Contain)
                        .into_any_element(),
                    Err(e) => div().child(e.to_string()).into_any_element(),
                }
            }
        };
        let titlebar = self.detached.then(|| {
            crate::view::client_titlebar(
                format!("ForgeDesk · 文档预览 · {}", self.path.display()),
                window,
                None,
            )
        });
        v_flex()
            .size_full()
            .min_h_0()
            .text_size(px(13.))
            .text_color(rgb(palette().text))
            .bg(rgb(palette().background))
            .when_some(titlebar.flatten(), |el, bar| el.child(bar))
            .child(
                v_flex()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .gap_2()
                    .when(self.detached, |el| {
                        el.p_4().child(crate::view::wheel::listener(window, cx))
                    })
                    .when(!self.detached, |el| el.p_2().rounded_md())
                    .child(bar)
                    .child(
                        div()
                            .id("document-body")
                            .test_support()
                            .min_h_0()
                            .flex_1()
                            .w_full()
                            .overflow_hidden()
                            .child(content),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::{Format, Path, open_pdf, raster};

    #[test]
    fn pdf_bounds_and_page_selection() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let path = Path::new("文档.PDF");
        assert!(Format::detect(path) == Some(Format::Pdf));
        std::fs::write(root.join(path), b"not a PDF").unwrap();
        assert!(open_pdf(&root, path).is_err());
        std::fs::write(
            root.join(path),
            include_bytes!("../../tests/fixtures/preview.pdf"),
        )
        .unwrap();
        let pdf = open_pdf(&root, path).unwrap();
        assert_eq!(pdf.pages().len(), 2);
        assert!(raster(&pdf, 2).is_err());
        assert!(open_pdf(&root, Path::new("../文档.PDF")).is_err());
    }

    #[cfg(feature = "ui-tests")]
    #[gpui_kit::test]
    fn native_document_preview(cx: &mut gpui_kit::TestAppContext) {
        use super::{Content, PathBuf, Reader};
        use gpui_kit::{AppContext, base::Root, px, size, test::TestWindowExt};
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        std::fs::write(
            root.join("a.pdf"),
            include_bytes!("../../tests/fixtures/preview.pdf"),
        )
        .unwrap();
        std::fs::write(
            root.join("a.html"),
            "<h1>预览</h1><script>hidden()</script><p>正文</p>",
        )
        .unwrap();
        let mut sample_md = String::from("# 预览\n\n|标题|\n|---|\n|正文|\n\n");
        for section in 1..=12 {
            sample_md.push_str(&format!(
                "## 第 {section} 节\n\n这是用于验证分段虚拟列表渲染的长文档段落，包含足够字节触发分页边界。\n\n"
            ));
        }
        std::fs::write(root.join("a.md"), &sample_md).unwrap();
        image::RgbaImage::new(32, 24)
            .save(root.join("a.png"))
            .unwrap();
        std::fs::write(
            root.join("a.svg"),
            r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64"><rect width="64" height="64" fill="#ffb783"/></svg>"##,
        )
        .unwrap();
        cx.update(gpui_kit::init);
        for name in ["a.pdf", "a.md", "a.html", "a.png", "a.svg"] {
            let path = PathBuf::from(name);
            let format = Format::detect(&path).unwrap();
            let mut entity = None;
            let window = cx.open_window(size(px(320.), px(480.)), |w, cx| {
                let view = Reader::open(root.clone(), path, format, 0, false, cx);
                entity = Some(view.clone());
                Root::new(view, w, cx)
            });
            let reader = entity.unwrap();
            cx.run_until_parked();
            cx.update_window(window.into(), |_, w, cx| {
                w.render_frame(cx);
                assert!(w.find("document-body").visible());
                let md = match &reader.read(cx).content {
                    Content::Page {
                        index: 0,
                        image: Ok(_),
                        ..
                    } => {
                        w.click("next-page", cx);
                        None
                    }
                    Content::Picture {
                        width,
                        height,
                        kind,
                        ..
                    } => {
                        assert!(*width > 0 && *height > 0, "{name}");
                        if format == Format::Svg {
                            assert_eq!(*kind, "SVG");
                        } else {
                            assert_eq!(*kind, "PNG");
                        }
                        None
                    }
                    Content::Markdown {
                        source,
                        parts,
                        segments,
                        ..
                    } => Some((source.clone(), parts.clone(), segments.clone())),
                    Content::Html(state) => {
                        let text = state.read(cx).rendered_text();
                        assert!(text.as_str().contains("正文"), "{text:?}");
                        assert!(!text.as_str().contains("hidden()"));
                        None
                    }
                    _ => panic!("cannot preview {name}"),
                };
                if let Some((source, parts, segments)) = md {
                    assert!(
                        parts.page_count() >= 2,
                        "multi-section markdown should segment"
                    );
                    let (start, end) = parts.page_bounds(0);
                    let slice = parts.display(&source, start, end);
                    let state = segments.get("reader", start, &slice, cx).unwrap();
                    let text = state.read(cx).rendered_text();
                    assert!(text.as_str().contains("预览"), "{text:?}");
                    assert!(source.contains("正文"));
                }
            })
            .unwrap();
            if format == Format::Pdf {
                cx.run_until_parked();
                cx.update_window(window.into(), |_, w, cx| {
                    w.render_frame(cx);
                    assert!(matches!(
                        reader.read(cx).content,
                        Content::Page {
                            index: 1,
                            image: Ok(_),
                            ..
                        }
                    ));
                    w.click("prev-page", cx);
                })
                .unwrap();
                cx.run_until_parked();
                cx.update(|cx| {
                    assert!(matches!(
                        reader.read(cx).content,
                        Content::Page {
                            index: 0,
                            image: Ok(_),
                            ..
                        }
                    ))
                });
            }
        }
    }
}
