//! Format TurnForge’s scoped, completed-turn matches for the sidebar and switcher.
use super::*;
use std::{collections::HashMap, sync::Arc};

#[derive(Default)]
pub(crate) struct History {
    pub collapsed: bool,
    pub collapsed_workspaces: std::collections::HashSet<PathBuf>,
    pub searching: bool,
    pub archived: bool,
    pub full: bool,
    pub hits: HashMap<String, String>,
    pub status: Option<&'static str>,
    pub locate: bool,
    token: Arc<()>,
}

pub(super) fn scan(
    db: &Path,
    ws: &Workspace,
    query: &str,
    cancelled: impl Fn() -> bool,
) -> anyhow::Result<HashMap<String, String>> {
    let mut hits = HashMap::new();
    if cancelled() {
        return Ok(hits);
    }
    let pattern = conversation::pattern(query)?;
    let store = turnforge::Harness::open(db)?;
    for hit in store.search_history(&ws.scope, "local", turnforge::Channel::Topic, query)? {
        if cancelled() {
            break;
        }
        for (kind, text) in [("问", hit.input), ("答", hit.output)] {
            if let Some(found) = pattern.find(&text) {
                let start = text[..found.start()]
                    .char_indices()
                    .rev()
                    .nth(7)
                    .map_or(0, |(i, _)| i);
                let excerpt: String = text[start..].chars().take(65).collect();
                hits.insert(
                    hit.name,
                    format!(
                        "第{}轮 · {kind}  {}{}",
                        hit.ordinal,
                        if start == 0 { "" } else { "…" },
                        excerpt.replace(['\n', '\r', '\t'], " ")
                    ),
                );
                break;
            }
        }
    }
    Ok(hits)
}

impl Desk {
    pub(crate) fn search_history(&mut self, cx: &mut Context<Self>) {
        self.history.token = Arc::new(());
        self.history.status = None;
        self.history.hits.clear();
        self.notify_sidebar(cx);
        if !self.history.full {
            return;
        }
        let Some(ws) = self.workspace.clone() else {
            return;
        };
        let query = self.session_filter.read(cx).value().trim().to_owned();
        if query.is_empty() {
            return;
        }
        if query.len() > conversation::MAX_QUERY_BYTES {
            self.history.status = Some("查找内容过长");
            return;
        }
        self.history.status = Some("查找本项目会话…");
        let db = self.db.clone();
        let token = Arc::downgrade(&self.history.token);
        let delay = cx.background_executor().timer(Duration::from_millis(65));
        let task = cx.background_spawn(async move {
            delay.await;
            if token.strong_count() == 0 {
                return None;
            }
            let hits = scan(&db, &ws, &query, || token.strong_count() == 0);
            Some((token, hits))
        });
        cx.spawn(async move |this, cx| {
            let Some((token, hits)) = task.await else {
                return;
            };
            let _ = this.update(cx, |s, cx| {
                if token.strong_count() == 0 {
                    return;
                }
                match hits {
                    Ok(hits) => {
                        s.history.hits = hits;
                        s.history.status = None;
                    }
                    Err(_) => s.history.status = Some("读取会话失败，请重试"),
                }
                s.notify_sidebar(cx);
            });
        })
        .detach();
    }

    pub(super) fn close_history_search(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.history.searching = false;
        self.history.full = false;
        self.session_filter
            .update(cx, |i, cx| i.set_value("", w, cx));
        self.input.update(cx, |i, cx| i.focus(w, cx));
        self.search_history(cx);
    }

    pub(super) fn history_mode(&mut self, full: bool, w: &mut Window, cx: &mut Context<Self>) {
        self.history.collapsed = false;
        if let Some(ws) = &self.workspace {
            self.history.collapsed_workspaces.remove(&ws.root);
        }
        self.history.searching = true;
        self.history.full = full;
        self.session_filter.update(cx, |i, cx| {
            i.set_placeholder(
                if full {
                    "查找提问或回复"
                } else {
                    "筛选标题或智能体"
                },
                w,
                cx,
            );
            i.focus(w, cx);
            i.select_all(w, cx);
        });
        self.search_history(cx);
    }
}

#[cfg(test)]
mod tests {
    use super::scan;
    use crate::store::Workspace;
    use turnforge::{Harness, Start};
    #[test]
    fn search_is_scoped_to_completed_text_and_does_not_consume_queue() {
        let dir = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();
        let db = dir.path().join("data.sqlite");
        let ws = Workspace::open(dir.path()).unwrap();
        let other = Workspace::open(second.path()).unwrap();
        let mut h = Harness::open(&db).unwrap();
        for (w, topic, input, output) in [
            (&ws, "one", "first", "结果 RUST[.]"),
            (&ws, "two", "rust[.]", "ok"),
            (&other, "three", "rust[.]", "other"),
        ] {
            let Start::Ready { ticket, .. } = h
                .begin(&w.key(topic), "codex-app-server", topic, input)
                .unwrap()
            else {
                panic!()
            };
            h.bind(&ticket, topic).unwrap();
            h.complete(&ticket, output).unwrap();
        }
        h.enqueue(&ws.key("queue"), "codex-app-server", "later", "rust[.]")
            .unwrap();
        let hits = scan(&db, &ws, "rust[.]", || false).unwrap();
        assert_eq!(hits.len(), 2);
        assert!(hits["one"].contains("答") && hits["two"].contains("问"));
        assert!(scan(&db, &ws, "rust[.]", || true).unwrap().is_empty());
        assert_eq!(ws.load(&db, "queue").unwrap().queued, ["later"]);
    }
}
