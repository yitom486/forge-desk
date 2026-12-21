//! The draft dialog and the composer use the same model/effort selectors.
use super::*;
use crate::{interaction::Model, report::Selection};
use gpui_kit::component::{
    IndexPath,
    menu::{DropdownMenu, PopupMenuItem},
    select::{SearchableVec, Select, SelectEvent, SelectItem, SelectState},
};
use std::sync::Arc;

#[derive(Clone)]
pub(super) struct Item {
    pub key: String,
    pub label: String,
    pub disabled: bool,
}
impl Item {
    pub fn new(key: &str, label: impl Into<String>) -> Self {
        Self {
            key: key.to_owned(),
            label: label.into(),
            disabled: false,
        }
    }
}
impl SelectItem for Item {
    type Value = String;
    fn title(&self) -> SharedString {
        self.label.clone().into()
    }
    fn value(&self) -> &String {
        &self.key
    }
    fn disabled(&self) -> bool {
        self.disabled
    }
    fn matches(&self, query: &str) -> bool {
        let q = query.to_lowercase();
        self.label.to_lowercase().contains(&q) || self.key.to_lowercase().contains(&q)
    }
}

pub(super) type Picker = Entity<SelectState<SearchableVec<Item>>>;
pub(super) type Change = SelectEvent<SearchableVec<Item>>;
pub(super) fn picker(
    items: Vec<Item>,
    selected: &str,
    search: bool,
    w: &mut Window,
    cx: &mut App,
) -> Picker {
    let index = items
        .iter()
        .position(|i| i.key == selected && !i.disabled)
        .map(IndexPath::new);
    cx.new(|cx| SelectState::new(SearchableVec::new(items), index, w, cx).searchable(search))
}

#[derive(Clone, Default)]
pub(crate) struct Catalog {
    list: Arc<Vec<Model>>,
    pub selection: Option<Selection>,
}

impl Catalog {
    fn current(&self) -> Option<&Model> {
        let id = &self.selection.as_ref()?.model;
        self.list.iter().find(|m| m.model == *id)
    }

    fn choose(&mut self, key: &str) {
        if self.current().is_some_and(|m| m.model == key) {
            return;
        }
        self.selection = self
            .list
            .iter()
            .find(|m| m.model == key)
            .map(|m| Selection {
                model: m.model.clone(),
                effort: None,
            });
    }
}

pub(crate) struct Models {
    pub catalog: Catalog,
    model: Picker,
    effort: Option<Picker>,
    program: PathBuf,
    root: PathBuf,
    loading: bool,
    error: Option<String>,
}

impl Models {
    pub fn build(
        program: PathBuf,
        root: PathBuf,
        catalog: Catalog,
        w: &mut Window,
        cx: &mut App,
    ) -> Entity<Self> {
        cx.new(|cx| {
            let mut items = vec![Item::new("", "默认模型")];
            items.extend(
                catalog
                    .list
                    .iter()
                    .map(|m| Item::new(&m.model, &m.display_name)),
            );
            let selected = catalog.current().map_or("", |m| m.model.as_str());
            let model = picker(items, selected, true, w, cx);
            cx.subscribe_in(&model, w, |s: &mut Self, _, event: &Change, w, cx| {
                if let Change::Confirm(Some(id)) = event {
                    s.catalog.choose(id);
                    s.sync_effort(w, cx);
                    cx.notify();
                }
            })
            .detach();
            let mut controls = Self {
                catalog,
                model,
                effort: None,
                program,
                root,
                loading: false,
                error: None,
            };
            controls.sync_effort(w, cx);
            controls
        })
    }

    fn sync_effort(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.effort = None;
        let Some(m) = self.catalog.current().filter(|m| !m.efforts.is_empty()) else {
            return;
        };
        let mut items = vec![Item::new(
            "",
            m.default_effort
                .as_ref()
                .map_or_else(|| "默认强度".to_owned(), |d| format!("默认 · {d}")),
        )];
        items.extend(m.efforts.iter().map(|e| Item::new(e, e)));
        let id = self
            .catalog
            .selection
            .as_ref()
            .and_then(|s| s.effort.as_deref())
            .unwrap_or("");
        let effort = picker(items, id, false, w, cx);
        cx.subscribe(&effort, |s, source, event: &Change, cx| {
            if s.effort.as_ref() == Some(&source)
                && let Change::Confirm(Some(id)) = event
                && let Some(selection) = &mut s.catalog.selection
            {
                selection.effort = (!id.is_empty()).then(|| id.clone());
                cx.notify();
            }
        })
        .detach();
        self.effort = Some(effort);
    }

    pub(super) fn load(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.loading {
            return;
        }
        self.loading = true;
        self.error = None;
        let program = self.program.clone();
        let root = self.root.clone();
        let task = cx.background_spawn(async move { agent::discover(program, root) });
        cx.spawn_in(w, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |s, w, cx| {
                s.loading = false;
                match result {
                    Ok(list) if list.is_empty() => s.error = Some("没有可用模型".into()),
                    Err(e) => s.error = Some(format!("读取失败 · {e}")),
                    Ok(list) => {
                        // Never silently downgrade an explicit selection on refresh.
                        if let Some(sel) = &s.catalog.selection
                            && !list.iter().any(|m| {
                                m.model == sel.model
                                    && sel.effort.as_ref().is_none_or(|e| m.efforts.contains(e))
                            })
                        {
                            s.error = Some("选择已失效，请切回默认再刷新".into());
                        } else {
                            let mut items = vec![Item::new("", "默认模型")];
                            items.extend(list.iter().map(|m| Item::new(&m.model, &m.display_name)));
                            s.catalog.list = Arc::new(list);
                            let selected = s
                                .catalog
                                .selection
                                .as_ref()
                                .map(|v| v.model.clone())
                                .unwrap_or_default();
                            s.model.update(cx, |state, cx| {
                                state.set_items(SearchableVec::new(items), w, cx);
                                state.set_selected_value(&selected, w, cx);
                            });
                            s.sync_effort(w, cx);
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
}
impl Render for Models {
    fn render(&mut self, w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let compact = w.viewport_size().width < px(1440.);
        let empty = self.catalog.list.is_empty();
        h_flex()
            .gap_1()
            .min_w_0()
            .when(!empty, |el| {
                el.child(
                    Select::new(&self.model)
                        .id("choose-model")
                        .small()
                        .w(px(if w.viewport_size().width < px(1200.) {
                            116.
                        } else if compact {
                            144.
                        } else {
                            184.
                        }))
                        .menu_width(px(340.))
                        .menu_max_h(px(280.))
                        .accessibility_label("模型")
                        .search_placeholder("搜索模型名称或 ID")
                        .disabled(self.loading),
                )
            })
            .when_some(self.effort.as_ref(), |el, state| {
                el.child(
                    Select::new(state)
                        .id("choose-effort")
                        .small()
                        .w(px(if compact { 96. } else { 116. }))
                        .menu_width(px(152.))
                        .accessibility_label("推理强度")
                        .disabled(self.loading),
                )
            })
            .child(
                Button::new("load-models")
                    .small()
                    .ghost()
                    .icon(if empty { I::Cpu } else { I::RefreshCw })
                    .when(empty, |b| {
                        b.label(if self.loading {
                            "正在加载…"
                        } else {
                            "默认模型 · 加载列表"
                        })
                    })
                    .tooltip(
                        self.error
                            .clone()
                            .unwrap_or_else(|| "从 Codex 读取模型，不发送消息".into()),
                    )
                    .disabled(self.loading)
                    .on_click(cx.listener(|s, _, w, cx| s.load(w, cx))),
            )
            .when_some(self.error.clone(), |el, e| {
                el.child(
                    div()
                        .truncate()
                        .max_w(px(108.))
                        .text_color(rgb(palette().accent))
                        .text_size(px(12.))
                        .child(e),
                )
            })
    }
}

impl Desk {
    pub(crate) fn reset_models(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.models = self
            .profile()
            .filter(|p| p.native())
            .and_then(|p| p.program.clone())
            .zip(self.workspace.as_ref())
            .map(|(program, ws)| {
                let saved = self
                    .session_models
                    .get(&(ws.root.clone(), self.selected.clone()))
                    .cloned()
                    .unwrap_or_default();
                Models::build(program, ws.root.clone(), saved, w, cx)
            });
    }

    pub(crate) fn model_selection(&self, cx: &App) -> Option<Selection> {
        self.models.as_ref()?.read(cx).catalog.selection.clone()
    }

    pub(super) fn permission_menu(
        &self,
        disabled: bool,
        compact: bool,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let native = self.native();
        let write = self.agent_write;
        let local = self.write;
        let auto = self.agents.auto;
        let ask = self.agents.ask;
        let owner = cx.weak_entity();
        let session = self.selected.clone();
        let title = if native {
            match (write, ask) {
                (true, true) => "可写 · 询问",
                (false, true) => "只读 · 询问",
                (true, false) => "工作区可写",
                (false, false) => "只读",
            }
        } else if auto {
            "自动允许单次"
        } else {
            "逐次询问"
        };
        Button::new("permissions")
            .small()
            .ghost()
            .disabled(disabled)
            .when(!compact, |b| {
                b.icon(if native && !write {
                    I::Eye
                } else {
                    I::FileText
                })
            })
            .label(title)
            .child(icon(I::ChevronDown, palette().muted, 12.))
            .tooltip(if local {
                "本地编辑器与 Git 可写"
            } else {
                "本地编辑器与 Git 只读"
            })
            .dropdown_menu_with_anchor(Anchor::BottomLeft, move |mut menu, _, _| {
                menu = menu.label(if native {
                    "Codex 沙箱"
                } else {
                    "外部程序 · 仅处理主动发起的审批"
                });
                for enabled in [false, true] {
                    let desk = owner.clone();
                    let target = session.clone();
                    let name = match (native, enabled) {
                        (true, false) => "只读",
                        (true, true) => "工作区可写",
                        (false, false) => "逐次询问",
                        (false, true) => "自动允许普通单次请求",
                    };
                    menu = menu.item(
                        PopupMenuItem::new(name)
                            .checked(enabled == if native { write } else { auto })
                            .on_click(move |_, _, cx| {
                                let _ = desk.update(cx, |s, cx| {
                                    if s.selected == target
                                        && !s.composer_blocked()
                                        && s.job.is_none()
                                        && s.native() == native
                                    {
                                        if native {
                                            s.agent_write = enabled;
                                        } else {
                                            s.agents.auto = enabled;
                                        }
                                        cx.notify();
                                    }
                                });
                            }),
                    );
                }
                if native {
                    menu = menu.separator().label("额外权限 · 命令和文件变更");
                    for (enabled, label) in [(false, "不申请"), (true, "按需询问 · 仅允许本次")]
                    {
                        let desk = owner.clone();
                        let target = session.clone();
                        menu =
                            menu.item(PopupMenuItem::new(label).checked(ask == enabled).on_click(
                                move |_, _, cx| {
                                    let _ = desk.update(cx, |s, cx| {
                                        if s.selected == target
                                            && !s.composer_blocked()
                                            && s.job.is_none()
                                            && s.native()
                                        {
                                            s.agents.ask = enabled;
                                            cx.notify();
                                        }
                                    });
                                },
                            ));
                    }
                }
                let desk = owner.clone();
                let target = session.clone();
                menu.separator()
                    .label("本地工具 · 新打开的编辑器和 Git")
                    .item(PopupMenuItem::new("允许本地写入").checked(local).on_click(
                        move |_, _, cx| {
                            let _ = desk.update(cx, |s, cx| {
                                if s.selected == target && !s.composer_blocked() && s.job.is_none()
                                {
                                    s.write = !local;
                                    s.confirm_commit = None;
                                    cx.notify();
                                }
                            });
                        },
                    ))
            })
    }
}

#[cfg(test)]
mod tests {
    use super::{Arc, Catalog, Model, Selection};
    #[cfg(feature = "ui-tests")]
    #[gpui_kit::test]
    fn session_controls_fit_and_search_reopens_the_tree(cx: &mut gpui_kit::TestAppContext) {
        use crate::{Desk, Library, Preferences, view::Tasks};
        use gpui_kit::{AppContext, base::Root, px, size, test::TestWindowExt};
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("sessions.sqlite");
        cx.update(|cx| {
            gpui_kit::init(cx);
            cx.set_global(Library::load(&db));
            cx.set_global(Preferences::load(&db));
            cx.set_global(Tasks::default());
        });
        for (width, height) in [(870., 630.), (1080., 720.), (1110., 768.), (1440., 900.)] {
            let mut desk = None;
            let handle = cx.open_window(size(px(width), px(height)), |w, cx| {
                let view = cx.new(|cx| Desk::new(db.clone(), Some(tmp.path().to_owned()), w, cx));
                desk = Some(view.clone());
                Root::new(view, w, cx)
            });
            cx.run_until_parked();
            let desk = desk.unwrap();
            cx.update_window(handle.into(), |_, w, cx| {
                desk.update(cx, |s, cx| {
                    s.agents.all = crate::profiles::parse("{}").unwrap();
                    let profile = s.agents.all.iter_mut().find(|p| p.native()).unwrap();
                    let program = tmp.path().join("fixture.exe");
                    profile.program = Some(program.clone());
                    s.selected = profile.topic();
                    s.data.sessions = vec![(
                        s.selected.clone(),
                        "从项目名称中识别一个很长的会话标题".repeat(5),
                    )];
                    s.agent_write = true;
                    s.agents.ask = true;
                    let catalog = Catalog {
                        list: Arc::new(vec![Model {
                            model: "model".into(),
                            display_name: "A very long model name from a custom catalog".into(),
                            efforts: vec!["high".into()],
                            default_effort: Some("high".into()),
                        }]),
                        selection: Some(Selection {
                            model: "model".into(),
                            effort: Some("high".into()),
                        }),
                    };
                    s.models = Some(super::Models::build(
                        program,
                        tmp.path().to_owned(),
                        catalog,
                        w,
                        cx,
                    ));
                    cx.notify();
                });
                w.render_frame(cx);
                for id in [
                    "terminal",
                    "tools",
                    "session-actions",
                    "changes",
                    "choose-model",
                    "choose-effort",
                    "permissions",
                    "send",
                ] {
                    let node = w.find(id);
                    assert!(
                        node.visible()
                            && node.bounds().right() <= px(width)
                            && node.bounds().bottom() <= px(height),
                        "{id} at {width}: {:?}",
                        node.bounds()
                    );
                }
                #[cfg(windows)]
                {
                    let files = w.find("files").bounds();
                    let min = w.find("minimize").bounds();
                    let close = w.find("close").bounds();
                    assert!(
                        files.right() <= min.left() && close.right() <= px(width),
                        "caption overlaps at {width}: files={files:?}, min={min:?}, close={close:?}"
                    );
                }
                let send = w.find("send").bounds();
                let model = w.find("choose-model").bounds();
                assert!(
                    send.top() < model.bottom() && model.top() < send.bottom(),
                    "toolbar wrapped at {width}: {model:?} {send:?}"
                );
                let initial = w.find("composer-box").bounds().size.height;
                for (lines, grow) in [(8, true), (1, false)] {
                    desk.read(cx).input.clone().update(cx, |i, cx| {
                        i.set_value("正文\n".repeat(lines), w, cx);
                    });
                    w.render_frame(cx);
                    w.render_frame(cx);
                    let height = w.find("composer-box").bounds().size.height;
                    assert_eq!(height > initial, grow, "{width}: {initial:?} to {height:?}");
                    assert!(height <= px(224.));
                }
                w.click("terminal", cx);
                w.render_frame(cx);
                let terminal = w.find("terminal-dock").bounds();
                let chat = w.find("chat-pane").bounds();
                assert!(
                    chat.bottom() <= terminal.top() && terminal.bottom() <= px(height) + px(1.),
                    "terminal and chat at {width}: {terminal:?} {chat:?}"
                );
                assert!(w.try_find("workspace-list").is_some());
                assert!(w.try_find("side-panel").is_none());
                w.click("tools", cx);
                w.render_frame(cx);
                let pane = w.find("side-panel").bounds();
                assert!(pane.bottom() <= w.find("terminal-dock").bounds().top());
                let chat = w.find("chat-pane").bounds();
                assert!(
                    chat.right() <= pane.left() && pane.right() <= px(width) + px(1.),
                    "pane and chat at {width}: {pane:?} {chat:?}"
                );
                let send = w.find("send").bounds();
                let model = w.find("choose-model").bounds();
                assert!(
                    send.top() < model.bottom() && send.right() <= pane.left(),
                    "panel toolbar at {width}: {model:?} {send:?} {pane:?}"
                );
                assert_eq!(w.try_find("workspace-list").is_some(), width >= 1110.);
                w.click("close-panel", cx);
                w.render_frame(cx);
                w.click("hide-terminal", cx);
                w.render_frame(cx);
                assert!(w.try_find("terminal-dock").is_none());
                w.click(("open-project", 0usize), cx);
                assert!(desk.read(cx).history.collapsed);
                w.click("search-sessions", cx);
                assert!(!desk.read(cx).history.collapsed && desk.read(cx).history.searching);
                w.press("escape", cx);
                assert!(!desk.read(cx).history.searching);
                w.click("manage-agents", cx);
                w.render_frame(cx);
                let ix = desk
                    .read(cx)
                    .agents
                    .all
                    .iter()
                    .position(|p| p.native())
                    .unwrap();
                w.click(("agent", ix), cx);
                w.render_frame(cx);
                assert!(w.find("confirm-create").visible());
                w.press("escape", cx);
                assert!(desk.read(cx).agent_write);
                w.render_frame(cx);
                assert!(w.try_find("confirm-create").is_none());
            })
            .unwrap();
        }
    }

    #[cfg(feature = "ui-tests")]
    #[gpui_kit::test]
    fn model_and_effort_are_independent_keyboard_choices(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::{AppContext, base::Root, px, size, test::TestWindowExt};
        cx.update(gpui_kit::init);
        let mut models = None;
        let handle = cx.open_window(size(px(1152.), px(768.)), |w, cx| {
            let catalog = Catalog {
                list: Arc::new(vec![Model {
                    model: "big".into(),
                    display_name: "Large".into(),
                    efforts: vec!["high".into()],
                    default_effort: Some("high".into()),
                }]),
                selection: None,
            };
            let m = super::Models::build("unused".into(), "unused".into(), catalog, w, cx);
            models = Some(m.clone());
            Root::new(m, w, cx)
        });
        let m = models.unwrap();
        for (id, expected) in [("choose-model", None), ("choose-effort", Some("high"))] {
            cx.run_until_parked();
            cx.update_window(handle.into(), |_, w, cx| {
                w.render_frame(cx);
                w.within(id).click("input", cx);
                w.press("down", cx);
                w.press("enter", cx);
            })
            .unwrap();
            cx.run_until_parked();
            cx.update(|cx| {
                let selection = m.read(cx).catalog.selection.as_ref().unwrap();
                assert_eq!(selection.model, "big");
                assert_eq!(selection.effort.as_deref(), expected);
            });
        }
    }
    #[test]
    fn model_change_never_carries_over_an_effort_or_invents_a_model() {
        let mut c = Catalog {
            list: Arc::new(
                ["a", "b"]
                    .map(|m| Model {
                        model: m.into(),
                        display_name: m.into(),
                        efforts: vec![],
                        default_effort: None,
                    })
                    .into(),
            ),
            selection: Some(Selection {
                model: "a".into(),
                effort: Some("high".into()),
            }),
        };
        c.choose("b");
        assert_eq!(c.selection.as_ref().unwrap().effort, None);
        c.choose("");
        assert!(c.selection.is_none());
    }
}
