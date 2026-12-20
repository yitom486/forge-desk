use super::*;
use crate::library::TabSet;

impl Project {
    fn remember_tabs(&mut self, clear: bool, cx: &mut Context<Self>) {
        let set = if clear {
            None
        } else {
            let items = self.buffers.iter().map(|b| b.place(cx)).collect();
            Some(TabSet {
                items,
                active: self.active,
            })
        };
        cx.update_global::<Library, _>(|lib, _| {
            lib.store_tabs(&self.root, set);
            lib.save(&self.db);
        });
        self.message = cx.global::<Library>().error.clone().unwrap_or_else(|| {
            if clear {
                "已清除标签记录，已打开的文件保持不变。".into()
            } else {
                "已记住标签和阅读位置，不包含未保存的文字。".into()
            }
        });
        cx.notify();
    }

    fn restore_tabs(&mut self, cx: &mut Context<Self>) {
        let Some(set) = cx.global::<Library>().tabs(&self.root).cloned() else {
            return;
        };
        if self.restoring || !set.valid() {
            return;
        }
        self.restoring = true;
        self.message = "正在读取已记住的标签…".into();
        cx.notify();
        let root = self.root.clone();
        let current = self.buffers.get(self.active).map(|b| b.editor.entity_id());
        let task = cx.background_spawn(async move {
            let target = set.items[set.active].path.clone();
            let items = set
                .items
                .into_iter()
                .map(|p| {
                    let doc = Document::open(&root, &p.path).ok();
                    (p, doc)
                })
                .collect::<Vec<_>>();
            (target, items)
        });
        cx.spawn(async move |this, cx| {
            let (target, items) = task.await;
            let _ = this.update_in(cx, |s, w, cx| {
                s.restoring = false;
                let unchanged = s.buffers.get(s.active).map(|b| b.editor.entity_id()) == current;
                let mut added = 0;
                let mut skipped = 0;
                for (place, doc) in items {
                    if s.buffers.iter().any(|b| b.file.path == place.path) {
                        continue;
                    }
                    let Some(doc) = doc else {
                        skipped += 1;
                        continue;
                    };
                    let buffer = s.create_buffer(doc, None, w, cx);
                    buffer.restore(&place, cx);
                    s.buffers.push(buffer);
                    added += 1;
                }
                if unchanged
                    && s.operation.is_none()
                    && s.discard_armed.is_none()
                    && let Some(i) = s.buffers.iter().position(|b| b.file.path == target)
                {
                    s.visit_tab(i, w, cx);
                } else {
                    s.sync_tree(cx);
                }
                s.check_disk(true, cx);
                s.schedule_search(cx);
                s.message = format!(
                    "已打开 {added} 个新标签，跳过 {skipped} 个不可用文件。已有标签保持原样。"
                );
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn tab_controls(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let set = cx.global::<Library>().tabs(&self.root);
        let n = set.map_or(0, |s| s.items.len());
        let disabled = self.restoring || self.operation.is_some() || self.discard_armed.is_some();
        h_flex()
            .gap_1()
            .child(
                Button::new("store-tabs")
                    .small()
                    .ghost()
                    .label("记住标签")
                    .tooltip("替换本机记录 · 最多 16 个相对路径与阅读位置，不保存文件内容")
                    .disabled(disabled || !(1..=TabSet::LIMIT).contains(&self.buffers.len()))
                    .on_click(cx.listener(|s, _, _, cx| s.remember_tabs(false, cx))),
            )
            .child(
                Button::new("restore-tabs")
                    .small()
                    .ghost()
                    .label(format!("恢复 ({n})"))
                    .tooltip("重新打开缺少的标签，保留已有编辑")
                    .disabled(disabled || !set.is_some_and(TabSet::valid))
                    .on_click(cx.listener(|s, _, _, cx| s.restore_tabs(cx))),
            )
            .when(n > 0, |el| {
                el.child(
                    Button::new("clear-tabs")
                        .small()
                        .ghost()
                        .icon(I::Close)
                        .disabled(self.restoring)
                        .tooltip("清除本项目记住的标签记录")
                        .on_click(cx.listener(|s, _, _, cx| s.remember_tabs(true, cx))),
                )
            })
    }
}
