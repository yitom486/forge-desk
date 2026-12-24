//! Pure-Rust native GPUI LaTeX math renderer for inline (`$...$`) and display (`$$...$$`) math.
//! Zero `unsafe`, bounded recursion depth, theme-aware, and falls back gracefully on unknown commands.
use super::*;
use gpui_kit::base::text::{
    InlineElement, InlineRenderContext, MarkdownNode, MarkdownParseContext, MarkdownPlugin,
};
use markdown::mdast::Node;

const MAX_DEPTH: usize = 16;
const MAX_SOURCE_BYTES: usize = 4096;

#[derive(Clone, Debug, PartialEq, Eq)]
enum Atom {
    Text(String),
    Ident(String),
    Op(String),
    Bold(Vec<Atom>),
    Group(Vec<Atom>),
    Frac(Vec<Atom>, Vec<Atom>),
    Sqrt {
        root: Option<Vec<Atom>>,
        body: Vec<Atom>,
    },
    Script {
        base: Box<Atom>,
        sub: Option<Vec<Atom>>,
        sup: Option<Vec<Atom>>,
    },
    BigOp {
        symbol: &'static str,
        sub: Option<Vec<Atom>>,
        sup: Option<Vec<Atom>>,
    },
}

struct MathInlineData(SharedString);

#[derive(Clone, Copy)]
pub(super) struct MathInline;

impl MarkdownPlugin for MathInline {
    fn name(&self) -> &str {
        "math_inline"
    }

    fn parse(&self, node: &Node, ctx: &MarkdownParseContext<'_>) -> Option<MarkdownNode> {
        let Node::InlineMath(math) = node else {
            return None;
        };
        if !looks_like_math(&math.value) {
            return None;
        }
        let raw = math.value.trim().to_owned();
        let src = ctx.node_source(node).unwrap_or(&raw).to_owned();
        Some(
            MarkdownNode::new("math_inline", MathInlineData(raw.clone().into()))
                .text(raw)
                .markdown(src),
        )
    }

    fn render_inline(
        &self,
        node: &MarkdownNode,
        context: &InlineRenderContext,
        _: &mut Window,
        _: &mut App,
    ) -> Option<InlineElement> {
        let data = node.data::<MathInlineData>()?;
        let font_px = context.font_size().as_f32().clamp(11., 24.);
        let atoms = parse_expr(&data.0);
        let el = h_flex()
            .items_center()
            .px(px(1.5))
            .text_color(rgb(palette().text))
            .child(render_atoms(&atoms, font_px, false));
        Some(InlineElement::new(el))
    }
}

/// Guards against ordinary currency prose like `"spent $5 and $10"` while accepting
/// genuine inline math such as `$144\text{ Hz}$`, `$O(n^2)$`, `$O(n)$`, `$x_i$`, `$\alpha$`.
pub(super) fn looks_like_math(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_SOURCE_BYTES {
        return false;
    }
    if trimmed.bytes().any(|b| {
        matches!(
            b,
            b'\\'
                | b'^'
                | b'_'
                | b'='
                | b'<'
                | b'>'
                | b'+'
                | b'*'
                | b'/'
                | b'{'
                | b'}'
                | b'('
                | b')'
                | b'|'
        )
    }) {
        return true;
    }
    // Single variable or short symbol like `$x$`, `$n$`, `$f' $`, `$a - b$`.
    if trimmed.chars().count() <= 3 && trimmed.chars().any(|c| c.is_ascii_alphabetic()) {
        return true;
    }
    // Reject currency prose starting with a digit followed by English words (`5 and `).
    if trimmed.as_bytes()[0].is_ascii_digit() && trimmed.contains(' ') {
        return false;
    }
    trimmed.contains('-') && trimmed.chars().count() <= 16
}

pub(super) fn render_display_math(raw: &str, index: usize) -> AnyElement {
    let p = palette();
    let cleaned = strip_environments(raw);
    let lines = split_display_lines(&cleaned);
    let mut stack = v_flex().w_full().items_center().gap_2().py_1();
    for line in lines {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let atoms = parse_expr(trimmed);
        stack = stack.child(
            h_flex()
                .items_center()
                .justify_center()
                .flex_wrap()
                .child(render_atoms(&atoms, 16., true)),
        );
    }

    div()
        .w_full()
        .min_w_0()
        .relative()
        .rounded_md()
        .bg(rgb(p.sidebar))
        .border_1()
        .border_color(rgb(p.border))
        .px_4()
        .py_3()
        .text_color(rgb(p.text))
        .child(
            div()
                .id(("math-scroll", index))
                .w_full()
                .overflow_x_scroll()
                .pr_6()
                .child(stack),
        )
        .child(
            div().absolute().top_1p5().right_1p5().child(
                Clipboard::new(("copy-math", index))
                    .small()
                    .value(SharedString::from(raw.trim().to_owned()))
                    .accessibility_label("复制 LaTeX 公式")
                    .tooltip("复制 LaTeX 公式"),
            ),
        )
        .into_any_element()
}

fn strip_environments(raw: &str) -> String {
    let mut out = raw.trim().to_owned();
    for env in [
        "aligned",
        "align*",
        "align",
        "equation*",
        "equation",
        "gather*",
        "gather",
    ] {
        let begin = format!("\\begin{{{env}}}");
        let end = format!("\\end{{{env}}}");
        if let Some(rest) = out.strip_prefix(&begin)
            && let Some(inner) = rest.trim().strip_suffix(&end)
        {
            out = inner.trim().to_owned();
            break;
        }
    }
    out
}

fn split_display_lines(raw: &str) -> Vec<String> {
    let mut lines = Vec::new();
    let mut current = String::new();
    let mut depth = 0usize;
    let bytes = raw.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'{' {
            depth += 1;
            current.push('{');
            i += 1;
        } else if bytes[i] == b'}' {
            depth = depth.saturating_sub(1);
            current.push('}');
            i += 1;
        } else if depth == 0 && bytes[i] == b'\\' && bytes.get(i + 1) == Some(&b'\\') {
            lines.push(std::mem::take(&mut current));
            i += 2;
        } else if depth == 0 && bytes[i] == b'&' {
            current.push(' ');
            i += 1;
        } else {
            let ch = raw[i..].chars().next().unwrap();
            current.push(ch);
            i += ch.len_utf8();
        }
    }
    if !current.trim().is_empty() || lines.is_empty() {
        lines.push(current);
    }
    lines
}

struct Parser<'a> {
    src: &'a str,
    pos: usize,
}

impl<'a> Parser<'a> {
    fn new(src: &'a str) -> Self {
        Self { src, pos: 0 }
    }

    fn rest(&self) -> &'a str {
        &self.src[self.pos..]
    }

    fn peek(&self) -> Option<char> {
        self.rest().chars().next()
    }

    fn bump(&mut self) -> Option<char> {
        let ch = self.peek()?;
        self.pos += ch.len_utf8();
        Some(ch)
    }

    fn skip_ws(&mut self) {
        while let Some(ch) = self.peek() {
            if ch.is_whitespace() {
                self.pos += ch.len_utf8();
            } else {
                break;
            }
        }
    }

    fn parse_seq(&mut self, stop_at_brace: bool, depth: usize) -> Vec<Atom> {
        let mut out = Vec::new();
        if depth >= MAX_DEPTH {
            let rem = self.rest().trim();
            if !rem.is_empty() {
                out.push(Atom::Text(rem.to_owned()));
            }
            self.pos = self.src.len();
            return out;
        }
        loop {
            self.skip_ws();
            let Some(ch) = self.peek() else {
                break;
            };
            if stop_at_brace && ch == '}' {
                self.pos += 1;
                break;
            }
            if ch == '^' || ch == '_' {
                let is_sup = ch == '^';
                self.pos += 1;
                let script = self.parse_arg(depth + 1);
                attach_script(&mut out, is_sup, script);
                continue;
            }
            if let Some(atom) = self.parse_atom(depth) {
                out.push(atom);
            }
        }
        out
    }

    fn parse_arg(&mut self, depth: usize) -> Vec<Atom> {
        self.skip_ws();
        if self.peek() == Some('{') {
            self.pos += 1;
            self.parse_seq(true, depth)
        } else if let Some(atom) = self.parse_atom(depth) {
            vec![atom]
        } else {
            Vec::new()
        }
    }

    fn parse_raw_braced(&mut self) -> String {
        self.skip_ws();
        if self.peek() != Some('{') {
            return self.bump().map(|c| c.to_string()).unwrap_or_default();
        }
        self.pos += 1;
        let start = self.pos;
        let mut depth = 1usize;
        while let Some(ch) = self.bump() {
            match ch {
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        return self.src[start..self.pos - 1].to_owned();
                    }
                }
                _ => {}
            }
        }
        self.src[start..].to_owned()
    }

    fn parse_atom(&mut self, depth: usize) -> Option<Atom> {
        self.skip_ws();
        let ch = self.peek()?;
        match ch {
            '{' => {
                self.pos += 1;
                Some(Atom::Group(self.parse_seq(true, depth + 1)))
            }
            '}' => {
                self.pos += 1;
                None
            }
            '\\' => self.parse_command(depth),
            '0'..='9' => {
                let start = self.pos;
                while let Some(c) = self.peek() {
                    if c.is_ascii_digit() || c == '.' {
                        self.pos += 1;
                    } else {
                        break;
                    }
                }
                Some(Atom::Text(self.src[start..self.pos].to_owned()))
            }
            'a'..='z' | 'A'..='Z' => {
                self.pos += 1;
                Some(Atom::Ident(ch.to_string()))
            }
            '=' | '+' | '<' | '>' => {
                self.pos += 1;
                Some(Atom::Op(ch.to_string()))
            }
            '-' => {
                self.pos += 1;
                Some(Atom::Op("−".to_owned()))
            }
            '*' => {
                self.pos += 1;
                Some(Atom::Op("·".to_owned()))
            }
            _ => {
                self.bump();
                Some(Atom::Text(ch.to_string()))
            }
        }
    }

    fn parse_command(&mut self, depth: usize) -> Option<Atom> {
        self.pos += 1; // skip `\`
        let first = self.peek()?;
        if !first.is_ascii_alphabetic() {
            self.bump();
            return match first {
                ',' | ';' | ':' | ' ' => Some(Atom::Text(" ".to_owned())),
                '!' => None,
                '{' | '}' | '%' | '$' | '#' | '&' | '_' => Some(Atom::Text(first.to_string())),
                _ => Some(Atom::Text(first.to_string())),
            };
        }
        let start = self.pos;
        while let Some(c) = self.peek() {
            if c.is_ascii_alphabetic() {
                self.pos += 1;
            } else {
                break;
            }
        }
        let cmd = &self.src[start..self.pos];
        match cmd {
            "frac" | "dfrac" | "tfrac" => {
                let num = self.parse_arg(depth + 1);
                let den = self.parse_arg(depth + 1);
                Some(Atom::Frac(num, den))
            }
            "sqrt" => {
                self.skip_ws();
                let root = if self.peek() == Some('[') {
                    self.pos += 1;
                    let r_start = self.pos;
                    while let Some(c) = self.bump() {
                        if c == ']' {
                            break;
                        }
                    }
                    let inner = self.src[r_start..self.pos.saturating_sub(1)].trim();
                    (!inner.is_empty()).then(|| parse_expr(inner))
                } else {
                    None
                };
                let body = self.parse_arg(depth + 1);
                Some(Atom::Sqrt { root, body })
            }
            "text" | "textrm" | "mathrm" | "operatorname" | "mbox" | "mathsf" | "mathtt" => {
                Some(Atom::Text(self.parse_raw_braced()))
            }
            "mathbf" | "boldsymbol" | "bm" => Some(Atom::Bold(self.parse_arg(depth + 1))),
            "mathcal" | "mathbb" | "mathit" => Some(Atom::Group(self.parse_arg(depth + 1))),
            "left" | "right" | "big" | "Big" | "bigg" | "Bigg" => {
                self.skip_ws();
                match self.peek() {
                    Some('.') => {
                        self.pos += 1;
                        None
                    }
                    Some('\\') => self.parse_command(depth + 1),
                    Some(c) => {
                        self.bump();
                        Some(Atom::Text(c.to_string()))
                    }
                    None => None,
                }
            }
            "sum" => Some(Atom::BigOp {
                symbol: "∑",
                sub: None,
                sup: None,
            }),
            "prod" => Some(Atom::BigOp {
                symbol: "∏",
                sub: None,
                sup: None,
            }),
            "int" => Some(Atom::BigOp {
                symbol: "∫",
                sub: None,
                sup: None,
            }),
            "bigcup" => Some(Atom::BigOp {
                symbol: "⋃",
                sub: None,
                sup: None,
            }),
            "bigcap" => Some(Atom::BigOp {
                symbol: "⋂",
                sub: None,
                sup: None,
            }),
            "lim" => Some(Atom::BigOp {
                symbol: "lim",
                sub: None,
                sup: None,
            }),
            "quad" | "qquad" => Some(Atom::Text("  ".to_owned())),
            "displaystyle" | "textstyle" | "scriptstyle" | "limits" | "nolimits" => None,
            _ => {
                if let Some((sym, is_op)) = lookup_symbol(cmd) {
                    Some(if is_op {
                        Atom::Op(sym.to_owned())
                    } else {
                        Atom::Text(sym.to_owned())
                    })
                } else {
                    Some(Atom::Text(cmd.to_owned()))
                }
            }
        }
    }
}

fn attach_script(out: &mut Vec<Atom>, is_sup: bool, script: Vec<Atom>) {
    match out.last_mut() {
        Some(Atom::BigOp { sub, sup, .. }) => {
            if is_sup {
                *sup = Some(script);
            } else {
                *sub = Some(script);
            }
        }
        Some(Atom::Script { sub, sup, .. }) => {
            if is_sup {
                *sup = Some(script);
            } else {
                *sub = Some(script);
            }
        }
        Some(_) => {
            let base = out.pop().unwrap();
            let (sub, sup) = if is_sup {
                (None, Some(script))
            } else {
                (Some(script), None)
            };
            out.push(Atom::Script {
                base: Box::new(base),
                sub,
                sup,
            });
        }
        None => {
            let (sub, sup) = if is_sup {
                (None, Some(script))
            } else {
                (Some(script), None)
            };
            out.push(Atom::Script {
                base: Box::new(Atom::Text(String::new())),
                sub,
                sup,
            });
        }
    }
}

fn lookup_symbol(cmd: &str) -> Option<(&'static str, bool)> {
    Some(match cmd {
        // Relations & binary operators
        "approx" => ("≈", true),
        "sim" => ("∼", true),
        "simeq" => ("≃", true),
        "cong" => ("≅", true),
        "equiv" => ("≡", true),
        "neq" | "ne" => ("≠", true),
        "le" | "leq" => ("≤", true),
        "ge" | "geq" => ("≥", true),
        "ll" => ("≪", true),
        "gg" => ("≫", true),
        "times" => ("×", true),
        "cdot" => ("·", true),
        "div" => ("÷", true),
        "pm" => ("±", true),
        "mp" => ("∓", true),
        "to" | "rightarrow" => ("→", true),
        "leftarrow" => ("←", true),
        "leftrightarrow" => ("↔", true),
        "Rightarrow" | "implies" => ("⇒", true),
        "Leftarrow" => ("⇐", true),
        "Leftrightarrow" | "iff" => ("⇔", true),
        "mapsto" => ("↦", true),
        "in" => ("∈", true),
        "notin" => ("∉", true),
        "subset" => ("⊂", true),
        "subseteq" => ("⊆", true),
        "supset" => ("⊃", true),
        "supseteq" => ("⊇", true),
        "cup" => ("∪", true),
        "cap" => ("∩", true),
        "land" | "wedge" => ("∧", true),
        "lor" | "vee" => ("∨", true),
        "oplus" => ("⊕", true),
        "otimes" => ("⊗", true),
        "propto" => ("∝", true),
        // Non-spaced symbols, Greek letters, functions
        "infty" => ("∞", false),
        "partial" => ("∂", false),
        "nabla" => ("∇", false),
        "forall" => ("∀", false),
        "exists" => ("∃", false),
        "emptyset" | "varnothing" => ("∅", false),
        "neg" | "lnot" => ("¬", false),
        "dots" | "ldots" => ("…", false),
        "cdots" => ("⋯", false),
        "vdots" => ("⋮", false),
        "ddots" => ("⋱", false),
        "angle" => ("∠", false),
        "degree" => ("°", false),
        "prime" => ("′", false),
        "alpha" => ("α", false),
        "beta" => ("β", false),
        "gamma" => ("γ", false),
        "delta" => ("δ", false),
        "epsilon" | "varepsilon" => ("ε", false),
        "zeta" => ("ζ", false),
        "eta" => ("η", false),
        "theta" | "vartheta" => ("θ", false),
        "iota" => ("ι", false),
        "kappa" => ("κ", false),
        "lambda" => ("λ", false),
        "mu" => ("μ", false),
        "nu" => ("ν", false),
        "xi" => ("ξ", false),
        "pi" | "varpi" => ("π", false),
        "rho" | "varrho" => ("ρ", false),
        "sigma" | "varsigma" => ("σ", false),
        "tau" => ("τ", false),
        "upsilon" => ("υ", false),
        "phi" | "varphi" => ("φ", false),
        "chi" => ("χ", false),
        "psi" => ("ψ", false),
        "omega" => ("ω", false),
        "Gamma" => ("Γ", false),
        "Delta" => ("Δ", false),
        "Theta" => ("Θ", false),
        "Lambda" => ("Λ", false),
        "Xi" => ("Ξ", false),
        "Pi" => ("Π", false),
        "Sigma" => ("Σ", false),
        "Phi" => ("Φ", false),
        "Psi" => ("Ψ", false),
        "Omega" => ("Ω", false),
        "log" => ("log", false),
        "ln" => ("ln", false),
        "exp" => ("exp", false),
        "sin" => ("sin", false),
        "cos" => ("cos", false),
        "tan" => ("tan", false),
        "min" => ("min", false),
        "max" => ("max", false),
        "arg" => ("arg", false),
        "det" => ("det", false),
        "mod" | "bmod" => ("mod", true),
        "langle" => ("⟨", false),
        "rangle" => ("⟩", false),
        "lfloor" => ("⌊", false),
        "rfloor" => ("⌋", false),
        "lceil" => ("⌈", false),
        "rceil" => ("⌉", false),
        "Vert" | "lVert" | "rVert" => ("‖", false),
        _ => return None,
    })
}

fn parse_expr(src: &str) -> Vec<Atom> {
    Parser::new(src).parse_seq(false, 0)
}

fn render_atoms(atoms: &[Atom], size_px: f32, display: bool) -> AnyElement {
    let mut row = h_flex().items_center().text_size(px(size_px));
    for atom in atoms {
        row = row.child(render_atom(atom, size_px, display));
    }
    row.into_any_element()
}

fn render_atom(atom: &Atom, size_px: f32, display: bool) -> AnyElement {
    let script_px = (size_px * 0.72).max(10.);
    match atom {
        Atom::Text(s) => div()
            .text_size(px(size_px))
            .child(s.clone())
            .into_any_element(),
        Atom::Ident(s) => div()
            .italic()
            .text_size(px(size_px))
            .child(s.clone())
            .into_any_element(),
        Atom::Op(s) => div()
            .px(px(if display { 4. } else { 2.5 }))
            .text_size(px(size_px))
            .child(s.clone())
            .into_any_element(),
        Atom::Bold(inner) => div()
            .font_weight(FontWeight::BOLD)
            .child(render_atoms(inner, size_px, display))
            .into_any_element(),
        Atom::Group(inner) => render_atoms(inner, size_px, display),
        Atom::Frac(num, den) => {
            let part_px = (size_px * if display { 0.88 } else { 0.78 }).max(10.5);
            v_flex()
                .items_center()
                .px(px(3.))
                .child(
                    div()
                        .px(px(2.))
                        .pb(px(1.))
                        .child(render_atoms(num, part_px, false)),
                )
                .child(div().w_full().h(px(1.)).bg(rgb(palette().text)))
                .child(
                    div()
                        .px(px(2.))
                        .pt(px(1.))
                        .child(render_atoms(den, part_px, false)),
                )
                .into_any_element()
        }
        Atom::Sqrt { root, body } => h_flex()
            .items_center()
            .px(px(1.))
            .when_some(root.as_ref(), |el, r| {
                el.child(
                    div()
                        .pb(px(size_px * 0.45))
                        .text_size(px(script_px))
                        .child(render_atoms(r, script_px, false)),
                )
            })
            .child(div().text_size(px(size_px * 1.1)).child("√"))
            .child(
                div()
                    .border_t_1()
                    .border_color(rgb(palette().text))
                    .px(px(2.))
                    .child(render_atoms(body, size_px, false)),
            )
            .into_any_element(),
        Atom::Script { base, sub, sup } => {
            let mut row = h_flex()
                .items_center()
                .child(render_atom(base, size_px, display));
            match (sup, sub) {
                (Some(sup), Some(sub)) => {
                    row = row.child(
                        v_flex()
                            .items_start()
                            .justify_between()
                            .pl(px(0.5))
                            .child(render_atoms(sup, script_px, false))
                            .child(render_atoms(sub, script_px, false)),
                    );
                }
                (Some(sup), None) => {
                    row = row.child(
                        div()
                            .pb(px(size_px * 0.42))
                            .pl(px(0.5))
                            .child(render_atoms(sup, script_px, false)),
                    );
                }
                (None, Some(sub)) => {
                    row = row.child(
                        div()
                            .pt(px(size_px * 0.38))
                            .pl(px(0.5))
                            .child(render_atoms(sub, script_px, false)),
                    );
                }
                (None, None) => {}
            }
            row.into_any_element()
        }
        Atom::BigOp { symbol, sub, sup } => {
            let op_px = if display && symbol.len() <= 4 && *symbol != "lim" {
                size_px * 1.35
            } else {
                size_px * 1.05
            };
            if display && (sub.is_some() || sup.is_some()) {
                v_flex()
                    .items_center()
                    .px(px(3.))
                    .when_some(sup.as_ref(), |el, s| {
                        el.child(render_atoms(s, script_px, false))
                    })
                    .child(
                        div()
                            .text_size(px(op_px))
                            .line_height(px(op_px * 1.05))
                            .child(*symbol),
                    )
                    .when_some(sub.as_ref(), |el, s| {
                        el.child(render_atoms(s, script_px, false))
                    })
                    .into_any_element()
            } else {
                let mut row = h_flex()
                    .items_center()
                    .px(px(2.))
                    .child(div().text_size(px(op_px)).child(*symbol));
                if sup.is_some() || sub.is_some() {
                    row = row.child(
                        v_flex()
                            .items_start()
                            .pl(px(1.))
                            .when_some(sup.as_ref(), |el, s| {
                                el.child(render_atoms(s, script_px, false))
                            })
                            .when_some(sub.as_ref(), |el, s| {
                                el.child(render_atoms(s, script_px, false))
                            }),
                    );
                }
                row.into_any_element()
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Atom, looks_like_math, parse_expr};

    #[test]
    fn currency_guard_keeps_plain_dollars_literal_and_accepts_math() {
        assert!(!looks_like_math("5 and "));
        assert!(!looks_like_math("   "));
        assert!(looks_like_math(r"144\text{ Hz}"));
        assert!(looks_like_math("O(n^2)"));
        assert!(looks_like_math("O(n)"));
        assert!(looks_like_math("x"));
        assert!(looks_like_math(r"\alpha + \beta"));
    }

    #[test]
    fn parser_builds_fractions_scripts_and_big_operators() {
        let frame = parse_expr(r"T_{\text{frame}} = \frac{1000}{144} \approx 6.94\text{ ms}");
        assert!(matches!(frame[0], Atom::Script { sub: Some(_), .. }));
        assert!(frame.iter().any(|a| matches!(a, Atom::Frac(_, _))));
        assert!(frame.iter().any(|a| matches!(a, Atom::Op(s) if s == "≈")));

        let sum = parse_expr(r"S(n)=\sum_{i=1}^{n}i =\frac{n(n+1)}{2}");
        assert!(sum.iter().any(|a| matches!(
            a,
            Atom::BigOp {
                symbol: "∑",
                sub: Some(_),
                sup: Some(_)
            }
        )));
    }
}
