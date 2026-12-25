//! Markdown integration uses the existing parser and GPUI's native dialog.
mod assets;
mod blocks;
mod math;
use super::*;
use assets::Source;
pub(in crate::view) use assets::load_workspace_image;
pub(in crate::view) use blocks::RichContext;
pub(in crate::view::conversation) use blocks::wrap_details_blocks;
use gpui_kit::{
    base::text::{MarkdownExtensions, MarkdownNode, MarkdownParseContext, MarkdownPlugin},
    component::WindowExt as _,
};
use markdown::mdast::Node;
use std::sync::Arc;
use url::Url;

fn external(raw: &str) -> Option<Url> {
    if raw.len() > 4096
        || raw
            .chars()
            .any(|c| c.is_control() || c.is_whitespace() || c == '\\')
    {
        return None;
    }
    let (scheme, rest) = raw.split_once("://")?;
    if !matches!(scheme.to_ascii_lowercase().as_str(), "http" | "https")
        || rest.starts_with('/')
        || rest.split(['/', '?', '#']).next()?.contains('@')
    {
        return None;
    }
    let url = Url::parse(raw).ok()?;
    (url.has_host() && url.username().is_empty() && url.password().is_none()).then_some(url)
}

fn confirm(url: Url, w: &mut Window, cx: &mut App) {
    if w.has_active_dialog(cx) {
        return;
    }
    w.open_dialog(cx, move |d, _, _| {
        let target = url.clone();
        d.title("在默认浏览器中打开？")
            .w(px(500.))
            .child(
                div()
                    .text_color(rgb(palette().accent))
                    .child(url.origin().ascii_serialization()),
            )
            .child(
                div()
                    .id("url-preview")
                    .max_h(px(134.))
                    .overflow_scroll()
                    .text_size(px(13.))
                    .child(url.to_string()),
            )
            .footer(
                h_flex()
                    .justify_end()
                    .gap_2()
                    .child(
                        Button::new("cancel-url")
                            .ghost()
                            .label("取消")
                            .on_click(|_, w, cx| w.close_dialog(cx)),
                    )
                    .child(
                        Button::new("open-url")
                            .primary()
                            .label("打开浏览器")
                            .on_click(move |_, w, cx| {
                                w.close_dialog(cx);
                                cx.open_url(target.as_str());
                            }),
                    ),
            )
            .on_ok(|_, _, _| false)
    });
}

pub(in crate::view::conversation) fn cached_thumb(
    db: &Path,
    sha256: &str,
    mime: &str,
    w: &mut Window,
    cx: &mut App,
) -> Option<Result<Arc<RenderImage>, &'static str>> {
    if let Some(mem) = cx
        .try_global::<crate::media_cache::Thumbnails>()
        .and_then(|t| t.get(sha256))
    {
        return Some(Ok(mem));
    }
    let source = Source::CachedMedia {
        db: Arc::new(db.to_path_buf()),
        sha256: SharedString::from(sha256.to_owned()),
        mime: SharedString::from(mime.to_owned()),
        full: false,
    };
    source.fetch(w, cx)
}

pub(in crate::view::conversation) fn enlarge_cached(
    title: SharedString,
    db: PathBuf,
    sha256: String,
    mime: String,
    fallback: Arc<RenderImage>,
    w: &mut Window,
    cx: &mut App,
) {
    let source = Source::CachedMedia {
        db: Arc::new(db),
        sha256: SharedString::from(sha256),
        mime: SharedString::from(mime),
        full: true,
    };
    w.open_dialog(cx, move |d, w, cx| {
        let viewport = w.viewport_size();
        let shown = source
            .fetch(w, cx)
            .and_then(Result::ok)
            .unwrap_or_else(|| fallback.clone());
        d.title(div().truncate().child(title.clone()))
            .w((viewport.width - px(72.)).min(px(1260.)))
            .child(
                img(shown)
                    .w_full()
                    .h(viewport.height * 0.65)
                    .object_fit(ObjectFit::Contain),
            )
            .footer(
                h_flex().justify_end().child(
                    Button::new("close-preview")
                        .outline()
                        .label("关闭")
                        .on_click(|_, w, cx| w.close_dialog(cx)),
                ),
            )
    });
}

fn enlarge(title: SharedString, image: Arc<RenderImage>, w: &mut Window, cx: &mut App) {
    w.open_dialog(cx, move |d, w, _| {
        let viewport = w.viewport_size();
        d.title(div().truncate().child(title.clone()))
            .w((viewport.width - px(72.)).min(px(1260.)))
            .child(
                img(image.clone())
                    .w_full()
                    .h(viewport.height * 0.65)
                    .object_fit(ObjectFit::Contain),
            )
            .footer(
                h_flex().justify_end().child(
                    Button::new("close-preview")
                        .outline()
                        .label("关闭")
                        .on_click(|_, w, cx| w.close_dialog(cx)),
                ),
            )
    });
}

#[derive(Clone)]
struct Pictures(Option<Arc<PathBuf>>);

enum Media {
    Picture {
        src: SharedString,
        alt: SharedString,
    },
    Diagram(SharedString),
}
fn picture(image: &markdown::mdast::Image) -> MarkdownNode {
    let alt = if image.alt.is_empty() {
        SharedString::from("图片")
    } else {
        image.alt.clone().into()
    };
    MarkdownNode::new(
        "picture",
        Media::Picture {
            src: image.url.clone().into(),
            alt: alt.clone(),
        },
    )
    .text(alt)
}

impl MarkdownPlugin for Pictures {
    fn name(&self) -> &str {
        "picture"
    }
    fn parse(&self, node: &Node, _: &MarkdownParseContext<'_>) -> Option<MarkdownNode> {
        match node {
            Node::Image(image) => Some(picture(image)),
            _ => None,
        }
    }
    fn render(&self, node: &MarkdownNode, w: &mut Window, cx: &mut App) -> impl IntoElement {
        self.render_media(node, true, w, cx)
    }
}

impl Pictures {
    fn render_media(
        &self,
        node: &MarkdownNode,
        inline: bool,
        w: &mut Window,
        cx: &mut App,
    ) -> AnyElement {
        let index = node.source_range().map_or(0, |r| r.start);
        let Some(media) = node.data::<Media>() else {
            return div().into_any_element();
        };
        let (source, label) = match media {
            Media::Picture { src, alt } => {
                if let Some(url) = external(src) {
                    return Button::new(("remote-image", index))
                        .small()
                        .outline()
                        .label(if inline {
                            alt.clone()
                        } else {
                            format!("外部图片 · {alt}").into()
                        })
                        .tooltip("确认后在默认浏览器中打开")
                        .on_click(move |_, w, cx| confirm(url.clone(), w, cx))
                        .into_any_element();
                }
                let Some(root) = self.0.clone() else {
                    return div()
                        .text_color(rgb(palette().muted))
                        .text_size(px(12.))
                        .child(format!("工作区图片 · {alt}"))
                        .into_any_element();
                };
                (Source::Local(root, src.clone()), alt.clone())
            }
            Media::Diagram(code) => (
                Source::Diagram(code.clone(), theme::dark()),
                SharedString::from("Mermaid"),
            ),
        };
        let mut panel = v_flex()
            .gap_1()
            .min_w_0()
            .text_color(rgb(palette().muted))
            .text_size(px(12.));
        if !inline {
            panel = panel.w_full();
        }
        let mut header = h_flex()
            .gap_2()
            .w_full()
            .child(div().flex_1().min_w_0().truncate().child(label.clone()));
        if let Media::Diagram(code) = media {
            header = header.child(
                Clipboard::new(("copy-mermaid", index))
                    .value(code.clone())
                    .tooltip("复制 Mermaid 源码")
                    .accessibility_label("复制 Mermaid 源码"),
            );
        }
        if matches!(media, Media::Picture { .. }) && !inline {
            let target = source.clone();
            header = header.child(
                Button::new(("refresh-media", index))
                    .small()
                    .ghost()
                    .label("刷新")
                    .on_click(move |_, w, cx| {
                        target.invalidate(w, cx);
                        w.refresh();
                    }),
            );
        }
        let body = match source.fetch(w, cx) {
            None => div().child("加载中…").into_any_element(),
            Some(Err(reason)) => {
                let mut fallback = v_flex().gap_1().child(reason);
                if let Media::Diagram(code) = media {
                    fallback =
                        fallback.child(div().text_color(rgb(palette().text)).child(code.clone()));
                }
                fallback.into_any_element()
            }
            Some(Ok(image)) => {
                let dims = image.size(0);
                let height = if inline {
                    px(36.)
                } else {
                    px((dims.height.0 as f32 * 510. / dims.width.0.max(1) as f32).clamp(96., 340.))
                };
                let full = image.clone();
                let name = label.clone();
                header = header.child(
                    Button::new(("expand-media", index))
                        .small()
                        .ghost()
                        .label("放大")
                        .on_click(move |_, w, cx| enlarge(name.clone(), full.clone(), w, cx)),
                );
                div()
                    .id(("preview-media", index))
                    .cursor_pointer()
                    .bg(rgb(palette().background))
                    .rounded_md()
                    .when(inline, |el| el.w(px(56.)))
                    .when(!inline, |el| el.w_full())
                    .child(
                        img(image.clone())
                            .object_fit(ObjectFit::Contain)
                            .w_full()
                            .h(height),
                    )
                    .on_click(move |_, w, cx| {
                        cx.stop_propagation();
                        enlarge(label.clone(), image.clone(), w, cx);
                    })
                    .into_any_element()
            }
        };
        if inline {
            return body;
        }
        panel.child(header).child(body).into_any_element()
    }
}

fn block(node: &Node, ctx: &MarkdownParseContext<'_>) -> Option<MarkdownNode> {
    let custom = match node {
        Node::Paragraph(p) => {
            let [Node::Image(image)] = p.children.as_slice() else {
                return None;
            };
            picture(image)
        }
        Node::Code(code)
            if code
                .lang
                .as_deref()
                .is_some_and(|s| s.eq_ignore_ascii_case("mermaid")) =>
        {
            let src = ctx.node_source(node)?.trim();
            let marker = src.chars().next()?;
            let n = src.chars().take_while(|c| *c == marker).count();
            let end = src.lines().last()?.trim();
            if !matches!(marker, '`' | '~')
                || n < 3
                || end.len() < n
                || !end.chars().all(|c| c == marker)
                || code.value.len() > 16_384
            {
                return None;
            }
            MarkdownNode::new("picture", Media::Diagram(code.value.clone().into()))
                .text(code.value.clone())
        }
        _ => return None,
    };
    Some(custom.markdown(ctx.node_source(node)?.to_string()))
}

pub(super) fn attach_links(text: TextView, desk: Option<WeakEntity<Desk>>) -> TextView {
    text.link(|link, _| {
        if let Some(url) = external(&link.url) {
            Some(link.clone().url(url.to_string()))
        } else {
            blocks::encode_workspace_link(&link.url).map(|encoded| link.clone().url(encoded))
        }
    })
    .on_link_click(move |target, _, w, cx| {
        if let Some(url) = external(target) {
            confirm(url, w, cx);
        } else if let Some((path, lines)) = blocks::decode_workspace_link(target)
            && let Some(desk) = desk.as_ref().and_then(WeakEntity::upgrade)
        {
            desk.update(cx, |s, cx| {
                if s.workspace.is_some() {
                    s.show_project(Some((path.clone(), lines)), false, cx);
                }
            });
        }
    })
}

pub(super) fn attach_nested(text: TextView, ctx: &RichContext) -> TextView {
    attach_links(text, ctx.desk.clone())
        .markdown_extensions(blocks::install(
            MarkdownExtensions::default().raw_html(true),
            ctx.clone(),
        ))
        .image_source(|_| ImageSource::from("icons/file.svg"))
}

pub(in crate::view) fn slice_has_media(slice: &str) -> bool {
    let bytes = slice.as_bytes();
    bytes.windows(2).any(|w| w == b"![")
        || bytes.windows(7).any(|w| w.eq_ignore_ascii_case(b"mermaid"))
}

pub(in crate::view) fn slice_has_rich(slice: &str, allow_file_refs: bool) -> bool {
    let bytes = slice.as_bytes();
    if bytes.contains(&b'$')
        || bytes.windows(2).any(|w| w == b"[!")
        || bytes
            .windows(8)
            .any(|w| w.eq_ignore_ascii_case(b"<details"))
        || bytes
            .windows(9)
            .any(|w| w.eq_ignore_ascii_case(b"</details"))
        || bytes.windows(21).any(|w| w == b"__forgedesk_details__")
        || ((bytes.contains(&b'`') || bytes.contains(&b'~'))
            && (bytes.windows(4).any(|w| w.eq_ignore_ascii_case(b"diff"))
                || bytes.windows(5).any(|w| w.eq_ignore_ascii_case(b"patch"))))
    {
        return true;
    }
    if !allow_file_refs || !bytes.contains(&b'`') {
        return false;
    }
    for line in slice.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty()
            || ((trimmed.starts_with('|') || trimmed.ends_with('|'))
                && trimmed.bytes().filter(|&b| b == b'|').count() >= 2)
        {
            continue;
        }
        let mut rest = line;
        while let Some(open) = rest.find('`') {
            rest = &rest[open + 1..];
            if rest.starts_with('`') {
                rest = rest.trim_start_matches('`');
                continue;
            }
            let Some(close) = rest.find('`') else {
                break;
            };
            if blocks::parse_workspace_ref(&rest[..close]).is_some() {
                return true;
            }
            rest = &rest[close + 1..];
        }
    }
    false
}

pub(in crate::view) fn attach(text: TextView, ctx: RichContext) -> TextView {
    let text = attach_links(text, ctx.desk.clone());
    // When a slice needs neither custom rich blocks nor media plugins, leave
    // MarkdownExtensions at its gpui-base default (which already enables safe
    // raw_html while keeping parser configuration identical to TextViewState::markdown,
    // avoiding a redundant second full-document parse on first layout).
    if !ctx.rich && !ctx.media {
        let Some(root) = ctx.root.map(Arc::new) else {
            return text.image_source(|_| ImageSource::from("icons/file.svg"));
        };
        return text.image_source(move |uri| {
            let source = Source::Local(root.clone(), uri.to_string().into());
            ImageSource::Custom(Arc::new(move |w, cx| {
                source.fetch(w, cx).map(|result| {
                    result.map_err(|msg| ImageCacheError::Other(Arc::new(anyhow::anyhow!(msg))))
                })
            }))
        });
    }
    let mut extensions = MarkdownExtensions::default().raw_html(true);
    if ctx.rich {
        extensions = blocks::install(extensions, ctx.clone());
    }
    let root = ctx.root.map(Arc::new);
    if ctx.media {
        let pictures = Pictures(root.clone());
        extensions = extensions
            .plugin(pictures.clone())
            .block_parser(block)
            .block_renderer("picture", move |node, w, cx| {
                pictures.render_media(node, false, w, cx)
            });
    }
    let text = text.markdown_extensions(extensions);
    let Some(root) = root else {
        return text.image_source(|_| ImageSource::from("icons/file.svg"));
    };
    // Reference-style images also go through the workspace reader. The
    // document URI is never handed to GPUI's default network loader.
    text.image_source(move |uri| {
        let source = Source::Local(root.clone(), uri.to_string().into());
        ImageSource::Custom(Arc::new(move |w, cx| {
            source.fetch(w, cx).map(|result| {
                result.map_err(|msg| ImageCacheError::Other(Arc::new(anyhow::anyhow!(msg))))
            })
        }))
    })
}

#[cfg(test)]
mod tests {
    use super::{external, slice_has_media, slice_has_rich};
    #[test]
    fn slice_detectors_gate_plugins_precisely() {
        assert!(!slice_has_rich(
            "普通中文段落和 `TextViewState` 代码名。",
            true
        ));
        assert!(!slice_has_rich(
            "| 文件 | 说明 |\n| --- | --- |\n| `src/main.rs` | 表格内走缓存 |\n",
            true
        ));
        assert!(slice_has_rich("请检查 `src/main.rs` 的入口。", true));
        assert!(!slice_has_rich("请检查 `src/main.rs` 的入口。", false));
        assert!(slice_has_rich("公式 $O(n)$ 与说明", false));
        assert!(slice_has_rich("> [!TIP]\n> 提示", false));
        assert!(slice_has_rich("```diff\n-a\n+b\n```", false));
        assert!(!slice_has_media("普通段落与表格"));
        assert!(slice_has_media("![图](a.png)"));
        assert!(slice_has_media("```mermaid\nflowchart LR\nA-->B\n```"));
    }

    #[test]
    fn external_links_require_a_web_origin_without_credentials() {
        assert_eq!(
            external("https://EXAMPLE.org:443/path?q=test")
                .unwrap()
                .as_str(),
            "https://example.org/path?q=test"
        );
        for bad in [
            "javascript:alert(1)",
            "file:///C:/x",
            "data:text/html,x",
            "//server/path",
            "https://user@example.org/",
            "https://example.org\\@evil.org",
            "http:///empty",
            "https://exam\nple.org",
        ] {
            assert!(external(bad).is_none(), "{bad}");
        }
    }
}

#[cfg(all(test, feature = "ui-tests"))]
mod ui_tests {
    use super::{TextView, attach};
    use gpui_kit::{
        AppContext, Context, IntoElement, Render, TestAppContext, Window, base::Root,
        component::WindowExt as _, px, size, test::TestWindowExt,
    };

    struct Sample(std::path::PathBuf);
    impl Render for Sample {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            attach(
                TextView::markdown(
                    "sample",
                    "![本机](test.png)\n\n![在线](https://example.org/preview.png)",
                ),
                super::RichContext {
                    root: Some(self.0.clone()),
                    media: true,
                    rich: true,
                    desk: None,
                    row: 0,
                },
            )
        }
    }

    #[gpui_kit::test]
    fn preview_and_external_confirmation_are_distinct(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        image::RgbaImage::new(32, 24)
            .save(root.join("test.png"))
            .unwrap();
        cx.update(|cx| {
            gpui_kit::init(cx);
        });
        let handle = cx.open_window(size(px(870.), px(630.)), |w, cx| {
            let view = cx.new(|_| Sample(root));
            Root::new(view, w, cx)
        });
        let remote = ("remote-image", "![本机](test.png)\n\n".len());
        for _ in 0..4 {
            cx.run_until_parked();
            cx.update_window(handle.into(), |_, w, cx| w.render_frame(cx))
                .unwrap();
        }
        cx.update_window(handle.into(), |_, w, cx| {
            w.click(("expand-media", 0usize), cx);
            w.render_frame(cx);
            assert!(w.has_active_dialog(cx));
            w.click("close-preview", cx);
            w.render_frame(cx);
            assert!(!w.has_active_dialog(cx));
            w.click(remote, cx);
            w.render_frame(cx);
            w.click("cancel-url", cx);
            w.render_frame(cx);
            assert!(!w.has_active_dialog(cx));
        })
        .unwrap();
        assert_eq!(cx.opened_url(), None);
        cx.update_window(handle.into(), |_, w, cx| {
            w.click(remote, cx);
            w.render_frame(cx);
            w.click("open-url", cx);
        })
        .unwrap();
        assert_eq!(
            cx.opened_url().as_deref(),
            Some("https://example.org/preview.png")
        );
    }

    #[gpui_kit::test]
    fn rich_blocks_render_alerts_diff_details_and_safe_html(cx: &mut TestAppContext) {
        struct RichSample;
        impl Render for RichSample {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                attach(
                    TextView::markdown(
                        "rich-sample",
                        super::wrap_details_blocks(concat!(
                            "> [!TIP] 单行提示内容\n\n",
                            "> [!WARNING]\n> 多行注意内容\n\n",
                            "```diff\n-old\n+new\n```\n\n",
                            "行内公式 $144\\text{ Hz}$ 和 $O(n^2)$，路径 `src/main.rs`。\n\n",
                            "$$\nT_{\\text{frame}} = \\frac{1000}{144} \\approx 6.94\\text{ ms}\n$$\n\n",
                            "<details><summary><strong>点击展开</strong></summary>\n\n隐藏细节\n\n```json\n{\"ok\": true}\n```\n\n</details>\n\n",
                            "<sub>下标说明</sub><script>evil()</script>",
                        ))
                        .into_owned(),
                    ),
                    super::RichContext {
                        root: None,
                        media: true,
                        rich: true,
                        desk: None,
                        row: 0,
                    },
                )
            }
        }
        cx.update(|cx| {
            gpui_kit::init(cx);
        });
        let handle = cx.open_window(size(px(870.), px(630.)), |w, cx| {
            let view = cx.new(|_| RichSample);
            Root::new(view, w, cx)
        });
        for _ in 0..4 {
            cx.run_until_parked();
            cx.update_window(handle.into(), |_, w, cx| w.render_frame(cx))
                .unwrap();
        }
        cx.update_window(handle.into(), |_, w, cx| {
            let toggle = ("md-details-toggle", 59usize);
            // Click the collapsible details header to verify interactive toggle does not panic.
            if w.try_find(toggle).is_some() {
                w.click(toggle, cx);
                w.render_frame(cx);
            }
        })
        .unwrap();
    }
}
