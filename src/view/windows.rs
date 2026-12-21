use super::*;
use std::collections::BTreeSet;

const MAX_WINDOWS: usize = 8;

fn missing(
    lib: &Library,
    root: &Path,
    sessions: &[(String, String)],
    open: &BTreeSet<String>,
) -> BTreeSet<String> {
    lib.saved_windows(root)
        .iter()
        .filter(|id| {
            !open.contains(*id)
                && !lib.archived(root, id)
                && sessions.iter().any(|(key, _)| key == *id)
        })
        .cloned()
        .collect()
}

impl Desk {
    fn save_group(&self, topics: Vec<String>, cx: &mut Context<Self>) {
        let Some(ws) = self.workspace.as_ref() else {
            return;
        };
        cx.update_global::<Library, _>(|lib, _| {
            lib.remember_windows(&ws.root, topics);
            lib.save(&self.db);
        });
    }

    fn windows_action(&mut self, restore: bool, cx: &mut Context<Self>) {
        if self.restoring {
            return;
        }
        let Some(ws) = self.workspace.clone() else {
            return;
        };
        let owner = cx.weak_entity();
        // The initiating window is also part of the snapshot. Read all windows
        // once GPUI has released the current window and entity borrows.
        cx.defer(move |cx| {
            let mut open = BTreeSet::new();
            let mut saved = BTreeSet::new();
            for (_, view) in windows::<Desk>(cx) {
                let desk = view.read(cx);
                if desk.workspace.as_ref().is_some_and(|p| p.root == ws.root) {
                    open.insert(desk.selected.clone());
                    if desk
                        .data
                        .sessions
                        .iter()
                        .any(|(id, _)| id == &desk.selected)
                        && !cx.global::<Library>().archived(&ws.root, &desk.selected)
                    {
                        saved.insert(desk.selected.clone());
                    }
                }
            }
            let _ = owner.update(cx, |s, cx| {
                if s.workspace.as_ref().is_none_or(|p| p.root != ws.root) {
                    return;
                }
                cx.notify();
                if !restore {
                    s.window_note = Some(match saved.len() {
                        0 => "没有可记住的会话，原有记录已保留。".into(),
                        n if n > MAX_WINDOWS => {
                            format!("最多记住 {MAX_WINDOWS} 个会话，请先关闭部分窗口。")
                        }
                        n => {
                            s.save_group(saved.into_iter().collect(), cx);
                            format!("已记住 {n} 个会话。")
                        }
                    });
                    return;
                }
                if !Workspace::open(&ws.root).is_ok_and(|p| p.root == ws.root) {
                    s.window_note = Some("工作区位置已改变，请重新打开。".into());
                    return;
                }
                let mut topics = missing(cx.global::<Library>(), &ws.root, &s.data.sessions, &open);
                topics.retain(|id| cx.global::<Tasks>().active(&ws.root, id).is_none());
                if topics.is_empty() || topics.len() > MAX_WINDOWS {
                    s.window_note =
                        Some("没有待恢复的窗口。已打开、运行中、已归档或缺失的会话会跳过。".into());
                    return;
                }
                s.restoring = true;
                s.window_note = Some("正在打开会话…".into());
                let mut jobs = Vec::new();
                for id in topics {
                    let db = s.db.clone();
                    let workspace = ws.clone();
                    let options = window_options("ForgeDesk", cx);
                    jobs.push(gpui_kit::open_window(options, cx, move |w, cx| {
                        cx.new(|cx| {
                            let mut desk = Desk::new(db, None, w, cx);
                            desk.workspace = Some(workspace);
                            desk.show_topic(id, w, cx);
                            desk
                        })
                    }));
                }
                cx.spawn(async move |this, cx| {
                    let total = jobs.len();
                    let mut count = 0;
                    for job in jobs {
                        count += usize::from(job.await.is_ok());
                    }
                    let _ = this.update(cx, |s, cx| {
                        s.restoring = false;
                        if s.workspace.as_ref().is_some_and(|p| p.root == ws.root) {
                            s.window_note =
                                Some(format!("已打开 {count}/{total} 个窗口，排队任务保持暂停。"));
                        }
                        cx.notify();
                    });
                })
                .detach();
            });
        });
    }

    pub(super) fn window_group(&self, ws: &Workspace, cx: &Context<Self>) -> impl IntoElement {
        let count = cx.global::<Library>().saved_windows(&ws.root).len();
        v_flex()
            .gap_1()
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .truncate()
                            .child(format!("{} · 会话窗口", ws.name())),
                    )
                    .child(
                        Button::new("save-windows")
                            .small()
                            .outline()
                            .label("记住本项目窗口")
                            .tooltip("替换本项目记录，最多 8 个已保存且未归档的会话")
                            .disabled(self.restoring || self.loading)
                            .on_click(cx.listener(|s, _, _, cx| s.windows_action(false, cx))),
                    )
                    .child(
                        Button::new("restore-windows")
                            .small()
                            .outline()
                            .label(format!("恢复 ({count})"))
                            .disabled(count == 0 || self.restoring || self.loading)
                            .on_click(cx.listener(|s, _, _, cx| s.windows_action(true, cx))),
                    )
                    .child(
                        Button::new("forget-windows")
                            .small()
                            .ghost()
                            .label("清除记录")
                            .disabled(count == 0 || self.restoring)
                            .on_click(cx.listener(|s, _, _, cx| {
                                s.save_group(vec![], cx);
                                s.window_note = None;
                                cx.notify();
                            })),
                    ),
            )
            .child(
                div()
                    .text_size(px(12.))
                    .text_color(rgb(palette().muted))
                    .child(self.window_note.clone().unwrap_or_else(|| {
                        "仅记住本项目已保存的会话。恢复时跳过已打开和归档的会话，新窗口默认只读。"
                            .into()
                    })),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::{BTreeSet, Library, missing};
    #[test]
    fn restore_only_missing_sessions_and_keep_archives_scoped() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let db = root.join("sessions.sqlite");
        let mut lib = Library::default();
        lib.edit(root, "hidden", |n| n.archived = true);
        lib.remember_windows(
            root,
            ["open", "hidden", "deleted", "a", "a"]
                .map(str::to_string)
                .to_vec(),
        );
        lib.save(&db);
        let mut lib = Library::load(&db);
        let sessions =
            ["a", "open", "hidden", "other"].map(|id| (id.to_owned(), "label".to_string()));
        let open = BTreeSet::from(["open".into()]);
        assert_eq!(
            missing(&lib, root, &sessions, &open),
            BTreeSet::from(["a".into()])
        );
        assert!(lib.saved_windows(&root.join("x")).is_empty());
        assert!(!lib.archived(&root.join("x"), "hidden"));
        lib.edit(root, "hidden", |n| n.archived = false);
        assert_eq!(missing(&lib, root, &sessions, &open).len(), 2);
        lib.remember_windows(root, vec![]);
        lib.save(&db);
        assert!(Library::load(&db).saved_windows(root).is_empty());
        assert!(!db.exists());
    }
}
