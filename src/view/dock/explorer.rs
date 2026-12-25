use super::*;
use crate::files::{self, Document, Entry};
use crate::view::reader::{Format, Reader};
use gpui_kit::component::{
    input::{Editor, EditorState, Input, InputEvent},
    tree::TreeState,
};

pub(super) struct Explorer {
    root: PathBuf,
    owner: WeakEntity<Desk>,
    filter: Entity<InputState>,
    tree: Entity<TreeState>,
    entries: Vec<Entry>,
    pub(super) path: Option<PathBuf>,
    editor: Option<Entity<EditorState>>,
    pub(super) reader: Option<Entity<Reader>>,
    notice: Option<String>,
    first: Option<PathBuf>,
    scanning: bool,
    empty: bool,
    incomplete: bool,
    load_id: u64,
}
impl Explorer {
    pub(super) fn new(
        root: PathBuf,
        owner: WeakEntity<Desk>,
        w: &mut Window,
        cx: &mut App,
    ) -> Entity<Self> {
        cx.new(|cx| {
            let filter = cx.new(|cx| InputState::new(w, cx).placeholder("筛选文件或路径"));
            cx.subscribe_in(&filter, w, |s: &mut Self, _, event: &InputEvent, w, cx| {
                if matches!(event, InputEvent::Change) {
                    s.apply_filter(cx);
                } else if matches!(event, InputEvent::PressEnter { .. })
                    && let Some(path) = s.first.clone()
                {
                    s.open(path, w, cx);
                }
            })
            .detach();
            let mut view = Self {
                root,
                owner,
                filter,
                tree: cx.new(|cx| TreeState::new(cx)),
                entries: Vec::new(),
                path: None,
                editor: None,
                reader: None,
                notice: None,
                first: None,
                scanning: false,
                empty: true,
                incomplete: false,
                load_id: 0,
            };
            view.refresh(w, cx);
            view
        })
    }
    fn apply_filter(&mut self, cx: &mut Context<Self>) {
        let query = self.filter.read(cx).value();
        let items = project::visible_items(&self.entries, &query);
        self.first = items
            .first()
            .filter(|i| !i.is_folder())
            .map(|i| PathBuf::from(i.id.as_ref()));
        self.empty = items.is_empty();
        self.tree.update(cx, |tree, cx| tree.set_items(items, cx));
        cx.notify();
    }
    pub(super) fn refresh(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if let Some(path) = self.path.clone() {
            self.display(path, self.reader.is_some(), w, cx);
            return;
        }
        if self.scanning {
            return;
        }
        self.notice = None;
        self.scanning = true;
        let root = self.root.clone();
        let scan = cx.background_spawn(async move { files::scan(&root) });
        cx.spawn(async move |this, cx| {
            let result = scan.await;
            let _ = this.update(cx, |s, cx| {
                s.scanning = false;
                match result {
                    Ok((entries, partial)) => {
                        s.entries = entries;
                        s.incomplete = partial;
                    }
                    Err(e) => {
                        s.entries.clear();
                        s.notice = Some(e.to_string());
                    }
                }
                s.apply_filter(cx);
            });
        })
        .detach();
        cx.notify();
    }
    pub(super) fn open(&mut self, path: PathBuf, w: &mut Window, cx: &mut Context<Self>) {
        self.display(path, true, w, cx);
    }
    fn display(&mut self, path: PathBuf, preview: bool, w: &mut Window, cx: &mut Context<Self>) {
        self.load_id += 1;
        let id = self.load_id;
        self.path = Some(path.clone());
        self.notice = None;
        self.editor = None;
        self.reader = None;
        if preview && let Some(format) = Format::detect(&path) {
            self.reader = Some(Reader::open(self.root.clone(), path, format, 0, false, cx));
            cx.notify();
            return;
        }
        let root = self.root.clone();
        let result = cx.background_spawn(async move { Document::open(&root, &path) });
        cx.spawn_in(w, async move |this, cx| {
            let doc = result.await;
            let _ = this.update_in(cx, |s, w, cx| {
                if s.load_id != id || s.path.is_none() {
                    return;
                }
                match doc {
                    Ok(doc) => {
                        let language = syntax::editor(&doc.path, &doc.original);
                        s.editor = Some(cx.new(|cx| {
                            EditorState::new(w, cx)
                                .language(language)
                                .searchable(true)
                                .replaceable(false)
                                .line_number(true)
                                .default_value(doc.original)
                        }));
                    }
                    Err(e) => s.notice = Some(e.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
    fn mention(&mut self, selection: bool, w: &mut Window, cx: &mut Context<Self>) {
        let Some(path) = &self.path else { return };
        let result = self
            .owner
            .update(cx, |desk, cx| -> anyhow::Result<()> {
                anyhow::ensure!(
                    desk.workspace
                        .as_ref()
                        .is_some_and(|ws| ws.root == self.root)
                        && desk.active_pane() == Some(Pane::Files)
                        && !desk.composer_blocked()
                        && desk.rename.is_none(),
                    "当前会话无法添加引用"
                );
                let mention = files::mention(&self.root, path)?;
                if selection {
                    let Some(editor) = self.editor.as_ref() else {
                        anyhow::bail!("请选择源码中的一段文本")
                    };
                    let editor = editor.read(cx);
                    anyhow::ensure!(editor.selections().len() == 1, "请只选择一段代码");
                    let block = project::code_block(
                        editor
                            .value()
                            .get(editor.selected_range())
                            .unwrap_or_default(),
                        "",
                    )
                    .map_err(anyhow::Error::msg)?;
                    let separator = if desk.input.read(cx).value().is_empty() {
                        ""
                    } else {
                        "\n"
                    };
                    return desk
                        .append_to_draft(
                            format!("{separator}{mention}（只读预览选区）\n{block}"),
                            w,
                            cx,
                        )
                        .map_err(anyhow::Error::msg);
                }
                let draft = desk.input.read(cx).value();
                let sep = if draft.is_empty() || draft.ends_with(char::is_whitespace) {
                    ""
                } else {
                    " "
                };
                desk.append_to_draft(format!("{sep}{mention} "), w, cx)
                    .map_err(anyhow::Error::msg)
            })
            .and_then(|r| r);
        self.notice = result.err().map(|e| e.to_string());
        cx.notify();
    }
}
impl Render for Explorer {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let owner = cx.weak_entity();
        let mut col = v_flex().size_full().p_2().gap_2().text_size(px(13.));
        if let Some(path) = &self.path {
            col = col
                .child(
                    h_flex()
                        .gap_1()
                        .child(
                            Button::new("tree-back")
                                .ghost()
                                .small()
                                .icon(I::ArrowLeft)
                                .tooltip("返回文件树")
                                .on_click(cx.listener(|s, _, _, cx| {
                                    s.path = None;
                                    s.editor = None;
                                    s.reader = None;
                                    s.notice = None;
                                    cx.notify()
                                })),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .flex_1()
                                .truncate()
                                .child(path.display().to_string()),
                        )
                        .when(
                            matches!(
                                Format::detect(path),
                                Some(Format::Markdown | Format::Html | Format::Svg)
                            ),
                            |bar| {
                                let preview = self.reader.is_none();
                                let target = path.clone();
                                bar.child(
                                    Button::new("toggle-preview")
                                        .small()
                                        .ghost()
                                        .label(if preview { "预览" } else { "源码" })
                                        .on_click(cx.listener(move |s, _, w, cx| {
                                            s.display(target.clone(), preview, w, cx)
                                        })),
                                )
                            },
                        )
                        .child(
                            Button::new("mention-path")
                                .small()
                                .outline()
                                .label("引用")
                                .tooltip("仅将文件路径加入当前草稿")
                                .on_click(cx.listener(|s, _, w, cx| s.mention(false, w, cx))),
                        ),
                )
                .when(self.reader.is_none(), |el| {
                    el.child(
                        div()
                            .text_size(px(12.))
                            .text_color(rgb(palette().muted))
                            .child("只读预览 · Ctrl+Shift+L 引用选区"),
                    )
                });
            if let Some(reader) = &self.reader {
                col = col.child(div().min_h_0().flex_1().child(reader.clone()));
            } else if let Some(editor) = &self.editor {
                col = col.child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .id("file-preview")
                        .capture_key_down(cx.listener(|s, e: &KeyDownEvent, w, cx| {
                            let k = &e.keystroke;
                            if k.key == "l"
                                && k.modifiers.shift
                                && !k.modifiers.alt
                                && (k.modifiers.control || k.modifiers.platform)
                            {
                                cx.stop_propagation();
                                w.prevent_default();
                                s.mention(true, w, cx);
                            }
                        }))
                        .test_support()
                        .child(
                            Editor::new(editor)
                                .readonly(true)
                                .h(relative(1.))
                                .appearance(false)
                                .aria_label("文件预览"),
                        ),
                );
            } else if self.notice.is_none() {
                col = col.child("正在读取文件…");
            }
        } else {
            col = col.child(
                Input::new(&self.filter)
                    .small()
                    .cleanable(true)
                    .aria_label("筛选项目文件"),
            );
            if self.scanning {
                col = col.child("正在读取文件树…");
            } else if self.empty && self.notice.is_none() {
                col = col.child("没有匹配的文件");
            } else {
                col = col.child(div().flex_1().min_h_0().child(project::file_tree(
                    &self.tree,
                    move |path, w, cx| {
                        let _ = owner.update(cx, |s, cx| s.open(path, w, cx));
                    },
                )));
            }
            if self.incomplete {
                col = col.child("仅显示部分文件");
            }
        }
        col.when_some(self.notice.clone(), |el, n| {
            el.child(div().text_color(rgb(palette().accent)).child(n))
        })
    }
}
