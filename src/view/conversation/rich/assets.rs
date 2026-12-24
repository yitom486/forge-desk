//! Bounded previews. These loaders run on GPUI's background executor.
use super::*;
use image::{DynamicImage, Frame, ImageFormat, ImageReader, RgbaImage};
use resvg::{tiny_skia, usvg};
use std::{
    io::{Cursor, Read},
    sync::{Arc, OnceLock},
};

#[derive(Hash, Clone, Eq, PartialEq)]
pub(super) enum Source {
    Local(Arc<PathBuf>, SharedString),
    Diagram(SharedString, bool),
}

struct Preview;
type Loaded = Result<Arc<RenderImage>, &'static str>;
impl Asset for Preview {
    type Source = Source;
    type Output = Loaded;
    fn load(source: Source, _: &mut App) -> impl Future<Output = Loaded> + Send + 'static {
        // The returned future must be Send + 'static and cannot capture the App borrow.
        decode(source)
    }
}

async fn decode(source: Source) -> Loaded {
    let mut buffer = match source {
        Source::Local(root, path) => {
            picture(&root, &path).map_err(|_| "无法预览，请检查工作区路径、图片格式与大小")?
        }
        Source::Diagram(code, dark) => std::panic::catch_unwind(|| diagram(&code, dark))
            .ok()
            .and_then(Result::ok)
            .ok_or("图表无法渲染，已保留源码")?,
    };
    for pixel in buffer.pixels_mut() {
        pixel.0.swap(0, 2);
    }
    Ok(Arc::new(RenderImage::new([Frame::new(buffer)])))
}

#[derive(Default)]
struct Recent(std::collections::VecDeque<(Source, std::time::Instant)>);
impl Global for Recent {}
impl Source {
    pub(super) fn invalidate(&self, w: &mut Window, cx: &mut App) {
        if let Some(Ok(image)) = w.get_asset::<Preview>(self, cx) {
            cx.drop_image(image, Some(w));
        }
        cx.remove_asset::<Preview>(self);
    }
    pub(super) fn fetch(&self, w: &mut Window, cx: &mut App) -> Option<Loaded> {
        // Release both CPU pixels and atlas entries when long histories scroll away.
        let recent = &mut cx.default_global::<Recent>().0;
        if let Some(index) = recent.iter().position(|(old, _)| old == self) {
            recent.remove(index);
        }
        // A page with more distinct images than cache slots must not continuously
        // evict and re-decode its own visible images as each load triggers redraw.
        if recent.len() >= 24
            && recent
                .front()
                .is_some_and(|(_, used)| used.elapsed() < Duration::from_millis(300))
        {
            return Some(Err("同时预览的内容过多，请稍后刷新"));
        }
        recent.push_back((self.clone(), std::time::Instant::now()));
        if recent.len() > 24
            && let Some((old, _)) = recent.pop_front()
        {
            old.invalidate(w, cx);
        }
        w.use_asset::<Preview>(self, cx)
    }
}

fn picture(root: &Path, src: &str) -> anyhow::Result<RgbaImage> {
    use anyhow::ensure;
    const LIMIT: u64 = 8 * 1024 * 1024;
    ensure!(src.len() <= 2048 && !src.contains(['?', '#', ':']));
    let decoded = percent_encoding::percent_decode_str(src).decode_utf8()?;
    let relative = decoded.strip_prefix("./").unwrap_or(&decoded);
    ensure!(!relative.contains(['\\', ':']) && !relative.starts_with('/'));
    let full = crate::files::resolve(root, Path::new(relative))?;
    let file = std::fs::File::open(full)?;
    ensure!(file.metadata()?.len() <= LIMIT);
    let mut bytes = Vec::new();
    file.take(LIMIT + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= LIMIT as usize);
    let format = image::guess_format(&bytes)?;
    ensure!(matches!(
        format,
        ImageFormat::Png | ImageFormat::Jpeg | ImageFormat::WebP | ImageFormat::Gif
    ));
    let mut input = ImageReader::with_format(Cursor::new(&bytes), format);
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(8192);
    limits.max_image_height = Some(8192);
    limits.max_alloc = Some(64 * 1024 * 1024);
    input.limits(limits);
    let (width, height) =
        ImageReader::with_format(Cursor::new(&bytes), format).into_dimensions()?;
    ensure!(u64::from(width) * u64::from(height) <= 12_000_000);
    let decoded = input.decode()?;
    let preview: DynamicImage = if width > 1600 || height > 1200 {
        decoded.thumbnail(1600, 1200)
    } else {
        decoded
    };
    Ok(preview.into_rgba8())
}

const MAX_DIAGRAM_BYTES: usize = 16_384;
const MAX_DIAGRAM_LINES: usize = 160;

fn strip_mermaid_directives(code: &str) -> String {
    let mut out = String::with_capacity(code.len());
    for line in code.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("%%{") && trimmed.ends_with("}%%") {
            continue;
        }
        out.push_str(line);
        out.push('\n');
    }
    out
}

fn is_supported_mermaid_header(code: &str) -> bool {
    let mut in_frontmatter = false;
    for raw_line in code.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed == "---" {
            in_frontmatter = !in_frontmatter;
            continue;
        }
        if in_frontmatter || trimmed.starts_with("%%") {
            continue;
        }
        let without_comment = trimmed.split("%%").next().unwrap_or("").trim();
        if without_comment.is_empty() {
            continue;
        }
        let lower = without_comment.to_ascii_lowercase();
        const HEADERS: &[&str] = &[
            "flowchart",
            "graph",
            "sequencediagram",
            "classdiagram",
            "statediagram",
            "erdiagram",
            "pie",
            "mindmap",
            "journey",
            "timeline",
            "gantt",
            "gitgraph",
            "quadrantchart",
            "xychart",
            "block",
            "kanban",
            "architecture",
            "sankey",
            "radar",
            "treemap",
            "packet",
            "requirementdiagram",
            "c4context",
            "c4container",
            "c4component",
            "c4dynamic",
            "c4deployment",
        ];
        return HEADERS.iter().any(|header| {
            lower.strip_prefix(header).is_some_and(|rest| {
                rest.is_empty()
                    || rest.starts_with(|c: char| c.is_ascii_whitespace() || matches!(c, '-' | ':'))
            })
        });
    }
    false
}

fn diagram(code: &str, dark: bool) -> anyhow::Result<RgbaImage> {
    use anyhow::ensure;
    use mermaid_rs_renderer as mermaid;
    ensure!(code.len() <= MAX_DIAGRAM_BYTES && code.lines().count() <= MAX_DIAGRAM_LINES);
    let sanitized = strip_mermaid_directives(code);
    ensure!(!sanitized.contains("%%{") && is_supported_mermaid_header(&sanitized));
    let graph = mermaid::parse_mermaid(&sanitized)?.graph;
    ensure!(
        graph.nodes.len() <= 96
            && graph.edges.len() <= 160
            && graph.subgraphs.len() <= 20
            && graph.sequence_participants.len() <= 32
            && graph.gantt_tasks.len() <= 80
            && graph.pie_slices.len() <= 32
            && graph.mindmap.nodes.len() <= 96
    );
    let colors = theme::for_mode(dark);
    let hex = |color: u32| format!("#{color:06x}");
    let mut options = mermaid::RenderOptions::modern();
    if dark {
        options.theme = mermaid::Theme::dark();
    }
    let style = &mut options.theme;
    style.text_color = hex(colors.text);
    style.primary_text_color = hex(colors.text);
    style.primary_color = hex(colors.surface);
    style.primary_border_color = hex(colors.accent);
    style.secondary_color = hex(colors.sidebar);
    style.tertiary_color = hex(colors.surface);
    style.line_color = hex(colors.muted);
    style.background = hex(colors.background);
    style.edge_label_background = hex(colors.background);
    style.cluster_background = hex(colors.sidebar);
    style.cluster_border = hex(colors.border);
    style.sequence_actor_fill = hex(colors.surface);
    style.sequence_actor_border = hex(colors.accent);
    style.sequence_actor_line = hex(colors.muted);
    style.sequence_note_fill = hex(colors.surface);
    style.sequence_note_border = hex(colors.border);
    style.sequence_activation_fill = hex(colors.sidebar);
    style.sequence_activation_border = hex(colors.accent);
    style.pie_title_text_color = hex(colors.text);
    style.pie_section_text_color = hex(colors.text);
    style.pie_legend_text_color = hex(colors.text);
    style.pie_stroke_color = hex(colors.border);
    style.pie_outer_stroke_color = hex(colors.border);
    style.git_commit_label_color = hex(colors.text);
    style.git_commit_label_background = hex(colors.surface);
    style.git_tag_label_color = hex(colors.text);
    style.git_tag_label_background = hex(colors.sidebar);
    style.git_tag_label_border = hex(colors.border);
    let layout = mermaid::compute_layout(&graph, style, &options.layout);
    let svg = mermaid::render_svg(&layout, style, &options.layout);
    static FONTS: OnceLock<Arc<usvg::fontdb::Database>> = OnceLock::new();
    let fonts = FONTS.get_or_init(|| {
        let mut db = usvg::fontdb::Database::new();
        db.load_system_fonts();
        db.set_sans_serif_family(if cfg!(windows) {
            "Microsoft YaHei"
        } else if cfg!(target_os = "macos") {
            "PingFang SC"
        } else {
            "DejaVu Sans"
        });
        Arc::new(db)
    });
    // Only rasterize the generated diagram. Never follow SVG image references.
    let opts = usvg::Options {
        fontdb: fonts.clone(),
        image_href_resolver: usvg::ImageHrefResolver {
            resolve_data: Box::new(|_, _, _| None),
            resolve_string: Box::new(|_, _| None),
        },
        ..Default::default()
    };
    let tree = usvg::Tree::from_str(&svg, &opts)?;
    let dims = tree.size();
    let scale = (1600. / dims.width()).min(1200. / dims.height()).min(2.);
    let width = (dims.width() * scale).ceil() as u32;
    let height = (dims.height() * scale).ceil() as u32;
    ensure!(width > 0 && height > 0 && width <= 1601 && height <= 1201);
    let mut pixels =
        tiny_skia::Pixmap::new(width, height).ok_or_else(|| anyhow::anyhow!("empty diagram"))?;
    let [_, r, g, b] = colors.background.to_be_bytes();
    pixels.fill(tiny_skia::Color::from_rgba8(r, g, b, 255));
    resvg::render(
        &tree,
        tiny_skia::Transform::from_scale(scale, scale),
        &mut pixels.as_mut(),
    );
    RgbaImage::from_raw(width, height, pixels.take())
        .ok_or_else(|| anyhow::anyhow!("invalid image"))
}

#[cfg(test)]
mod tests {
    use super::{diagram, picture};
    #[test]
    fn local_only_and_bounded() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let save = |p| image::RgbaImage::new(15, 12).save(p).unwrap();
        save(root.join("图 片.png"));
        assert_eq!(
            picture(&root, "./图%20片.png").unwrap().dimensions(),
            (15, 12)
        );
        std::fs::create_dir(root.join(".git")).unwrap();
        save(root.join(".git/hidden.png"));
        std::fs::write(root.join("invalid.png"), b"not a bitmap").unwrap();
        for path in [
            "../a.png",
            "%2e%2e/a.png",
            "https://example.org/image.png",
            "invalid.png",
            ".git/hidden.png",
            "data:image/png,x",
            "file:///x",
            "//network/share",
            "C:/users/a.png",
        ] {
            assert!(picture(&root, path).is_err(), "{path}");
        }
    }
    #[test]
    fn renders_bounded_native_diagrams() {
        for src in [
            "flowchart LR\n A[开始] --> B[结束]",
            "%%{init: {'theme': 'dark'}}%%\n%% leading comment\nflowchart TD\n A --> B",
            "sequenceDiagram\n A->>B: Hello\n B-->>A: Done",
            "stateDiagram-v2\n [*] --> Idle\n Idle --> Streaming: token\n Streaming --> [*]",
            "classDiagram\n class Desk {\n +render()\n }\n Desk --> Theme",
            "erDiagram\n SESSION ||--o{ TURN : contains",
            "pie title 渲染开销\n \"排版\" : 35\n \"绘制\" : 65",
            "gantt\n title 发布计划\n section 核心\n 流式优化 :a1, 2026-01-01, 3d",
            "mindmap\n root((ForgeDesk))\n  GPUI\n  TurnForge",
        ] {
            for dark in [true, false] {
                let image = diagram(src, dark).unwrap_or_else(|e| panic!("{src}: {e}"));
                assert!(image.width() <= 1601 && image.height() <= 1201);
                assert!(image.pixels().any(|p| p != image.get_pixel(0, 0)));
            }
        }
        assert!(diagram("unknown\nx", false).is_err());
        assert!(diagram(&"graph LR\n".repeat(162), false).is_err());
    }
}
