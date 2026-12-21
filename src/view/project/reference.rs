use super::*;
use std::ops::Range;

// A selection ending at column zero does not include that last line.
fn line_label(text: &str, range: Range<usize>) -> String {
    let Some(selected) = text.get(range.clone()).filter(|s| !s.is_empty()) else {
        return String::new();
    };
    let start = text[..range.start].matches('\n').count() + 1;
    let end = start
        + selected
            .strip_suffix('\n')
            .unwrap_or(selected)
            .matches('\n')
            .count();
    if start == end {
        format!(" 第 {start} 行")
    } else {
        format!(" 第 {start}–{end} 行")
    }
}

fn line_selection(text: &str, (first, last): (usize, usize)) -> Option<Range<usize>> {
    if first == 0 || last < first {
        return None;
    }
    let mut offset = 0;
    let mut start = 0;
    for (i, line) in text.split('\n').enumerate() {
        if i + 1 == first {
            start = offset;
        }
        offset += line.len();
        if i + 1 == last {
            return Some(start..offset);
        }
        offset += 1;
    }
    None
}

// Use a fence longer than any run of backticks inside the selection.
pub(in crate::view) fn code_block(text: &str, language: &str) -> Result<String, &'static str> {
    if text.is_empty() {
        return Err("请先在当前标签中选中代码。");
    }
    if text.len() > 32 * 1024 {
        return Err("选区超过 32 KiB，请缩小范围或只引用路径。");
    }
    let longest = text
        .split(|c| c != '`')
        .map(str::len)
        .max()
        .unwrap_or_default();
    let fence = "`".repeat(3.max(longest + 1));
    let tag = if language.len() <= 24
        && language
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-+".contains(&b))
    {
        language
    } else {
        ""
    };
    let newline = if text.ends_with('\n') { "" } else { "\n" };
    Ok(format!("{fence}{tag}\n{text}{newline}{fence}\n"))
}

impl Project {
    pub(super) fn load_location(
        &mut self,
        (path, lines): Location,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let old = self.current_place(cx);
        self.load(path.clone(), false, w, cx);
        self.focus_current(w, cx);
        let Some(buffer) = self
            .buffers
            .get(self.active)
            .filter(|b| b.file.path == path)
        else {
            return;
        };
        let Some(lines) = lines else {
            self.record_jump(old, cx);
            return;
        };
        let text = buffer.editor.read(cx).value();
        if let Some(range) = line_selection(&text, lines) {
            buffer.editor.update(cx, |editor, cx| {
                editor.focus(w, cx);
                editing::reveal(editor, range, cx);
            });
            self.message = format!("已定位到第 {} 行，请核对当前内容。", lines.0);
        } else {
            self.message = "引用行号超出当前文件范围，请核对文件内容。".into();
        }
        self.record_jump(old, cx);
        cx.notify();
    }

    pub(super) fn reference_chat(&mut self, include_code: bool, cx: &mut Context<Self>) {
        let Some(buffer) = self.buffers.get(self.active) else {
            return;
        };
        let file = &buffer.file;
        let reference = crate::files::mention(&self.root, &file.path);
        let path = match reference {
            Ok(path) => path,
            Err(err) => {
                self.message = err.to_string();
                cx.notify();
                return;
            }
        };
        let editor = buffer.editor.read(cx);
        let selection = editor.selected_range();
        let block = if include_code {
            if editor.selections().len() != 1 {
                self.message = "请在当前标签中只选择一段代码。".into();
                cx.notify();
                return;
            }
            match code_block(
                editor.value().get(selection.clone()).unwrap_or_default(),
                buffer.language.unwrap_or(&buffer.automatic),
            ) {
                Ok(block) => Some(block),
                Err(message) => {
                    self.message = message.into();
                    cx.notify();
                    return;
                }
            }
        } else {
            None
        };
        let lines = if !selection.is_empty()
            && !buffer.dirty(cx)
            && Document::open(&self.root, &file.path).is_ok_and(|d| d.original == file.original)
        {
            line_label(&file.original, selection)
        } else {
            String::new()
        };
        let result = self.origin.update_in(cx, |desk, w, cx| {
            if desk
                .workspace
                .as_ref()
                .is_none_or(|ws| ws.root != self.root)
                || desk.selected != self.topic
            {
                return "原窗口已切换项目或会话。请从目标对话重新打开文件窗口。";
            }
            if !desk.transcript_visible() || desk.rename.is_some() || desk.composer_blocked() {
                return "原对话暂时无法输入。请返回对话后重试。";
            }
            let draft = desk.input.read(cx).value();
            let separator = if draft.is_empty() || draft.ends_with(char::is_whitespace) {
                ""
            } else {
                " "
            };
            let addition = if let Some(block) = block {
                let newline = if draft.is_empty() || draft.ends_with('\n') {
                    ""
                } else {
                    "\n"
                };
                let source = if lines.is_empty() {
                    "（编辑器选区，可能与磁盘不同）"
                } else {
                    ""
                };
                format!("{newline}{path}{lines}{source}\n{block}")
            } else {
                format!("{separator}{path}{lines} ")
            };
            if let Err(message) = desk.append_to_draft(addition, w, cx) {
                return message;
            }
            w.activate_window();
            cx.notify();
            if include_code {
                "已将选中的代码加入草稿。"
            } else if lines.is_empty() {
                "已将文件路径加入草稿。"
            } else {
                "已将文件路径和行号加入草稿。"
            }
        });
        self.message = result
            .unwrap_or("原对话窗口已关闭，请使用复制引用。")
            .into();
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::{code_block, line_label, line_selection};
    #[test]
    fn code_blocks_preserve_selection_and_keep_nested_fences_inside() {
        assert_eq!(
            code_block("你好\n```\n", "md").unwrap(),
            "````md\n你好\n```\n````\n"
        );
        assert_eq!(code_block("x", "rs\nextra").unwrap(), "```\nx\n```\n");
        assert!(code_block("", "rust").is_err());
        assert!(code_block(&"a".repeat(32768), "rust").is_ok());
        assert!(code_block(&"a".repeat(32769), "rust").is_err());
    }

    #[test]
    fn reference_selection_uses_current_utf8_buffer_and_checks_both_ends() {
        let text = "a\n你好\n🙂\n";
        assert_eq!(&text[line_selection(text, (2, 3)).unwrap()], "你好\n🙂");
        assert_eq!(line_selection(text, (4, 4)), Some(text.len()..text.len()));
        for lines in [(0, 1), (3, 1), (2, 5), (usize::MAX, usize::MAX)] {
            assert!(line_selection(text, lines).is_none());
        }
    }

    #[test]
    fn references_use_inclusive_lines_without_copying_selected_text() {
        let text = "a\n中文\nmore\nlast";
        assert_eq!(line_label(text, 2..2), "");
        assert_eq!(line_label(text, 2..9), " 第 2 行");
        assert_eq!(line_label(text, 2..14), " 第 2–3 行");
        assert_eq!(line_label(text, 2..text.len()), " 第 2–4 行");
        assert_eq!(line_label(text, 3..7), "");
    }
}
