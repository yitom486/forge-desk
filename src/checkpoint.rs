//! Throttled crash-recovery checkpoints for in-flight turns.
//!
//! Stores only the active turn's already-received output and summary so an abrupt
//! process kill or power loss never wipes out work produced before interruption.
//! Keys are hashed workspace/topic scopes; entries are removed as soon as a turn settles.

use crate::library::scope;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    io::Write,
    path::Path,
    sync::{Mutex, OnceLock},
};

#[derive(Clone, Default, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct LiveCheckpoint {
    pub request_id: String,
    pub question: String,
    pub partial: String,
    pub thought: String,
    pub completed_tools: usize,
    pub updated_ms: u64,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Store {
    entries: BTreeMap<String, LiveCheckpoint>,
}

fn lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

fn key(root: &Path, topic: &str) -> String {
    format!("{}:{}", scope(root), scope(Path::new(topic)))
}

fn file_path(db: &Path) -> std::path::PathBuf {
    db.with_file_name("live-checkpoints.json")
}

fn read_store(db: &Path) -> Store {
    match std::fs::read(file_path(db)) {
        Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_default(),
        Err(_) => Store::default(),
    }
}

fn write_store(db: &Path, store: &Store) {
    let path = file_path(db);
    if store.entries.is_empty() {
        let _ = std::fs::remove_file(path);
        return;
    }
    let parent = db.parent().unwrap_or(Path::new("."));
    if let Ok(mut tmp) = tempfile::NamedTempFile::new_in(parent)
        && serde_json::to_writer(&mut tmp, store).is_ok()
        && tmp.flush().is_ok()
    {
        let _ = tmp.persist(path);
    }
}

pub(crate) fn save(db: &Path, root: &Path, topic: &str, cp: LiveCheckpoint) {
    if cp.request_id.is_empty() {
        return;
    }
    let _guard = lock().lock().unwrap_or_else(|e| e.into_inner());
    let mut store = read_store(db);
    let k = key(root, topic);
    // Background saves can finish out of order. Keep an empty revision as
    // a tombstone until the corresponding turn settles.
    if store
        .entries
        .get(&k)
        .is_some_and(|old| old.updated_ms > cp.updated_ms)
    {
        return;
    }
    store.entries.insert(k, cp);
    write_store(db, &store);
}

pub(crate) fn clear(db: &Path, root: &Path, topic: &str, request_id: Option<&str>) {
    let _guard = lock().lock().unwrap_or_else(|e| e.into_inner());
    let mut store = read_store(db);
    let k = key(root, topic);
    let should_remove = match request_id {
        Some(expected) => store
            .entries
            .get(&k)
            .is_some_and(|cp| cp.request_id == expected),
        None => store.entries.contains_key(&k),
    };
    if should_remove {
        store.entries.remove(&k);
        write_store(db, &store);
    }
}

pub(crate) fn load(
    db: &Path,
    root: &Path,
    topic: &str,
    request_id: &str,
) -> Option<LiveCheckpoint> {
    let _guard = lock().lock().unwrap_or_else(|e| e.into_inner());
    let store = read_store(db);
    store
        .entries
        .get(&key(root, topic))
        .filter(|cp| {
            cp.request_id == request_id
                && (!cp.partial.is_empty() || !cp.thought.is_empty() || cp.completed_tools > 0)
        })
        .cloned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_late_save_cannot_restore_withdrawn_text() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let db = root.join("db");
        let save_text = |text: &str, updated_ms| {
            save(
                &db,
                root,
                "topic",
                LiveCheckpoint {
                    request_id: "one".into(),
                    partial: text.into(),
                    updated_ms,
                    ..Default::default()
                },
            )
        };
        save_text("旧稿", 1);
        save_text("", 2);
        save_text("旧稿", 1);
        assert!(load(&db, root, "topic", "one").is_none());
        save_text("新稿", 3);
        save_text("旧稿", 1);
        assert_eq!(load(&db, root, "topic", "one").unwrap().partial, "新稿");
    }

    #[test]
    fn checkpoint_roundtrips_matches_request_and_clears_file_when_empty() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("sessions.sqlite");
        let root = dir.path().join("private-repo");
        let cp = LiveCheckpoint {
            request_id: "req-1".into(),
            question: "do work".into(),
            partial: "halfway output".into(),
            thought: "thinking".into(),
            completed_tools: 3,
            updated_ms: 12345,
        };
        save(&db, &root, "secret-topic", cp.clone());
        let raw = std::fs::read_to_string(file_path(&db)).unwrap();
        assert!(!raw.contains("private-repo") && !raw.contains("secret-topic"));
        assert_eq!(load(&db, &root, "secret-topic", "req-1"), Some(cp));
        assert_eq!(load(&db, &root, "secret-topic", "req-other"), None);
        clear(&db, &root, "secret-topic", Some("req-other"));
        assert!(load(&db, &root, "secret-topic", "req-1").is_some());
        clear(&db, &root, "secret-topic", Some("req-1"));
        assert!(load(&db, &root, "secret-topic", "req-1").is_none());
        assert!(!file_path(&db).exists());
    }
}
