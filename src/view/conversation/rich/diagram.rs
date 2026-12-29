//! A diagram owns its layout box. GPUI sizes the box from the actual column
//! width, while the bitmap is painted inside it and cannot affect sibling flow.
use super::*;
use std::cell::Cell;
mod viewer;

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

#[derive(Clone, Copy, Default, PartialEq, Debug)]
enum Layout {
    #[default]
    Auto,
    Original,
    Expanded,
}

// GPUI measures in logical pixels. Use display density only for raster quality.
// Aim for 12 px labels in reading mode at Mermaid’s standard 16 px.
const MIN_SCALE: f32 = 0.75;
const MAX_SCALE: f32 = 1.125;

#[derive(Clone, Copy)]
struct Frame {
    column: Pixels,
    viewport: Pixels,
}

impl Frame {
    fn fit(self, natural: Size<Pixels>) -> f32 {
        (self.column / natural.width)
            .min(self.viewport * 0.7 / natural.height)
            .min(MAX_SCALE)
    }

    fn prefers(self, original: Size<Pixels>, candidate: Size<Pixels>) -> bool {
        // Preserve the author's orientation for marginal gains. A candidate
        // that requires horizontal scrolling must not displace a readable one.
        let current = self.fit(original);
        let other = self.fit(candidate);
        (candidate.width * MIN_SCALE <= self.column || candidate.width <= original.width)
            && (other > current * 1.1 || (other >= MIN_SCALE && current < MIN_SCALE))
    }

    fn prefers_candidate(
        self,
        original: Size<Pixels>,
        new: Size<Pixels>,
        mode: assets::Arrangement,
    ) -> bool {
        use assets::Arrangement::*;
        self.prefers(original, new)
            || (matches!(mode, Grouped | GroupedNarrow)
                && new.width <= original.width
                && new.height <= original.height)
    }

    fn alternative(self, picture: &assets::Picture) -> Option<assets::Arrangement> {
        use assets::Arrangement::*;
        match picture.alternative? {
            // Group spacing matters even on screens where the whole sparse
            // canvas would fit. Only cache two discrete column classes.
            Grouped if self.column < px(512.) => Some(GroupedNarrow),
            Grouped => Some(Grouped),
            other if self.fit(natural(picture)) < 0.875 => Some(other),
            _ => None,
        }
    }

    fn plan(self, natural: Size<Pixels>, mode: Layout, changed: bool, drafting: bool) -> Plan {
        let fit = self.fit(natural);
        let tall = natural.height * MIN_SCALE > self.viewport * 2.;
        let (scale, toggle) = match mode {
            _ if drafting => (fit, None),
            Layout::Original => (fit, Some(("自适应", Layout::Auto))),
            Layout::Expanded => (fit.max(MIN_SCALE), Some(("收起", Layout::Auto))),
            Layout::Auto if tall => (fit, Some(("展开", Layout::Expanded))),
            Layout::Auto if changed || fit < MIN_SCALE => {
                // Avoid a horizontal scrollbar for a near fit. Give up at
                // most one logical pixel of label size on a reflowed chart.
                let width_fit = self.column / natural.width;
                let min = if changed && width_fit >= MIN_SCALE - 1. / 16. {
                    width_fit.min(MIN_SCALE)
                } else {
                    MIN_SCALE
                };
                (fit.max(min), Some(("原图", Layout::Original)))
            }
            Layout::Auto => (fit, None),
        };
        Plan {
            size: size(natural.width * scale, natural.height * scale),
            toggle,
        }
    }
}

struct Plan {
    size: Size<Pixels>,
    toggle: Option<(&'static str, Layout)>,
}

fn natural(picture: &assets::Picture) -> Size<Pixels> {
    let dims = picture.image.size(0);
    let width = px(picture.logical_width);
    size(
        width,
        width * (dims.height.0 as f32 / dims.width.0.max(1) as f32),
    )
}

#[derive(Default)]
struct Preview {
    layout: Layout,
    column: Option<Pixels>,
    scroll: ScrollHandle,
    phase: Phase,
    last: Option<assets::Picture>,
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
    ) -> Result<Option<assets::Picture>, &'static str> {
        let code = &diagram.code;
        // A recycled row or an edit must never display another diagram's draft.
        if !code.starts_with(self.input.as_ref()) {
            self.phase = Phase::Ready;
            self.layout = Layout::Auto;
            self.scroll = ScrollHandle::new();
            self.last = None;
        }
        self.input = code.clone();
        let mut action = self.phase.next(code, drafting);
        if let Action::Fetch(source) = &action {
            let result = Source::Diagram(assets::Drawing::new(
                source.clone(),
                theme::dark(),
                w.scale_factor(),
            ))
            .fetch_sized(w, cx);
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
        let layout = state.read(cx).layout;
        let column = state.read(cx).column;
        let frame = Frame {
            column: column.unwrap_or(w.viewport_size().width).max(px(1.)),
            viewport: w.viewport_size().height.max(px(1.)),
        };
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
            Ok(Some(mut picture)) => {
                let settled = !drafting
                    && matches!(&state.read(cx).phase, Phase::Shown(src) if src==&self.code);
                let mut spec =
                    assets::Drawing::new(self.code.clone(), theme::dark(), w.scale_factor());
                // Keep the original visible until a better layout is ready.
                // A failed alternate must never replace a successful preview.
                if settled
                    && column.is_some()
                    && layout != Layout::Original
                    && let Some(arrangement) = frame.alternative(&picture)
                    && let Some(Ok(candidate)) = Source::Diagram(assets::Drawing {
                        arrangement,
                        ..spec.clone()
                    })
                    .fetch_sized(w, cx)
                    && frame.prefers_candidate(natural(&picture), natural(&candidate), arrangement)
                {
                    picture = candidate;
                    spec.arrangement = arrangement;
                }
                let changed = spec.arrangement != assets::Arrangement::Original;
                let plan = frame.plan(natural(&picture), layout, changed, !settled);
                let image = picture.image;
                let wide = plan.size.width > frame.column + px(0.5);
                let scroll = state.read(cx).scroll.clone();
                if let Some((label, next)) = plan.toggle {
                    let toggle = state.clone();
                    header = header.child(
                        Button::new(("mermaid-toggle", index))
                            .small()
                            .ghost()
                            .label(label)
                            .tooltip(match next {
                                Layout::Original => "按源码方向查看整张图",
                                Layout::Expanded => "按可读字号展开长图",
                                Layout::Auto => "根据消息栏宽度重新排版",
                            })
                            .on_click(move |_, _, cx| {
                                toggle.update(cx, |preview, cx| {
                                    preview.layout = next;
                                    cx.notify();
                                });
                            }),
                    );
                }
                let exportable = settled.then_some(spec);
                let export_source = exportable.clone();
                let full = image.clone();
                let canvas_image = image.clone();
                header = header.child(
                    Button::new(("expand-media", index))
                        .small()
                        .ghost()
                        .label("放大")
                        .on_click(move |_, w, cx| {
                            viewer::open(full.clone(), export_source.clone(), w, cx)
                        }),
                );
                div()
                    .id(("preview-media", index))
                    .test_support()
                    .relative()
                    .w_full()
                    .min_w_0()
                    .flex_shrink_0()
                    .overflow_hidden()
                    .flex()
                    .when(!wide, |el| el.justify_center())
                    .when(wide, |el| el.overflow_x_scroll().track_scroll(&scroll))
                    .child(
                        div()
                            .id(("mermaid-canvas", index))
                            .cursor_pointer()
                            .on_click(move |_, w, cx| {
                                cx.stop_propagation();
                                viewer::open(image.clone(), exportable.clone(), w, cx);
                            })
                            .test_support()
                            .relative()
                            .flex_shrink_0()
                            .w(plan.size.width)
                            .h(plan.size.height)
                            .child(
                                img(canvas_image)
                                    .absolute()
                                    .inset_0()
                                    .size_full()
                                    .object_fit(ObjectFit::Contain),
                            ),
                    )
                    .when(wide, |el| el.horizontal_scrollbar(&scroll))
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
                let measured = header.size.width;
                let changed = state
                    .read(cx)
                    .height
                    .replace(Some(height))
                    .is_some_and(|old| (old - height).abs() >= px(1.));
                if measured > px(0.) && column.is_none_or(|old| (old - measured).abs() >= px(0.5)) {
                    let state = state.downgrade();
                    cx.defer(move |cx| {
                        let _ = state.update(cx, |preview, cx| {
                            if preview.column == column {
                                preview.column = Some(measured);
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
    fn mermaid_plans_preserve_readability_and_bound_very_tall_previews() {
        use super::{Frame, Layout, px, size};
        let frame = Frame {
            column: px(360.),
            viewport: px(720.),
        };
        let big = size(px(1897.), px(1610.));
        let auto = frame.plan(big, Layout::Auto, false, false);
        assert_eq!(auto.size.width, big.width * 0.75);
        assert_eq!(auto.toggle, Some(("原图", Layout::Original)));
        assert!(frame.plan(big, Layout::Original, false, false).size.width <= frame.column);
        let tall = size(px(240.), px(3600.));
        let collapsed = frame.plan(tall, Layout::Auto, false, false);
        assert!(collapsed.size.height <= px(505.));
        assert_eq!(collapsed.toggle, Some(("展开", Layout::Expanded)));
        assert_eq!(
            frame.plan(tall, Layout::Expanded, false, false).size.height,
            px(2700.)
        );
        let tiny = size(px(120.), px(60.));
        assert_eq!(
            frame.plan(tiny, Layout::Auto, false, false).size.width,
            px(135.)
        );
        assert!(!frame.prefers(tall, big));
        assert!(frame.prefers(big, size(px(300.), px(640.))));
    }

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
        for width in [360., 620., 720.] {
            cx.update(|cx| {
                view.update(cx, |view, cx| {
                    view.1 = width;
                    cx.notify();
                })
            });
            settle(cx);
            let resized = preview(cx);
            assert_eq!(resized.size.width, px(width));
            cx.update_window(handle.into(), |_, w, _| {
                let table = w.find("following-table").bounds();
                assert!(table.top() > resized.bottom(), "{table:?} vs {resized:?}");
            })
            .unwrap();
        }
        assert_eq!(preview(cx), diagram);
    }

    #[gpui_kit::test]
    fn mermaid_grouped_layout_selects_by_column_without_user_input(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
        });
        let source = format!("~~~mermaid\n{}\n~~~", super::assets::SAMPLE);
        let state = cx.update(|cx| cx.new(|cx| TextViewState::markdown(&source, cx)));
        let view = cx.update(|cx| cx.new(|_| Sample(state, 800., false)));
        let handle = cx.open_window(size(px(1152.), px(760.)), |w, cx| {
            Root::new(view.clone(), w, cx)
        });
        for width in [800., 360., 800.] {
            cx.update(|cx| {
                view.update(cx, |v, cx| {
                    v.1 = width;
                    cx.notify();
                })
            });
            for _ in 0..6 {
                cx.run_until_parked();
                cx.update_window(handle.into(), |_, w, cx| w.render_frame(cx))
                    .unwrap();
            }
            cx.update_window(handle.into(), |_, w, _| {
                let frame = w.find(("preview-media", 0usize)).bounds();
                let chart = w.find(("mermaid-canvas", 0usize)).bounds();
                assert_eq!(frame.size.width, px(width));
                assert!(
                    chart.size.width <= px(width + 0.5)
                        && chart.size.width > px(width.min(460.) * 0.75),
                    "{chart:?}"
                );
                assert!(chart.size.height > chart.size.width, "{chart:?}");
            })
            .unwrap();
        }
    }

    #[gpui_kit::test]
    fn wide_mermaid_reflows_with_column_and_preserves_original_view(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
        });
        let source = "~~~mermaid\nflowchart LR\nA[Starting point] --> B[Queue] --> C[Dispatch] --> D[Distributed workers] --> E[End]\n~~~";
        let state = cx.update(|cx| cx.new(|cx| TextViewState::markdown(source, cx)));
        let view = cx.update(|cx| cx.new(|_| Sample(state.clone(), 360., false)));
        let handle = cx.open_window(size(px(1440.), px(850.)), |w, cx| {
            Root::new(view.clone(), w, cx)
        });
        let settle = |cx: &mut TestAppContext| {
            for _ in 0..6 {
                cx.run_until_parked();
                cx.update_window(handle.into(), |_, w, cx| w.render_frame(cx))
                    .unwrap();
            }
        };
        let resize = |cx: &mut TestAppContext, width: f32, density: f32| {
            cx.update_window(handle.into(), |_, w, cx| {
                w.set_scale_factor(density);
                view.update(cx, |v, cx| {
                    v.1 = width;
                    cx.notify();
                });
            })
            .unwrap();
            settle(cx);
            cx.update_window(handle.into(), |_, w, _| {
                let outer = w.find(("preview-media", 0usize)).bounds();
                let inner = w.find(("mermaid-canvas", 0usize)).bounds();
                assert_eq!(outer.size.width, px(width));
                assert!((outer.size.height - inner.size.height).abs() < px(1.));
                assert!(
                    (inner.center().x - outer.center().x).abs() < px(1.),
                    "{inner:?} vs {outer:?}"
                );
                inner.size
            })
            .unwrap()
        };
        let narrow = resize(cx, 360., 1.);
        assert!(narrow.height > narrow.width, "{narrow:?}");
        let wide = resize(cx, 1200., 1.);
        assert!(wide.width > wide.height, "{wide:?}");
        for density in [1.25, 1.5, 2., 3., 1.] {
            let next = resize(cx, 360., density);
            assert!(
                (next.height - narrow.height).abs() < px(2.)
                    && (next.width - narrow.width).abs() < px(2.),
                "{next:?} vs {narrow:?}"
            );
        }
        let toggle = |cx: &mut TestAppContext| {
            cx.update_window(handle.into(), |_, w, cx| {
                w.click(("mermaid-toggle", 0usize), cx)
            })
            .unwrap();
            settle(cx);
        };
        toggle(cx);
        let original = resize(cx, 360., 1.);
        assert!(original.width > original.height);
        toggle(cx);
        assert_eq!(resize(cx, 360., 1.), narrow);
        cx.update_window(handle.into(), |_, w, cx| {
            w.click(("expand-media", 0usize), cx)
        })
        .unwrap();
        settle(cx);
        for button in ["diagram-plus", "diagram-fit", "close-preview"] {
            cx.update_window(handle.into(), |_, w, cx| {
                assert!(w.find("diagram-viewport").bounds().size.width > px(360.));
                w.click(button, cx);
            })
            .unwrap();
            settle(cx);
        }
    }

    #[gpui_kit::test]
    fn mermaid_sequence_scrolls_inside_a_narrow_column_and_returns_to_fit(cx: &mut TestAppContext) {
        use gpui_kit::{ScrollDelta, point};
        cx.update(|cx| {
            gpui_kit::init(cx);
        });
        let source = "~~~mermaid\nsequenceDiagram\nA->>B: Start\nB->>C: Query\nC->>D: Read\nD->>E: Finish\n~~~";
        let state = cx.update(|cx| cx.new(|cx| TextViewState::markdown(source, cx)));
        let view = cx.update(|cx| cx.new(|_| Sample(state.clone(), 320., false)));
        let handle = cx.open_window(size(px(1440.), px(800.)), |w, cx| {
            Root::new(view.clone(), w, cx)
        });
        let measure = |cx: &mut TestAppContext| {
            for _ in 0..6 {
                cx.run_until_parked();
                cx.update_window(handle.into(), |_, w, cx| w.render_frame(cx))
                    .unwrap();
            }
            cx.update_window(handle.into(), |_, w, _| {
                (
                    w.find(("preview-media", 0usize)).bounds(),
                    w.find(("mermaid-canvas", 0usize)).bounds(),
                )
            })
            .unwrap()
        };
        let (outer, first) = measure(cx);
        assert_eq!(outer.size.width, px(320.));
        assert!(first.size.width > outer.size.width, "{first:?}");
        cx.update_window(handle.into(), |_, w, cx| {
            w.scroll(
                ("preview-media", 0usize),
                ScrollDelta::Pixels(point(px(-120.), px(0.))),
                cx,
            )
        })
        .unwrap();
        let (after, moved) = measure(cx);
        assert_eq!(outer, after);
        assert!(moved.left() < first.left(), "{first:?} vs {moved:?}");
        cx.update(|cx| {
            view.update(cx, |v, cx| {
                v.1 = 1320.;
                cx.notify();
            })
        });
        let (large, fit) = measure(cx);
        assert!(
            fit.left() >= large.left() && fit.right() <= large.right(),
            "{large:?} vs {fit:?}"
        );
        assert!((fit.center().x - large.center().x).abs() < px(1.));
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
