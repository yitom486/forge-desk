//! Explicit UI interaction state machines:
//! - [`ActiveSurface`]: single source of truth for which full-pane surface owns the main column.
//! - [`EscapeLayer`] / [`ShortcutAction`]: deterministic shortcut and Escape dismissal ordering.
//! - [`FrameBudget`]: bounded `800 µs` per-frame stream ingestion slice so event bursts never
//!   starve input or scrolling.

use std::time::{Duration, Instant};

use super::Panel;

/// Target per-frame budget for draining queued agent stream updates without dropping frames.
pub(crate) const STREAM_SLICE_BUDGET: Duration = Duration::from_micros(800);

/// Maximum UTF-8 byte chunk ingested from an active stream in one frame when pacing/slicing.
/// Keeps `AnswerParts::extend` and `TextViewState::push_str` bounded under sudden bursts.
pub(crate) const MAX_FRAME_TEXT_BYTES: usize = 16 * 1024;

/// Quiet window after the most recent manual scroll event during which non-critical background
/// work (disk draft backups, cross-window session reloads) defers off active scroll frames.
pub(crate) const SCROLL_QUIET_WINDOW: Duration = Duration::from_millis(180);

/// Which exclusive surface currently occupies the main workspace column.
///
/// Priority order (highest to lowest): `Form > Review > Agents > Workspace > Transcript`.
/// Rendering through this enum guarantees two full-pane surfaces never stack simultaneously.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ActiveSurface {
    Form,
    Review,
    Agents(Panel),
    Workspace,
    Transcript,
}

impl ActiveSurface {
    pub(crate) fn resolve(
        has_form: bool,
        has_review: bool,
        agents_panel: Option<Panel>,
        workspace_panel: bool,
    ) -> Self {
        if has_form {
            Self::Form
        } else if has_review {
            Self::Review
        } else if let Some(panel) = agents_panel {
            Self::Agents(panel)
        } else if workspace_panel {
            Self::Workspace
        } else {
            Self::Transcript
        }
    }

    #[inline]
    pub(crate) fn is_transcript(self) -> bool {
        self == Self::Transcript
    }
}

/// Ordered dismissible layers popped by the `Escape` key from innermost to outermost.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EscapeLayer {
    Rename,
    HistoryFilter,
    Find,
    WorkspacePanel,
    AgentsPanel,
    ReviewPanel,
}

/// Pure snapshot of the inputs needed to classify a window-level keystroke.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct KeyContext {
    pub(crate) has_workspace: bool,
    pub(crate) can_find: bool,
    pub(crate) rename_open: bool,
    pub(crate) history_filtering: bool,
    pub(crate) find_open: bool,
    pub(crate) surface: ActiveSurface,
}

/// Deterministic command resolved from a window-level keystroke.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ShortcutAction {
    NewSession { separate_window: bool },
    ToggleSidebar,
    TogglePane,
    Terminal,
    NewTerminal,
    FocusDraft,
    OpenProject,
    Switcher,
    HistoryFullSearch,
    ProjectTextSearch,
    OpenFind,
    Dismiss(EscapeLayer),
}

/// Resolves a window-level shortcut or Escape dismissal deterministically.
///
/// Escape priority:
/// `Rename -> HistoryFilter -> Find -> WorkspacePanel -> AgentsPanel -> ReviewPanel`.
/// Blocking agent forms (`ActiveSurface::Form`) are intentionally not dismissed by bare Escape
/// so users do not accidentally cancel an in-flight elicitation.
pub(crate) fn resolve_shortcut(
    key: &str,
    command: bool,
    shift: bool,
    ctx: KeyContext,
) -> Option<ShortcutAction> {
    if command {
        return match key {
            "b" if !shift => Some(ShortcutAction::ToggleSidebar),
            "b" if ctx.has_workspace && ctx.surface == ActiveSurface::Transcript => {
                Some(ShortcutAction::TogglePane)
            }
            "`" | "backtick" if ctx.has_workspace && ctx.surface == ActiveSurface::Transcript => {
                Some(if shift {
                    ShortcutAction::NewTerminal
                } else {
                    ShortcutAction::Terminal
                })
            }
            "l" if !shift && ctx.surface == ActiveSurface::Transcript => {
                Some(ShortcutAction::FocusDraft)
            }
            "n" => Some(ShortcutAction::NewSession {
                separate_window: shift,
            }),
            "p" if shift && ctx.has_workspace => Some(ShortcutAction::Switcher),
            "p" if !shift && ctx.has_workspace => Some(ShortcutAction::OpenProject),
            "k" if ctx.has_workspace => Some(ShortcutAction::HistoryFullSearch),
            "f" if shift && ctx.has_workspace => Some(ShortcutAction::ProjectTextSearch),
            "f" if !shift && ctx.can_find => Some(ShortcutAction::OpenFind),
            _ => None,
        };
    }

    if key == "escape" {
        if ctx.rename_open {
            return Some(ShortcutAction::Dismiss(EscapeLayer::Rename));
        }
        if ctx.history_filtering {
            return Some(ShortcutAction::Dismiss(EscapeLayer::HistoryFilter));
        }
        if ctx.can_find && ctx.find_open {
            return Some(ShortcutAction::Dismiss(EscapeLayer::Find));
        }
        return match ctx.surface {
            ActiveSurface::Workspace => Some(ShortcutAction::Dismiss(EscapeLayer::WorkspacePanel)),
            ActiveSurface::Agents(_) => Some(ShortcutAction::Dismiss(EscapeLayer::AgentsPanel)),
            ActiveSurface::Review => Some(ShortcutAction::Dismiss(EscapeLayer::ReviewPanel)),
            ActiveSurface::Form | ActiveSurface::Transcript => None,
        };
    }

    None
}

/// Explicit per-frame time budget tracker for bounded stream consumption.
#[derive(Clone, Copy, Debug)]
pub(crate) struct FrameBudget {
    started_at: Instant,
    limit: Duration,
    items: usize,
}

impl FrameBudget {
    pub(crate) fn start() -> Self {
        Self::with_limit(STREAM_SLICE_BUDGET)
    }

    pub(crate) fn with_limit(limit: Duration) -> Self {
        Self {
            started_at: Instant::now(),
            limit,
            items: 0,
        }
    }

    #[inline]
    pub(crate) fn note_item(&mut self) {
        self.items += 1;
    }

    /// Always allows at least one item to make forward progress before enforcing the time cap.
    #[inline]
    pub(crate) fn exhausted(&self) -> bool {
        self.items >= 1 && self.started_at.elapsed() >= self.limit
    }
}

/// End of a bounded UTF-8 prefix. The owner advances an offset instead of
/// moving the entire unconsumed tail on each 16 KiB slice.
pub(crate) fn utf8_prefix_len(buf: &str, max_bytes: usize) -> usize {
    if buf.len() <= max_bytes || max_bytes == 0 {
        return buf.len();
    }
    let mut split = max_bytes.min(buf.len());
    while split > 0 && !buf.is_char_boundary(split) {
        split -= 1;
    }
    // Prefer ending cleanly at a nearby newline so Markdown line boundaries stay intact.
    let window_start = buf.ceil_char_boundary(split.saturating_sub(256));
    if let Some(rel) = buf[window_start..split].rfind('\n') {
        let candidate = window_start + rel + 1;
        if candidate > 0 {
            split = candidate;
        }
    }
    if split == 0 {
        // A single multibyte char exceeded `max_bytes`; make guaranteed forward progress.
        split = buf.char_indices().nth(1).map_or(buf.len(), |(idx, _)| idx);
    }
    split
}

#[cfg(test)]
mod tests {
    use super::{
        ActiveSurface, EscapeLayer, FrameBudget, KeyContext, ShortcutAction, resolve_shortcut,
        utf8_prefix_len,
    };
    use crate::view::Panel;
    use std::time::Duration;

    #[test]
    fn active_surface_enforces_strict_precedence() {
        assert_eq!(
            ActiveSurface::resolve(true, true, Some(Panel::Agents), true),
            ActiveSurface::Form
        );
        assert_eq!(
            ActiveSurface::resolve(false, true, Some(Panel::Agents), true),
            ActiveSurface::Review
        );
        assert_eq!(
            ActiveSurface::resolve(false, false, Some(Panel::Settings), true),
            ActiveSurface::Agents(Panel::Settings)
        );
        assert_eq!(
            ActiveSurface::resolve(false, false, None, true),
            ActiveSurface::Workspace
        );
        assert_eq!(
            ActiveSurface::resolve(false, false, None, false),
            ActiveSurface::Transcript
        );
    }

    #[test]
    fn escape_dismisses_innermost_layer_and_never_drops_active_form() {
        let base = KeyContext {
            has_workspace: true,
            can_find: true,
            rename_open: false,
            history_filtering: false,
            find_open: false,
            surface: ActiveSurface::Transcript,
        };
        assert_eq!(
            resolve_shortcut(
                "escape",
                false,
                false,
                KeyContext {
                    rename_open: true,
                    history_filtering: true,
                    find_open: true,
                    surface: ActiveSurface::Workspace,
                    ..base
                }
            ),
            Some(ShortcutAction::Dismiss(EscapeLayer::Rename))
        );
        assert_eq!(
            resolve_shortcut(
                "escape",
                false,
                false,
                KeyContext {
                    history_filtering: true,
                    find_open: true,
                    ..base
                }
            ),
            Some(ShortcutAction::Dismiss(EscapeLayer::HistoryFilter))
        );
        assert_eq!(
            resolve_shortcut(
                "escape",
                false,
                false,
                KeyContext {
                    find_open: true,
                    ..base
                }
            ),
            Some(ShortcutAction::Dismiss(EscapeLayer::Find))
        );
        assert_eq!(
            resolve_shortcut(
                "escape",
                false,
                false,
                KeyContext {
                    surface: ActiveSurface::Agents(Panel::Agents),
                    ..base
                }
            ),
            Some(ShortcutAction::Dismiss(EscapeLayer::AgentsPanel))
        );
        assert_eq!(
            resolve_shortcut(
                "escape",
                false,
                false,
                KeyContext {
                    surface: ActiveSurface::Review,
                    ..base
                }
            ),
            Some(ShortcutAction::Dismiss(EscapeLayer::ReviewPanel))
        );
        assert_eq!(
            resolve_shortcut(
                "escape",
                false,
                false,
                KeyContext {
                    surface: ActiveSurface::Form,
                    ..base
                }
            ),
            None
        );
    }

    #[test]
    fn large_multibyte_batches_round_trip_at_production_limit() {
        for text in ["中".repeat(6000), "🙂中文abc".repeat(5000)] {
            let mut buf = text.clone();
            let mut result = String::new();
            while !buf.is_empty() {
                let n = utf8_prefix_len(&buf, super::MAX_FRAME_TEXT_BYTES);
                let chunk = buf.drain(..n).collect::<String>();
                assert!(!chunk.is_empty() && chunk.len() <= super::MAX_FRAME_TEXT_BYTES);
                result.push_str(&chunk);
            }
            assert_eq!(result, text);
        }
    }

    #[test]
    fn bounded_utf8_prefix_preserves_multibyte_chars_and_prefers_newlines() {
        let mut buf = "第一行🙂\n第二行测试\n第三行".to_owned();
        let expected = buf.clone();
        let mut rebuilt = String::new();
        let mut steps = 0;
        loop {
            let n = utf8_prefix_len(&buf, 12);
            let chunk = buf.drain(..n).collect::<String>();
            let more = !buf.is_empty();
            assert!(!chunk.is_empty());
            rebuilt.push_str(&chunk);
            steps += 1;
            if !more {
                break;
            }
        }
        assert!(steps >= 2);
        assert_eq!(rebuilt, expected);
        assert!(buf.is_empty());
    }

    #[test]
    fn frame_budget_always_permits_first_item_before_exhausting() {
        let mut budget = FrameBudget::with_limit(Duration::ZERO);
        assert!(!budget.exhausted());
        budget.note_item();
        assert!(budget.exhausted());
    }
}
