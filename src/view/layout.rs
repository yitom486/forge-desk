use super::*;
use crate::preferences::Preferences;
use gpui_kit::base::{HandleEdge, InteractiveElementExt, resize_handle};
use std::cell::Cell;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum PanelSize {
    Sessions,
    Tools,
    Tree,
    Review,
    Terminal,
}

struct Resize {
    panel: PanelSize,
    origin: Cell<Pixels>,
    initial: Pixels,
}

impl PanelSize {
    fn stored(self, p: &Preferences) -> Option<u16> {
        match self {
            Self::Terminal => p.terminal_height,
            _ => p.widths[self as usize],
        }
    }
    fn set(self, p: &mut Preferences, value: Option<u16>) {
        match self {
            Self::Terminal => p.terminal_height = value,
            _ => p.widths[self as usize] = value,
        }
    }
    fn viewport(self, w: &Window) -> f32 {
        let size = w.viewport_size();
        if self == Self::Terminal {
            size.height.into()
        } else {
            size.width.into()
        }
    }
    fn pointer(self, position: Point<Pixels>) -> Pixels {
        if self == Self::Terminal {
            position.y
        } else {
            position.x
        }
    }
    fn limits(self, viewport: f32, occupied: f32) -> (f32, f32) {
        let (min, max, reserve) = match self {
            Self::Sessions => (188., 460., if occupied > 0. { 504. } else { 620. }),
            Self::Tools => (270., 860., 504.),
            Self::Tree => (210., 620., 420.),
            Self::Review => (188., 480., 360.),
            Self::Terminal => (158., 640., 380.),
        };
        (min, (viewport - occupied - reserve).clamp(min, max))
    }
    pub(super) fn extent(self, w: &Window, cx: &App, default: f32, occupied: Pixels) -> Pixels {
        let (min, max) = self.limits(self.viewport(w), occupied.into());
        let value = cx.try_global::<Preferences>().and_then(|p| self.stored(p));
        px(value.map(f32::from).unwrap_or(default).clamp(min, max))
    }
    pub(super) fn handle<V: Render>(
        self,
        extent: Pixels,
        occupied: Pixels,
        db: &Path,
        cx: &Context<V>,
    ) -> impl IntoElement {
        let reverse = matches!(self, Self::Tools | Self::Terminal);
        let edge = if reverse {
            HandleEdge::Leading
        } else {
            HandleEdge::Trailing
        };
        let db = db.to_path_buf();
        let file = db.clone();
        resize_handle(
            ("column", self as usize),
            if self == Self::Terminal {
                Axis::Vertical
            } else {
                Axis::Horizontal
            },
        )
        .inside(edge)
        .on_drag(
            Resize {
                panel: self,
                initial: extent,
                origin: Cell::default(),
            },
            move |drag, _, w, cx| {
                drag.origin.set(self.pointer(w.mouse_position()));
                let file = file.clone();
                cx.new(|cx| {
                    cx.on_release(move |_: &mut Empty, cx| {
                        cx.update_global::<Preferences, _>(|p, _| p.save(&file));
                    })
                    .detach();
                    Empty
                })
            },
        )
        .on_drag_move(cx.listener(move |_, e: &DragMoveEvent<Resize>, w, cx| {
            let drag = e.drag(cx);
            if drag.panel != self {
                return;
            }
            let delta = self.pointer(e.event.position) - drag.origin.get();
            let next = if reverse {
                drag.initial - delta
            } else {
                drag.initial + delta
            };
            let (min, max) = self.limits(self.viewport(w), occupied.into());
            let next = Some(f32::from(next).clamp(min, max).round() as u16);
            if self.stored(cx.global::<Preferences>()) != next {
                self.set(cx.global_mut::<Preferences>(), next);
                cx.notify();
            }
        }))
        .on_double_click(cx.listener(move |_, _, _, cx| {
            cx.update_global::<Preferences, _>(|p, _| {
                self.set(p, None);
                p.save(&db);
            });
            cx.notify();
        }))
    }
}

impl Desk {
    pub(super) fn sessions_visible(&self, w: &Window) -> bool {
        !self.dock.sidebar_hidden
            && (w.viewport_size().width >= px(1110.) || self.active_pane().is_none())
    }
    pub(super) fn toggle_sidebar(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let visible = self.sessions_visible(w);
        if !visible && w.viewport_size().width < px(1110.) {
            self.dock.hide();
        }
        self.dock.sidebar_hidden = visible;
        if visible && self.transcript_visible() {
            self.input.update(cx, |i, cx| i.focus(w, cx));
        }
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::PanelSize;
    #[test]
    fn pinned_columns_leave_a_readable_chat() {
        for w in [1110., 1250., 1440., 1920.] {
            let left = PanelSize::Sessions.limits(w, 270.).1;
            let right = PanelSize::Tools.limits(w, left).1;
            assert!(w - left - right >= 504.);
        }
    }
}
