//! Rich Markdown block & inline extensions shared across all assistant replies:
//! - GitHub Alerts (`[!NOTE]`, `[!TIP]`, `[!IMPORTANT]`, `[!WARNING]`, `[!CAUTION]`),
//!   supporting both standard multi-line block surfaces and single-line alerts.
//! - Red/green syntax-tinted `diff` / `patch` fenced code blocks.
//! - Interactive `<details>` / `<summary>` collapsible cards (both single-block and
//!   multi-block with inner blank lines, lists, and fenced code blocks).
//! - Native LaTeX display (`$$...$$`) and inline (`$...$`) math via [`super::math`].
//! - Clickable workspace file references (`src/main.rs`, `src/turn.rs:744`, `[f](src/main.rs#L10)`).
use super::*;
use gpui_kit::{
    base::text::{
        InlineElement, InlineRenderContext, MarkdownExtensions, MarkdownNode, MarkdownParseContext,
        MarkdownPlugin,
    },
    rgba,
};
use markdown::mdast::{self, Node};
use std::borrow::Cow;

const DETAILS_FENCE_LANG: &str = "__forgedesk_details__";
const WORKSPACE_REF_SCHEME: &str = "forgedesk-ref:";

#[derive(Clone)]
pub(in crate::view) struct RichContext {
    pub(in crate::view) root: Option<PathBuf>,
    pub(in crate::view) media: bool,
    pub(in crate::view) streaming: bool,
    pub(in crate::view) rich: bool,
    pub(in crate::view) desk: Option<WeakEntity<Desk>>,
    pub(in crate::view) row: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum AlertKind {
    Note,
    Tip,
    Important,
    Warning,
    Caution,
}

impl AlertKind {
    const ALL: [Self; 5] = [
        Self::Note,
        Self::Tip,
        Self::Important,
        Self::Warning,
        Self::Caution,
    ];

    fn key(self) -> &'static str {
        match self {
            Self::Note => "note",
            Self::Tip => "tip",
            Self::Important => "important",
            Self::Warning => "warning",
            Self::Caution => "caution",
        }
    }

    fn parse(name: &str) -> Option<Self> {
        match name.to_ascii_lowercase().as_str() {
            "note" => Some(Self::Note),
            "tip" => Some(Self::Tip),
            "important" => Some(Self::Important),
            "warning" => Some(Self::Warning),
            "caution" => Some(Self::Caution),
            _ => None,
        }
    }

    fn title(self) -> &'static str {
        match self {
            Self::Note => "说明",
            Self::Tip => "提示",
            Self::Important => "重要",
            Self::Warning => "注意",
            Self::Caution => "警示",
        }
    }

    fn icon(self) -> I {
        match self {
            Self::Note => I::Info,
            Self::Tip => I::CircleCheck,
            Self::Important => I::Star,
            Self::Warning => I::TriangleAlert,
            Self::Caution => I::CircleAlert,
        }
    }

    fn color(self) -> u32 {
        let p = palette();
        match self {
            Self::Note => p.function,
            Self::Tip => p.success,
            Self::Important => p.keyword,
            Self::Warning => p.accent,
            Self::Caution => p.danger,
        }
    }
}

struct InlineAlert {
    kind: AlertKind,
    body_markdown: SharedString,
}

struct DiffBlock {
    lang: SharedString,
    code: SharedString,
}

struct MathBlock(SharedString);

enum DetailsBlock {
    /// Complete `<details>...</details>` that toggles open/closed on click.
    Collapsible {
        summary: SharedString,
        body: SharedString,
        initially_open: bool,
    },
    /// Opening `<details>` when still streaming and not yet closed by `</details>`.
    OpenHeader { summary: SharedString },
    /// Standalone closing `</details>`.
    CloseRule,
}

struct FileRefData {
    label: SharedString,
    path: String,
    lines: Option<(usize, usize)>,
}

#[derive(Clone)]
struct FileRefPlugin {
    desk: Option<WeakEntity<Desk>>,
}

fn is_gfm_table_row(source: &str, node: &Node) -> bool {
    let Some(pos) = node.position() else {
        return false;
    };
    let offset = pos.start.offset.min(source.len());
    let line_start = source[..offset].rfind('\n').map_or(0, |i| i + 1);
    let line_end = source[offset..]
        .find('\n')
        .map_or(source.len(), |i| offset + i);
    let trimmed = source[line_start..line_end].trim();
    (trimmed.starts_with('|') || trimmed.ends_with('|'))
        && trimmed.bytes().filter(|&b| b == b'|').count() >= 2
}

impl MarkdownPlugin for FileRefPlugin {
    fn name(&self) -> &str {
        "file_ref"
    }

    fn parse(&self, node: &Node, ctx: &MarkdownParseContext<'_>) -> Option<MarkdownNode> {
        let Node::InlineCode(code) = node else {
            return None;
        };
        // Keep inline code inside GFM tables as native text runs so gpui-base's
        // TableColumnWidths cache stays 100% hot during scroll frames.
        if is_gfm_table_row(ctx.source(), node) {
            return None;
        }
        let (path, lines) = parse_workspace_ref(&code.value)?;
        let src = ctx.node_source(node).unwrap_or(&code.value).to_owned();
        Some(
            MarkdownNode::new(
                "file_ref",
                FileRefData {
                    label: code.value.clone().into(),
                    path,
                    lines,
                },
            )
            .text(code.value.clone())
            .markdown(src),
        )
    }

    fn render_inline(
        &self,
        node: &MarkdownNode,
        context: &InlineRenderContext,
        _: &mut Window,
        cx: &mut App,
    ) -> Option<InlineElement> {
        let data = node.data::<FileRefData>()?;
        let index = node.source_range().map_or(0, |r| r.start);
        let p = palette();
        let desk = self.desk.clone();
        let path = PathBuf::from(&data.path);
        let lines = data.lines;
        let mono = Theme::global(cx).mono_font_family.clone();
        let font_px = (context.font_size().as_f32() * 0.92).clamp(11., 20.);
        let chip = div()
            .id(("md-file-ref", index))
            .cursor_pointer()
            .px(px(4.))
            .py(px(0.5))
            .rounded_sm()
            .bg(rgb(p.surface))
            .border_b_1()
            .border_color(rgba(tint(p.function, 0x80, 0x70)))
            .font_family(mono)
            .text_size(px(font_px))
            .text_color(rgb(p.function))
            .hover(|s| s.bg(rgba(tint(p.function, 0x26, 0x1a))))
            .child(data.label.clone())
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(move |_, _, cx| {
                cx.stop_propagation();
                if let Some(desk) = desk.as_ref().and_then(WeakEntity::upgrade) {
                    desk.update(cx, |s, cx| {
                        if s.workspace.is_some() {
                            s.show_project(Some((path.clone(), lines)), false, cx);
                        }
                    });
                }
            });
        Some(InlineElement::new(chip))
    }
}

/// Pure syntactic validator for workspace-relative file references (zero disk I/O).
/// Supports `src/main.rs`, `src/turn.rs:744`, `src/turn.rs:744-760`, `src/main.rs#L10-L20`.
pub(super) fn parse_workspace_ref(raw: &str) -> Option<(String, Option<(usize, usize)>)> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > 260
        || trimmed.contains("://")
        || trimmed.chars().any(|c| {
            c.is_control() || c.is_whitespace() || matches!(c, '\\' | '"' | '\'' | '<' | '>' | '*')
        })
    {
        return None;
    }
    let trimmed = trimmed.strip_prefix("./").unwrap_or(trimmed);
    let (path_part, lines) = split_ref_location(trimmed)?;
    if path_part.is_empty()
        || path_part.starts_with('/')
        || path_part.contains(':')
        || !review::safe_path(path_part)
        || path_part
            .split('/')
            .any(|part| part.is_empty() || part == "." || files::check_name(part.as_ref()).is_err())
    {
        return None;
    }
    let name = path_part.rsplit('/').next()?;
    let is_known_file = |n: &str| {
        matches!(
            n,
            "Cargo.toml"
                | "Cargo.lock"
                | "README.md"
                | "AGENTS.md"
                | "LICENSE"
                | "Makefile"
                | "Dockerfile"
                | "Justfile"
                | "Procfile"
                | "build.rs"
                | "package.json"
                | "tsconfig.json"
                | ".gitignore"
                | ".env"
                | ".env.local"
        )
    };
    if path_part.contains('/') {
        let has_ext = name.rsplit_once('.').is_some_and(|(stem, ext)| {
            !stem.is_empty()
                && !ext.is_empty()
                && ext.len() <= 12
                && ext.bytes().all(|b| b.is_ascii_alphanumeric())
        });
        if !has_ext && !is_known_file(name) {
            return None;
        }
    } else if !is_known_file(name) {
        return None;
    }
    Some((path_part.to_owned(), lines))
}

fn split_ref_location(raw: &str) -> Option<(&str, Option<(usize, usize)>)> {
    if let Some((path, frag)) = raw.split_once('#') {
        let lines = parse_hash_lines(frag)?;
        return Some((path, Some(lines)));
    }
    if let Some((path, loc)) = raw.rsplit_once(':')
        && loc.bytes().next().is_some_and(|b| b.is_ascii_digit())
    {
        let lines = parse_colon_lines(loc)?;
        return Some((path, Some(lines)));
    }
    Some((raw, None))
}

fn parse_hash_lines(frag: &str) -> Option<(usize, usize)> {
    let rest = frag.strip_prefix('L').or_else(|| frag.strip_prefix('l'))?;
    if let Some((a, b)) = rest.split_once('-') {
        let b = b
            .strip_prefix('L')
            .or_else(|| b.strip_prefix('l'))
            .unwrap_or(b);
        let start = a.parse::<usize>().ok()?;
        let end = b.parse::<usize>().ok()?;
        (start > 0 && end >= start).then_some((start, end))
    } else {
        let line = rest.parse::<usize>().ok()?;
        (line > 0).then_some((line, line))
    }
}

fn parse_colon_lines(loc: &str) -> Option<(usize, usize)> {
    let sep = if loc.contains('–') {
        '–'
    } else if loc.contains('-') {
        '-'
    } else {
        let line = loc.parse::<usize>().ok()?;
        return (line > 0).then_some((line, line));
    };
    let (a, b) = loc.split_once(sep)?;
    let start = a.parse::<usize>().ok()?;
    let end = b.parse::<usize>().ok()?;
    (start > 0 && end >= start).then_some((start, end))
}

pub(super) fn encode_workspace_link(raw: &str) -> Option<String> {
    let (path, lines) = parse_workspace_ref(raw)?;
    Some(match lines {
        Some((start, end)) if start == end => format!("{WORKSPACE_REF_SCHEME}{path}:{start}"),
        Some((start, end)) => format!("{WORKSPACE_REF_SCHEME}{path}:{start}-{end}"),
        None => format!("{WORKSPACE_REF_SCHEME}{path}"),
    })
}

pub(super) fn decode_workspace_link(target: &str) -> Option<(PathBuf, Option<(usize, usize)>)> {
    let rest = target.strip_prefix(WORKSPACE_REF_SCHEME)?;
    let (path, lines) = parse_workspace_ref(rest)?;
    Some((PathBuf::from(path), lines))
}

/// Wraps balanced top-level `<details>...</details>` blocks that contain blank lines
/// (or nested fenced code blocks) inside a tilde fence with language
/// `DETAILS_FENCE_LANG` so CommonMark keeps the entire disclosure as one interactive
/// block instead of splitting it into separate top-level nodes.
///
/// Only called on display copies handed to `TextView`; original conversation text,
/// clipboard copies, and search offsets remain untouched.
pub(in crate::view::conversation) fn wrap_details_blocks(source: &str) -> Cow<'_, str> {
    if !source
        .as_bytes()
        .windows(8)
        .any(|w| w.eq_ignore_ascii_case(b"<details"))
    {
        return Cow::Borrowed(source);
    }
    let lines: Vec<&str> = source.split_inclusive('\n').collect();
    let mut out: Option<String> = None;
    let mut i = 0;
    let mut outer_fence: Option<(u8, usize)> = None;

    while i < lines.len() {
        let raw_line = lines[i];
        let trimmed = raw_line.trim();
        if let Some((marker, len)) = outer_fence {
            if is_fence_close(trimmed, marker, len) {
                outer_fence = None;
            }
            if let Some(buf) = out.as_mut() {
                buf.push_str(raw_line);
            }
            i += 1;
            continue;
        }
        if let Some(open) = parse_fence_marker(trimmed) {
            outer_fence = Some(open);
            if let Some(buf) = out.as_mut() {
                buf.push_str(raw_line);
            }
            i += 1;
            continue;
        }
        if starts_details_open(trimmed) && !contains_ascii_ci(trimmed, "</details>") {
            // Find the matching `</details>` line while skipping nested fences.
            let mut j = i + 1;
            let mut depth = 1usize;
            let mut inner_fence: Option<(u8, usize)> = None;
            let mut has_blank_or_fence = false;
            let mut closed_at = None;
            while j < lines.len() {
                let inner_trimmed = lines[j].trim();
                if let Some((marker, len)) = inner_fence {
                    if is_fence_close(inner_trimmed, marker, len) {
                        inner_fence = None;
                    }
                    j += 1;
                    continue;
                }
                if let Some(open) = parse_fence_marker(inner_trimmed) {
                    inner_fence = Some(open);
                    has_blank_or_fence = true;
                    j += 1;
                    continue;
                }
                if inner_trimmed.is_empty() {
                    has_blank_or_fence = true;
                }
                if starts_details_open(inner_trimmed)
                    && !contains_ascii_ci(inner_trimmed, "</details>")
                {
                    depth += 1;
                } else if contains_ascii_ci(inner_trimmed, "</details>") {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        closed_at = Some(j);
                        break;
                    }
                }
                j += 1;
            }
            if let Some(end_ix) = closed_at
                && has_blank_or_fence
            {
                let buf = out.get_or_insert_with(|| {
                    let mut prefix = String::with_capacity(source.len() + 32);
                    for prev in &lines[..i] {
                        prefix.push_str(prev);
                    }
                    prefix
                });
                let mut max_tildes = 3usize;
                for line in &lines[i..=end_ix] {
                    let run = line.trim_start().bytes().take_while(|&b| b == b'~').count();
                    max_tildes = max_tildes.max(run);
                }
                let fence = "~".repeat(max_tildes + 1);
                if !buf.is_empty() && !buf.ends_with('\n') {
                    buf.push('\n');
                }
                buf.push_str(&fence);
                buf.push_str(DETAILS_FENCE_LANG);
                buf.push('\n');
                for line in &lines[i..=end_ix] {
                    buf.push_str(line);
                }
                if !buf.ends_with('\n') {
                    buf.push('\n');
                }
                buf.push_str(&fence);
                if end_ix + 1 < lines.len() || source.ends_with('\n') {
                    buf.push('\n');
                }
                i = end_ix + 1;
                continue;
            }
        }
        if let Some(buf) = out.as_mut() {
            buf.push_str(raw_line);
        }
        i += 1;
    }

    match out {
        Some(rewritten) => Cow::Owned(rewritten),
        None => Cow::Borrowed(source),
    }
}

fn parse_fence_marker(trimmed: &str) -> Option<(u8, usize)> {
    let bytes = trimmed.as_bytes();
    let &mark = bytes.first()?;
    if !matches!(mark, b'`' | b'~') {
        return None;
    }
    let len = bytes.iter().take_while(|&&b| b == mark).count();
    (len >= 3 && (mark != b'`' || !bytes[len..].contains(&b'`'))).then_some((mark, len))
}

fn is_fence_close(trimmed: &str, marker: u8, min_len: usize) -> bool {
    let bytes = trimmed.as_bytes();
    bytes.len() >= min_len && bytes.iter().all(|&b| b == marker)
}

fn starts_details_open(trimmed: &str) -> bool {
    trimmed.len() >= 9
        && trimmed.as_bytes()[..8].eq_ignore_ascii_case(b"<details")
        && matches!(trimmed.as_bytes()[8], b'>' | b' ' | b'\t' | b'\r' | b'\n')
}

fn contains_ascii_ci(haystack: &str, needle: &str) -> bool {
    find_ascii_ci(haystack, needle).is_some()
}

fn tint(color: u32, dark_alpha: u32, light_alpha: u32) -> u32 {
    (color << 8)
        | if theme::dark() {
            dark_alpha
        } else {
            light_alpha
        }
}

fn alert_container(kind: AlertKind) -> Div {
    let color = kind.color();
    v_flex()
        .w_full()
        .min_w_0()
        .gap_1p5()
        .px_3()
        .py_2()
        .rounded_r_lg()
        .rounded_l_sm()
        .border_l(px(3.))
        .border_color(rgb(color))
        .bg(rgba(tint(color, 0x18, 0x12)))
        .text_color(rgb(palette().text))
        .child(
            h_flex()
                .items_center()
                .gap_1p5()
                .text_size(px(12.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(color))
                .child(icon(kind.icon(), color, 14.))
                .child(kind.title()),
        )
}

pub(super) fn install(mut extensions: MarkdownExtensions, ctx: RichContext) -> MarkdownExtensions {
    for kind in AlertKind::ALL {
        extensions = extensions.block_surface(kind.key(), move |_, _| alert_container(kind));
    }
    let alert_ctx = ctx.clone();
    let details_ctx = ctx.clone();
    extensions = extensions.plugin(super::math::MathInline);
    if ctx.desk.is_some() {
        extensions = extensions.plugin(FileRefPlugin {
            desk: ctx.desk.clone(),
        });
    }
    extensions
        .block_parser(parse_block)
        .block_renderer("diff", render_diff)
        .block_renderer("math_block", render_math_block)
        .block_renderer("alert", move |node, w, cx| {
            render_inline_alert(node, &alert_ctx, w, cx)
        })
        .block_renderer("details", move |node, w, cx| {
            render_details(node, &details_ctx, w, cx)
        })
}

fn parse_block(node: &Node, ctx: &MarkdownParseContext<'_>) -> Option<MarkdownNode> {
    let custom = match node {
        Node::Code(code) if code.lang.as_deref() == Some(DETAILS_FENCE_LANG) => {
            parse_details_html(&code.value)?
        }
        Node::Code(code)
            if code.lang.as_deref().is_some_and(|lang| {
                lang.eq_ignore_ascii_case("diff") || lang.eq_ignore_ascii_case("patch")
            }) =>
        {
            let lang = code.lang.clone().unwrap_or_else(|| "diff".into());
            MarkdownNode::new(
                "diff",
                DiffBlock {
                    lang: lang.into(),
                    code: code.value.clone().into(),
                },
            )
            .text(code.value.clone())
        }
        Node::Math(math) => MarkdownNode::new("math_block", MathBlock(math.value.clone().into()))
            .text(math.value.clone()),
        Node::Blockquote(quote) => parse_inline_alert(quote, ctx)?,
        Node::Html(html) => parse_details_html(&html.value)?,
        _ => return None,
    };
    Some(custom.markdown(ctx.node_source(node)?.to_string()))
}

fn parse_inline_alert(
    quote: &mdast::Blockquote,
    ctx: &MarkdownParseContext<'_>,
) -> Option<MarkdownNode> {
    let Node::Paragraph(paragraph) = quote.children.first()? else {
        return None;
    };
    let Node::Text(first_text) = paragraph.children.first()? else {
        return None;
    };
    let src = ctx.node_source(&Node::Blockquote(quote.clone()))?;
    let first_line = first_text.value.lines().next()?;
    let trimmed = first_line.trim_start();
    let rest = trimmed.strip_prefix("[!")?;
    let end = rest.find(']')?;
    let kind = AlertKind::parse(&rest[..end])?;
    let after_marker = &rest[end + 1..];
    if after_marker.trim().is_empty() && paragraph.children.len() == 1 {
        return None;
    }
    let mut unquoted = String::with_capacity(src.len());
    for (ix, raw_line) in src.lines().enumerate() {
        if ix > 0 {
            unquoted.push('\n');
        }
        let line = raw_line.trim_start_matches([' ', '\t']);
        let line = line.strip_prefix('>').unwrap_or(line);
        let line = line.strip_prefix(' ').unwrap_or(line);
        unquoted.push_str(line);
    }
    let marker = &trimmed[..end + 3];
    let stripped = unquoted.trim_start();
    let body = stripped
        .strip_prefix(marker)?
        .trim_start_matches([' ', '\t']);
    if body.is_empty() {
        return None;
    }
    let body_markdown = body.to_owned();
    Some(
        MarkdownNode::new(
            "alert",
            InlineAlert {
                kind,
                body_markdown: body_markdown.clone().into(),
            },
        )
        .text(body_markdown),
    )
}

fn find_ascii_ci(haystack: &str, needle: &str) -> Option<usize> {
    let h = haystack.as_bytes();
    let n = needle.as_bytes();
    if n.is_empty() || n.len() > h.len() {
        return None;
    }
    h.windows(n.len()).position(|w| w.eq_ignore_ascii_case(n))
}

fn strip_html_tags(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut in_tag = false;
    for ch in raw.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn parse_details_html(raw: &str) -> Option<MarkdownNode> {
    let trimmed = raw.trim();
    if trimmed.eq_ignore_ascii_case("</details>") {
        return Some(MarkdownNode::new("details", DetailsBlock::CloseRule).text(""));
    }
    if !starts_details_open(trimmed) {
        return None;
    }
    let open_end = trimmed.find('>')?;
    let open_attrs = &trimmed[8..open_end];
    let initially_open = open_attrs.split_whitespace().any(|tok| {
        tok.eq_ignore_ascii_case("open") || tok.to_ascii_lowercase().starts_with("open=")
    });
    let after_open = &trimmed[open_end + 1..];
    let (summary, remainder) = if let Some(s_start) = find_ascii_ci(after_open, "<summary")
        && let Some(s_tag_end) = after_open[s_start..].find('>')
        && let Some(s_close_rel) =
            find_ascii_ci(&after_open[s_start + s_tag_end + 1..], "</summary>")
    {
        let content_start = s_start + s_tag_end + 1;
        let content_end = content_start + s_close_rel;
        let label = strip_html_tags(&after_open[content_start..content_end]);
        let rest = &after_open[content_end + "</summary>".len()..];
        (
            if label.is_empty() {
                "详情".to_owned()
            } else {
                label
            },
            rest,
        )
    } else {
        ("详情".to_owned(), after_open)
    };

    if let Some(close_pos) = find_last_ascii_ci(remainder, "</details>") {
        let body = remainder[..close_pos].trim().to_owned();
        let plain = if body.is_empty() {
            summary.clone()
        } else {
            format!("{summary}\n{body}")
        };
        return Some(
            MarkdownNode::new(
                "details",
                DetailsBlock::Collapsible {
                    summary: summary.into(),
                    body: body.into(),
                    initially_open,
                },
            )
            .text(plain),
        );
    }

    Some(
        MarkdownNode::new(
            "details",
            DetailsBlock::OpenHeader {
                summary: summary.clone().into(),
            },
        )
        .text(summary),
    )
}

fn find_last_ascii_ci(haystack: &str, needle: &str) -> Option<usize> {
    let h = haystack.as_bytes();
    let n = needle.as_bytes();
    if n.is_empty() || n.len() > h.len() {
        return None;
    }
    h.windows(n.len()).rposition(|w| w.eq_ignore_ascii_case(n))
}

fn render_math_block(node: &MarkdownNode, _: &mut Window, _: &mut App) -> AnyElement {
    let Some(math) = node.data::<MathBlock>() else {
        return div().into_any_element();
    };
    let index = node.source_range().map_or(0, |r| r.start);
    super::math::render_display_math(&math.0, index)
}

fn render_inline_alert(
    node: &MarkdownNode,
    ctx: &RichContext,
    _: &mut Window,
    _: &mut App,
) -> AnyElement {
    let Some(alert) = node.data::<InlineAlert>() else {
        return div().into_any_element();
    };
    let index = node.source_range().map_or(0, |r| r.start);
    let body = super::attach_nested(
        TextView::markdown(
            SharedString::from(format!("alert-body-{index}")),
            alert.body_markdown.clone(),
        ),
        ctx,
    )
    .scrollable(false)
    .selectable(true)
    .style(markdown_style(StyleRefinement::default()));
    alert_container(alert.kind).child(body).into_any_element()
}

fn render_diff(node: &MarkdownNode, _: &mut Window, cx: &mut App) -> AnyElement {
    let Some(diff) = node.data::<DiffBlock>() else {
        return div().into_any_element();
    };
    let index = node.source_range().map_or(0, |r| r.start);
    let mut additions = 0usize;
    let mut deletions = 0usize;
    for line in diff.code.lines() {
        if line.starts_with('+') && !line.starts_with("+++") {
            additions += 1;
        } else if line.starts_with('-') && !line.starts_with("---") {
            deletions += 1;
        }
    }
    let p = palette();
    let add_bg = rgba(tint(p.success, 0x22, 0x1a));
    let del_bg = rgba(tint(p.danger, 0x22, 0x1a));
    let hunk_bg = rgba(tint(p.function, 0x18, 0x14));
    let mono = Theme::global(cx).mono_font_family.clone();

    let mut rows = v_flex()
        .w_full()
        .min_w_full()
        .py_2()
        .font_family(mono)
        .text_size(px(13.))
        .line_height(px(20.));
    for line in diff.code.split('\n') {
        let display = line.strip_suffix('\r').unwrap_or(line);
        let text = if display.is_empty() {
            " ".to_owned()
        } else {
            display.to_owned()
        };
        let row = div().w_full().px_3().whitespace_nowrap().child(text);
        let styled = if display.starts_with("@@") {
            row.bg(hunk_bg)
                .text_color(rgb(p.function))
                .font_weight(FontWeight::MEDIUM)
        } else if display.starts_with("+++")
            || display.starts_with("---")
            || display.starts_with("diff --git")
            || display.starts_with("index ")
        {
            row.text_color(rgb(p.muted)).font_weight(FontWeight::MEDIUM)
        } else if display.starts_with('+') {
            row.bg(add_bg).text_color(rgb(p.success))
        } else if display.starts_with('-') {
            row.bg(del_bg).text_color(rgb(p.danger))
        } else {
            row.text_color(rgb(p.text))
        };
        rows = rows.child(styled);
    }

    v_flex()
        .w_full()
        .min_w_0()
        .rounded_md()
        .bg(rgb(p.sidebar))
        .border_1()
        .border_color(rgb(p.border))
        .overflow_hidden()
        .child(
            h_flex()
                .w_full()
                .items_center()
                .justify_between()
                .px_3()
                .py_1p5()
                .border_b_1()
                .border_color(rgb(p.border))
                .text_size(px(12.))
                .child(
                    h_flex()
                        .items_center()
                        .gap_2()
                        .child(div().text_color(rgb(p.muted)).child(diff.lang.clone()))
                        .when(additions > 0, |el| {
                            el.child(
                                div()
                                    .text_color(rgb(p.success))
                                    .font_weight(FontWeight::MEDIUM)
                                    .child(format!("+{additions}")),
                            )
                        })
                        .when(deletions > 0, |el| {
                            el.child(
                                div()
                                    .text_color(rgb(p.danger))
                                    .font_weight(FontWeight::MEDIUM)
                                    .child(format!("-{deletions}")),
                            )
                        }),
                )
                .child(
                    Clipboard::new(("copy-diff", index))
                        .value(diff.code.clone())
                        .accessibility_label("复制 Diff")
                        .tooltip("复制 Diff 代码块"),
                ),
        )
        .child(
            div()
                .id(("diff-scroll", index))
                .w_full()
                .overflow_x_scroll()
                .child(rows),
        )
        .into_any_element()
}

fn render_details(
    node: &MarkdownNode,
    ctx: &RichContext,
    w: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let Some(details) = node.data::<DetailsBlock>() else {
        return div().into_any_element();
    };
    let p = palette();
    let index = node.source_range().map_or(0, |r| r.start);
    match details {
        DetailsBlock::CloseRule => div()
            .w_full()
            .h(px(1.))
            .bg(rgb(p.border))
            .into_any_element(),
        DetailsBlock::OpenHeader { summary } => h_flex()
            .w_full()
            .items_center()
            .gap_1p5()
            .px_3()
            .py_1p5()
            .rounded_md()
            .bg(rgb(p.surface))
            .border_1()
            .border_color(rgb(p.border))
            .text_size(px(13.))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(rgb(p.text))
            .child(icon(I::ChevronDown, p.accent, 14.))
            .child(summary.clone())
            .into_any_element(),
        DetailsBlock::Collapsible {
            summary,
            body,
            initially_open,
        } => {
            let init = *initially_open;
            let details_key = ctx.row.wrapping_mul(100_000).wrapping_add(index);
            let open_state = w.use_keyed_state(("md-details", details_key), cx, |_, _| init);
            let is_open = *open_state.read(cx);
            let toggle = open_state.clone();
            let desk = ctx.desk.clone();
            let row = ctx.row;
            let mut card = v_flex()
                .w_full()
                .min_w_0()
                .rounded_md()
                .bg(rgb(p.sidebar))
                .border_1()
                .border_color(rgb(p.border))
                .overflow_hidden()
                .child(
                    h_flex()
                        .id(("md-details-toggle", ctx.row * 100_000 + index))
                        .w_full()
                        .items_center()
                        .gap_1p5()
                        .px_3()
                        .py_2()
                        .cursor_pointer()
                        .bg(rgb(p.surface))
                        .text_size(px(13.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(p.text))
                        .child(icon(
                            if is_open {
                                I::ChevronDown
                            } else {
                                I::ChevronRight
                            },
                            p.accent,
                            14.,
                        ))
                        .child(summary.clone())
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(move |_, _, cx| {
                            cx.stop_propagation();
                            toggle.update(cx, |open, cx| {
                                *open = !*open;
                                cx.notify();
                            });
                            if let Some(desk) = desk.as_ref().and_then(WeakEntity::upgrade) {
                                desk.update(cx, |s, cx| {
                                    if row < s.transcript_list.item_count() {
                                        s.transcript_list.remeasure_items(row..row + 1);
                                    }
                                    s.notify_timeline(cx);
                                });
                            }
                        }),
                );
            if is_open && !body.is_empty() {
                let inner = super::attach_nested(
                    TextView::markdown(
                        SharedString::from(format!("md-details-body-{}-{index}", ctx.row)),
                        body.clone(),
                    ),
                    ctx,
                )
                .scrollable(false)
                .selectable(true)
                .style(markdown_style(StyleRefinement::default()));
                card = card.child(div().w_full().px_3().py_2().child(inner));
            }
            card.into_any_element()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        AlertKind, DetailsBlock, parse_details_html, parse_workspace_ref, strip_html_tags,
        wrap_details_blocks,
    };

    #[test]
    fn alert_kind_matches_github_names_case_insensitively() {
        assert_eq!(AlertKind::parse("NOTE"), Some(AlertKind::Note));
        assert_eq!(AlertKind::parse("tip"), Some(AlertKind::Tip));
        assert_eq!(AlertKind::parse("Important"), Some(AlertKind::Important));
        assert_eq!(AlertKind::parse("WARNING"), Some(AlertKind::Warning));
        assert_eq!(AlertKind::parse("caution"), Some(AlertKind::Caution));
        assert_eq!(AlertKind::parse("unknown"), None);
    }

    #[test]
    fn details_html_parses_collapsible_header_and_close_forms() {
        let single = parse_details_html(
            "<details open><summary><strong>技术细节</strong></summary>\n正文内容\n</details>",
        )
        .expect("single-block details");
        match single.data::<DetailsBlock>().unwrap() {
            DetailsBlock::Collapsible {
                summary,
                body,
                initially_open,
            } => {
                assert_eq!(summary.as_ref(), "技术细节");
                assert_eq!(body.as_ref(), "正文内容");
                assert!(*initially_open);
            }
            _ => panic!("expected collapsible"),
        }

        let header =
            parse_details_html("<details> <summary><strong>点击展开技术细节</strong></summary>")
                .expect("split opening header");
        match header.data::<DetailsBlock>().unwrap() {
            DetailsBlock::OpenHeader { summary } => {
                assert_eq!(summary.as_ref(), "点击展开技术细节");
            }
            _ => panic!("expected open header"),
        }

        let close = parse_details_html("  </DETAILS> ").expect("closing rule");
        assert!(matches!(
            close.data::<DetailsBlock>(),
            Some(DetailsBlock::CloseRule)
        ));
        assert_eq!(
            strip_html_tags("<strong>粗体</strong> <em>斜体</em>"),
            "粗体 斜体"
        );
    }

    #[test]
    fn wrap_details_keeps_multiblock_code_inside_one_collapsible_fence() {
        let md = "前文\n\n<details> <summary><strong>点击展开技术细节</strong></summary>\n\n这里是内部内容。\n\n```json\n{\"ok\": true}\n```\n\n</details>\n\n后文\n";
        let wrapped = wrap_details_blocks(md);
        assert!(wrapped.contains("~~~~__forgedesk_details__\n<details>"));
        assert!(wrapped.contains("```json\n{\"ok\": true}\n```"));
        assert!(wrapped.contains("</details>\n~~~~\n\n后文"));
        // Plain text without `<details` borrows without allocation.
        assert!(matches!(
            wrap_details_blocks("普通文本"),
            std::borrow::Cow::Borrowed(_)
        ));
    }

    #[test]
    fn workspace_ref_accepts_safe_paths_and_rejects_escapes_or_identifiers() {
        assert_eq!(
            parse_workspace_ref("src/main.rs"),
            Some(("src/main.rs".into(), None))
        );
        assert_eq!(
            parse_workspace_ref("./src/turn.rs:744"),
            Some(("src/turn.rs".into(), Some((744, 744))))
        );
        assert_eq!(
            parse_workspace_ref("src/view/conversation.rs:1050-1080"),
            Some(("src/view/conversation.rs".into(), Some((1050, 1080))))
        );
        assert_eq!(
            parse_workspace_ref("src/main.rs#L10-L20"),
            Some(("src/main.rs".into(), Some((10, 20))))
        );
        assert_eq!(
            parse_workspace_ref("Cargo.toml"),
            Some(("Cargo.toml".into(), None))
        );
        for bad in [
            "self.reply",
            "foo.bar",
            "a/b",
            "../secret.rs",
            "/etc/passwd",
            ".git/config",
            "https://example.com/a.rs",
            "C:\\Windows\\a.txt",
            "src/main.rs:0",
            "src/main.rs:20-10",
        ] {
            assert!(parse_workspace_ref(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn gfm_table_row_detection_protects_table_width_cache() {
        let md = "| File | Notes |\n| --- | --- |\n| `src/main.rs` | entry |\n\nSee `src/main.rs` and `a | b`.\n";
        let ast = markdown::to_mdast(md, &markdown::ParseOptions::gfm()).unwrap();
        let mut results = Vec::new();
        fn walk(md: &str, node: &markdown::mdast::Node, out: &mut Vec<(String, bool)>) {
            if let markdown::mdast::Node::InlineCode(code) = node {
                out.push((code.value.clone(), super::is_gfm_table_row(md, node)));
            }
            if let Some(children) = node.children() {
                for child in children {
                    walk(md, child, out);
                }
            }
        }
        walk(md, &ast, &mut results);
        assert_eq!(
            results,
            vec![
                ("src/main.rs".into(), true),
                ("src/main.rs".into(), false),
                ("a | b".into(), false),
            ]
        );
    }
}
