use super::*;
use std::time::Instant;

const DURATION: Duration = Duration::from_millis(320);

pub(super) struct Flight {
    request: String,
    source: Bounds<Pixels>,
    sent: Instant,
    first_frame: std::cell::OnceCell<Instant>,
}

impl Desk {
    pub(crate) fn start_send_flight(&mut self, request: String, cx: &App) {
        self.reading.flight = self
            .reading
            .composer_bounds
            .get()
            .filter(|_| !cx.reduce_motion() && self.follows_reply())
            .map(|source| Flight {
                request,
                source,
                sent: Instant::now(),
                first_frame: Default::default(),
            });
    }
}

impl Flight {
    pub(super) fn bubble(&self, request: &str, bubble: Bubble) -> AnyElement {
        // A background submission may not have a visible row until the first snapshot.
        if self.request != request || self.sent.elapsed() >= Duration::from_secs(1) {
            return bubble.into_any_element();
        }
        let elapsed = self.first_frame.get_or_init(Instant::now).elapsed();
        if elapsed >= DURATION {
            return bubble.into_any_element();
        }
        let t = elapsed.as_secs_f32() / DURATION.as_secs_f32();
        Transfer {
            child: Some(bubble.opacity((0.4 + 2. * t).min(1.)).into_any_element()),
            source: self.source,
            remaining: residual(t),
        }
        .into_any_element()
    }
}

// A damped spring with zero initial velocity and one small overshoot.
fn residual(t: f32) -> f32 {
    (-7. * t).exp() * ((5. * t).cos() + 1.4 * (5. * t).sin())
}

// Measure the actual bubble in the list, then draw it above the list's clip
// for the crossing. The row, footer and following reply keep their final layout.
struct Transfer {
    child: Option<AnyElement>,
    source: Bounds<Pixels>,
    remaining: f32,
}

impl Element for Transfer {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }
    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        w: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        (self.child.as_mut().unwrap().request_layout(w, cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        w: &mut Window,
        _: &mut App,
    ) {
        let dx = (self.source.left() + px(12.) - bounds.left()).min(px(0.));
        let dy = (self.source.top() + px(6.) - bounds.top()).max(px(0.));
        let offset = w.element_offset() + point(dx * self.remaining, dy * self.remaining);
        w.defer_draw(self.child.take().unwrap(), offset, 0, None);
        w.request_animation_frame();
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        _: &mut (),
        _: &mut Window,
        _: &mut App,
    ) {
    }
}

#[cfg(all(test, feature = "ui-tests"))]
mod tests {
    use super::{Transfer, residual};
    use gpui_kit::{
        AppContext, Bounds, Context, InteractiveElement, IntoElement, ParentElement, Render,
        Styled, Window, div, point, px, size,
    };
    use gpui_kit::{TestAppContext, TestSupportExt, base::Root, test::TestWindowExt};

    struct Stage(f32);

    impl Render for Stage {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full().child(
                div()
                    .id("row")
                    .test_support()
                    .absolute()
                    .left(px(300.))
                    .top(px(80.))
                    .overflow_hidden()
                    .child(Transfer {
                        source: Bounds::new(point(px(40.), px(380.)), size(px(420.), px(100.))),
                        remaining: self.0,
                        child: Some(
                            div()
                                .id("sent")
                                .test_support()
                                .w(px(120.))
                                .h(px(44.))
                                .into_any_element(),
                        ),
                    }),
            )
        }
    }

    #[gpui_kit::test]
    fn send_flight_crosses_clip_without_moving_row(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let mut stage = None;
        let handle = cx.open_window(size(px(550.), px(500.)), |w, cx| {
            let view = cx.new(|_| Stage(residual(0.)));
            stage = Some(view.clone());
            Root::new(view, w, cx)
        });
        let stage = stage.unwrap();
        cx.run_until_parked();
        cx.update_window(handle.into(), |_, w, cx| {
            w.render_frame(cx);
            let row = w.find("row").bounds();
            let start = w.find("sent").bounds();
            assert_eq!(start.origin, point(px(52.), px(386.)));
            assert_eq!(row.size, start.size);
            for t in [0.25, 0.6, 1.] {
                stage.update(cx, |state, cx| {
                    state.0 = residual(t);
                    cx.notify();
                });
                w.render_frame(cx);
                assert_eq!(row, w.find("row").bounds());
                let pos = w.find("sent").bounds().origin;
                if t == 0.25 {
                    assert!(pos.x > start.left() && pos.x < row.left());
                    assert!(pos.y < start.top() && pos.y > row.top());
                } else if t == 0.6 {
                    assert!(pos.y < row.top() && pos.y > row.top() - px(5.));
                } else {
                    assert!((pos.y - row.top()).abs() < px(1.));
                }
            }
        })
        .unwrap();
    }
}
