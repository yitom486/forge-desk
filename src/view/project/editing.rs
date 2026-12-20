use super::*;
use gpui_kit::component::{
    input::{FoldRange, RopeExt, TabSize},
    menu::{DropdownMenu, PopupMenuItem},
};
use std::ops::Range;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Indent {
    Two,
    Four,
    Tabs,
}

impl Indent {
    pub(super) fn tab(self) -> TabSize {
        TabSize {
            tab_size: if self == Self::Two { 2 } else { 4 },
            hard_tabs: self == Self::Tabs,
        }
    }
    fn label(self) -> &'static str {
        match self {
            Self::Two => "2 空格",
            Self::Four => "4 空格",
            Self::Tabs => "Tab",
        }
    }
}

// Inspect a bounded sample once on load. Count indentation steps rather
// than absolute widths so deep nesting doesn't look like four-space style.
pub(super) fn detect_indent(text: &str, language: &str) -> Indent {
    use Indent::*;
    if language == "make" {
        return Tabs;
    }
    let fallback = match language {
        "go" => Tabs,
        "rust" | "python" | "java" | "cs" | "php" | "swift" | "kt" | "kotlin" | "c" | "cpp" => Four,
        _ => Two,
    };
    let (mut tabs, mut spaces, mut two, mut four) = (0, 0, 0, 0);
    let mut previous = 0usize;
    for line in text.lines().take(400) {
        if line.trim().is_empty() {
            continue;
        }
        if line.starts_with('\t') {
            tabs += 1;
            previous = 0;
            continue;
        }
        let width = line.len() - line.trim_start_matches(' ').len();
        if width > 0 {
            spaces += 1;
        }
        match width.saturating_sub(previous) {
            2 => two += 1,
            4 => four += 1,
            _ => {}
        }
        previous = width;
    }
    if tabs > spaces {
        Tabs
    } else if two > four {
        Two
    } else if four > two {
        Four
    } else {
        fallback
    }
}

#[derive(Clone, Copy, Default)]
pub(super) struct Options {
    pub(super) indent: Option<Indent>,
    pub(super) whitespace: bool,
    pub(super) disable_pairs: bool,
}

pub(super) fn reveal(editor: &mut EditorState, range: Range<usize>, cx: &mut Context<EditorState>) {
    for offset in [range.start, range.end] {
        editor.unfold_at(editor.text().offset_to_position(offset), cx);
    }
    editor.set_selected_range(range, cx);
}

fn enclosing(ranges: &[FoldRange], line: usize) -> Option<FoldRange> {
    ranges
        .iter()
        .rev()
        .find(|r| r.start_line <= line && line <= r.end_line)
        .copied()
}

#[derive(Clone, Copy)]
enum Action {
    Jump,
    Select,
    Fold,
    Expand,
    Whitespace,
    Pairs,
    Indentation(Option<Indent>),
}

impl Buffer {
    pub(super) fn tab_size(&self) -> TabSize {
        self.options.indent.unwrap_or(self.detected).tab()
    }

    fn apply(&mut self, action: Action, w: &mut Window, cx: &mut Context<Project>) -> &'static str {
        let options = &mut self.options;
        self.editor.update(cx, |e, cx| {
            e.focus(w, cx);
            match action {
                Action::Indentation(indent) => {
                    options.indent = indent;
                    e.set_tab_size(indent.unwrap_or(self.detected).tab(), cx);
                }
                Action::Pairs => {
                    options.disable_pairs = !options.disable_pairs;
                    e.set_auto_close(!options.disable_pairs, w, cx);
                }
                Action::Whitespace => {
                    options.whitespace = !options.whitespace;
                    e.set_show_whitespaces(options.whitespace, w, cx);
                }
                Action::Expand => e.unfold_all(cx),
                Action::Jump | Action::Select | Action::Fold => {
                    let line = e.cursor_position().line as usize;
                    let Some(block) = enclosing(e.fold_candidates(), line) else {
                        return "光标所在位置没有可折叠的多行大括号块。";
                    };
                    let start = e.text().line_start_offset(block.start_line);
                    let end = e.text().line_end_offset(block.end_line);
                    if matches!(action, Action::Fold) {
                        e.set_selected_range(start..start, cx);
                        e.set_folded(block.start_line, true, cx);
                    } else if matches!(action, Action::Select) {
                        e.set_folded(block.start_line, false, cx);
                        reveal(e, start..end, cx);
                    } else {
                        let target = if line == block.start_line {
                            block.end_line
                        } else {
                            block.start_line
                        };
                        let offset = e.text().line_start_offset(target);
                        reveal(e, offset..offset, cx);
                    }
                }
            }
            ""
        })
    }
}

impl Project {
    pub(super) fn editing_menu(&self, b: &Buffer, cx: &Context<Self>) -> impl IntoElement {
        let owner = cx.weak_entity();
        let id = b.editor.entity_id();
        let editor = b.editor.downgrade();
        let opts = b.options;
        let detected = b.detected;
        let writable = self.writable;
        let plain = b.language.unwrap_or(&b.automatic) == "text";
        Button::new("editing-options")
            .small()
            .ghost()
            .label(format!(
                "代码 · {}",
                opts.indent.unwrap_or(detected).label()
            ))
            .tooltip("当前标签 · 代码块、缩进与空白字符")
            .dropdown_caret(true)
            .dropdown_menu(move |menu, _, cx| {
                let no_blocks = editor
                    .upgrade()
                    .is_none_or(|e| e.read(cx).fold_candidates().is_empty());
                let item = |title: &'static str, action: Action| {
                    let owner = owner.clone();
                    PopupMenuItem::new(title).on_click(move |_, w, cx| {
                        let _ = owner.update(cx, |s, cx| {
                            let old = s.current_place(cx);
                            let Some(b) = s
                                .buffers
                                .get_mut(s.active)
                                .filter(|b| b.editor.entity_id() == id)
                            else {
                                return;
                            };
                            s.message = b.apply(action, w, cx).into();
                            if matches!(action, Action::Jump | Action::Select) {
                                s.record_jump(old, cx);
                            }
                            cx.notify();
                        });
                    })
                };
                let mut menu = menu
                    .min_w(px(188.))
                    .scrollable(true)
                    .max_h(px(440.))
                    .item(item("跳转块首 / 块尾", Action::Jump).disabled(no_blocks))
                    .item(item("选中当前代码块", Action::Select).disabled(no_blocks))
                    .item(item("折叠当前代码块", Action::Fold).disabled(no_blocks))
                    .item(item("全部展开", Action::Expand).disabled(no_blocks))
                    .separator()
                    .item(item("显示空白字符", Action::Whitespace).checked(opts.whitespace));
                if writable && !plain {
                    menu = menu.item(
                        item("自动闭合括号和引号", Action::Pairs).checked(!opts.disable_pairs),
                    );
                }
                menu = menu.separator().label("缩进方式");
                for indent in [
                    None,
                    Some(Indent::Two),
                    Some(Indent::Four),
                    Some(Indent::Tabs),
                ] {
                    let title = indent.map_or("自动识别", Indent::label);
                    menu = menu.item(
                        item(title, Action::Indentation(indent)).checked(opts.indent == indent),
                    );
                }
                menu
            })
    }
}

#[cfg(test)]
mod tests {
    use super::{FoldRange, Indent::*, detect_indent, enclosing};
    #[test]
    fn file_indent_uses_existing_steps_and_language_fallbacks() {
        for (text, language, expected) in [
            ("", "rust", Four),
            ("def f():\n", "python", Four),
            (
                "fn f() {\n  if a {\n    b();\n    c();\n  }\n}",
                "rust",
                Two,
            ),
            ("{\n    \"a\": 1\n}", "json", Four),
            ("a\n\tb\n\t\tc\n", "javascript", Tabs),
            ("all:\n    # note\n", "make", Tabs),
            ("", "go", Tabs),
            ("\n    \n\t\nhello", "text", Two),
        ] {
            assert_eq!(
                detect_indent(text, language),
                expected,
                "{language} {text:?}"
            );
        }
        assert!(Tabs.tab().hard_tabs);
        assert_eq!(Four.tab().tab_size, 4);
        assert_eq!(Two.tab().tab_size, 2);
    }
    #[test]
    fn block_commands_choose_innermost_inclusive_range() {
        let outer = FoldRange::new(1, 10);
        let inner = FoldRange::new(3, 7);
        let blocks = [outer, inner];
        for line in [3, 4, 7] {
            assert_eq!(enclosing(&blocks, line), Some(inner));
        }
        assert_eq!(enclosing(&blocks, 8), Some(outer));
        assert_eq!(enclosing(&blocks, 11), None);
        assert_eq!(enclosing(&[], 0), None);
    }
}
