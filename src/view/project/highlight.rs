use super::*;
use gpui_kit::component::menu::{DropdownMenu, PopupMenuItem};
impl Project {
    pub(super) fn language_menu(&self, b: &Buffer, cx: &Context<Self>) -> impl IntoElement {
        let handle = cx.weak_entity();
        let automatic = b.automatic.clone();
        let automatic_label = syntax::label(&automatic)
            .chars()
            .take(16)
            .collect::<String>();
        let selected = b.language;
        let editor = b.editor.entity_id();
        let name = syntax::label(selected.unwrap_or(&automatic))
            .chars()
            .take(16)
            .collect::<String>();
        Button::new("file-language")
            .small()
            .ghost()
            .label(name)
            .tooltip("切换当前标签的语法高亮，不修改文件")
            .dropdown_caret(true)
            .dropdown_menu(move |menu, _, _| {
                let mut menu = menu.scrollable(true).max_h(px(350.)).min_w(px(188.));
                for (id, label) in std::iter::once((None, format!("自动 · {automatic_label}")))
                    .chain(
                        syntax::CHOICES
                            .iter()
                            .map(|&(id, name)| (Some(id), name.to_owned())),
                    )
                {
                    let weak = handle.clone();
                    menu = menu.item(PopupMenuItem::new(label).checked(selected == id).on_click(
                        move |_, _, cx| {
                            let _ = weak.update(cx, |s, cx| {
                                let Some(b) = s
                                    .buffers
                                    .iter_mut()
                                    .find(|b| b.editor.entity_id() == editor)
                                else {
                                    return;
                                };
                                b.language = id;
                                let language = id.unwrap_or(&b.automatic).to_owned();
                                b.editor.update(cx, |e, cx| {
                                    e.unfold_all(cx);
                                    e.apply_highlighter_fold_candidates(Vec::new(), cx);
                                    e.set_highlighter(language, cx);
                                });
                                cx.notify();
                            });
                        },
                    ));
                }
                menu
            })
    }
}
