//! Isolated native replay. No agents, user database, or simulated OS input.
use super::*;
use gpui_kit::InputEvent as _;
use std::io::Write;

pub(super) fn run() -> anyhow::Result<()> {
    let scratch = tempfile::tempdir()?;
    let base = scratch.path().to_owned();
    let report = std::fs::File::create_new(
        std::env::args_os()
            .nth(2)
            .ok_or_else(|| anyhow::anyhow!("provide a new output file"))?,
    )?;
    let app = gpui_kit::application().with_assets(gpui_kit::assets::Assets);
    app.run(move |cx| {
        gpui_kit::init(cx);
        let mut prefs = Preferences::load(&base.join("sessions.sqlite"));
        prefs.direct_wheel = std::env::args_os().any(|s| s == "--direct");
        cx.set_global(prefs);
        view::theme::install(cx);
        cx.set_global(Library::default());
        cx.set_global(view::Tasks::default());
        let db = base.join("sessions.sqlite");
        gpui_kit::open_window(window_options("ForgeDesk", cx), cx, move |w, cx| {
            let desk = cx.new(|cx| Desk::new(db, None, w, cx));
            w.set_debug_frame_overlay_mode(DebugFrameOverlayMode::Hidden);
            w.activate_window();
            desk.update(cx, |s, cx| {
                s.workspace = Some(Workspace::open(&base).unwrap());
                s.reading.segments.disabled = std::env::args_os().any(|s| s == "--uncached");
                let blocks = (0..150)
                    .map(|i| format!(
                        "### {i} · 手动滚动测试\n\n一段中文和 **Markdown**，包含命令与表格。\n\n```rust\nfn example_{i}() {{ println!(\"test\"); }}\n```\n\n|项目|指标|\n|---|---|\n|帧间隔|ms|\n\n"
                    ))
                    .collect::<Vec<_>>();
                let batch = if std::env::args_os().any(|s| s == "--multi") { 3 } else { blocks.len() };
                let turns: Vec<_> = blocks.chunks(batch).enumerate().map(|(i, chunk)| turnforge::Turn {
                    request: format!("benchmark-{i}"),
                    input: format!("滚轮回放 {i}"),
                    output: chunk.concat(),
                    images: vec![],
                    audio: vec![],
                }).collect();
                let parts = turns.iter().map(|turn| view::AnswerParts::from_source(&turn.output)).collect();
                s.data.total_turns = turns.len();
                s.data.turns = std::sync::Arc::new(turns);
                s.reading.references = view::Reading::index_references(&s.data.turns);
                s.restore_rows(0, parts, true);
                s.transcript_list.set_follow_mode(FollowMode::Tail);
                cx.notify();
            });
            let flag = |name: &str| std::env::args_os().any(|s| s == name);
            step(w, desk.clone(), 0, Replay {
                report, last: None, moved: 0, active: true, sent: 0, start: None,
                jitter: flag("--jitter"), timed: flag("--timed"),
                stride: if flag("--fast") {20.} else {3.},
            });
            desk
        }).detach();
    });
    Ok(())
}

struct Replay {
    report: std::fs::File,
    last: Option<Pixels>,
    moved: usize,
    active: bool,
    sent: usize,
    start: Option<(std::time::Instant, FrameDurationSnapshot)>,
    jitter: bool,
    timed: bool,
    stride: f32,
}

fn step(w: &mut Window, desk: Entity<Desk>, frame: usize, mut run: Replay) {
    w.on_next_frame(move |w, cx| {
        let list = desk.read(cx).transcript_list.clone();
        let offset = list.scroll_px_offset_for_scrollbar().y;
        let mut position = list.viewport_bounds().center();
        if run.jitter && frame % 2 == 1 {
            position.x += px(1.);
        }
        if frame == 15 || (run.jitter && frame >= 20 && run.sent < 30) {
            w.dispatch_event(
                MouseMoveEvent {
                    position,
                    pressed_button: None,
                    modifiers: w.modifiers(),
                }
                .to_platform_input(),
                cx,
            );
        }
        if frame < 20 {
            step(w, desk, frame + 1, run);
            return;
        }
        let (start, before) = run
            .start
            .get_or_insert_with(|| (std::time::Instant::now(), w.frame_duration_snapshot()));
        let elapsed = start.elapsed();
        run.active &= w.is_window_active() && w.is_visible();
        if run.last.replace(offset).is_some_and(|old| old != offset) {
            run.moved += 1;
        }
        // Timed input keeps the same 15 notches/s even when Windows changes cadence.
        let due = if run.timed {
            elapsed.as_secs_f64() * 15. >= run.sent as f64
        } else {
            (frame - 20).is_multiple_of(8)
        };
        if run.sent < 30 && due {
            let lines = if run.sent < 15 {
                run.stride
            } else {
                -run.stride
            };
            run.sent += 1;
            w.dispatch_event(
                ScrollEvent {
                    position,
                    delta: ScrollDelta::Lines(point(0., lines)),
                    ..Default::default()
                }
                .to_platform_input(),
                cx,
            );
        }
        let done = if run.timed {
            run.sent == 30 && elapsed >= Duration::from_millis(2050)
        } else {
            frame == 285
        };
        if done {
            let report = &mut run.report;
            let mut snap = w.frame_duration_snapshot();
            snap.draw_duration_histogram
                .subtract(&before.draw_duration_histogram)
                .unwrap();
            snap.present_interval_histogram
                .subtract(&before.present_interval_histogram)
                .unwrap();
            let cache = &desk.read(cx).reading.segments;
            let _ = writeln!(
                report,
                "turns={} rows={} hits={} misses={} cache={}",
                desk.read(cx).data.total_turns,
                list.item_count(),
                cache.hits.get(),
                cache.misses.get(),
                !cache.disabled
            );
            let _ = writeln!(
                report,
                "display={:?} active={} moved={} range={:?}",
                w.refresh_interval(cx),
                run.active,
                run.moved,
                list.max_offset_for_scrollbar().y
            );
            if let Some(period) = w.refresh_interval(cx) {
                let intervals = &snap.present_interval_histogram;
                let late = intervals.len()
                    - intervals.count_between(0, (period.as_nanos() * 3 / 2) as u64);
                let _ = writeln!(
                    report,
                    "mean_present_fps={:.1} intervals_over_1.5_refresh={}/{}",
                    1e9 / intervals.mean(),
                    late,
                    intervals.len()
                );
            }
            for (name, h) in [
                ("draw", snap.draw_duration_histogram),
                ("present", snap.present_interval_histogram),
            ] {
                let _ = writeln!(
                    report,
                    "{} samples={} p50/p95/p99 ms={:?}",
                    name,
                    h.len(),
                    [0.5, 0.95, 0.99].map(|p| h.value_at_quantile(p) as f64 / 1e6)
                );
            }
            cx.quit();
            return;
        }
        step(w, desk, frame + 1, run);
    });
}
