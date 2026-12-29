//! A diagram owns its layout box. GPUI sizes the box from the actual column
//! width, while the bitmap is painted inside it and cannot affect sibling flow.
use super::*;
use std::cell::Cell;

const PREVIEW_INTERVAL: Duration = Duration::from_millis(300);

pub(super) struct Diagram {
    code: SharedString,
    closed: bool,
}

#[derive(Default)]
enum Phase {
    #[default]
    Ready,
    Loading(SharedString),
    Shown(SharedString),
    Waiting {
        _timer: Task<()>,
    },
}

enum Action {
    Fetch(SharedString),
    Wait,
    Keep,
}

impl Phase {
    // Do not queue every incoming line behind a slow renderer. The timer
    // samples the newest block when it wakes. A closing fence always wins.
    fn next(&self, code: &SharedString, drafting: bool) -> Action {
        if !drafting {
            return Action::Fetch(code.clone());
        }
        match self {
            Self::Ready if code.lines().take(2).count() < 2 => Action::Keep,
            Self::Ready => Action::Fetch(code.clone()),
            Self::Loading(previous) => Action::Fetch(previous.clone()),
            Self::Shown(previous) if previous != code => Action::Wait,
            Self::Shown(_) | Self::Waiting { .. } => Action::Keep,
        }
    }
}

#[derive(Clone, Copy, Default, PartialEq)]
enum Layout {
    #[default]
    Fit,
    Collapsed,
    Expanded,
}

impl Layout {
    fn measured(self, tall: bool) -> Self {
        match (self, tall) {
            (_, false) => Self::Fit,
            (Self::Expanded, true) => Self::Expanded,
            (_, true) => Self::Collapsed,
        }
    }

    fn toggle(self) -> Self {
        match self {
            Self::Fit => Self::Fit,
            Self::Collapsed => Self::Expanded,
            Self::Expanded => Self::Collapsed,
        }
    }
}

#[derive(Default)]
struct Preview {
    layout: Layout,
    phase: Phase,
    last: Option<Arc<RenderImage>>,
    input: SharedString,
    height: Cell<Option<Pixels>>,
}

impl Preview {
    fn update_image(
        &mut self,
        diagram: &Diagram,
        drafting: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<Option<Arc<RenderImage>>, &'static str> {
        let code = &diagram.code;
        // A recycled row or an edit must never display another diagram's draft.
        if !code.starts_with(self.input.as_ref()) {
            self.phase = Phase::Ready;
            self.layout = Layout::Fit;
            self.last = None;
        }
        self.input = code.clone();
        let mut action = self.phase.next(code, drafting);
        if let Action::Fetch(source) = &action {
            let result = Source::Diagram(source.clone(), theme::dark()).fetch(w, cx);
            match result {
                None => self.phase = Phase::Loading(source.clone()),
                Some(result) => {
                    match result {
                        Ok(image) => self.last = Some(image),
                        Err(reason) if !drafting => {
                            self.last = None;
                            return Err(reason);
                        }
                        Err(_) => {} // Incomplete syntax: retain the last valid preview.
                    }
                    self.phase = Phase::Shown(source.clone());
                    action = self.phase.next(code, drafting);
                }
            }
        }
        if matches!(action, Action::Wait) {
            self.phase = Phase::Waiting {
                _timer: cx.spawn(async |this, cx| {
                    cx.background_executor().timer(PREVIEW_INTERVAL).await;
                    let _ = this.update(cx, |state, cx| {
                        state.phase = Phase::Ready;
                        cx.notify();
                    });
                }),
            };
        }
        Ok(self.last.clone())
    }
}

impl Diagram {
    pub(super) fn parse(src: &str, code: &str) -> Option<Self> {
        let src = src.trim();
        let marker = src.chars().next()?;
        let count = src.chars().take_while(|c| *c == marker).count();
        if !matches!(marker, '`' | '~') || count < 3 || code.len() > assets::MAX_DIAGRAM_BYTES {
            return None;
        }
        let end = src.lines().last()?.trim();
        let closed = end.len() >= count && end.chars().all(|c| c == marker);
        Some(Self {
            code: code.to_owned().into(),
            closed,
        })
    }

    pub(super) fn render(
        &self,
        index: usize,
        pictures: &Pictures,
        w: &mut Window,
        cx: &mut App,
    ) -> AnyElement {
        let drafting = pictures.streaming && !self.closed;
        let row = pictures.row;
        let desk = pictures.desk.clone();
        let key = format!("mermaid-{row}-{index}-{}", theme::dark());
        let state = w.use_keyed_state(key, cx, |_, _| Preview::default());
        let result = state.update(cx, |state, cx| state.update_image(self, drafting, w, cx));
        let limit = w.viewport_size().height * 0.7;
        let layout = state.read(cx).layout;
        let mut image_ratio = None;
        let mut header = h_flex()
            .w_full()
            .gap_2()
            .flex_shrink_0()
            .child(div().flex_1().min_w_0().truncate().child(if drafting {
                "Mermaid · 正在绘制…"
            } else {
                "Mermaid"
            }))
            .child(
                Clipboard::new(("copy-mermaid", index))
                    .value(self.code.clone())
                    .tooltip("复制 Mermaid 源码")
                    .accessibility_label("复制 Mermaid 源码"),
            );
        let body = match result {
            Ok(Some(image)) => {
                if layout != Layout::Fit {
                    let toggle = state.clone();
                    header = header.child(
                        Button::new(("mermaid-toggle", index))
                            .small()
                            .ghost()
                            .label(if layout == Layout::Expanded {
                                "收起"
                            } else {
                                "展开"
                            })
                            .on_click(move |_, _, cx| {
                                toggle.update(cx, |preview, cx| {
                                    preview.layout = preview.layout.toggle();
                                    cx.notify();
                                });
                            }),
                    );
                }
                let full = image.clone();
                header = header.child(
                    Button::new(("expand-media", index))
                        .small()
                        .ghost()
                        .label("放大")
                        .on_click(move |_, w, cx| enlarge("Mermaid".into(), full.clone(), w, cx)),
                );
                let dims = image.size(0);
                let ratio = dims.width.0 as f32 / dims.height.0.max(1) as f32;
                image_ratio = Some(ratio);
                div()
                    .id(("preview-media", index))
                    .test_support()
                    .relative()
                    .w_full()
                    .aspect_ratio(ratio)
                    .when(layout != Layout::Expanded, |el| el.max_h(limit))
                    .flex_shrink_0()
                    .overflow_hidden()
                    .cursor_pointer()
                    .child(
                        img(image.clone())
                            .absolute()
                            .inset_0()
                            .size_full()
                            .object_fit(ObjectFit::Contain),
                    )
                    .on_click(move |_, w, cx| {
                        cx.stop_propagation();
                        enlarge("Mermaid".into(), image.clone(), w, cx);
                    })
                    .into_any_element()
            }
            Ok(None) => div()
                .id(("mermaid-pending", index))
                .test_support()
                .w_full()
                .h(px(96.))
                .flex()
                .items_center()
                .justify_center()
                .child(if drafting {
                    "等待图表内容…"
                } else {
                    "正在绘制图表…"
                })
                .into_any_element(),
            Err(reason) => v_flex()
                .id(("mermaid-error", index))
                .test_support()
                .gap_1()
                .child(reason)
                .child(
                    div()
                        .text_color(rgb(palette().text))
                        .child(self.code.clone()),
                )
                .into_any_element(),
        };
        v_flex()
            .gap_1()
            .w_full()
            .min_w_0()
            .flex_shrink_0()
            .overflow_hidden()
            .text_color(rgb(palette().muted))
            .text_size(px(12.))
            .on_children_prepainted(move |bounds, _, cx| {
                let [header, body] = bounds.as_slice() else {
                    return;
                };
                let height = body.size.height;
                let next = layout.measured(
                    image_ratio.is_some_and(|ratio| header.size.width / ratio > limit + px(1.)),
                );
                let changed = state
                    .read(cx)
                    .height
                    .replace(Some(height))
                    .is_some_and(|old| (old - height).abs() >= px(1.));
                if next != layout {
                    let state = state.downgrade();
                    cx.defer(move |cx| {
                        let _ = state.update(cx, |preview, cx| {
                            if preview.layout == layout {
                                preview.layout = next;
                                cx.notify();
                            }
                        });
                    });
                }
                // Asset completion can change layout without adding any Markdown bytes.
                if changed && let Some(desk) = desk.clone() {
                    cx.defer(move |cx| {
                        let _ = desk.update(cx, |desk, cx| {
                            if row < desk.transcript_list.item_count() {
                                desk.transcript_list.remeasure_items(row..row + 1);
                                desk.notify_timeline(cx);
                            }
                        });
                    });
                }
            })
            .child(header)
            .child(body)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::{Action, Diagram, Phase, SharedString, assets};

    #[test]
    fn mermaid_fence_requires_a_matching_close() {
        for (source, closed) in [
            ("~~~mermaid\nflowchart LR\n", false),
            ("~~~~mermaid\nA\n~~~", false),
            ("~~~~mermaid\nA\n~~~~~  ", true),
            ("```mermaid\r\nA\r\n~~~", false),
            ("```mermaid\r\nA\r\n```", true),
        ] {
            assert_eq!(Diagram::parse(source, "A").unwrap().closed, closed);
        }
        assert!(Diagram::parse("~~~mermaid", &"A".repeat(assets::MAX_DIAGRAM_BYTES + 1)).is_none());
    }

    #[test]
    fn mermaid_coalesces_updates_and_closes_without_waiting() {
        let old: SharedString = "graph TD\nA-->B".into();
        let new: SharedString = "graph TD\nA-->B\nB-->C".into();
        assert!(matches!(
            Phase::Ready.next(&"graph TD".into(), true),
            Action::Keep
        ));
        assert!(
            matches!(Phase::Loading(old.clone()).next(&new, true), Action::Fetch(s) if s == old)
        );
        let phase = Phase::Shown(old.clone());
        assert!(matches!(phase.next(&old, true), Action::Keep));
        assert!(matches!(phase.next(&new, true), Action::Wait));
        assert!(matches!(phase.next(&new, false), Action::Fetch(s) if s == new));
    }
}

#[cfg(all(test, feature = "ui-tests"))]
mod ui_tests {
    use super::{RichContext, TextView, TextViewState, attach};
    use gpui_kit::{
        AppContext, Context, Entity, InteractiveElement, IntoElement, ParentElement, Render,
        Styled, TestSupportExt, Window, div, px, size,
    };
    use gpui_kit::{TestAppContext, base::Root, test::TestWindowExt};

    struct Sample(Entity<TextViewState>, f32, bool);
    impl Render for Sample {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().w(px(self.1)).child(
                attach(
                    TextView::new(&self.0),
                    RichContext {
                        root: None,
                        desk: None,
                        media: true,
                        streaming: self.2,
                        rich: false,
                        row: 0,
                    },
                )
                .scrollable(false)
                .table_actions(|_, _, _| {
                    div()
                        .id("following-table")
                        .test_support()
                        .h(px(20.))
                        .child("表格")
                }),
            )
        }
    }

    #[gpui_kit::test]
    fn mermaid_streams_then_reserves_space_above_table(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
        });
        let state = cx.update(|cx| cx.new(|cx| TextViewState::markdown("```mermaid\n", cx)));
        let view = cx.update(|cx| cx.new(|_| Sample(state.clone(), 720., true)));
        let handle = cx.open_window(size(px(880.), px(760.)), |w, cx| {
            let view = view.clone();
            Root::new(view, w, cx)
        });
        let settle = |cx: &mut TestAppContext| {
            for _ in 0..4 {
                cx.run_until_parked();
                cx.update_window(handle.into(), |_, w, cx| w.render_frame(cx))
                    .unwrap();
            }
        };
        let append = |cx: &mut TestAppContext, delta: &str| {
            cx.update(|cx| state.update(cx, |s, cx| s.push_str(delta, cx)));
            settle(cx);
        };
        settle(cx);
        cx.update_window(handle.into(), |_, w, _| {
            w.find(("mermaid-pending", 0usize));
        })
        .unwrap();
        append(cx, "flowchart TD\nA-->B\nB-->C\nC-->D\nD-->E\n");
        let preview = |cx: &mut TestAppContext| {
            cx.update_window(handle.into(), |_, w, _| {
                w.find(("preview-media", 0usize)).bounds()
            })
            .unwrap()
        };
        let first = preview(cx);
        assert!(first.size.height > px(340.), "{first:?}");
        assert!(first.size.height <= px(533.), "{first:?}");
        append(cx, "E-->F\n");
        assert_eq!(first, preview(cx));
        cx.dispatcher.advance_clock(super::PREVIEW_INTERVAL);
        settle(cx);
        preview(cx);
        append(
            cx,
            "```\n\n紧随的正文\n\n|状态|说明|\n|---|---|\n|完成|测试|\n",
        );
        let diagram = preview(cx);
        cx.update_window(handle.into(), |_, w, _| {
            let table = w.find("following-table").bounds();
            assert!(table.top() > diagram.bottom(), "{table:?} vs {diagram:?}");
        })
        .unwrap();
        let toggle = |cx: &mut TestAppContext| {
            cx.update_window(handle.into(), |_, w, cx| {
                w.click(("mermaid-toggle", 0usize), cx)
            })
            .unwrap();
            settle(cx);
        };
        toggle(cx);
        let large = preview(cx);
        assert!(large.size.height > diagram.size.height, "{large:?}");
        cx.update(|cx| {
            view.update(cx, |view, cx| {
                view.1 = 360.;
                cx.notify();
            })
        });
        settle(cx);
        let narrow = preview(cx);
        assert!((large.size.height - narrow.size.height * 2.).abs() < px(3.));
        toggle(cx);
        assert_eq!(preview(cx).size.height, diagram.size.height);
    }

    #[gpui_kit::test]
    fn mermaid_holds_last_preview_until_interrupted_or_closed(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
        });
        let state = cx
            .update(|cx| cx.new(|cx| TextViewState::markdown("~~~mermaid\ngraph LR\nA-->B\n", cx)));
        let view = cx.update(|cx| cx.new(|_| Sample(state.clone(), 500., true)));
        let handle = cx.open_window(size(px(800.), px(600.)), |w, cx| {
            Root::new(view.clone(), w, cx)
        });
        let settle = |cx: &mut TestAppContext| {
            for _ in 0..4 {
                cx.run_until_parked();
                cx.update_window(handle.into(), |_, w, cx| w.render_frame(cx))
                    .unwrap();
            }
        };
        settle(cx);
        cx.update(|cx| state.update(cx, |s, cx| s.push_str("%%{incomplete\n", cx)));
        settle(cx);
        cx.dispatcher.advance_clock(super::PREVIEW_INTERVAL);
        settle(cx);
        cx.update_window(handle.into(), |_, w, _| {
            w.find(("preview-media", 0usize));
            assert!(w.try_find(("mermaid-error", 0usize)).is_none());
        })
        .unwrap();
        cx.update(|cx| {
            view.update(cx, |view, cx| {
                view.2 = false;
                cx.notify();
            })
        });
        settle(cx);
        cx.update_window(handle.into(), |_, w, _| {
            w.find(("mermaid-error", 0usize));
            assert!(w.try_find(("preview-media", 0usize)).is_none());
        })
        .unwrap();
    }
}
