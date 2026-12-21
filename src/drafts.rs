//! Window-local text or an explicit on-disk backup, never an execution queue.
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

#[derive(Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct Drafts(BTreeMap<PathBuf, BTreeMap<String, String>>);

pub struct Row<'a> {
    pub id: &'a str,
    pub title: &'a str,
    pub draft: bool,
}

impl Drafts {
    #[cfg(any(feature = "dev-reload", all(windows, target_arch = "x86_64")))]
    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn get(&self, root: &Path, id: &str) -> &str {
        self.0
            .get(root)
            .and_then(|m| m.get(id))
            .map_or("", String::as_str)
    }

    pub fn put(&mut self, root: &Path, id: &str, text: String) {
        if text.is_empty() {
            self.take(root, id);
        } else {
            self.0
                .entry(root.to_owned())
                .or_default()
                .insert(id.into(), text);
        }
    }

    pub fn take(&mut self, root: &Path, id: &str) -> Option<String> {
        let items = self.0.get_mut(root)?;
        let draft = items.remove(id);
        if items.is_empty() {
            self.0.remove(root);
        }
        draft
    }

    pub fn merge_missing(&mut self, other: &Self) {
        for (root, topics) in &other.0 {
            for (id, text) in topics {
                if self.get(root, id).is_empty() {
                    self.put(root, id, text.clone());
                }
            }
        }
    }

    pub fn count(&self, root: &Path) -> usize {
        self.0.get(root).map_or(0, BTreeMap::len)
    }

    pub fn rows<'a>(&'a self, root: &Path, sessions: &'a [(String, String)]) -> Vec<Row<'a>> {
        let drafts = self.0.get(root);
        let mut rows = Vec::new();
        if let Some(drafts) = drafts {
            for (id, text) in drafts.iter().rev() {
                let title = sessions
                    .iter()
                    .find(|(sid, _)| sid == id)
                    .map(|(_, title)| title.as_str())
                    .unwrap_or_else(|| text.trim().lines().next().unwrap_or("新对话"));
                rows.push(Row {
                    id,
                    title,
                    draft: true,
                });
            }
        }
        rows.extend(
            sessions
                .iter()
                .filter(|(id, _)| !drafts.is_some_and(|d| d.contains_key(id)))
                .map(|(id, title)| Row {
                    id,
                    title,
                    draft: false,
                }),
        );
        rows
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn drafts_are_scoped_and_consumed_only_by_their_own_topic() {
        let mut drafts = Drafts::default();
        let a = Path::new("repo");
        let b = Path::new("other");
        drafts.put(a, "1", "  第一行\n第二行  ".into());
        drafts.put(b, "1", "other".into());
        drafts.put(a, "2", "".into());
        assert_eq!(drafts.count(a), 1);
        assert_eq!(drafts.take(a, "2"), None);
        assert_eq!(drafts.take(a, "1").unwrap(), "  第一行\n第二行  ");
        assert_eq!(drafts.take(a, "1"), None);
        assert_eq!(drafts.count(a), 0);
        assert_eq!(drafts.take(b, "1").unwrap(), "other");
    }

    #[test]
    fn unsent_topics_are_visible_without_duplicating_history() {
        let mut drafts = Drafts::default();
        let root = Path::new("repo");
        drafts.put(root, "3", "draft\nbody".into());
        drafts.put(root, "1", "follow up".into());
        let history = [("2".into(), "second".into()), ("1".into(), "first".into())];
        let rows = drafts.rows(root, &history);
        assert_eq!(
            rows.iter()
                .map(|r| (r.id, r.title, r.draft))
                .collect::<Vec<_>>(),
            [
                ("3", "draft", true),
                ("1", "first", true),
                ("2", "second", false)
            ]
        );
    }
}
