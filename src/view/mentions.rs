use super::*;
use crate::files;

#[derive(Default)]
pub(crate) struct Mentions {
    scanning: bool,
    files: Option<Vec<(PathBuf, String)>>,
    hint: Option<String>,
}

// Completion always edits the last word. Never reinterpret an email or
// silently attach contents when the user pastes a path.
fn query(value: &str, trigger: char) -> Option<&str> {
    let last = value.rsplit(char::is_whitespace).next()?;
    let what = last.strip_prefix(trigger)?;
    (!what.starts_with('"') && what.len() <= 256).then_some(what)
}
impl Desk {
    pub(crate) fn suggestions_changed(&mut self, cx: &mut Context<Self>) {
        self.notify_composer(cx);
        if query(&self.input.read(cx).value(), '@').is_none() {
            self.mentions.files = None;
            self.mentions.hint = None;
            return;
        }
        if self.mentions.scanning || self.mentions.files.is_some() {
            return;
        }
        let Some(root) = self.workspace.as_ref().map(|w| w.root.clone()) else {
            return;
        };
        self.mentions.scanning = true;
        let job = cx.background_spawn(async move {
            let result = files::scan(&root).map(|(entries, incomplete)| {
                let items = entries
                    .into_iter()
                    .filter(|e| !e.folder)
                    .map(|e| {
                        let search = e.path.to_string_lossy().to_lowercase().replace('\\', "/");
                        (e.path, search)
                    })
                    .collect();
                (items, incomplete)
            });
            (root, result)
        });
        cx.spawn(async move |this, cx| {
            let (root, result) = job.await;
            let _ = this.update(cx, |s, cx| {
                if s.workspace.as_ref().is_none_or(|w| w.root != root) {
                    return;
                }
                s.mentions.scanning = false;
                match result {
                    Ok((files, partial)) => {
                        s.mentions.files = Some(files);
                        s.mentions.hint = partial.then(|| "仅显示已扫描的工作区文件".into());
                    }
                    Err(e) => {
                        s.mentions.hint = Some(e.to_string());
                        s.mentions.files = Some(Vec::new());
                    }
                }
                s.notify_composer(cx);
            });
        })
        .detach();
    }
    pub(super) fn suggestions(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let input = self.input.read(cx).value();
        let mut outer = v_flex().gap_1().text_size(px(12.));
        if let Some(q) = query(&input, '@') {
            let needle = q.to_lowercase().replace('\\', "/");
            if self.mentions.scanning {
                return outer.child("正在查找项目文件…");
            }
            let mut count = 0usize;
            for (path, _) in self
                .mentions
                .files
                .iter()
                .flatten()
                .filter(|(_, s)| s.contains(&needle))
                .take(5)
            {
                let target = path.clone();
                count += 1;
                outer = outer.child(
                    Button::new(("mention", count))
                        .small()
                        .ghost()
                        .w_full()
                        .icon(I::FileText)
                        .child(div().flex_1().truncate().child(path.display().to_string()))
                        .on_click(cx.listener(move |s, _, w, cx| {
                            let Some(ws) = &s.workspace else { return };
                            match files::mention(&ws.root, &target) {
                                Ok(token) => s.complete_word('@', &token, w, cx),
                                Err(e) => {
                                    s.notice = Some(e.to_string());
                                    cx.notify();
                                }
                            }
                        })),
                );
            }
            if count == 0 {
                outer = outer.child("未找到匹配的项目文件");
            }
            if let Some(hint) = &self.mentions.hint {
                outer = outer.child(hint.clone())
            }
        } else if let Some(q) = input.strip_prefix('/') {
            for (i, (name, desc)) in self
                .agents
                .controls
                .commands
                .iter()
                .filter(|(n, _)| n.starts_with(q))
                .take(5)
                .enumerate()
            {
                let cmd = format!("/{name}");
                outer = outer.child(
                    Button::new(("command", i))
                        .small()
                        .ghost()
                        .child(div().flex_1().truncate().child(format!("{cmd}    {desc}")))
                        .on_click(
                            cx.listener(move |s, _, w, cx| s.complete_word('/', &cmd, w, cx)),
                        ),
                );
            }
        }
        outer
    }
    fn complete_word(
        &mut self,
        trigger: char,
        replacement: &str,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let value = self.input.read(cx).value();
        let Some(q) = query(&value, trigger) else {
            return;
        };
        let prefix = &value[..value.len() - q.len() - trigger.len_utf8()];
        let next = format!("{prefix}{replacement} ");
        self.input.update(cx, |i, cx| {
            i.set_value(next, w, cx);
            i.focus(w, cx);
        });
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::query;
    #[test]
    fn completion_only_uses_a_trailing_word() {
        assert_eq!(query("看一下 @src/main", '@'), Some("src/main"));
        assert_eq!(query("x@y.com", '@'), None);
        assert_eq!(query("@abc ", '@'), None);
        assert_eq!(query("/review", '/'), Some("review"));
    }
}
