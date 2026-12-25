mod compare;
mod disk;
mod editing;
mod highlight;
mod navigation;
mod tabs;
use disk::Disk;
use std::sync::Arc;
mod reference;
pub(super) use reference::code_block;
mod search;
use super::*;
use crate::files::{Document, Entry, scan};
use gpui_kit::component::{
    input::{Editor, EditorState, Input, InputEvent, InputState},
    list::ListItem,
    tab::{Tab, TabBar},
    tree::{TreeItem, TreeState, tree},
};

type Location = (PathBuf, Option<(usize, usize)>);

struct Buffer {
    file: Arc<Document>,
    disk: Disk,
    editor: Entity<EditorState>,
    modified: bool,
    options: editing::Options,
    detected: editing::Indent,
    automatic: String,
    language: Option<&'static str>,
}
impl Buffer {
    fn dirty(&self, cx: &App) -> bool {
        self.file.original.as_str() != self.editor.read(cx).value().as_ref()
    }
}

fn after_close(active: usize, removed: usize, remaining: usize) -> usize {
    (active - usize::from(removed < active)).min(remaining.saturating_sub(1))
}

#[derive(PartialEq)]
enum Discard {
    Reload,
    Close,
}

#[derive(Clone, Copy, PartialEq)]
enum Operation {
    File,
    Folder,
    Rename,
    Copy,
}
impl Operation {
    fn label(self) -> &'static str {
        match self {
            Self::File => "新建文件",
            Self::Folder => "建目录",
            Self::Rename => "改名",
            Self::Copy => "另存为",
        }
    }
}

pub(crate) struct Project {
    db: PathBuf,
    trail: navigation::Trail,
    restoring: bool,
    origin: WeakEntity<Desk>,
    topic: String,
    operation: Option<(Operation, Entity<InputState>)>,
    root: PathBuf,
    writable: bool,
    tree: Entity<TreeState>,
    filter: Entity<InputState>,
    entries: std::sync::Arc<[Entry]>,
    no_matches: bool,
    search: Option<search::Search>,
    incomplete: bool,
    buffers: Vec<Buffer>,
    comparison: Option<compare::Snapshot>,
    active: usize,
    message: String,
    discard_armed: Option<Discard>,
    scanning: bool,
    checking: bool,
    recheck: bool,
}

fn nodes<'a>(
    items: &mut std::iter::Peekable<impl Iterator<Item = &'a Entry>>,
    depth: usize,
) -> Vec<TreeItem> {
    let mut result = vec![];
    while let Some(entry) = items.peek() {
        if entry.path.components().count() <= depth {
            break;
        }
        let e = items.next().unwrap();
        let mut item = TreeItem::new(
            e.path.to_string_lossy().into_owned(),
            e.path.file_name().unwrap().to_string_lossy().into_owned(),
        );
        if e.folder {
            item = item.folder(true).children(nodes(items, depth + 1));
        }
        result.push(item);
    }
    result.sort_by_key(|i| !i.is_folder());
    result
}

pub(super) fn visible_items(entries: &[Entry], query: &str) -> Vec<TreeItem> {
    let query = query.trim().to_lowercase().replace('\\', "/");
    if query.is_empty() {
        return nodes(&mut entries.iter().peekable(), 0);
    }
    let mut hits: Vec<_> = entries
        .iter()
        .filter(|e| !e.folder)
        .filter_map(|e| {
            let path = e.path.to_string_lossy();
            let label = path.replace('\\', "/");
            let lower = label.to_lowercase();
            if !lower.contains(&query) {
                return None;
            }
            let name = lower.rsplit('/').next().unwrap_or("");
            let rank = if lower == query {
                0
            } else if name == query {
                1
            } else if name.starts_with(&query) {
                2
            } else {
                3
            };
            Some((rank, TreeItem::new(path.into_owned(), label)))
        })
        .collect();
    hits.sort_by_key(|(rank, _)| *rank);
    hits.into_iter().map(|(_, item)| item).collect()
}

impl Desk {
    pub(super) fn open_project(&mut self, path: Option<PathBuf>, cx: &mut Context<Self>) {
        self.show_project(path.map(|p| (p, None)), false, cx);
    }
    pub(super) fn show_project(
        &mut self,
        path: Option<Location>,
        search: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(ws) = &self.workspace else { return };
        let root = ws.root.clone();
        let writable = self.write;
        self.editors.retain(|e| e.upgrade().is_some());
        for editor in &self.editors {
            if editor
                .read_with(cx, |p, _| p.root == root && p.writable == writable)
                .unwrap_or(false)
                && editor
                    .update_in(cx, |p, w, cx| {
                        p.topic.clone_from(&self.selected);
                        if let Some(path) = path.clone() {
                            p.load_location(path, w, cx);
                        }
                        w.activate_window();
                        if search {
                            p.open_search(w, cx);
                        } else if path.is_none() {
                            p.quick(false, w, cx);
                        }
                    })
                    .is_ok()
            {
                return;
            }
        }
        let open = Project::open(root, self, path, search, cx.weak_entity(), cx);
        cx.spawn(async move |desk, cx| match open.await {
            Ok((_, project)) => {
                let _ = desk.update(cx, |desk, _| desk.editors.push(project.downgrade()));
            }
            Err(err) => {
                let _ = desk.update(cx, |desk, cx| {
                    desk.notice = Some(format!("无法打开项目文件窗口 · {err}"));
                    cx.notify();
                });
            }
        })
        .detach();
    }
}

impl Project {
    fn filter_tree(&mut self, cx: &mut Context<Self>) {
        let query = self.filter.read(cx).value();
        let name = navigation::target(&query).map_or(query.as_ref(), |(name, _)| name);
        let items = visible_items(&self.entries, name);
        self.no_matches = items.is_empty() && !query.trim().is_empty();
        self.tree.update(cx, |tree, cx| tree.set_items(items, cx));
        self.sync_tree(cx);
        cx.notify();
    }

    fn can_close(&mut self, cx: &mut Context<Self>) -> bool {
        if let Some(index) = self.buffers.iter().position(|b| b.dirty(cx)) {
            self.select_tab(index, cx);
            self.message = "有未保存的编辑，请保存或放弃修改后再关闭。".into();
            cx.notify();
            false
        } else {
            true
        }
    }

    fn open(
        root: PathBuf,
        desk: &Desk,
        initial: Option<Location>,
        search: bool,
        origin: WeakEntity<Desk>,
        cx: &mut App,
    ) -> Task<anyhow::Result<(AnyWindowHandle, Entity<Self>)>> {
        let writable = desk.write;
        let topic = desk.selected.clone();
        let db = desk.db.clone();
        let options = window_options("ForgeDesk · 项目文件", cx);
        gpui_kit::open_window(options, cx, move |w, cx| {
            crate::view::theme::watch(w);
            cx.new(|cx| {
                let weak = cx.weak_entity();
                w.on_window_should_close(cx, move |_, cx| {
                    weak.update(cx, |this: &mut Self, cx| this.can_close(cx))
                        .unwrap_or(true)
                });
                let filter = cx.new(|cx| InputState::new(w, cx).placeholder("文件名或路径:行号"));
                cx.subscribe_in(&filter, w, |s: &mut Self, _, event: &InputEvent, w, cx| {
                    if matches!(event, InputEvent::Change) {
                        s.filter_tree(cx);
                    } else if matches!(event, InputEvent::PressEnter { .. }) {
                        s.open_first(w, cx);
                    }
                })
                .detach();
                cx.observe_global::<Library>(|_, cx| cx.notify()).detach();
                let mut project = Self {
                    db,
                    trail: Default::default(),
                    restoring: false,
                    origin,
                    topic,
                    operation: None,
                    filter,
                    entries: Default::default(),
                    no_matches: false,
                    search: None,
                    incomplete: false,
                    root,
                    writable,
                    tree: cx.new(|cx| TreeState::new(cx)),
                    buffers: vec![],
                    comparison: None,
                    active: 0,
                    message: String::new(),
                    scanning: false,
                    checking: false,
                    recheck: false,
                    discard_armed: None,
                };
                Self::monitor(w, cx);
                project.refresh(cx);
                if search {
                    project.open_search(w, cx);
                } else {
                    project.filter.update(cx, |i, cx| i.focus(w, cx));
                }
                if let Some(path) = initial {
                    project.load_location(path, w, cx);
                }
                project
            })
        })
    }
    fn refresh(&mut self, cx: &mut Context<Self>) {
        let path = self.root.clone();
        self.scanning = true;
        self.schedule_search(cx);
        let job = cx.background_spawn(async move { scan(&path) });
        cx.spawn(async move |this, cx| {
            let result = job.await;
            let _ = this.update(cx, |s, cx| {
                s.scanning = false;
                match result {
                    Ok((entries, incomplete)) => {
                        s.incomplete = incomplete;
                        s.entries = entries.into();
                        s.filter_tree(cx);
                        if incomplete && s.message.is_empty() {
                            s.message = "目录过深、文件过多或无法读取，仅列出部分文件。".into();
                        }
                    }
                    Err(e) => {
                        s.incomplete = true;
                        s.entries = Default::default();
                        s.filter_tree(cx);
                        s.message = e.to_string();
                    }
                }
                s.schedule_search(cx);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
    fn sync_tree(&self, cx: &mut Context<Self>) {
        let item = self
            .buffers
            .get(self.active)
            .map(|b| TreeItem::new(b.file.path.display().to_string(), ""));
        self.tree
            .update(cx, |tree, cx| tree.set_selected_item(item.as_ref(), cx));
    }

    fn select_tab(&mut self, index: usize, cx: &mut Context<Self>) {
        self.operation = None;
        self.active = index;
        self.sync_tree(cx);
        self.discard_armed = None;
        self.message.clear();
        self.check_disk(false, cx);
        cx.notify();
    }

    fn close_tab(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(buffer) = self.buffers.get(index) else {
            return;
        };
        if buffer.dirty(cx) {
            self.select_tab(index, cx);
            self.discard_armed = Some(Discard::Close);
            self.message = "此标签尚未保存。请保存，或点击上方的「放弃并关闭」。".into();
            return;
        }
        self.remove_tab(index, cx);
    }

    fn remove_tab(&mut self, index: usize, cx: &mut Context<Self>) {
        self.buffers.remove(index);
        if self.buffers.is_empty() {
            self.comparison = None;
        }
        self.schedule_search(cx);
        self.select_tab(after_close(self.active, index, self.buffers.len()), cx);
    }

    fn create_buffer(
        &self,
        doc: Document,
        previous: Option<&Buffer>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Buffer {
        let language = syntax::editor(&doc.path, &doc.original);
        let selected = previous.and_then(|b| b.language);
        let options = previous.map(|b| b.options).unwrap_or_default();
        let detected = editing::detect_indent(&doc.original, &language);
        let editor = cx.new(|cx| {
            EditorState::new(w, cx)
                .language(selected.unwrap_or(&language).to_owned())
                .tab_size(options.indent.unwrap_or(detected).tab())
                .auto_close(!options.disable_pairs)
                .show_whitespaces(options.whitespace)
                .searchable(true)
                .replaceable(self.writable)
                .line_number(true)
                .default_value(doc.original.clone())
        });
        cx.subscribe(&editor, |s, editor, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change)
                && let Some(i) = s.buffers.iter().position(|b| b.editor == editor)
            {
                s.buffers[i].modified = s.buffers[i].dirty(cx);
                s.schedule_search(cx);
                if i == s.active {
                    s.discard_armed = None;
                    s.message.clear();
                }
                cx.notify();
            }
        })
        .detach();
        Buffer {
            file: Arc::new(doc),
            disk: Disk::Same,
            editor,
            modified: false,
            options,
            detected,
            automatic: language,
            language: selected,
        }
    }
    fn load(&mut self, path: PathBuf, discard: bool, w: &mut Window, cx: &mut Context<Self>) {
        if let Some(format @ (reader::Format::Pdf | reader::Format::Image)) =
            reader::Format::detect(&path)
        {
            reader::Reader::window(self.root.clone(), path, format, 0, cx);
            return;
        }
        let existing = self.buffers.iter().position(|b| b.file.path == path);
        if !discard && let Some(index) = existing {
            self.select_tab(index, cx);
            return;
        }
        match Document::open(&self.root, &path) {
            Err(err) => self.message = err.to_string(),
            Ok(doc) => {
                let place = existing.map(|i| self.buffers[i].place(cx));
                let tab = self.create_buffer(doc, existing.map(|i| &self.buffers[i]), w, cx);
                if let Some(place) = place {
                    tab.restore(&place, cx);
                }
                let index = if let Some(i) = existing {
                    self.buffers[i] = tab;
                    i
                } else {
                    self.buffers.push(tab);
                    self.buffers.len() - 1
                };
                self.select_tab(index, cx);
                if discard {
                    self.schedule_search(cx);
                }
            }
        }
        cx.notify();
    }
    fn save(&mut self, cx: &mut Context<Self>) {
        let Some(buffer) = self.buffers.get_mut(self.active) else {
            return;
        };
        if !self.writable || !buffer.dirty(cx) {
            return;
        }
        if buffer.disk != Disk::Same {
            self.check_disk(true, cx);
            return;
        }
        self.message = match Arc::make_mut(&mut buffer.file)
            .save(&self.root, &buffer.editor.read(cx).value())
        {
            Ok(()) => {
                buffer.modified = false;
                buffer.disk = Disk::Same;
                "已保存".into()
            }
            Err(e) => e.to_string(),
        };
        self.discard_armed = None;
        cx.notify();
    }

    fn begin_operation(&mut self, op: Operation, w: &mut Window, cx: &mut Context<Self>) {
        if !self.writable {
            return;
        }
        let value = if matches!(op, Operation::Rename | Operation::Copy) {
            let Some(b) = self.buffers.get(self.active) else {
                return;
            };
            b.file.path.display().to_string()
        } else {
            String::new()
        };
        let input = cx.new(|cx| {
            InputState::new(w, cx)
                .placeholder("工作区相对路径")
                .default_value(value)
        });
        input.update(cx, |i, cx| {
            i.focus(w, cx);
            i.select_all(w, cx);
        });
        cx.subscribe_in(&input, w, |s, _, ev: &InputEvent, w, cx| {
            if matches!(ev, InputEvent::PressEnter { .. }) {
                s.apply_operation(w, cx);
            }
        })
        .detach();
        self.operation = Some((op, input));
        self.message.clear();
        self.discard_armed = None;
        cx.notify();
    }
    fn apply_operation(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if !self.writable {
            return;
        }
        let Some((op, input)) = &self.operation else {
            return;
        };
        let op = *op;
        let path = PathBuf::from(input.read(cx).value().as_ref());
        let mut run = || -> anyhow::Result<()> {
            anyhow::ensure!(
                !self.buffers.iter().any(|b| b.file.path == path),
                "目标已在编辑器中打开"
            );
            match op {
                Operation::File => crate::files::create_file(&self.root, &path, ""),
                Operation::Folder => crate::files::create_folder(&self.root, &path),
                Operation::Rename | Operation::Copy => {
                    let b = self
                        .buffers
                        .get_mut(self.active)
                        .ok_or_else(|| anyhow::anyhow!("请先选择文件"))?;
                    if op == Operation::Copy {
                        b.file
                            .save_as(&self.root, &path, &b.editor.read(cx).value())
                    } else {
                        anyhow::ensure!(!b.dirty(cx), "请保存后改名，或另存为副本");
                        Arc::make_mut(&mut b.file).rename(&self.root, &path)
                    }
                }
            }
        };
        match run() {
            Err(e) => self.message = e.to_string(),
            Ok(()) => {
                self.operation = None;
                self.filter.update(cx, |i, cx| i.set_value("", w, cx));
                self.message = format!("已完成{} · {}", op.label(), path.display());
                if op != Operation::Folder {
                    self.load(path, op == Operation::Rename, w, cx);
                }
                self.refresh(cx);
            }
        }
        cx.notify();
    }
    fn operations(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let has_file = !self.buffers.is_empty();
        v_flex()
            .w_full()
            .gap_1()
            .pb_2()
            .child(
                h_flex().flex_wrap().gap_1().children(
                    [
                        Operation::File,
                        Operation::Folder,
                        Operation::Rename,
                        Operation::Copy,
                    ]
                    .into_iter()
                    .map(|op| {
                        Button::new(op.label())
                            .small()
                            .ghost()
                            .label(op.label())
                            .disabled(
                                self.scanning
                                    || (!has_file
                                        && matches!(op, Operation::Rename | Operation::Copy)),
                            )
                            .on_click(cx.listener(move |s, _, w, cx| s.begin_operation(op, w, cx)))
                    }),
                ),
            )
            .when_some(self.operation.as_ref(), |el, (op, input)| {
                el.child(Input::new(input).small().aria_label("工作区相对路径"))
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                Button::new("apply-file")
                                    .small()
                                    .outline()
                                    .label(format!("确认{}", op.label()))
                                    .on_click(cx.listener(|s, _, w, cx| s.apply_operation(w, cx))),
                            )
                            .child(
                                Button::new("cancel-file")
                                    .ghost()
                                    .small()
                                    .label("取消")
                                    .on_click(cx.listener(|s, _, _, cx| {
                                        s.operation = None;
                                        cx.notify();
                                    })),
                            ),
                    )
            })
    }
    fn tabs(&self, cx: &mut Context<Self>) -> impl IntoElement {
        TabBar::new("documents")
            .underline()
            .menu(true)
            .max_width(px(216.))
            .selected_index(self.active)
            .children(self.buffers.iter().enumerate().map(|(i, b)| {
                let path = &b.file.path;
                let name = path.file_name().unwrap_or_default().to_string_lossy();
                let title = if self.buffers.iter().any(|other| {
                    other.file.path != *path && other.file.path.file_name() == path.file_name()
                }) {
                    path.display().to_string()
                } else {
                    name.into_owned()
                };
                let title = if b.disk != Disk::Same {
                    format!("! {title}")
                } else {
                    title
                };
                Tab::new()
                    .label(if b.modified {
                        format!("● {title}")
                    } else {
                        title
                    })
                    .suffix(
                        Button::new(("close-tab", i))
                            .ghost()
                            .xsmall()
                            .icon(I::Close)
                            .tooltip(format!("关闭 {}", path.display()))
                            .on_click(cx.listener(move |s, _, _, cx| {
                                cx.stop_propagation();
                                s.close_tab(i, cx);
                            })),
                    )
            }))
            .on_click(cx.listener(|s, i: &usize, w, cx| {
                s.visit_tab(*i, w, cx);
            }))
    }
}
pub(super) fn file_tree(
    state: &Entity<TreeState>,
    open: impl Fn(PathBuf, &mut Window, &mut App) + Clone + 'static,
) -> impl IntoElement {
    tree(state, move |ix, entry, _, _, _| {
        let item = entry.item();
        let id = item.id.clone();
        let open = open.clone();
        let glyph = if entry.is_folder() {
            if entry.is_expanded() {
                I::FolderOpen
            } else {
                I::Folder
            }
        } else {
            I::FileText
        };
        ListItem::new(("path", ix))
            .child(
                h_flex()
                    .pl(px(8. + entry.depth() as f32 * 14.))
                    .h(px(29.))
                    .gap_2()
                    .child(icon(
                        glyph,
                        if entry.is_folder() {
                            palette().accent
                        } else {
                            palette().muted
                        },
                        15.,
                    ))
                    .child(div().truncate().child(item.label.clone())),
            )
            .when(!entry.is_folder(), |row| {
                row.on_click(move |_, w, cx| {
                    open(PathBuf::from(id.as_ref()), w, cx);
                })
            })
    })
}

impl Render for Project {
    fn render(&mut self, w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let width = PanelSize::Tree.extent(
            w,
            cx,
            if self.search.is_some() { 310. } else { 260. },
            px(0.),
        );
        self.align_comparison(w, cx);
        let owner = cx.weak_entity();
        let current = self.buffers.get(self.active);
        let dirty = current.is_some_and(|b| b.modified);
        let name = current
            .map(|b| b.file.path.display().to_string())
            .unwrap_or_else(|| "项目文件".into());
        let browser = file_tree(&self.tree, move |path, w, cx| {
            let _ = owner.update(cx, |s, cx| s.load_location((path, None), w, cx));
        });
        let close_owner = cx.weak_entity();
        let titlebar = crate::view::client_titlebar(
            format!("ForgeDesk · 项目文件 · {name}"),
            w,
            Some(Box::new(move |_, w, cx| {
                let allowed = close_owner
                    .update(cx, |this: &mut Self, cx| this.can_close(cx))
                    .unwrap_or(true);
                if allowed {
                    w.remove_window();
                }
            })),
        );
        let body = h_flex()
            .flex_1()
            .min_h_0()
            .w_full()
            .child(crate::view::wheel::listener(w, cx))
            .bg(rgb(palette().background))
            .text_color(rgb(palette().text))
            .text_size(px(14.))
            .capture_key_down(cx.listener(|s, e: &KeyDownEvent, w, cx| {
                let key = &e.keystroke;
                if s.navigation_key(key, w, cx) {
                    cx.stop_propagation();
                    w.prevent_default();
                } else if key.key == "f"
                    && key.modifiers.shift
                    && (key.modifiers.control || key.modifiers.platform)
                {
                    cx.stop_propagation();
                    w.prevent_default();
                    s.open_search(w, cx);
                } else if key.key == "escape"
                    && s.search
                        .as_ref()
                        .is_some_and(|search| search.input.read(cx).focus_handle(cx).is_focused(w))
                {
                    cx.stop_propagation();
                    w.prevent_default();
                    s.close_search(w, cx);
                } else if key.key == "escape" && s.operation.is_some() {
                    s.operation = None;
                    cx.stop_propagation();
                    cx.notify();
                } else if key.key == "s" && (key.modifiers.control || key.modifiers.platform) {
                    cx.stop_propagation();
                    w.prevent_default();
                    s.save(cx)
                } else if key.key == "w"
                    && (key.modifiers.control || key.modifiers.platform)
                    && !s.buffers.is_empty()
                {
                    cx.stop_propagation();
                    w.prevent_default();
                    s.close_tab(s.active, cx);
                }
            }))
            .child(
                v_flex()
                    .h_full()
                    .w(width)
                    .relative()
                    .child(PanelSize::Tree.handle(width, px(0.), &self.db, cx))
                    .flex_shrink_0()
                    .bg(rgb(palette().sidebar))
                    .p_3()
                    .child(
                        h_flex()
                            .gap_2()
                            .h(px(40.))
                            .child(icon(I::FolderOpen, palette().accent, 17.))
                            .child(
                                div().truncate().flex_1().child(
                                    self.root
                                        .file_name()
                                        .unwrap_or_default()
                                        .to_string_lossy()
                                        .into_owned(),
                                ),
                            )
                            .child(
                                Button::new("refresh")
                                    .small()
                                    .ghost()
                                    .disabled(self.scanning)
                                    .icon(I::RefreshCw)
                                    .tooltip("刷新目录并核对已打开的文件")
                                    .on_click(cx.listener(|s, _, _, cx| {
                                        s.check_disk(true, cx);
                                        s.refresh(cx);
                                    })),
                            ),
                    )
                    .child(
                        h_flex()
                            .gap_1()
                            .w_full()
                            .pb_1()
                            .child(
                                Button::new("browse")
                                    .small()
                                    .ghost()
                                    .flex_1()
                                    .icon(I::Folder)
                                    .label("文件")
                                    .when(self.search.is_none(), |b| b.bg(rgb(palette().border)))
                                    .on_click(cx.listener(|s, _, w, cx| s.close_search(w, cx))),
                            )
                            .child(
                                Button::new("content-search")
                                    .small()
                                    .ghost()
                                    .flex_1()
                                    .icon(I::Search)
                                    .label("搜索内容")
                                    .tooltip(if cfg!(target_os = "macos") {
                                        "⌘⇧F"
                                    } else {
                                        "Ctrl+Shift+F"
                                    })
                                    .when(self.search.is_some(), |b| b.bg(rgb(palette().border)))
                                    .on_click(cx.listener(|s, _, w, cx| s.open_search(w, cx))),
                            ),
                    )
                    .when_some(self.search.as_ref(), |el, search| {
                        el.child(self.results_panel(search, cx))
                    })
                    .when(self.search.is_none(), |el| {
                        el.when(self.writable, |el| el.child(self.operations(cx)))
                            .child(
                                div().py_2().child(
                                    Input::new(&self.filter)
                                        .cleanable(true)
                                        .aria_label("筛选项目文件"),
                                ),
                            )
                            .when(self.no_matches && !self.scanning, |el| {
                                el.child(
                                    div()
                                        .text_color(rgb(palette().muted))
                                        .p_2()
                                        .child("没有匹配的文件"),
                                )
                            })
                            .child(div().min_h_0().flex_1().child(browser))
                    }),
            )
            .child(
                v_flex()
                    .h_full()
                    .min_w_0()
                    .flex_1()
                    .when(current.is_some(), |el| el.child(self.tabs(cx)))
                    .child(
                        h_flex()
                            .w_full()
                            .h(px(50.))
                            .px_4()
                            .gap_2()
                            .border_b_1()
                            .border_color(rgb(palette().border))
                            .child(div().truncate().flex_1().child(name))
                            .when_some(current, |el, b| el.child(self.language_menu(b, cx)))
                            .when(dirty, |el| {
                                el.child(div().text_color(rgb(palette().accent)).child("未保存"))
                            })
                            .when(!self.writable, |el| el.child("只读"))
                            .when(current.is_some(), |el| {
                                el.child(
                                    Button::new("reference-chat")
                                        .small()
                                        .outline()
                                        .label("引用到对话")
                                        .tooltip(
                                            "向原对话草稿追加 @ 路径和选中行号，不复制正文，不发送",
                                        )
                                        .on_click(
                                            cx.listener(|s, _, _, cx| s.reference_chat(false, cx)),
                                        ),
                                )
                                .child(
                                    Button::new("mention-path")
                                        .ghost()
                                        .small()
                                        .icon(I::Copy)
                                        .label("复制引用")
                                        .tooltip("复制工作区 @ 路径，不包含文件内容")
                                        .on_click(cx.listener(|s, _, _, cx| {
                                            let Some(file) =
                                                s.buffers.get(s.active).map(|b| &b.file)
                                            else {
                                                return;
                                            };
                                            s.message =
                                                match crate::files::mention(&s.root, &file.path) {
                                                    Ok(path) => {
                                                        cx.write_to_clipboard(
                                                            ClipboardItem::new_string(path),
                                                        );
                                                        "已复制 @ 文件引用".into()
                                                    }
                                                    Err(e) => e.to_string(),
                                                };
                                            cx.notify();
                                        })),
                                )
                                .child(
                                    Button::new("reload")
                                        .small()
                                        .ghost()
                                        .label(if self.discard_armed == Some(Discard::Close) {
                                            "放弃并关闭"
                                        } else if self.discard_armed.is_some() {
                                            "确认放弃修改"
                                        } else if dirty {
                                            "放弃修改"
                                        } else {
                                            "重新载入"
                                        })
                                        .on_click(cx.listener(|s, _, w, cx| {
                                            let Some(buffer) = s.buffers.get(s.active) else {
                                                return;
                                            };
                                            if s.discard_armed == Some(Discard::Close) {
                                                s.remove_tab(s.active, cx);
                                                return;
                                            }
                                            if buffer.dirty(cx) && s.discard_armed.is_none() {
                                                s.discard_armed = Some(Discard::Reload);
                                                cx.notify();
                                                return;
                                            }
                                            s.load(buffer.file.path.clone(), true, w, cx);
                                        })),
                                )
                            })
                            .when(self.writable, |el| {
                                el.child(
                                    Button::new("save")
                                        .small()
                                        .outline()
                                        .label("保存")
                                        .disabled(
                                            !dirty || current.is_some_and(|b| b.disk != Disk::Same),
                                        )
                                        .on_click(cx.listener(|s, _, _, cx| s.save(cx))),
                                )
                            }),
                    )
                    .when_some(current.and_then(|b| b.disk.warning(dirty)), |el, note| {
                        el.child(
                            h_flex()
                                .px_4()
                                .py_2()
                                .gap_2()
                                .bg(rgb(palette().surface))
                                .text_color(rgb(palette().accent))
                                .text_size(px(13.))
                                .child(div().flex_1().child(note))
                                .when(current.is_some_and(|b| b.disk == Disk::Changed), |row| {
                                    row.child(
                                        Button::new("review-first-change")
                                            .small()
                                            .outline()
                                            .label("定位首处差异")
                                            .tooltip("重新读取磁盘快照并在两侧定位，不覆盖当前内容")
                                            .on_click(cx.listener(|s, _, w, cx| {
                                                s.pin(compare::Source::FirstChange, w, cx)
                                            })),
                                    )
                                }),
                        )
                    })
                    .child(div().flex_1().min_h_0().w_full().p_3().map(|el| {
                        if let Some(buffer) = current {
                            el.child(self.editor_body(buffer, cx))
                        } else {
                            el.child(
                                v_flex()
                                    .size_full()
                                    .items_center()
                                    .justify_center()
                                    .gap_3()
                                    .text_color(rgb(palette().muted))
                                    .child(icon(I::FileText, palette().accent, 32.))
                                    .child(if self.scanning {
                                        "正在读取目录…"
                                    } else {
                                        "从左侧选择文件"
                                    }),
                            )
                        }
                    }))
                    .child(self.navigation(cx))
                    .when(!self.message.is_empty(), |el| {
                        el.child(
                            div()
                                .p_3()
                                .text_color(rgb(palette().accent))
                                .child(self.message.clone()),
                        )
                    }),
            );
        v_flex()
            .size_full()
            .bg(rgb(palette().background))
            .when_some(titlebar, |el, bar| el.child(bar))
            .child(body)
    }
}

#[cfg(test)]
mod tests {
    use super::{Entry, PathBuf, visible_items};
    #[test]
    fn closing_tabs_preserves_the_active_document_or_its_neighbor() {
        use super::after_close;
        assert_eq!(after_close(2, 0, 3), 1);
        assert_eq!(after_close(0, 2, 2), 0);
        assert_eq!(after_close(1, 1, 2), 1);
        assert_eq!(after_close(2, 2, 2), 1);
        assert_eq!(after_close(0, 0, 0), 0);
    }

    #[test]
    fn quick_open_prefers_exact_names_and_handles_nested_paths() {
        let entries =
            ["docs/main.rs.md", "src/main.rs", "main.rs", "domain.rs"].map(|path| Entry {
                path: path.into(),
                folder: false,
            });
        let results = visible_items(&entries, "MAIN.RS");
        assert_eq!(results[0].id.as_ref(), "main.rs");
        assert_eq!(results[1].id.as_ref(), "src/main.rs");
        assert_eq!(visible_items(&entries, "src/main").len(), 1);
    }

    #[test]
    fn file_filter_keeps_the_original_path_and_ignores_folders() {
        let entries = [
            Entry {
                path: "src".into(),
                folder: true,
            },
            Entry {
                path: PathBuf::from("src").join("Lib.rs"),
                folder: false,
            },
            Entry {
                path: "README.md".into(),
                folder: false,
            },
        ];
        let items = visible_items(&entries, " SRC/lib ");
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].id.as_ref(), entries[1].path.to_str().unwrap());
        assert_eq!(visible_items(&entries, "src").len(), 1);
        assert_eq!(visible_items(&entries, "").len(), 2);
        assert!(visible_items(&entries, "missing").is_empty());
    }
}
