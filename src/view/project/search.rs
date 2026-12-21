use super::*;
use crate::files::search::{self, Results};
use std::{collections::HashMap, sync::Arc};

pub(super) struct Search {
    pub(super) input: Entity<InputState>,
    exact_case: bool,
    // Only this panel owns the strong reference. New queries and closing the
    // panel invalidate both pending renders and the background file loop.
    request: Arc<()>,
    busy: bool,
    open_first: bool,
    results: Results,
    error: Option<String>,
    selected: Option<usize>,
}

impl Project {
    pub(super) fn open_search(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.search.is_none() {
            self.operation = None;
            let input = cx.new(|cx| InputState::new(w, cx).placeholder("搜索项目内容"));
            cx.subscribe_in(&input, w, |s, _, ev: &InputEvent, w, cx| match ev {
                InputEvent::Change => {
                    if let Some(search) = &mut s.search {
                        search.open_first = false;
                    }
                    s.schedule_search(cx);
                }
                InputEvent::PressEnter { .. } => {
                    if let Some(search) = &mut s.search
                        && search.busy
                    {
                        search.open_first = true;
                    } else {
                        s.open_hit(0, w, cx);
                    }
                }
                _ => {}
            })
            .detach();
            self.search = Some(Search {
                input,
                exact_case: false,
                request: Arc::new(()),
                busy: false,
                open_first: false,
                results: Results::default(),
                error: None,
                selected: None,
            });
        }
        if let Some(search) = &self.search {
            search.input.update(cx, |i, cx| {
                i.focus(w, cx);
                i.select_all(w, cx);
            });
        }
        cx.notify();
    }

    pub(super) fn close_search(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.search = None;
        self.filter.update(cx, |i, cx| i.focus(w, cx));
        cx.notify();
    }

    pub(super) fn schedule_search(&mut self, cx: &mut Context<Self>) {
        let Some(search) = &mut self.search else {
            return;
        };
        search.request = Arc::new(());
        search.results = Results::default();
        search.error = None;
        search.selected = None;

        let query = search.input.read(cx).value();
        search.busy = !query.is_empty();
        cx.notify();
        if !search.busy || self.scanning {
            return;
        }
        let current = Arc::downgrade(&search.request);
        let exact = search.exact_case;
        let root = self.root.clone();
        let entries = self.entries.clone();
        // Rope clones are cheap snapshots. Flatten only on the worker.
        let buffers: HashMap<_, _> = self
            .buffers
            .iter()
            .map(|b| (b.file.path.clone(), b.editor.read(cx).text().clone()))
            .collect();
        let delay = cx.background_executor().timer(Duration::from_millis(240));
        let work = cx.background_spawn(async move {
            delay.await;
            if current.strong_count() == 0 {
                return None;
            }
            let result = search::run(
                &root,
                entries.iter().filter(|e| !e.folder).map(|e| e.path.clone()),
                &query,
                exact,
                |path| buffers.get(path).map(|rope| rope.to_string()),
                || current.strong_count() == 0,
            );
            Some((current, result))
        });
        cx.spawn(async move |this, cx| {
            let Some((current, result)) = work.await else {
                return;
            };
            let _ = this.update_in(cx, |s, w, cx| {
                let Some(search) = &mut s.search else { return };
                if current.strong_count() == 0 {
                    return;
                }
                search.busy = false;
                match result {
                    Ok(results) => search.results = results,
                    Err(err) => search.error = Some(err.to_string()),
                }
                if std::mem::take(&mut search.open_first)
                    && search.input.read(cx).focus_handle(cx).is_focused(w)
                {
                    s.open_hit(0, w, cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn open_hit(&mut self, index: usize, w: &mut Window, cx: &mut Context<Self>) {
        let Some(hit) = self.search.as_ref().and_then(|s| s.results.rows.get(index)) else {
            return;
        };
        let path = hit.path.clone();
        let old = self.current_place(cx);
        self.load(path.clone(), false, w, cx);
        let Some(buffer) = self
            .buffers
            .get(self.active)
            .filter(|b| b.file.path == path)
        else {
            return;
        };
        let Some(search) = &mut self.search else {
            return;
        };
        let Some(range) = search.results.rows[index].selection(&buffer.editor.read(cx).value())
        else {
            self.message = "搜索位置已变化，正在重新搜索。".into();
            self.schedule_search(cx);
            return;
        };
        search.selected = Some(index);
        buffer.editor.update(cx, |editor, cx| {
            editor.focus(w, cx);
            editing::reveal(editor, range, cx);
        });
        self.record_jump(old, cx);
        cx.notify();
    }

    pub(super) fn results_panel(
        &self,
        search: &Search,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let results = &search.results;
        let status = if let Some(e) = &search.error {
            e.clone()
        } else if search.busy {
            "正在搜索…".into()
        } else if search.input.read(cx).value().is_empty() {
            "搜索文件树中的文本，含未保存的编辑".into()
        } else if results.rows.is_empty() {
            "没有匹配的行".into()
        } else if results.truncated {
            format!("仅显示前 {} 行", results.rows.len())
        } else {
            format!("{} 个文件 · {} 行", results.files, results.rows.len())
        };
        let rows = uniform_list(
            "content-results",
            results.rows.len(),
            cx.processor(|s, range: std::ops::Range<usize>, _, cx| {
                let Some(search) = &s.search else {
                    return vec![];
                };
                range
                    .filter_map(|i| {
                        let hit = search.results.rows.get(i)?;
                        let name = hit.path.file_name()?.to_string_lossy().into_owned();
                        let folder = hit.path.parent()?.display().to_string();
                        let preview = StyledText::new(hit.preview.clone()).with_highlights([(
                            hit.highlight.clone(),
                            HighlightStyle {
                                color: Some(rgb(palette().accent).into()),
                                ..Default::default()
                            },
                        )]);
                        let here = search.selected == Some(i)
                            && s.buffers
                                .get(s.active)
                                .is_some_and(|b| b.file.path == hit.path);
                        Some(
                            Button::new(("content-hit", i))
                                .ghost()
                                .small()
                                .w_full()
                                .h(px(62.))
                                .when(here, |b| b.bg(rgb(palette().border)))
                                .tooltip(format!("{} · 第 {} 行", hit.path.display(), hit.line))
                                .child(
                                    v_flex()
                                        .min_w_0()
                                        .flex_1()
                                        .gap_1()
                                        .child(
                                            h_flex()
                                                .w_full()
                                                .gap_2()
                                                .child(div().min_w_0().truncate().child(name))
                                                .child(
                                                    div()
                                                        .flex_1()
                                                        .min_w_0()
                                                        .text_size(px(11.))
                                                        .text_color(rgb(palette().muted))
                                                        .truncate()
                                                        .child(folder),
                                                )
                                                .child(
                                                    div()
                                                        .text_color(rgb(palette().muted))
                                                        .text_size(px(11.))
                                                        .child(format!("第 {} 行", hit.line)),
                                                ),
                                        )
                                        .child(
                                            div()
                                                .w_full()
                                                .truncate()
                                                .text_color(rgb(palette().muted))
                                                .text_size(px(12.))
                                                .child(preview),
                                        ),
                                )
                                .on_click(cx.listener(move |s, _, w, cx| s.open_hit(i, w, cx))),
                        )
                    })
                    .collect()
            }),
        );
        v_flex()
            .min_h_0()
            .flex_1()
            .gap_2()
            .pt_2()
            .child(
                h_flex()
                    .gap_1()
                    .child(
                        div().flex_1().min_w_0().child(
                            Input::new(&search.input)
                                .cleanable(true)
                                .aria_label("搜索项目内容"),
                        ),
                    )
                    .child(
                        Button::new("case-sensitive")
                            .ghost()
                            .small()
                            .label("Aa")
                            .tooltip("区分大小写")
                            .when(search.exact_case, |b| {
                                b.bg(rgb(palette().border))
                                    .text_color(rgb(palette().accent))
                            })
                            .on_click(cx.listener(|s, _, _, cx| {
                                if let Some(search) = &mut s.search {
                                    search.exact_case = !search.exact_case;
                                }
                                s.schedule_search(cx);
                            })),
                    ),
            )
            .child(
                div()
                    .text_size(px(12.))
                    .text_color(rgb(palette().muted))
                    .child(status),
            )
            .when(results.skipped > 0 || self.incomplete, |el| {
                el.child(
                    div()
                        .text_size(px(11.))
                        .text_color(rgb(palette().accent))
                        .child(format!(
                            "{}跳过 {} 个不可读或不支持的文件",
                            if self.incomplete {
                                "目录不完整 · "
                            } else {
                                ""
                            },
                            results.skipped
                        )),
                )
            })
            .child(div().flex_1().min_h_0().child(rows.size_full()))
    }
}
