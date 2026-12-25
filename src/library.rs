//! Local-only decorations and optional text backups. No execution records.
use crate::drafts::Drafts;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, io::Write, path::Path};

fn is_zero(v: &u64) -> bool {
    *v == 0
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Unread {
    Reply,
    Failed,
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Label {
    // A confirmed session exists locally before TurnForge has a first turn.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub created: bool,
    pub title: String,
    pub pinned: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub archived: bool,
    // Wall-clock millisecond timestamp of the last real message sent from ForgeDesk.
    #[serde(skip_serializing_if = "is_zero")]
    pub last_sent_ms: u64,
    // Unread indicator for background/unviewed completions or explicit manual unread.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unread: Option<Unread>,
}
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Library {
    labels: BTreeMap<String, BTreeMap<String, Label>>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    windows: BTreeMap<String, Vec<String>>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    tabs: BTreeMap<String, TabSet>,
    pub drafts: Option<Drafts>,
    #[serde(skip)]
    pub error: Option<String>,
    #[serde(skip)]
    broken: bool,
    #[serde(skip)]
    revision: std::sync::Arc<std::sync::Mutex<u64>>,
    #[serde(skip)]
    pub(crate) saving: bool,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Place {
    pub path: std::path::PathBuf,
    pub line: u32,
    pub column: u32,
    pub scroll: f64,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TabSet {
    pub items: Vec<Place>,
    pub active: usize,
}
impl TabSet {
    pub const LIMIT: usize = 16;
    pub fn valid(&self) -> bool {
        self.active < self.items.len()
            && self.items.len() <= Self::LIMIT
            && self.items.iter().all(|p| {
                !p.path.as_os_str().is_empty()
                    && p.path
                        .components()
                        .all(|part| matches!(part, std::path::Component::Normal(_)))
                    && p.scroll.is_finite()
            })
    }
}

impl gpui_kit::Global for Library {}
pub(crate) fn scope(root: &Path) -> String {
    format!("{:x}", Sha256::digest(root.as_os_str().as_encoded_bytes()))
}

impl Library {
    pub fn load(db: &Path) -> Self {
        match std::fs::read(db.with_file_name("local-sessions.json")) {
            Ok(bytes) => {
                if let Ok(data) = serde_json::from_slice(&bytes) {
                    return data;
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Self::default(),
            _ => {}
        }
        Self {
            broken: true,
            error: Some("会话设置无法读取，原文件已保留。本次改动仅在内存中生效。".into()),
            ..Self::default()
        }
    }
    pub fn labels(&self, root: &Path) -> Option<&BTreeMap<String, Label>> {
        self.labels.get(&scope(root))
    }
    pub fn tabs(&self, root: &Path) -> Option<&TabSet> {
        self.tabs.get(&scope(root))
    }
    pub fn store_tabs(&mut self, root: &Path, tabs: Option<TabSet>) {
        if let Some(set) = tabs {
            self.tabs.insert(scope(root), set);
        } else {
            self.tabs.remove(&scope(root));
        }
    }
    pub fn archived(&self, root: &Path, id: &str) -> bool {
        self.labels(root)
            .and_then(|m| m.get(id))
            .is_some_and(|n| n.archived)
    }
    pub fn unread(&self, root: &Path, id: &str) -> Option<Unread> {
        self.labels(root)
            .and_then(|m| m.get(id))
            .and_then(|n| n.unread)
    }
    pub fn mark_unread(&mut self, root: &Path, id: &str, kind: Unread, db: &Path) {
        if self.unread(root, id) == Some(kind) {
            return;
        }
        self.edit(root, id, |n| n.unread = Some(kind));
        self.save(db);
    }
    pub fn mark_read(&mut self, root: &Path, id: &str, db: &Path) {
        if self.unread(root, id).is_none() {
            return;
        }
        self.edit(root, id, |n| n.unread = None);
        self.save(db);
    }
    pub fn saved_windows(&self, root: &Path) -> &[String] {
        self.windows.get(&scope(root)).map_or(&[], Vec::as_slice)
    }
    pub fn remember_windows(&mut self, root: &Path, mut topics: Vec<String>) {
        topics.sort();
        topics.dedup();
        if topics.is_empty() {
            self.windows.remove(&scope(root));
        } else {
            self.windows.insert(scope(root), topics);
        }
    }
    pub fn edit(&mut self, root: &Path, id: &str, edit: impl FnOnce(&mut Label)) {
        let labels = self.labels.entry(scope(root)).or_default();
        let label = labels.entry(id.into()).or_default();
        edit(label);
        if !label.created
            && label.title.is_empty()
            && !label.pinned
            && !label.archived
            && label.last_sent_ms == 0
            && label.unread.is_none()
        {
            labels.remove(id);
        }
    }
    fn next_revision(&self) -> u64 {
        let mut revision = self.revision.lock().unwrap();
        *revision += 1;
        *revision
    }

    fn persist(&self, db: &Path, revision: u64) -> anyhow::Result<()> {
        if *self.revision.lock().unwrap() != revision {
            return Ok(());
        }
        let mut tmp = tempfile::NamedTempFile::new_in(db.parent().unwrap_or(Path::new(".")))?;
        serde_json::to_writer(&mut tmp, self)?;
        tmp.flush()?;
        // A later edit (including disabling backup) must win over a slower writer.
        let current = self.revision.lock().unwrap();
        if *current == revision {
            tmp.persist(db.with_file_name("local-sessions.json"))?;
        }
        Ok(())
    }

    pub fn save(&mut self, db: &Path) {
        if self.broken {
            return;
        }
        self.saving = false;
        self.error = self
            .persist(db, self.next_revision())
            .err()
            .map(|_| "会话设置保存失败，磁盘可能仍有旧备份。".into());
    }

    pub fn finish_backup(&mut self, db: &Path) {
        if self.saving {
            self.save(db);
        }
    }

    pub fn backup(&mut self, db: &Path, cx: &mut gpui_kit::App) {
        use gpui_kit::{AppContext, BorrowAppContext};
        if self.broken {
            return;
        }
        let revision = self.next_revision();
        self.saving = true;
        let snapshot = self.clone();
        let db = db.to_owned();
        let task = cx.background_spawn(async move { snapshot.persist(&db, revision) });
        cx.spawn(async move |cx| {
            let result = task.await;
            cx.update(|cx| {
                cx.update_global::<Library, _>(|lib, _| {
                    if *lib.revision.lock().unwrap() == revision {
                        lib.saving = false;
                        lib.error = result
                            .err()
                            .map(|_| "草稿备份失败，磁盘可能仍有旧备份。".into());
                    }
                });
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn older_backup_cannot_restore_removed_drafts() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("sessions.sqlite");
        let mut lib = Library {
            drafts: Some(Default::default()),
            ..Default::default()
        };
        let rev = lib.next_revision();
        let snapshot = lib.clone();
        lib.drafts = None;
        lib.save(&db);
        snapshot.persist(&db, rev).unwrap();
        assert!(Library::load(&db).drafts.is_none());
    }

    #[test]
    fn labels_and_opt_in_drafts_survive_restart_without_touching_history() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let db = root.join("sessions.sqlite");
        let mut lib = Library::load(&db);
        assert!(lib.drafts.is_none());
        lib.edit(root, "one", |n| {
            n.title = "工作计划".into();
            n.pinned = true;
        });
        lib.drafts
            .get_or_insert_default()
            .put(root, "one", "text".into());
        lib.save(&db);
        let mut lib = Library::load(&db);
        assert_eq!(lib.drafts.as_ref().unwrap().get(root, "one"), "text");
        assert!(lib.labels(&root.join("other")).is_none());
        lib.drafts = None;
        lib.save(&db);
        let lib = Library::load(&db);
        let label = &lib.labels(root).unwrap()["one"];
        assert!(label.pinned && lib.drafts.is_none());
        assert_eq!(label.title, "工作计划");
        assert!(!db.exists());
    }
    #[test]
    fn pre_archive_settings_keep_titles_pins_and_drafts() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let db = root.join("sessions.sqlite");
        let original = serde_json::json!({
            "labels": { (scope(root)): { "one": { "title":"本地标题","pinned":true } } },
            "drafts": { (root.to_str().unwrap()): { "one":"保留草稿" } }
        });
        std::fs::write(root.join("local-sessions.json"), original.to_string()).unwrap();
        let mut lib = Library::load(&db);
        assert!(lib.error.is_none() && lib.saved_windows(root).is_empty());
        assert!(!lib.archived(root, "one"));
        lib.edit(root, "one", |note| note.archived = true);
        lib.remember_windows(root, vec!["other".into()]);
        lib.save(&db);
        let lib = Library::load(&db);
        let note = &lib.labels(root).unwrap()["one"];
        assert!(note.pinned && note.archived);
        assert_eq!(note.title, "本地标题");
        assert_eq!(lib.drafts.as_ref().unwrap().get(root, "one"), "保留草稿");
        assert!(!db.exists());
    }

    #[test]
    fn saved_tab_positions_are_scoped_bounded_and_removable() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let db = root.join("sessions.sqlite");
        let mut lib = Library::load(&db);
        let place = Place {
            path: "src/示例.rs".into(),
            line: 134,
            column: 3,
            scroll: -1900.,
        };
        let mut set = TabSet {
            active: 0,
            items: vec![place.clone()],
        };
        assert!(set.valid());
        lib.store_tabs(root, Some(set.clone()));
        lib.save(&db);
        let mut saved = Library::load(&db);
        assert!(saved.tabs(&root.join("other")).is_none());
        assert_eq!(
            saved.tabs(root).unwrap().items,
            std::slice::from_ref(&place)
        );
        set.active = 1;
        assert!(!set.valid());
        set.items = vec![place; TabSet::LIMIT + 1];
        assert!(!set.valid());
        set.items.truncate(2);
        set.items[0].path = "../outside".into();
        assert!(!set.valid());
        saved.store_tabs(root, None);
        saved.save(&db);
        assert!(Library::load(&db).tabs(root).is_none());
        assert!(!db.exists());
    }

    #[test]
    fn broken_file_is_preserved() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("local-sessions.json");
        std::fs::write(&file, "broken").unwrap();
        let mut lib = Library::load(&file);
        lib.save(&file);
        assert!(lib.error.is_some());
        assert_eq!(std::fs::read_to_string(file).unwrap(), "broken");
    }
}
