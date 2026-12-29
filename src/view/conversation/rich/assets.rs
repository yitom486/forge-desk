//! Bounded previews. These loaders run on GPUI's background executor.
mod groups;
use super::*;
#[cfg(all(test, feature = "ui-tests"))]
pub(super) use groups::SAMPLE;
use image::{DynamicImage, Frame, ImageFormat, ImageReader, RgbaImage};
use resvg::{tiny_skia, usvg};
use std::{
    io::{Cursor, Read},
    sync::{Arc, OnceLock},
};

#[derive(Hash, Clone, Eq, PartialEq)]
pub(super) enum Source {
    Local(Arc<PathBuf>, SharedString),
    Diagram(Drawing),
    CachedMedia {
        db: Arc<PathBuf>,
        sha256: SharedString,
        mime: SharedString,
        full: bool,
    },
}

// Cache by a finite set of layouts and texture densities. Never include the
// raw column width: dragging a splitter must not enqueue a render per pixel.
#[derive(Hash, Clone, Copy, Default, Eq, PartialEq, Debug)]
pub(super) enum Arrangement {
    #[default]
    Original,
    Compact,
    CrossAxis,
    Grouped,
    GroupedNarrow,
}

#[derive(Hash, Clone, Eq, PartialEq)]
pub(super) struct Drawing {
    pub code: SharedString,
    pub dark: bool,
    pub arrangement: Arrangement,
    pub density: u8,
}

impl Drawing {
    pub(super) fn new(code: SharedString, dark: bool, scale_factor: f32) -> Self {
        Self {
            code,
            dark,
            arrangement: Arrangement::Original,
            density: if scale_factor > 2. { 3 } else { 2 },
        }
    }
}

struct Preview;
#[derive(Clone)]
pub(super) struct Picture {
    pub image: Arc<RenderImage>,
    pub logical_width: f32,
    pub alternative: Option<Arrangement>,
}
type Loaded = Result<Picture, &'static str>;
impl Asset for Preview {
    type Source = Source;
    type Output = Loaded;
    fn load(source: Source, _: &mut App) -> impl Future<Output = Loaded> + Send + 'static {
        // The returned future must be Send + 'static and cannot capture the App borrow.
        decode(source)
    }
}

async fn decode(source: Source) -> Loaded {
    let mut logical_width = None;
    let mut alternative = None;
    let mut buffer = match source {
        Source::Local(root, path) => {
            picture(&root, &path).map_err(|_| "无法预览，请检查工作区路径、图片格式与大小")?
        }
        Source::Diagram(spec) => std::panic::catch_unwind(|| raster(&spec))
            .ok()
            .and_then(Result::ok)
            .map(|(image, width, candidate)| {
                alternative = candidate;
                logical_width = Some(width);
                image
            })
            .ok_or("图表无法渲染，已保留源码")?,
        Source::CachedMedia {
            db,
            sha256,
            mime,
            full,
        } => decode_cached_media(&db, &sha256, &mime, full).ok_or("本地缓存不存在")?,
    };
    for pixel in buffer.pixels_mut() {
        pixel.0.swap(0, 2);
    }
    Ok(Picture {
        alternative,
        logical_width: logical_width.unwrap_or(buffer.width() as f32),
        image: Arc::new(RenderImage::new([Frame::new(buffer)])),
    })
}

fn decode_cached_media(db: &Path, sha256: &str, mime: &str, full: bool) -> Option<RgbaImage> {
    let bytes = crate::media_cache::load_verified_bytes(db, sha256, mime)?;
    let format = image::guess_format(&bytes).ok()?;
    if !matches!(
        format,
        ImageFormat::Png | ImageFormat::Jpeg | ImageFormat::WebP | ImageFormat::Gif
    ) {
        return None;
    }
    let mut input = ImageReader::with_format(Cursor::new(&bytes), format);
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(8192);
    limits.max_image_height = Some(8192);
    limits.max_alloc = Some(64 * 1024 * 1024);
    input.limits(limits);
    let decoded = input.decode().ok()?;
    let preview = if full {
        if decoded.width() > 1600 || decoded.height() > 1200 {
            decoded.thumbnail(1600, 1200)
        } else {
            decoded
        }
    } else {
        decoded.thumbnail(256, 256)
    };
    Some(preview.into_rgba8())
}

#[derive(Default)]
struct Recent(std::collections::VecDeque<(Source, std::time::Instant)>);
impl Global for Recent {}
impl Source {
    pub(super) fn invalidate(&self, w: &mut Window, cx: &mut App) {
        if let Some(Ok(image)) = w.get_asset::<Preview>(self, cx) {
            cx.drop_image(image.image, Some(w));
        }
        cx.remove_asset::<Preview>(self);
    }
    pub(super) fn fetch(
        &self,
        w: &mut Window,
        cx: &mut App,
    ) -> Option<Result<Arc<RenderImage>, &'static str>> {
        self.fetch_sized(w, cx)
            .map(|result| result.map(|p| p.image))
    }
    pub(super) fn fetch_sized(&self, w: &mut Window, cx: &mut App) -> Option<Loaded> {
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

fn resolve_local_image_src(root: &Path, src: &str) -> anyhow::Result<PathBuf> {
    use anyhow::ensure;
    let trimmed = src.trim();
    ensure!(trimmed.len() <= 2048 && !trimmed.contains('#'));
    let root_simple = dunce::simplified(root);
    let is_windows_drive = trimmed.as_bytes().get(1) == Some(&b':')
        && trimmed
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphabetic);
    if !is_windows_drive && let Ok(url) = url::Url::parse(trimmed) {
        ensure!(url.scheme() == "file", "只允许工作区内的本地图片");
        ensure!(url.query().is_none() && url.fragment().is_none());
        let abs = url
            .to_file_path()
            .map_err(|()| anyhow::anyhow!("无效的本地文件链接"))?;
        let rel = dunce::simplified(&abs)
            .strip_prefix(root_simple)
            .map_err(|_| anyhow::anyhow!("图片不在当前工作区内"))?;
        return crate::files::resolve(root, rel);
    }
    let decoded = percent_encoding::percent_decode_str(trimmed).decode_utf8()?;
    let normalized = dunce::simplified(Path::new(decoded.as_ref()));
    let normalized_str = normalized.to_string_lossy();
    ensure!(!normalized_str.contains('?'));
    if normalized.is_absolute() {
        ensure!(
            !normalized_str.starts_with("//") && !normalized_str.starts_with("\\\\"),
            "不支持网络共享路径"
        );
        let rel = normalized
            .strip_prefix(root_simple)
            .map_err(|_| anyhow::anyhow!("图片不在当前工作区内"))?;
        return crate::files::resolve(root, rel);
    }
    let relative = decoded.strip_prefix("./").unwrap_or(&decoded);
    ensure!(!relative.contains(['\\', ':', '?']) && !relative.starts_with('/'));
    crate::files::resolve(root, Path::new(relative))
}

fn svg_fonts() -> Arc<usvg::fontdb::Database> {
    static FONTS: OnceLock<Arc<usvg::fontdb::Database>> = OnceLock::new();
    FONTS
        .get_or_init(|| {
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
        })
        .clone()
}

fn rasterize_svg(bytes: &[u8]) -> anyhow::Result<(RgbaImage, u32, u32)> {
    use anyhow::ensure;
    const MAX_SVG_BYTES: usize = 2 * 1024 * 1024;
    ensure!(bytes.len() <= MAX_SVG_BYTES, "SVG 图片上限为 2 MiB");
    let opts = usvg::Options {
        fontdb: svg_fonts(),
        image_href_resolver: usvg::ImageHrefResolver {
            resolve_data: Box::new(|_, _, _| None),
            resolve_string: Box::new(|_, _| None),
        },
        ..Default::default()
    };
    let tree = usvg::Tree::from_data(bytes, &opts).map_err(|_| anyhow::anyhow!("无法解析 SVG"))?;
    let size = tree.size();
    let orig_w = size.width().max(1.).round() as u32;
    let orig_h = size.height().max(1.).round() as u32;
    let max_dim = size.width().max(size.height()).max(1.);
    let target_max = if max_dim < 512. {
        512.
    } else {
        max_dim.min(1600.)
    };
    let scale = (target_max / max_dim).min(1200. / size.height().max(1.));
    let width = ((size.width() * scale).ceil() as u32).clamp(1, 1600);
    let height = ((size.height() * scale).ceil() as u32).clamp(1, 1200);
    let mut pixmap =
        tiny_skia::Pixmap::new(width, height).ok_or_else(|| anyhow::anyhow!("SVG 尺寸无效"))?;
    resvg::render(
        &tree,
        tiny_skia::Transform::from_scale(scale, scale),
        &mut pixmap.as_mut(),
    );
    // tiny_skia stores premultiplied RGBA; convert back to straight RGBA for GPUI.
    let mut raw = pixmap.take();
    for px in raw.as_chunks_mut::<4>().0 {
        let a = px[3];
        if a > 0 && a < 255 {
            let af = f32::from(a) / 255.;
            px[0] = (f32::from(px[0]) / af).min(255.) as u8;
            px[1] = (f32::from(px[1]) / af).min(255.) as u8;
            px[2] = (f32::from(px[2]) / af).min(255.) as u8;
        }
    }
    let rgba =
        RgbaImage::from_raw(width, height, raw).ok_or_else(|| anyhow::anyhow!("SVG 像素无效"))?;
    Ok((rgba, orig_w, orig_h))
}

fn decode_local_file(full: &Path) -> anyhow::Result<(RgbaImage, u32, u32, &'static str)> {
    use anyhow::ensure;
    const LIMIT: u64 = 8 * 1024 * 1024;
    let file = std::fs::File::open(full)?;
    ensure!(file.metadata()?.len() <= LIMIT, "图片文件超过 8 MiB 上限");
    let mut bytes = Vec::new();
    file.take(LIMIT + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= LIMIT as usize, "图片文件超过 8 MiB 上限");
    if full
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("svg"))
    {
        let (rgba, w, h) = rasterize_svg(&bytes)?;
        return Ok((rgba, w, h, "SVG"));
    }
    let format = image::guess_format(&bytes)?;
    let kind = match format {
        ImageFormat::Png => "PNG",
        ImageFormat::Jpeg => "JPEG",
        ImageFormat::WebP => "WebP",
        ImageFormat::Gif => "GIF",
        _ => anyhow::bail!("暂不支持该图片格式"),
    };
    let mut input = ImageReader::with_format(Cursor::new(&bytes), format);
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(8192);
    limits.max_image_height = Some(8192);
    limits.max_alloc = Some(64 * 1024 * 1024);
    input.limits(limits);
    let (width, height) =
        ImageReader::with_format(Cursor::new(&bytes), format).into_dimensions()?;
    ensure!(
        u64::from(width) * u64::from(height) <= 12_000_000,
        "图片分辨率过高"
    );
    let decoded = input.decode()?;
    let preview: DynamicImage = if width > 1600 || height > 1200 {
        decoded.thumbnail(1600, 1200)
    } else {
        decoded
    };
    Ok((preview.into_rgba8(), width, height, kind))
}

fn picture(root: &Path, src: &str) -> anyhow::Result<RgbaImage> {
    let full = resolve_local_image_src(root, src)?;
    Ok(decode_local_file(&full)?.0)
}

pub(in crate::view) fn load_workspace_image(
    root: &Path,
    path: &Path,
) -> anyhow::Result<(Arc<RenderImage>, u32, u32, &'static str)> {
    let full = crate::files::resolve(root, path)?;
    let (mut rgba, width, height, kind) = decode_local_file(&full)?;
    for pixel in rgba.pixels_mut() {
        pixel.0.swap(0, 2);
    }
    Ok((
        Arc::new(RenderImage::new([Frame::new(rgba)])),
        width,
        height,
        kind,
    ))
}

pub(super) const MAX_DIAGRAM_BYTES: usize = 16_384;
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

fn flow_layout(
    graph: mermaid_rs_renderer::Graph,
    theme: &mermaid_rs_renderer::Theme,
    config: &mut mermaid_rs_renderer::LayoutConfig,
    arrangement: Arrangement,
) -> anyhow::Result<mermaid_rs_renderer::Layout> {
    use Arrangement::*;
    let spacing = match arrangement {
        Original if graph.subgraphs.len() < 2 || graph.nodes.len() < 8 => None,
        Original => Some((28., 30., 12., 9.)),
        GroupedNarrow => Some((16., 16., 9., 6.)),
        _ => Some((22., 25., 10., 7.)),
    };
    if let Some((node, rank, x, y)) = spacing {
        config.node_spacing = node;
        config.rank_spacing = rank;
        config.node_padding_x = x;
        config.node_padding_y = y;
    }
    match arrangement {
        Grouped | GroupedNarrow => {
            groups::compute(graph, theme, config, arrangement == GroupedNarrow)
        }
        _ => Ok(mermaid_rs_renderer::compute_layout(&graph, theme, config)),
    }
}

fn diagram_tree(spec: &Drawing) -> anyhow::Result<(usvg::Tree, Option<Arrangement>)> {
    let code = spec.code.as_ref();
    let dark = spec.dark;
    use anyhow::ensure;
    use mermaid_rs_renderer as mermaid;
    ensure!(code.len() <= MAX_DIAGRAM_BYTES && code.lines().count() <= MAX_DIAGRAM_LINES);
    let sanitized = strip_mermaid_directives(code);
    ensure!(!sanitized.contains("%%{") && is_supported_mermaid_header(&sanitized));
    let mut graph = mermaid::parse_mermaid(&sanitized)?.graph;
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
    let flow = graph.kind == mermaid::ir::DiagramKind::Flowchart;
    let can_turn = flow && graph.subgraphs.iter().all(|g| g.direction.is_none());
    if can_turn && spec.arrangement == Arrangement::CrossAxis {
        use mermaid::ir::Direction::*;
        graph.direction = match graph.direction {
            LeftRight => TopDown,
            TopDown => LeftRight,
            RightLeft => BottomTop,
            BottomTop => RightLeft,
        };
    }
    let mut layout = if flow {
        flow_layout(graph, style, &mut options.layout, spec.arrangement)?
    } else {
        mermaid::compute_layout(&graph, style, &options.layout)
    };
    // Override only the rendered group backgrounds, including class-based
    // fills. Keep semantic border colors and the original Mermaid source.
    for group in &mut layout.subgraphs {
        if group.style.fill.is_some() {
            group.style.fill = None;
            group.style.text_color = Some(hex(colors.text));
        }
    }
    let svg = mermaid::render_svg(&layout, style, &options.layout);
    // Never follow SVG image references, including during export.
    let opts = usvg::Options {
        fontdb: svg_fonts(),
        image_href_resolver: usvg::ImageHrefResolver {
            resolve_data: Box::new(|_, _, _| None),
            resolve_string: Box::new(|_, _| None),
        },
        ..Default::default()
    };
    let tree = usvg::Tree::from_str(&svg, &opts)?;
    let ratio = tree.size().width() / tree.size().height();
    // Only one extra candidate for a completed flowchart. Keep specialized
    // diagrams and explicitly directed subgraphs in their authored direction.
    let alternative = (flow && spec.arrangement == Arrangement::Original).then(|| {
        if groups::scattered(&layout) {
            Arrangement::Grouped
        } else if can_turn && !(0.65..=1.55).contains(&ratio) {
            Arrangement::CrossAxis
        } else {
            Arrangement::Compact
        }
    });
    Ok((tree, alternative))
}

// Never write model-supplied XML or raw renderer output. usvg normalizes
// the drawing, drops scripts/links and converts text to portable paths.
pub(super) fn export(spec: &Drawing, path: &std::path::Path, format: &str) -> anyhow::Result<()> {
    use std::io::Write;
    anyhow::ensure!(
        path.extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case(format))
    );
    let mut tmp = tempfile::NamedTempFile::new_in(
        path.parent()
            .ok_or_else(|| anyhow::anyhow!("no directory"))?,
    )?;
    match format {
        "svg" => {
            let (tree, _) = diagram_tree(spec)?;
            let svg = tree.to_string(&usvg::WriteOptions::default());
            tmp.write_all(svg.as_bytes())?;
        }
        "png" => {
            let (image, _, _) = raster(spec)?;
            image.write_to(&mut tmp, ImageFormat::Png)?;
        }
        _ => anyhow::bail!("unknown format"),
    }
    tmp.flush()?;
    tmp.persist_noclobber(path)?;
    Ok(())
}

fn raster(spec: &Drawing) -> anyhow::Result<(RgbaImage, f32, Option<Arrangement>)> {
    use anyhow::ensure;
    let (tree, alternative) = diagram_tree(spec)?;
    let colors = theme::for_mode(spec.dark);
    let dims = tree.size();
    // Preserve detail on large charts without an unbounded texture allocation.
    let scale = (3600. / dims.width())
        .min(3600. / dims.height())
        .min((3_500_000. / (dims.width() * dims.height())).sqrt())
        .min(f32::from(spec.density));
    let width = (dims.width() * scale).ceil() as u32;
    let height = (dims.height() * scale).ceil() as u32;
    ensure!(
        width > 0 && height > 0 && width <= 3601 && height <= 3601 && width * height <= 3_510_000
    );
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
        .map(|image| (image, dims.width(), alternative))
        .ok_or_else(|| anyhow::anyhow!("invalid image"))
}

#[cfg(test)]
mod tests {
    use super::{Drawing, picture};
    fn diagram(code: &str, dark: bool) -> anyhow::Result<(image::RgbaImage, f32)> {
        super::raster(&Drawing::new(code.to_owned().into(), dark, 1.))
            .map(|(image, width, _)| (image, width))
    }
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
        // In-workspace absolute path (including Windows \\?\ verbatim and simplified drive
        // forms) & file:// URL are accepted; out-of-workspace paths stay blocked.
        let abs = root.join("图 片.png");
        assert_eq!(
            picture(&root, abs.to_str().unwrap()).unwrap().dimensions(),
            (15, 12)
        );
        let simple = dunce::simplified(&abs);
        assert_eq!(
            picture(&root, simple.to_str().unwrap())
                .unwrap()
                .dimensions(),
            (15, 12)
        );
        let slash = simple.to_str().unwrap().replace('\\', "/");
        assert_eq!(picture(&root, &slash).unwrap().dimensions(), (15, 12));
        let file_url = url::Url::from_file_path(&abs).unwrap();
        assert_eq!(
            picture(&root, file_url.as_str()).unwrap().dimensions(),
            (15, 12)
        );
        std::fs::write(
            root.join("icon.svg"),
            r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64"><rect width="64" height="64" fill="#ffb783"/></svg>"##,
        )
        .unwrap();
        let svg = picture(&root, "icon.svg").unwrap();
        assert!(svg.width() >= 64 && svg.height() >= 64);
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
            "图 片.png?v=1",
            "图 片.png#top",
            "//network/share",
            "\\\\network\\share",
            "\\\\?\\UNC\\network\\share\\a.png",
            "C:/users/a.png",
        ] {
            assert!(picture(&root, path).is_err(), "{path}");
        }
    }
    #[test]
    fn mermaid_reflow_preserves_source_and_exports_the_displayed_direction() {
        let code = "flowchart LR\nA-->B-->C-->D-->E";
        let mut spec = Drawing::new(code.into(), true, 1.);
        let (wide, _, candidate) = super::raster(&spec).unwrap();
        assert!(wide.width() > wide.height());
        spec.arrangement = candidate.unwrap();
        let (tall, _, next) = super::raster(&spec).unwrap();
        assert!(tall.height() > tall.width());
        assert!(next.is_none());
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("test.png");
        super::export(&spec, &file, "png").unwrap();
        assert_eq!(image::image_dimensions(file).unwrap(), tall.dimensions());
        assert_eq!(spec.code.as_ref(), code);
        let seq = Drawing::new("sequenceDiagram\nA->>B: hello".into(), false, 1.);
        assert!(super::diagram_tree(&seq).unwrap().1.is_none());
    }

    #[test]
    fn mermaid_export_writes_static_files_and_never_replaces_existing_data() {
        let dir = tempfile::tempdir().unwrap();
        let code = "graph TD\nA[测试]-->B";
        for format in ["png", "svg"] {
            let path = dir.path().join(format!("diagram.{format}"));
            super::export(&Drawing::new(code.into(), true, 1.), &path, format).unwrap();
            let bytes = std::fs::read(&path).unwrap();
            if format == "png" {
                assert!(image::load_from_memory(&bytes).is_ok());
            } else {
                let svg = std::str::from_utf8(&bytes).unwrap();
                assert!(svg.contains("<svg") && !svg.contains("<script") && !svg.contains("href="));
            }
            assert!(
                super::export(
                    &Drawing::new("graph TD\nX-->Y".into(), false, 1.),
                    &path,
                    format
                )
                .is_err()
            );
            assert_eq!(std::fs::read(&path).unwrap(), bytes);
        }
    }

    #[test]
    fn grouped_flowchart_uses_theme_backgrounds_without_rewriting_source() {
        let src = "flowchart TB\nsubgraph A[Group A]\na-->b-->c-->d\nend\nsubgraph B[Group B]\ne-->f-->g-->h\nend\nA-->B\nstyle A fill:#fff4e5,stroke:#d97706\nstyle B fill:#edf4ff,stroke:#4979ba";
        let (image, width) = diagram(src, true).unwrap();
        assert!(width > 0.);
        assert!(
            !image
                .pixels()
                .any(|p| matches!(p.0, [255, 244, 229, 255] | [237, 244, 255, 255]))
        );
        assert!(image.pixels().any(|p| p != image.get_pixel(0, 0)));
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
                let (image, _) = diagram(src, dark).unwrap_or_else(|e| panic!("{src}: {e}"));
                assert!(
                    image.width() <= 3601
                        && image.height() <= 3601
                        && image.width() * image.height() <= 3_510_000
                );
                assert!(image.pixels().any(|p| p != image.get_pixel(0, 0)));
            }
        }
        assert!(diagram("unknown\nx", false).is_err());
        assert!(diagram(&"graph LR\n".repeat(162), false).is_err());
    }
}
