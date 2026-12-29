//! Turn-scoped display metadata. Never reconstruct attribution from the current Git tree.
use super::*;
use turnforge::{ChangeKind, ToolOutcome, TurnDiff, TurnPart, TurnParts};

fn state(outcome: ToolOutcome) -> crate::report::State {
    match outcome {
        ToolOutcome::Completed => crate::report::State::Done,
        ToolOutcome::Failed => crate::report::State::Failed,
        ToolOutcome::Unconfirmed => crate::report::State::Unconfirmed,
    }
}

fn file_label(file: &TurnDiff) -> String {
    match &file.change {
        ChangeKind::Add => format!("新增  {}", file.path),
        ChangeKind::Delete => format!("删除  {}", file.path),
        ChangeKind::Edit => format!("修改  {}", file.path),
        ChangeKind::Move { to } => format!("移动  {} → {to}", file.path),
    }
}

fn changed_files(parts: &TurnParts) -> Vec<&TurnDiff> {
    if let Some(files) = &parts.files {
        return files.iter().collect();
    }
    let mut seen = std::collections::HashSet::new();
    parts
        .items
        .iter()
        .rev()
        .filter_map(|item| match item {
            TurnPart::Tool {
                changes,
                outcome: ToolOutcome::Completed,
                ..
            } => Some(changes),
            _ => None,
        })
        .flatten()
        .filter(|file| seen.insert(&file.path))
        .collect()
}

impl Desk {
    pub(super) fn turn_trace(
        &self,
        ix: usize,
        request: &str,
        parts: Option<&TurnParts>,
        desk: Entity<Self>,
    ) -> Div {
        let items = parts.map_or(&[][..], |p| p.items.as_slice());
        let tools = items
            .iter()
            .filter(|p| matches!(p, TurnPart::Tool { .. }))
            .count();
        let issues = items
            .iter()
            .filter(|p| {
                matches!(
                    p,
                    TurnPart::Tool {
                        outcome: ToolOutcome::Failed | ToolOutcome::Unconfirmed,
                        ..
                    }
                )
            })
            .count();
        let commentary = parts.map_or(self.reading.live_commentary.as_str(), |p| {
            p.commentary.as_str()
        });
        let summary = if parts.is_some() {
            items.iter().any(|p| matches!(p, TurnPart::Summary { .. }))
        } else {
            !self.reading.live_summary.is_empty()
        };
        let files = parts.map(changed_files).unwrap_or_default();
        let mut tabs = h_flex().gap_1().flex_wrap();
        let mut body = v_flex()
            .w_full()
            .min_w_0()
            .gap_1()
            .text_size(px(13.))
            .text_color(rgb(palette().muted));
        for (key, label, count) in [
            ("progress", "执行进度", usize::from(!commentary.is_empty())),
            ("summary", "思考摘要", usize::from(summary)),
            ("tools", "工具", tools),
            ("changes", "文件变更", files.len()),
        ] {
            if count == 0 {
                continue;
            }
            let id = request.to_owned();
            let open = self.reading.trace_open.contains(&(id.clone(), key));
            let animation = disclosure::DisclosureKey::Trace(id.clone(), key);
            let frame = self.reading.disclosures.frame(&animation);
            let owner = desk.clone();
            let mut title = if matches!(key, "summary" | "progress") {
                label.into()
            } else {
                format!("{label} {count}")
            };
            if key == "tools" {
                title.push_str(&activity::counts(items.iter().filter_map(
                    |item| match item {
                        TurnPart::Tool {
                            outcome, details, ..
                        } => Some((state(*outcome), details)),
                        _ => None,
                    },
                )));
            }
            tabs = tabs.child(
                Button::new((key, ix))
                    .small()
                    .ghost()
                    .text_color(rgb(if key == "tools" && issues > 0 {
                        palette().accent
                    } else if open {
                        palette().text
                    } else {
                        palette().muted
                    }))
                    .icon(if open {
                        I::ChevronDown
                    } else {
                        I::ChevronRight
                    })
                    .label(title)
                    .on_click(move |_, _, cx| {
                        owner.update(cx, |s, cx| {
                            let Some(row) = s
                                .data
                                .turns
                                .iter()
                                .position(|turn| turn.request == id)
                                .or_else(|| (s.report_id == id).then_some(s.data.turns.len()))
                            else {
                                return;
                            };
                            let pair = (id.clone(), key);
                            let opening = if s.reading.trace_open.remove(&pair) {
                                false
                            } else {
                                s.reading.trace_open.insert(pair);
                                true
                            };
                            if s.should_animate_disclosure(cx) {
                                let height = if matches!(key, "summary" | "progress") {
                                    132.
                                } else {
                                    (count as f32 * 30. + 24.).min(220.)
                                };
                                s.reading.disclosures.toggle(
                                    disclosure::DisclosureKey::Trace(id.clone(), key),
                                    opening,
                                    0.,
                                    height,
                                    row,
                                    std::time::Instant::now(),
                                );
                            } else {
                                s.reading.disclosures.clear();
                            }
                            s.remeasure_header(row);
                            s.anchor_disclosure_row(s.reading.rows.first(row));
                            s.notify_timeline(cx);
                        })
                    }),
            );
            if !open && !self.reading.disclosures.is_shutting(&animation) {
                continue;
            }
            let mut panel = v_flex()
                .id((SharedString::from(format!("trace-{key}")), ix))
                .w_full()
                .min_w_0()
                .gap_1()
                .bg(rgb(palette().sidebar))
                .rounded_md()
                .px_3()
                .py_2()
                .when(key != "tools", |el| el.max_h(px(220.)).overflow_y_scroll());
            match key {
                "progress" => panel = panel.child(div().child(commentary.to_owned())),
                "summary" => {
                    if parts.is_none() {
                        panel = panel.child(div().child(self.reading.live_summary.clone()));
                    }
                    for item in items {
                        if let TurnPart::Summary { text } = item {
                            panel = panel.child(div().child(text.clone()));
                        }
                    }
                }
                "tools" => {
                    const PREVIEW: usize = 8;
                    let all = self
                        .reading
                        .trace_open
                        .contains(&(request.to_owned(), "all-tools"));
                    let errors = self
                        .reading
                        .trace_open
                        .contains(&(request.to_owned(), "tool-issues"));
                    let visible = if errors { issues } else { tools };
                    let toggle = |name: &'static str, label: String| {
                        let owner = desk.clone();
                        let id = request.to_owned();
                        Button::new((name, ix))
                            .small()
                            .ghost()
                            .label(label)
                            .on_click(move |_, _, cx| {
                                owner.update(cx, |s, cx| {
                                    let Some(row) =
                                        s.data.turns.iter().position(|t| t.request == id)
                                    else {
                                        return;
                                    };
                                    let key = (id.clone(), name);
                                    if !s.reading.trace_open.remove(&key) {
                                        s.reading.trace_open.insert(key);
                                    }
                                    s.remeasure_header(row);
                                    s.anchor_disclosure_row(s.reading.rows.first(row));
                                    s.notify_timeline(cx);
                                })
                            })
                    };
                    if issues > 0 || visible > PREVIEW {
                        panel = panel.child(
                            h_flex()
                                .gap_2()
                                .flex_wrap()
                                .when(issues > 0, |el| {
                                    el.child(toggle(
                                        "tool-issues",
                                        if errors {
                                            format!("显示全部 {tools} 次")
                                        } else {
                                            format!("只看异常 {issues} 次")
                                        },
                                    ))
                                })
                                .when(visible > PREVIEW, |el| {
                                    el.child(toggle(
                                        "all-tools",
                                        if all {
                                            "收起列表".into()
                                        } else {
                                            format!("展开全部 {visible} 次")
                                        },
                                    ))
                                }),
                        );
                    }
                    let mut n = 0;
                    let mut shown = 0;
                    for item in items {
                        let TurnPart::Tool {
                            kind,
                            outcome,
                            changes,
                            details,
                        } = item
                        else {
                            continue;
                        };
                        n += 1;
                        if errors && *outcome == ToolOutcome::Completed {
                            continue;
                        }
                        if !all && shown == PREVIEW {
                            break;
                        }
                        shown += 1;
                        let (_, title) = crate::report::operation_label(*kind, details);
                        panel = panel.child(activity::tool_button(
                            (SharedString::from(format!("trace-tool-{ix}")), n),
                            n,
                            title,
                            state(*outcome),
                            details,
                            changes.iter().map(file_label).collect(),
                        ));
                    }
                }
                _ => {
                    panel = panel.child(div().text_size(px(12.)).child(
                        if parts.is_some_and(|p| p.files.is_some()) {
                            "本轮差异 · 点击打开工作区当前文件"
                        } else {
                            "已完成的文件操作 · 点击打开当前文件"
                        },
                    ));
                    for (n, file) in files.iter().enumerate() {
                        let path = match &file.change {
                            ChangeKind::Move { to } => to,
                            _ => &file.path,
                        };
                        let path = PathBuf::from(path);
                        let owner = desk.clone();
                        let name = file_label(file);
                        let deleted = matches!(file.change, ChangeKind::Delete);
                        panel = panel.child(
                            Button::new((SharedString::from(format!("trace-file-{ix}")), n))
                                .small()
                                .ghost()
                                .disabled(deleted)
                                .w_full()
                                .flex_shrink_0()
                                .icon(I::FileText)
                                .tooltip(name.clone())
                                .child(div().flex_1().truncate().child(name))
                                .on_click(move |_, _, cx| {
                                    owner.update(cx, |s, cx| s.open_project(Some(path.clone()), cx))
                                }),
                        );
                    }
                }
            }
            body = body.child(disclosure::animated_clip(
                panel,
                frame,
                palette().background,
            ));
        }
        if parts.is_some_and(|p| p.truncated) {
            tabs = tabs.child(div().text_size(px(12.)).child("部分记录未保留"));
        }
        v_flex().w_full().min_w_0().gap_1().child(tabs).child(body)
    }
}

#[cfg(all(test, feature = "ui-tests"))]
mod tests {
    use super::changed_files;
    use crate::{
        Desk, Library, Preferences,
        store::Workspace,
        view::{Tasks, syntax},
    };
    use gpui_kit::{AppContext, base::Root, px, size, test::TestWindowExt};
    use turnforge::{ChangeKind, Harness, Start, ToolKind, ToolOutcome, TurnDiff, TurnPart};

    #[gpui_kit::test]
    async fn completed_trace_reopens_and_only_attributes_successful_writes(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        let temp = tempfile::tempdir().unwrap();
        let db = temp.path().join("restart.sqlite");
        let ws = Workspace::open(temp.path()).unwrap();
        std::fs::create_dir_all(ws.root.join("src/view")).unwrap();
        std::fs::write(ws.root.join("src/view/history.rs"), "// fixture").unwrap();
        let mut h = Harness::open(&db).unwrap();
        let Start::Ready { ticket, .. } = h
            .begin(&ws.key("topic"), "agent", "r", "检查历史检索")
            .unwrap()
        else {
            panic!()
        };
        h.bind(&ticket, "native").unwrap();
        let mut parts = turnforge::TurnParts {
            commentary: "检查项目结构".into(),
            items: vec![
                turnforge::TurnPart::Summary {
                    text: "已检查检索入口和索引更新逻辑，准备验证中文关键词匹配。".into(),
                },
                turnforge::TurnPart::Tool {
                    kind: turnforge::ToolKind::Read,
                    details: Default::default(),
                    outcome: turnforge::ToolOutcome::Completed,
                    changes: vec![],
                },
                turnforge::TurnPart::Tool {
                    kind: turnforge::ToolKind::Edit,
                    details: Default::default(),
                    outcome: turnforge::ToolOutcome::Completed,
                    changes: vec![turnforge::TurnDiff {
                        path: "src/view/history.rs".into(),
                        change: turnforge::ChangeKind::Edit,
                    }],
                },
                turnforge::TurnPart::Tool {
                    kind: turnforge::ToolKind::Execute,
                    details: turnforge::ToolDetails {
                        operation: Some("cargo test".into()),
                        duration_ms: Some(1270),
                        exit_code: Some(101),
                        output_bytes: Some(455),
                        reason: Some(turnforge::ToolReason::Failed),
                        diagnostic: Some("test failed".into()),
                    },
                    outcome: turnforge::ToolOutcome::Failed,
                    changes: vec![],
                },
            ],
            ..Default::default()
        };
        parts.items.push(TurnPart::Tool {
            kind: ToolKind::Edit,
            outcome: ToolOutcome::Unconfirmed,
            details: Default::default(),
            changes: vec![TurnDiff {
                path: "proposal.rs".into(),
                change: ChangeKind::Add,
            }],
        });
        parts
            .items
            .extend(std::iter::repeat_n(parts.items[1].clone(), 6));
        h.complete_with_parts(&ticket, "完成", &parts).unwrap();
        drop(h);
        cx.update(|cx| {
            gpui_kit::init(cx);
            syntax::install_palette(cx);
            cx.set_global(Library::load(&db));
            cx.set_global(Preferences::load(&db));
            cx.set_global(Tasks::default());
        });
        let mut desk = None;
        let handle = cx.open_window(size(px(1080.), px(820.)), |w, cx| {
            let view = cx.new(|cx| Desk::new(db.clone(), Some(ws.root.clone()), w, cx));
            view.update(cx, |s, cx| s.select("topic".into(), w, cx));
            desk = Some(view.clone());
            Root::new(view, w, cx)
        });
        let desk = desk.unwrap();
        cx.run_until_parked();
        for key in ["progress", "summary", "tools", "changes"] {
            cx.update_window(handle.into(), |_, w, cx| {
                w.render_frame(cx);
                w.click((key, 0usize), cx);
            })
            .unwrap();
            cx.executor()
                .timer(std::time::Duration::from_millis(300))
                .await;
        }
        cx.update_window(handle.into(), |_, w, cx| {
            w.render_frame(cx);
            let s = desk.read(cx);
            assert_eq!(s.data.timeline["r"], parts);
            assert_eq!(s.reading.trace_open.len(), 4);
            assert!(s.reading.trace_open.contains(&("r".into(), "progress")));
            let files = changed_files(&s.data.timeline["r"]);
            assert_eq!(files.len(), 1);
            assert_eq!(files[0].path, "src/view/history.rs");
            assert!(w.try_find(("trace-tool-0", 10usize)).is_none());
            w.click(("all-tools", 0usize), cx);
            w.render_frame(cx);
            w.find(("trace-tool-0", 10usize));
            w.click(("tool-issues", 0usize), cx);
            w.render_frame(cx);
            assert!(w.try_find(("trace-tool-0", 1usize)).is_none());
            w.find(("trace-tool-0", 4usize));
            w.click(("trace-tool-0", 3usize), cx);
            w.render_frame(cx);
            w.find("tool-details");
            w.click("close-tool-details", cx);
            w.render_frame(cx);
            w.click(("trace-file-0", 0usize), cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(handle.into(), |_, w, cx| {
            desk.update(cx, |s, cx| {
                assert_eq!(s.editors.len(), 1);
                s.select("other".into(), w, cx);
                assert!(s.data.timeline.is_empty());
                s.select("topic".into(), w, cx);
                assert_eq!(s.data.timeline["r"], parts);
            });
        })
        .unwrap();
    }
}
