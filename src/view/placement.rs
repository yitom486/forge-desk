//! Restore desk geometry independently of the manual, per-project session groups.
use super::*;
use crate::{library::scope, preferences::Placement};

struct Pending {
    _save: Task<()>,
}
impl Global for Pending {}

pub(crate) fn schedule(db: &Path, cx: &mut App) {
    if !cx.global::<Preferences>().restore_windows {
        return;
    }
    let db = db.to_owned();
    // Moving a window can produce hundreds of events. Sample all desks only after settling.
    let save = cx.spawn(async move |cx| {
        cx.background_executor()
            .timer(Duration::from_millis(420))
            .await;
        cx.update(|cx| save_layout(&db, cx));
    });
    cx.set_global(Pending { _save: save });
}

pub(super) fn save_layout(db: &Path, cx: &mut App) {
    let prefs = cx.global::<Preferences>();
    if !prefs.remember || !prefs.restore_windows {
        return;
    }
    let windows: Vec<_> = windows::<Desk>(cx).collect();
    let mut layout = Vec::new();
    for (handle, view) in windows {
        let Some((bounds, focused)) = handle
            .update(cx, |_, w, _| (w.window_bounds(), w.is_window_active()))
            .ok()
        else {
            continue;
        };
        let s = view.read(cx);
        // Wait for session titles to arrive before deciding whether a topic is durable.
        if s.loading {
            return;
        }
        let Some(ws) = &s.workspace else { continue };
        if !cx.global::<Preferences>().recent.contains(&ws.root) {
            continue;
        }
        let library = cx.global::<Library>();
        let known = s
            .data
            .sessions
            .iter()
            .any(|(topic, _)| topic == &s.selected)
            || library
                .labels(&ws.root)
                .and_then(|labels| labels.get(&s.selected))
                .is_some_and(|l| l.created);
        let topic = (known && !library.archived(&ws.root, &s.selected)).then(|| s.selected.clone());
        let b = bounds.get_bounds();
        let value = Placement {
            project: scope(&ws.root),
            topic,
            rect: [b.left(), b.top(), b.size.width, b.size.height]
                .map(|x| f32::from(x).round() as i32),
            maximized: matches!(bounds, WindowBounds::Maximized(_)),
        };
        if focused {
            layout.insert(0, value);
        } else {
            layout.push(value);
        }
    }
    layout.truncate(8);
    if layout.is_empty() || layout == cx.global::<Preferences>().layout {
        return;
    }
    cx.update_global::<Preferences, _>(|p, _| {
        p.layout = layout;
        p.save(db);
    });
}

type RestoredWindow = (PathBuf, Option<String>, Option<WindowBounds>);
pub(crate) fn restore(cx: &App) -> Vec<RestoredWindow> {
    let Some(prefs) = cx.try_global::<Preferences>() else {
        return vec![];
    };
    if !prefs.restore_windows || !prefs.remember {
        return vec![];
    }
    let displays: Vec<_> = cx.displays().iter().map(|d| d.bounds()).collect();
    prefs
        .layout
        .iter()
        .take(8)
        .filter_map(|item| {
            let root = prefs.recent.iter().find(|p| scope(p) == item.project)?;
            if !root.is_dir()
                || item.topic.as_ref().is_some_and(|t| {
                    t.is_empty() || t.len() > 512 || cx.global::<Library>().archived(root, t)
                })
            {
                return None;
            }
            Some((root.clone(), item.topic.clone(), fit(item, &displays)))
        })
        .collect()
}

fn fit(item: &Placement, displays: &[Bounds<Pixels>]) -> Option<WindowBounds> {
    let [x, y, width, height] = item.rect.map(|n| px(n as f32));
    let origin = point(x, y);
    // If the monitor was unplugged, let the default centered placement take over.
    let display = displays.iter().find(|screen| screen.contains(&origin))?;
    let width = width.max(px(870.)).min(display.size.width);
    let height = height.max(px(630.)).min(display.size.height);
    let bounds = Bounds::new(
        point(
            x.min(display.right() - width),
            y.min(display.bottom() - height),
        ),
        size(width, height),
    );
    Some(if item.maximized {
        WindowBounds::Maximized(bounds)
    } else {
        WindowBounds::Windowed(bounds)
    })
}

#[cfg(test)]
mod tests {
    use super::{Bounds, Placement, WindowBounds, fit, point, px, size};
    #[test]
    fn restored_geometry_fits_remaining_displays() {
        let mut p = Placement {
            project: String::new(),
            topic: None,
            rect: [1920, 0, 1400, 900],
            maximized: true,
        };
        let screens = [Bounds::new(
            point(px(0.), px(0.)),
            size(px(1280.), px(720.)),
        )];
        assert_eq!(fit(&p, &screens), None);
        p.rect = [900, 510, 1800, 900];
        assert_eq!(fit(&p, &screens), Some(WindowBounds::Maximized(screens[0])));
    }
}
