//! Parsed Markdown belongs to the conversation, not the lifetime of a GPUI row.
use super::{App, AppContext, Entity, TextViewState};
use std::{cell::RefCell, collections::VecDeque};

const MAX_ROWS: usize = 48;
const MAX_SOURCE_BYTES: usize = 512 * 1024;

struct Entry {
    request: String,
    start: usize,
    source: String,
    state: Entity<TextViewState>,
}

#[derive(Default)]
pub(crate) struct Segments {
    entries: RefCell<VecDeque<Entry>>,
    #[cfg(feature = "frame-profiler")]
    pub(crate) hits: std::cell::Cell<usize>,
    #[cfg(feature = "frame-profiler")]
    pub(crate) misses: std::cell::Cell<usize>,
    #[cfg(feature = "frame-profiler")]
    pub(crate) disabled: bool,
}

impl Segments {
    pub(in crate::view) fn trim(&self, keep: usize) {
        self.entries.borrow_mut().truncate(keep);
    }

    /// Adopts an already-parsed [`TextViewState`] (for example a live streaming
    /// tail that just froze at a cut boundary) so the next frame reuses its
    /// AST and syntax-highlight caches without reparsing.
    pub(super) fn insert(
        &self,
        request: &str,
        start: usize,
        source: &str,
        state: Entity<TextViewState>,
    ) {
        #[cfg(feature = "frame-profiler")]
        if self.disabled {
            return;
        }
        if request.is_empty() || source.len() > MAX_SOURCE_BYTES {
            return;
        }
        let mut entries = self.entries.borrow_mut();
        if let Some(index) = entries
            .iter()
            .position(|e| e.start == start && e.request == request)
        {
            entries.remove(index);
        }
        let mut bytes = source.len() + entries.iter().map(|e| e.source.len()).sum::<usize>();
        while entries.len() >= MAX_ROWS || bytes > MAX_SOURCE_BYTES {
            let Some(dropped) = entries.pop_back() else {
                break;
            };
            bytes -= dropped.source.len();
        }
        entries.push_front(Entry {
            request: request.into(),
            start,
            source: source.into(),
            state,
        });
    }

    pub(in crate::view) fn get(
        &self,
        request: &str,
        start: usize,
        source: &str,
        cx: &mut App,
    ) -> Option<Entity<TextViewState>> {
        #[cfg(feature = "frame-profiler")]
        if self.disabled {
            return None;
        }
        if request.is_empty() || source.len() > MAX_SOURCE_BYTES {
            return None;
        }
        let mut entries = self.entries.borrow_mut();
        if let Some(index) = entries
            .iter()
            .position(|e| e.start == start && e.request == request)
        {
            let entry = entries.remove(index)?;
            // A replaced history suffix or a changed fence prefix can reuse a byte offset.
            if entry.source == source {
                #[cfg(feature = "frame-profiler")]
                self.hits.set(self.hits.get() + 1);
                let state = entry.state.clone();
                entries.push_front(entry);
                return Some(state);
            }
        }
        #[cfg(feature = "frame-profiler")]
        self.misses.set(self.misses.get() + 1);
        let state = cx.new(|cx| TextViewState::markdown(source, cx));
        let mut bytes = source.len() + entries.iter().map(|e| e.source.len()).sum::<usize>();
        while entries.len() >= MAX_ROWS || bytes > MAX_SOURCE_BYTES {
            bytes -= entries.pop_back()?.source.len();
        }
        entries.push_front(Entry {
            request: request.into(),
            start,
            source: source.into(),
            state: state.clone(),
        });
        Some(state)
    }
}

#[cfg(all(test, feature = "ui-tests"))]
mod tests {
    use super::{AppContext, MAX_ROWS, MAX_SOURCE_BYTES, Segments, TextViewState};

    #[gpui_kit::test]
    fn history_cache_validates_text_and_evicts_least_recent_rows(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            let cache = Segments::default();
            let first = cache.get("one", 0, "first", cx).unwrap();
            let second = cache.get("one", 1, "second", cx).unwrap();
            for n in 2..MAX_ROWS {
                cache.get("one", n, "other", cx).unwrap();
            }
            assert_eq!(cache.get("one", 0, "first", cx).unwrap(), first);
            cache.get("two", 0, "first", cx).unwrap();
            assert_ne!(cache.get("one", 1, "second", cx).unwrap(), second);
            assert_ne!(cache.get("one", 0, "edited", cx).unwrap(), first);
            assert!(
                cache
                    .get("huge", 0, &"x".repeat(MAX_SOURCE_BYTES + 1), cx)
                    .is_none()
            );
            cache.trim(0);
            assert!(cache.entries.borrow().is_empty());

            let adopted = cx.new(|cx| TextViewState::markdown("adopted", cx));
            cache.insert("live", 0, "adopted", adopted.clone());
            assert_eq!(cache.get("live", 0, "adopted", cx).unwrap(), adopted);
            let replacement = cx.new(|cx| TextViewState::markdown("updated", cx));
            cache.insert("live", 0, "updated", replacement.clone());
            assert_eq!(cache.get("live", 0, "updated", cx).unwrap(), replacement);
            assert_ne!(cache.get("live", 0, "different", cx).unwrap(), replacement);
        });
    }
}
