//! A local camera over the already-decoded image. No parsing on zoom or pan.
use super::*;
use std::rc::Rc;

#[derive(Clone, Copy, Default)]
enum Gesture {
    #[default]
    Idle,
    Drag(Point<Pixels>),
}

#[derive(Clone, Copy)]
enum Event {
    Zoom(f32, Point<Pixels>),
    Fit,
    Resized(Size<Pixels>),
    Start(Point<Pixels>),
    Move(Point<Pixels>),
    End,
}

struct Camera {
    zoom: f32,
    pan: Point<Pixels>,
    gesture: Gesture,
}

impl Default for Camera {
    fn default() -> Self {
        Self {
            zoom: 1.,
            pan: Point::default(),
            gesture: Gesture::Idle,
        }
    }
}

impl Camera {
    fn step(&mut self, event: Event, frame: Size<Pixels>, ratio: f32) {
        match event {
            Event::Fit => *self = Self::default(),
            Event::Resized(old) => {
                // Carry the same point of the image through a monitor or window resize.
                let old_width = old.width.min(old.height * ratio);
                let new_width = frame.width.min(frame.height * ratio);
                if old_width > px(0.) {
                    self.pan *= new_width / old_width;
                }
                self.gesture = Gesture::Idle;
            }
            Event::Zoom(factor, anchor) => {
                let next = (self.zoom * factor).clamp(1., 8.);
                self.pan = anchor + (self.pan - anchor) * (next / self.zoom);
                self.zoom = next;
                self.gesture = Gesture::Idle;
            }
            Event::Start(p) => self.gesture = Gesture::Drag(p),
            Event::Move(p) => {
                if let Gesture::Drag(prev) = self.gesture {
                    self.pan += p - prev;
                    self.gesture = Gesture::Drag(p);
                }
            }
            Event::End => self.gesture = Gesture::Idle,
        }
        let width = frame.width.min(frame.height * ratio) * self.zoom;
        let x = ((width - frame.width) * 0.5).max(px(0.));
        let y = ((width / ratio - frame.height) * 0.5).max(px(0.));
        self.pan.x = self.pan.x.clamp(-x, x);
        self.pan.y = self.pan.y.clamp(-y, y);
    }
}

#[derive(Default)]
enum Export {
    #[default]
    Idle,
    Saving,
    Result(&'static str),
}

struct Viewer {
    source: Option<assets::Drawing>,
    export: Export,
    image: Arc<RenderImage>,
    bounds: Rc<Cell<Bounds<Pixels>>>,
    camera: Camera,
}

impl Viewer {
    fn save(&mut self, format: &'static str, cx: &mut Context<Self>) {
        let Some(spec) = self.source.clone() else {
            return;
        };
        if matches!(self.export, Export::Saving) {
            return;
        }
        let Some(dirs) = directories::BaseDirs::new() else {
            self.export = Export::Result("无法定位主目录");
            cx.notify();
            return;
        };
        let picker = cx.prompt_for_new_path(dirs.home_dir(), Some(&format!("diagram.{format}")));
        self.export = Export::Saving;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = match picker.await {
                Ok(Ok(Some(mut path))) => {
                    if path.extension().is_none() {
                        path.set_extension(format);
                    }
                    cx.background_spawn(async move {
                        match std::panic::catch_unwind(|| assets::export(&spec, &path, format)) {
                            Ok(Ok(())) => Export::Result("已导出"),
                            _ => Export::Result(
                                "导出失败，请选用未占用的文件名并检查扩展名和写入权限",
                            ),
                        }
                    })
                    .await
                }
                Ok(Ok(None)) => Export::Idle,
                _ => Export::Result("无法打开保存窗口"),
            };
            let _ = this.update(cx, |s, cx| {
                s.export = result;
                cx.notify();
            });
        })
        .detach();
    }

    fn step(&mut self, event: Event, cx: &mut Context<Self>) {
        let size = self.image.size(0);
        self.camera.step(
            event,
            self.bounds.get().size,
            size.width.0 as f32 / size.height.0.max(1) as f32,
        );
        cx.notify();
    }

    fn end(&mut self, _: &MouseUpEvent, _: &mut Window, cx: &mut Context<Self>) {
        if matches!(self.camera.gesture, Gesture::Drag(_)) {
            self.step(Event::End, cx);
        }
    }
}

impl Render for Viewer {
    fn render(&mut self, w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let bounds = self.bounds.clone();
        let viewer = cx.weak_entity();
        let compact = w.viewport_size().width < px(640.);
        let zoom = self.camera.zoom;
        let pan = self.camera.pan;
        let action = |id: &'static str, label: &'static str, event: Event| {
            Button::new(id)
                .small()
                .outline()
                .label(label)
                .on_click(cx.listener(move |s, _, _, cx| s.step(event, cx)))
        };
        v_flex()
            .w_full()
            .gap_2()
            .child(
                h_flex()
                    .gap_2()
                    .flex_wrap()
                    .child(action(
                        "diagram-minus",
                        "缩小",
                        Event::Zoom(0.8, Point::default()),
                    ))
                    .child(div().text_sm().child(format!("{:.0}%", zoom * 100.)))
                    .child(action(
                        "diagram-plus",
                        "放大",
                        Event::Zoom(1.25, Point::default()),
                    ))
                    .child(action("diagram-fit", "适应窗口", Event::Fit))
                    .when(self.source.is_some(), |row| {
                        row.children([("png", "导出 PNG"), ("svg", "导出 SVG")].map(
                            |(format, label)| {
                                Button::new(format)
                                    .small()
                                    .ghost()
                                    .label(label)
                                    .disabled(matches!(self.export, Export::Saving))
                                    .on_click(cx.listener(move |s, _, _, cx| s.save(format, cx)))
                            },
                        ))
                    })
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(rgb(palette().muted))
                            .child(match &self.export {
                                Export::Idle => "滚轮缩放 · 拖动平移 · 双击复位",
                                Export::Saving => "正在导出…",
                                Export::Result(label) => label,
                            }),
                    ),
            )
            .child(
                div()
                    .id("diagram-viewport")
                    .test_support()
                    .relative()
                    .w_full()
                    .h(
                        (w.viewport_size().height - px(if compact { 265. } else { 205. }))
                            .max(px(90.)),
                    )
                    .flex()
                    .justify_center()
                    .items_center()
                    .overflow_hidden()
                    .bg(rgb(palette().background))
                    .on_scroll(cx.listener(|s, e: &ScrollEvent, _, cx| {
                        let amount = e.delta.pixel_delta(px(32.)).y / px(160.);
                        if amount != 0. {
                            s.step(
                                Event::Zoom(
                                    amount.clamp(-0.7, 0.7).exp(),
                                    e.position - s.bounds.get().center(),
                                ),
                                cx,
                            );
                        }
                        cx.stop_propagation();
                    }))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|s, e: &MouseDownEvent, _, cx| {
                            s.step(
                                if e.click_count >= 2 {
                                    Event::Fit
                                } else {
                                    Event::Start(e.position)
                                },
                                cx,
                            );
                            cx.stop_propagation();
                        }),
                    )
                    .on_mouse_move(cx.listener(|s, e: &MouseMoveEvent, _, cx| {
                        if matches!(s.camera.gesture, Gesture::Drag(_)) {
                            s.step(
                                if e.pressed_button == Some(MouseButton::Left) {
                                    Event::Move(e.position)
                                } else {
                                    Event::End
                                },
                                cx,
                            );
                        }
                    }))
                    .on_mouse_up(MouseButton::Left, cx.listener(Self::end))
                    .on_mouse_up_out(MouseButton::Left, cx.listener(Self::end))
                    .child(
                        canvas(
                            move |b, _, cx| {
                                let old = bounds.replace(b);
                                if old.size != b.size && pan != Point::default() {
                                    cx.defer(move |cx| {
                                        let _ = viewer.update(cx, |s, cx| {
                                            s.step(Event::Resized(old.size), cx)
                                        });
                                    });
                                }
                            },
                            |_, _, _, _| {},
                        )
                        .absolute()
                        .inset_0()
                        .size_full(),
                    )
                    .child(
                        img(self.image.clone())
                            .relative()
                            .flex_shrink_0()
                            .w(relative(zoom))
                            .h(relative(zoom))
                            .left(pan.x)
                            .top(pan.y)
                            .object_fit(ObjectFit::Contain),
                    ),
            )
    }
}

pub(super) fn open(
    image: Arc<RenderImage>,
    source: Option<assets::Drawing>,
    w: &mut Window,
    cx: &mut App,
) {
    let viewer = cx.new(|_| Viewer {
        source,
        export: Export::Idle,
        image,
        bounds: Default::default(),
        camera: Default::default(),
    });
    w.open_dialog(cx, move |d, w, _| {
        d.title("Mermaid")
            .w((w.viewport_size().width - px(48.)).max(px(160.)))
            .child(viewer.clone())
            .footer(
                h_flex().justify_end().child(
                    Button::new("close-preview")
                        .outline()
                        .label("关闭")
                        .on_click(|_, w, cx| w.close_dialog(cx)),
                ),
            )
    });
}

#[cfg(test)]
mod tests {
    use super::{Camera, Event, Point, point, px, size};
    #[test]
    fn zoom_tracks_pointer_bounds_pan_and_resets() {
        let mut c = Camera::default();
        let frame = size(px(800.), px(600.));
        let p = point(px(80.), px(40.));
        c.step(Event::Zoom(2., p), frame, 2.);
        assert_eq!(c.pan, point(px(-80.), px(-40.)));
        c.step(Event::Start(p), frame, 2.);
        c.step(Event::Move(point(px(1200.), px(1200.))), frame, 2.);
        assert_eq!(c.pan, point(px(400.), px(100.)));
        c.step(Event::End, frame, 2.);
        c.step(Event::Move(p), frame, 2.);
        assert_eq!(c.pan, point(px(400.), px(100.)));
        c.step(Event::Resized(frame), size(px(320.), px(480.)), 2.);
        assert_eq!(c.pan, point(px(160.), px(0.)));
        assert_eq!(c.zoom, 2.);
        c.step(Event::Fit, frame, 2.);
        assert_eq!(c.zoom, 1.);
        assert_eq!(c.pan, Point::default());
    }
}
