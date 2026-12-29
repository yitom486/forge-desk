//! The draft dialog and the composer use the same model/effort selectors.
use super::*;
use crate::agent::NativeAccess;
use crate::{interaction::Model, report::Selection};
use gpui_kit::component::WindowExt as _;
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
    pub(super) fn from_saved(selection: Selection, list: Vec<Model>) -> Self {
        Self {
            list: Arc::new(list),
            selection: Some(selection),
        }
    }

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
        let grant = crate::project_env::grant(cx, &root);
        let task = cx.background_spawn(async move {
            let snapshot = crate::project_env::active(&root, grant.as_ref())?;
            agent::discover(program, root, &snapshot.env)
        });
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
        self.controls(w, Some(cx))
    }
}
impl Models {
    // Use the same Select states, dimensions, labels and layout during generation.
    pub(super) fn controls(&self, w: &Window, owner: Option<&Context<Self>>) -> Div {
        let locked = owner.is_none();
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
                        .disabled(self.loading || locked),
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
                        .disabled(self.loading || locked),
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
                    .disabled(self.loading || locked)
                    .when_some(owner, |b, cx| {
                        b.on_click(cx.listener(|s, _, w, cx| s.load(w, cx)))
                    }),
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
                let saved_native = |(selected, models): &(Selection, Vec<Model>)| {
                    models
                        .iter()
                        .any(|m| {
                            m.model == selected.model
                                && selected
                                    .effort
                                    .as_ref()
                                    .is_none_or(|e| m.efforts.contains(e))
                        })
                        .then(|| Catalog {
                            selection: Some(selected.clone()),
                            list: Arc::new(models.clone()),
                        })
                };
                let saved = self
                    .session_models
                    .get(&(ws.root.clone(), self.selected.clone()))
                    .cloned()
                    .or_else(|| saved_native(self.saved_settings(cx)?.native.as_ref()?))
                    .or_else(|| {
                        (self.data.total_turns == 0)
                            .then(|| {
                                saved_native(self.agent_default_settings(cx)?.native.as_ref()?)
                            })
                            .flatten()
                    })
                    .unwrap_or_default();
                Models::build(program, ws.root.clone(), saved, w, cx)
            });
        if let Some(models) = &self.models {
            let mut last = self.model_selection(cx);
            cx.observe(models, move |s, source, cx| {
                if s.models.as_ref() != Some(&source) {
                    return;
                }
                let selected = s.model_selection(cx);
                if selected != last {
                    last = selected;
                    s.persist_catalog(cx);
                }
            })
            .detach();
        }
    }

    pub(super) fn persist_catalog(&mut self, cx: &mut Context<Self>) {
        let Some(models) = &self.models else { return };
        let catalog = &models.read(cx).catalog;
        let native = catalog
            .selection
            .clone()
            .map(|choice| (choice, catalog.list.as_ref().clone()));
        let default_native = native.clone();
        self.edit_settings_with_defaults(
            cx,
            |saved| saved.native = native,
            Some(|defaults: &mut crate::session_settings::Saved| defaults.native = default_native),
        );
    }

    pub(crate) fn model_selection(&self, cx: &App) -> Option<Selection> {
        self.models.as_ref()?.read(cx).catalog.selection.clone()
    }

    pub(super) fn acp_picker(
        &self,
        index: usize,
        disabled: bool,
        compact: bool,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let settings = self.agents.panel == Some(Panel::Settings);
        let pending = self.agents.draft_options.loading();
        let group = &self.agents.controls.groups[index];
        let title = group.display_label().to_owned();
        let choice = group
            .values
            .first()
            .and_then(|(_, first, _)| self.agents.choices.iter().find(|v| v.key() == first.key()));
        let current = group
            .values
            .iter()
            .find(|(_, v, active)| choice.map_or(*active, |c| c == v));
        let name = current
            .map_or(title.as_str(), |(name, _, _)| name.as_str())
            .to_owned();
        let owner = cx.weak_entity();
        let session = self.current_session_key();
        Button::new((
            if settings {
                "setting-picker"
            } else {
                "acp-option"
            },
            index,
        ))
        .small()
        .when(settings, |b| b.outline())
        .when(!settings, |b| b.ghost())
        .disabled(disabled || pending)
        .tooltip(format!("{title} · {name}"))
        .child(
            div()
                .max_w(px(if settings {
                    252.
                } else if compact {
                    104.
                } else {
                    170.
                }))
                .truncate()
                .child(name),
        )
        .child(icon(I::ChevronDown, palette().muted, 12.))
        .dropdown_menu_with_anchor(
            if settings {
                Anchor::TopLeft
            } else {
                Anchor::BottomLeft
            },
            move |mut menu, _, context| {
                menu = menu.label(title.clone()).scrollable(true).max_h(px(310.));
                let Some(desk) = owner.upgrade() else {
                    return menu;
                };
                let state = desk.read(context);
                if state.current_session_key() != session {
                    return menu;
                }
                let Some(group) = state.agents.controls.groups.get(index) else {
                    return menu;
                };
                for (label, value, active) in &group.values {
                    let selected = state
                        .agents
                        .choices
                        .iter()
                        .find(|v| v.key() == value.key())
                        .map_or(*active, |v| v == value);
                    let desk = owner.clone();
                    let topic = session.clone();
                    let v = value.clone();
                    menu = menu.item(
                        PopupMenuItem::new(label.clone())
                            .checked(selected)
                            .on_click(move |_, _, cx| {
                                let _ = desk.update(cx, |s, cx| {
                                    if s.current_session_key() == topic
                                        && !s.composer_blocked()
                                        && !s.native()
                                    {
                                        s.choose_acp(v.clone(), cx);
                                    }
                                });
                            }),
                    );
                }
                menu
            },
        )
    }

    pub(super) fn acp_menus(
        &self,
        disabled: bool,
        compact: bool,
        cx: &Context<Self>,
    ) -> Vec<AnyElement> {
        use super::agents::DraftOptions;
        use crate::interaction::Role;
        let mut result = vec![];
        let pending = self.agents.draft_options.loading();
        for (index, group) in self.agents.controls.groups.iter().enumerate() {
            if group.role != Role::Other && !group.values.is_empty() {
                result.push(
                    self.acp_picker(index, disabled, compact, cx)
                        .into_any_element(),
                );
            }
        }
        if result.is_empty()
            && self.can_prepare_acp()
            && !matches!(self.agents.draft_options, DraftOptions::Ready)
        {
            let (label, hint) = match &self.agents.draft_options {
                DraftOptions::Failed(error) => ("重试加载", error.clone()),
                DraftOptions::Loading(_) => ("加载选项…", "正在读取智能体会话配置".into()),
                _ if self.data.total_turns > 0 => {
                    ("恢复模型与模式", "从原会话读取选项，不发送消息".into())
                }
                _ => (
                    "加载模型与模式",
                    "启动智能体，读取会话选项，不发送消息".into(),
                ),
            };
            result.push(
                Button::new("acp-load")
                    .small()
                    .ghost()
                    .label(label)
                    .tooltip(hint)
                    .disabled(disabled || pending)
                    .on_click(cx.listener(|s, _, _, cx| s.prepare_acp(cx)))
                    .into_any_element(),
            );
        }
        result
    }

    fn change_access(&mut self, access: NativeAccess, cx: &mut Context<Self>) {
        self.set_native_access(access, true, cx);
        if self.data.total_turns == 0 {
            self.prepare_new_codex(cx);
        }
        cx.notify();
    }

    fn confirm_full_access(&self, w: &mut Window, cx: &mut Context<Self>) {
        let (Some(scope), Some(ws)) = (self.settings_key(cx), self.workspace.as_ref()) else {
            return;
        };
        let root = ws.root.display().to_string();
        let owner = cx.weak_entity();
        w.open_dialog(cx, move |dialog,_,_|{
            let owner=owner.clone();
            let scope=scope.clone();
            dialog.title("允许 Codex 完全访问？")
                .child(div().child(root.clone()))
                .child(div().child("Codex 可无需逐次审批执行 Git 命令、访问项目外的文件和网络。请仅在信任项目代码及工具时开启。"))
                .child(div().child("此选择将用于当前会话和本项目新建的 Codex 会话。切回受限模式会撤销此项目的完全访问授权。"))
                .footer(h_flex().justify_end().gap_2()
                    .child(Button::new("cancel-full-access").outline().label("取消").on_click(|_,w,cx|w.close_dialog(cx)))
                    .child(Button::new("confirm-full-access").primary().label("为此项目开启").on_click(move |_,w,cx|{
                        w.close_dialog(cx);
                        let _=owner.update(cx,|s,cx|{
                            if s.settings_key(cx).as_ref()==Some(&scope) && !s.composer_blocked() && s.job.is_none() && s.data.background.is_none(){
                                s.change_access(NativeAccess::Full,cx);
                            }
                        });
                    })))
        });
    }

    pub(super) fn permission_menu(
        &self,
        disabled: bool,
        compact: bool,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let native = self.native();
        let access = self.native_access(cx);
        use crate::session_settings::ApprovalMode;
        #[derive(Clone, Copy, PartialEq, Eq)]
        enum Permission {
            Codex(NativeAccess),
            Acp { auto: bool },
        }
        use Permission::{Acp, Codex};
        let policy = self.approval_mode(cx);
        let auto_active = policy != ApprovalMode::Ask;
        let scope = self.settings_key(cx);

        let owner = cx.weak_entity();
        let session = self.selected.clone();
        let title = if native {
            access.label()
        } else if auto_active {
            "自动单次"
        } else {
            "逐次询问"
        };
        Button::new("permissions")
            .small()
            .ghost()
            .disabled(disabled)
            .when(!compact, |b| {
                b.icon(if native && !access.writes() {
                    I::Eye
                } else {
                    I::FileText
                })
            })
            .label(title)
            .when(native && access == NativeAccess::Full, |b| {
                b.text_color(rgb(palette().accent))
            })
            .child(icon(I::ChevronDown, palette().muted, 12.))
            .tooltip(if native {
                match access {
                    NativeAccess::Full => {
                        "完全访问 · 切回受限模式会撤销本项目授权，已开始的任务不受影响"
                    }
                    NativeAccess::Workspace => {
                        "仅限工作区，.git 受保护。需要提交时可选择按需询问或完全访问"
                    }
                    _ => "Codex 权限 · 选择受限模式会撤销本项目完全访问授权",
                }
            } else {
                "本会话工具审批策略（提问、表单与安全警告仍会人工确认，永不自动授予永久权限）"
            })
            .dropdown_menu_with_anchor(Anchor::BottomLeft, move |mut menu, _, _| {
                menu = menu.label(if native {
                    "Codex 权限 · 按项目记住"
                } else {
                    "ACP 审批 · 仅适用于智能体上报的请求"
                });
                let items: &[(&str, Permission)] = if native {
                    &[
                        ("只读", Codex(NativeAccess::ReadOnly)),
                        ("只读 · 按需询问", Codex(NativeAccess::ReadAsk)),
                        (
                            "工作区可写 · 不申请额外权限",
                            Codex(NativeAccess::Workspace),
                        ),
                        ("工作区可写 · 按需询问", Codex(NativeAccess::WorkspaceAsk)),
                        ("完全访问 · 无沙箱和逐次审批…", Codex(NativeAccess::Full)),
                    ]
                } else {
                    &[
                        ("逐次询问", Acp { auto: false }),
                        ("自动单次", Acp { auto: true }),
                    ]
                };
                let selected = if native {
                    Codex(access)
                } else {
                    Acp { auto: auto_active }
                };
                for &(name, mode) in items {
                    let desk = owner.clone();
                    let target = session.clone();
                    let scope = scope.clone();
                    menu = menu.item(PopupMenuItem::new(name).checked(selected == mode).on_click(
                        move |_, w, cx| {
                            let _ = desk.update(cx, |s, cx| {
                                if s.selected != target
                                    || s.settings_key(cx) != scope
                                    || s.composer_blocked()
                                    || s.native() != native
                                {
                                    return;
                                }
                                match mode {
                                    Acp { auto } => {
                                        let next = if !auto {
                                            ApprovalMode::Ask
                                        } else if scope.is_some() {
                                            ApprovalMode::Remember
                                        } else {
                                            ApprovalMode::Temporary
                                        };
                                        s.set_approval_mode(next, cx);
                                    }
                                    Codex(next) => {
                                        if s.job.is_some()
                                            || s.data.background.is_some()
                                            || (next == NativeAccess::Full
                                                && s.native_access(cx) == next)
                                        {
                                            return;
                                        }
                                        if next == NativeAccess::Full {
                                            s.confirm_full_access(w, cx);
                                            return;
                                        }
                                        s.change_access(next, cx);
                                    }
                                }
                                cx.notify();
                            });
                        },
                    ));
                }
                menu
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
        use gpui_kit::{AppContext, BorrowAppContext, base::Root, px, size, test::TestWindowExt};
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
                    s.agents.access = super::NativeAccess::WorkspaceAsk;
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
                    "session-actions",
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
                let title = w.find("session-title").bounds();
                let more = w.find("session-actions").bounds();
                let chat = w.find("chat-pane").bounds();
                let agent = w.find("agents").bounds();
                assert!(
                    title.size.width >= px(80.)
                        && agent.right() <= title.left()
                        && title.right() <= more.left()
                        && (title.left() + title.right() - chat.left() - chat.right()).abs()
                            <= px(2.),
                    "header at {width}: {title:?} {more:?} {chat:?} {agent:?}"
                );
                #[cfg(windows)]
                {
                    let min = w.find("minimize").bounds();
                    let max = w.find("maximize").bounds();
                    let close = w.find("close").bounds();
                    assert!(
                        more.right() <= min.left()
                            && close.right() <= px(width)
                            && min.right() == max.left()
                            && max.right() == close.left()
                            && [min, max, close]
                                .iter()
                                .all(|b| b.size.width == px(46.) && b.size.height >= px(50.)),
                        "caption overlaps at {width}: more={more:?}, min={min:?}, close={close:?}"
                    );
                }
                #[cfg(target_os = "linux")]
                {
                    assert!(w.try_find("close").is_none());
                }
                for id in ["terminal", "tools", "changes", "files"] {
                    assert!(w.try_find(id).is_none());
                }
                w.click("session-actions", cx);
                w.render_frame(cx);
                let popup = w.find("popup-menu").bounds();
                assert!(popup.bottom() <= px(height) && popup.right() <= px(width));
                for id in ["terminal", "tools", "changes", "files"] {
                    assert!(w.find(id).visible());
                }
                w.press("escape", cx);
            })
            .unwrap();
            // Popup dismissal is dispatched after the current window update.
            cx.run_until_parked();
            cx.update_window(handle.into(), |_, w, cx| {
                w.render_frame(cx);
                assert!(w.try_find("popup-menu").is_none());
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
                w.click("session-actions", cx);
                w.render_frame(cx);
                w.click("terminal", cx);
            })
            .unwrap();
            // Popup dismissal is dispatched after the current window update.
            cx.run_until_parked();
            cx.update_window(handle.into(), |_, w, cx| {
                w.render_frame(cx);
                assert!(w.try_find("popup-menu").is_none());
                let terminal = w.find("terminal-dock").bounds();
                let chat = w.find("chat-pane").bounds();
                assert!(
                    chat.bottom() <= terminal.top() && terminal.bottom() <= px(height) + px(1.),
                    "terminal and chat at {width}: {terminal:?} {chat:?}"
                );
                assert!(w.try_find("workspace-list").is_some());
                assert!(w.try_find("side-panel").is_none());
                w.click("session-actions", cx);
                w.render_frame(cx);
                w.click("tools", cx);
            })
            .unwrap();
            // Popup dismissal is dispatched after the current window update.
            cx.run_until_parked();
            cx.update_window(handle.into(), |_, w, cx| {
                w.render_frame(cx);
                assert!(w.try_find("popup-menu").is_none());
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
                assert!(w.try_find("history-full").is_none());
                assert!(w.try_find("history-archive").is_none());
                let root = desk.read(cx).workspace.as_ref().unwrap().root.clone();
                cx.update_global::<Library, _>(|lib, _| {
                    lib.edit(&root, "old", |label| {
                        label.created = true;
                        label.archived = true;
                    })
                });
                desk.update(cx, |s, cx| s.notify_sidebar(cx));
                w.render_frame(cx);
                w.click("history-archive", cx);
                w.render_frame(cx);
                assert!(desk.read(cx).history.archived);
                assert!(w.find(("session", 0usize)).visible());
                w.click("history-archive", cx);
                w.render_frame(cx);
                assert!(!desk.read(cx).history.archived);
                cx.update_global::<Library, _>(|lib, _| {
                    lib.edit(&root, "old", |label| *label = Default::default())
                });
                w.click(("open-project", 0usize), cx);
                assert!(desk.read(cx).history.collapsed);
                w.click("search-sessions", cx);
                assert!(!desk.read(cx).history.collapsed && desk.read(cx).history.searching);
                w.render_frame(cx);
                assert!(w.find("history-full").visible());
                w.click("history-full", cx);
                assert!(desk.read(cx).history.full);
                w.render_frame(cx);
                w.press("escape", cx);
                w.render_frame(cx);
                assert!(!desk.read(cx).history.searching);
                assert!(w.try_find("history-full").is_none());
                assert!(w.try_find("history-archive").is_none());
                let agents = w.find("manage-agents").bounds();
                let tasks = w.find("task-center").bounds();
                let projects = w.find("workspace-list").bounds();
                let settings = w.find("preferences").bounds();
                assert!(agents.bottom() <= tasks.top() && tasks.bottom() <= projects.top());
                assert!(projects.bottom() <= settings.top() && settings.bottom() <= px(height));
                assert_eq!(settings.left(), agents.left());
                assert_eq!(agents.left(), tasks.left());
                w.click("preferences", cx);
                w.render_frame(cx);
                assert!(desk.read(cx).workspace_panel);
                w.press("escape", cx);
                w.render_frame(cx);
                assert!(desk.read(cx).transcript_visible());
                w.click("preferences", cx);
                w.render_frame(cx);
                w.click("manage-agents", cx);
                w.render_frame(cx);
                assert!(!desk.read(cx).workspace_panel);
                w.press("escape", cx);
                w.render_frame(cx);
                assert!(desk.read(cx).transcript_visible());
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
                assert!(desk.read(cx).agents.access.writes());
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
    #[cfg(feature = "ui-tests")]
    #[gpui_kit::test]
    fn full_access_confirmation_restore_and_project_revocation(cx: &mut gpui_kit::TestAppContext) {
        use crate::{
            Desk, Library, Preferences,
            agent::NativeAccess,
            session_settings::{SessionSettings, project_policy},
            view::Tasks,
        };
        use gpui_kit::{AppContext, base::Root, px, size, test::TestWindowExt};
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let db = root.join("db");
        cx.update(|cx| {
            gpui_kit::init(cx);
            cx.set_global(Library::load(&db));
            cx.set_global(Preferences::load(&db));
            cx.set_global(Tasks::default());
        });
        let mut desk = None;
        let handle = cx.open_window(size(px(1080.), px(720.)), |w, cx| {
            let view = cx.new(|cx| Desk::new(db.clone(), Some(root.clone()), w, cx));
            desk = Some(view.clone());
            Root::new(view, w, cx)
        });
        let desk = desk.unwrap();
        cx.run_until_parked();
        cx.update_window(handle.into(), |_, w, cx| {
            desk.update(cx, |s, cx| {
                let profile = s.agents.all.iter_mut().find(|p| p.native()).unwrap();
                profile.program = Some(root.join("mock"));
                s.selected = profile.topic();
                s.confirm_full_access(w, cx);
            });
            w.render_frame(cx);
            w.click("cancel-full-access", cx);
            assert_eq!(desk.read(cx).native_access(cx), NativeAccess::ReadOnly);
            desk.update(cx, |s, cx| s.confirm_full_access(w, cx));
            w.render_frame(cx);
            w.click("confirm-full-access", cx);
            assert_eq!(desk.read(cx).native_access(cx), NativeAccess::Full);
            cx.set_global(SessionSettings::load(&db));
            desk.update(cx, |s, cx| {
                let original = s.selected.clone();
                s.agents.access = NativeAccess::ReadOnly;
                s.restore_native_policy(cx);
                assert_eq!(s.native_access(cx), NativeAccess::Full);
                let mut p = s.profile().unwrap().clone();
                assert_eq!(
                    project_policy(&root, "", &p, cx).unwrap().access(),
                    NativeAccess::Full
                );
                assert!(project_policy(&root.join("other"), "", &p, cx).is_none());
                p.args.push("--other-route".into());
                assert!(project_policy(&root, "", &p, cx).is_none());
                s.selected = s.profile().unwrap().topic();
                assert_eq!(s.native_access(cx), NativeAccess::ReadOnly);
                s.set_native_access(NativeAccess::WorkspaceAsk, true, cx);
                s.selected = original;
                s.restore_native_policy(cx);
                assert_eq!(s.native_access(cx), NativeAccess::ReadOnly);
                assert!(!s.write);
            });
        })
        .unwrap();
    }

    #[cfg(feature = "ui-tests")]
    #[gpui_kit::test]
    fn native_model_and_effort_survive_a_cold_reopen(cx: &mut gpui_kit::TestAppContext) {
        use crate::{Desk, Library, Preferences, session_settings::SessionSettings, view::Tasks};
        use gpui_kit::{AppContext, base::Root, px, size, test::TestWindowExt};
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("sessions.sqlite");
        cx.update(|cx| {
            gpui_kit::init(cx);
            cx.set_global(Library::load(&db));
            cx.set_global(Preferences::load(&db));
            cx.set_global(Tasks::default());
        });
        let mut desk = None;
        let handle = cx.open_window(size(px(1080.), px(720.)), |w, cx| {
            let view = cx.new(|cx| Desk::new(db.clone(), Some(tmp.path().to_owned()), w, cx));
            desk = Some(view.clone());
            Root::new(view, w, cx)
        });
        let desk = desk.unwrap();
        cx.run_until_parked();
        cx.update_window(handle.into(), |_, w, cx| {
            desk.update(cx, |s, cx| {
                let profile = s.agents.all.iter_mut().find(|p| p.native()).unwrap();
                profile.program = Some(tmp.path().join("fixture.exe"));
                s.selected = profile.topic();
                let key = s.current_session_key().unwrap();
                s.session_models.insert(
                    key,
                    Catalog {
                        list: Arc::new(vec![Model {
                            model: "big".into(),
                            display_name: "Large".into(),
                            efforts: vec!["high".into()],
                            default_effort: None,
                        }]),
                        selection: None,
                    },
                );
                s.reset_models(w, cx);
                cx.notify();
            });
        })
        .unwrap();
        for id in ["choose-model", "choose-effort"] {
            cx.run_until_parked();
            cx.update_window(handle.into(), |_, w, cx| {
                w.render_frame(cx);
                w.within(id).click("input", cx);
                w.press("down", cx);
                w.press("enter", cx);
            })
            .unwrap();
        }
        cx.run_until_parked();
        cx.update_window(handle.into(), |_, w, cx| {
            cx.set_global(SessionSettings::load(&db));
            desk.update(cx, |s, cx| {
                s.session_models.clear();
                s.models = None;
                s.reset_models(w, cx);
                assert_eq!(
                    s.model_selection(cx),
                    Some(Selection {
                        model: "big".into(),
                        effort: Some("high".into()),
                    })
                );
                assert!(!s.auto_once(cx));
                cx.notify();
            });
            w.render_frame(cx);
            let ids = ["choose-model", "choose-effort", "load-models"];
            let bounds = ids.map(|id| w.find(id).bounds());
            desk.update(cx, |s, cx| {
                s.loading = true;
                cx.notify();
            });
            w.render_frame(cx);
            assert_eq!(bounds, ids.map(|id| w.find(id).bounds()));
            assert_eq!(
                desk.read(cx).model_selection(cx).unwrap().effort.as_deref(),
                Some("high")
            );
        })
        .unwrap();
    }

    #[cfg(all(target_os = "linux", feature = "ui-tests"))]
    #[gpui_kit::test]
    fn linux_client_decorations_render_non_overlapping_window_controls(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        use crate::{Desk, Library, Preferences, view::Tasks};
        use gpui_kit::{
            AppContext, Decorations, Tiling, base::Root, px, size, test::TestWindowExt,
        };
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("sessions.sqlite");
        cx.update(|cx| {
            gpui_kit::init(cx);
            cx.set_global(Library::load(&db));
            cx.set_global(Preferences::load(&db));
            cx.set_global(Tasks::default());
        });
        let mut desk = None;
        let handle = cx.open_window(size(px(1080.), px(720.)), |w, cx| {
            let view = cx.new(|cx| Desk::new(db.clone(), Some(tmp.path().to_owned()), w, cx));
            desk = Some(view.clone());
            Root::new(view, w, cx)
        });
        cx.run_until_parked();
        let desk = desk.unwrap();
        cx.simulate_window_decorations_change(
            handle.into(),
            Decorations::Client {
                tiling: Tiling::default(),
            },
        );
        cx.run_until_parked();
        cx.update_window(handle.into(), |_, w, cx| {
            desk.update(cx, |s, cx| {
                s.data.sessions = vec![(
                    s.selected.clone(),
                    "一个非常长的会话标题测试在Wayland客户端装饰下是否会挤掉三大键".repeat(4),
                )];
                cx.notify();
            });
            w.render_frame(cx);
            let title = w.find("session-title").bounds();
            let more = w.find("session-actions").bounds();
            let min = w.find("minimize").bounds();
            let max = w.find("maximize").bounds();
            let close = w.find("close").bounds();
            assert!(
                title.size.width >= px(80.)
                    && title.right() <= more.left()
                    && more.right() <= min.left()
                    && min.right() <= max.left()
                    && max.right() <= close.left()
                    && close.right() <= px(1080.)
                    && [min, max, close]
                        .iter()
                        .all(|b| b.size.width >= px(32.) && b.size.height >= px(50.)),
                "linux csd caption layout invalid: title={title:?}, more={more:?}, min={min:?}, max={max:?}, close={close:?}"
            );
        })
        .unwrap();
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
