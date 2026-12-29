//! Only presentation preferences belong here. No drafts, authority or connection data.
use serde::{Deserialize, Serialize};
use std::{
    io::{self, Write},
    path::{Path, PathBuf},
};

#[derive(Clone, Copy, Default, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Appearance {
    #[default]
    Dark,
    Light,
    System,
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct Placement {
    pub project: String,
    pub topic: Option<String>,
    pub rect: [i32; 4],
    pub maximized: bool,
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Preferences {
    #[serde(skip_serializing_if = "empty_widths")]
    pub widths: [Option<u16>; 4],
    #[serde(skip_serializing_if = "Option::is_none")]
    pub terminal_height: Option<u16>,
    pub appearance: Appearance,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub check_updates: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub disable_auto_updates: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub direct_wheel: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub mute_notifications: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub hide_notification_questions: bool,
    pub split_diff: bool,
    pub installed_only: bool,
    pub remember: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub restore_windows: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub layout: Vec<Placement>,
    pub recent: Vec<PathBuf>,
    #[serde(skip)]
    pub error: Option<String>,
    #[serde(skip)]
    read_failed: bool,
}
fn empty_widths(widths: &[Option<u16>; 4]) -> bool {
    widths.iter().all(Option::is_none)
}

impl gpui_kit::Global for Preferences {}

impl Preferences {
    pub fn load(db: &Path) -> Self {
        let mut prefs: Self = match std::fs::read(db.with_file_name("desktop.json")) {
            Ok(bytes) => match serde_json::from_slice(&bytes) {
                Ok(prefs) => prefs,
                Err(_) => return Self::unreadable(),
            },
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Self::default(),
            Err(_) => return Self::unreadable(),
        };
        let paths = std::mem::take(&mut prefs.recent);
        if prefs.remember {
            for path in paths.into_iter().rev().filter(|p| p.is_absolute()) {
                prefs.visit(&path);
            }
        }
        prefs
    }
    fn unreadable() -> Self {
        Self {
            read_failed: true,
            error: Some("无法读取 desktop.json，本次偏好仅在内存中生效。".into()),
            ..Default::default()
        }
    }
    fn visit(&mut self, root: &Path) {
        self.recent.retain(|p| p != root);
        self.recent.insert(0, root.to_owned());
        self.recent.truncate(8);
    }
    pub fn opened(&mut self, root: &Path, db: &Path) {
        if self.recent.first().is_some_and(|p| p == root) {
            return;
        }
        self.visit(root);
        if self.remember {
            self.save(db);
        }
    }
    pub fn save(&mut self, db: &Path) {
        if self.read_failed {
            return;
        }
        self.restore_windows &= self.remember;
        if !self.restore_windows {
            self.layout.clear();
        } else {
            self.layout.retain(|p| {
                self.recent
                    .iter()
                    .any(|r| crate::library::scope(r) == p.project)
            });
        }
        let mut saved = self.clone();
        if !saved.remember {
            saved.recent.clear();
        }
        let write = || -> anyhow::Result<()> {
            let mut tmp = tempfile::NamedTempFile::new_in(db.parent().unwrap_or(Path::new(".")))?;
            serde_json::to_writer_pretty(&mut tmp, &saved)?;
            tmp.flush()?;
            tmp.persist(db.with_file_name("desktop.json"))?;
            Ok(())
        };
        self.error = write()
            .err()
            .map(|_| "偏好保存失败，磁盘上的旧设置可能仍然有效。".into());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn old_preferences_keep_dark_and_system_choice_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("sessions.sqlite");
        std::fs::write(db.with_file_name("desktop.json"), r#"{"split_diff":true}"#).unwrap();
        let mut prefs = Preferences::load(&db);
        assert_eq!(prefs.appearance, Appearance::Dark);
        assert!(!prefs.check_updates);
        assert!(!prefs.disable_auto_updates);
        prefs.check_updates = true;
        prefs.disable_auto_updates = true;
        prefs.direct_wheel = true;
        prefs.mute_notifications = true;
        prefs.hide_notification_questions = true;
        prefs.appearance = Appearance::System;
        prefs.save(&db);
        let restored = Preferences::load(&db);
        assert_eq!(restored.appearance, Appearance::System);
        assert!(restored.split_diff);
        assert!(restored.check_updates);
        assert!(restored.disable_auto_updates);
        assert!(
            restored.direct_wheel
                && restored.mute_notifications
                && restored.hide_notification_questions
        );
        prefs.disable_auto_updates = false;
        prefs.direct_wheel = false;
        prefs.mute_notifications = false;
        prefs.save(&db);
        let restored = Preferences::load(&db);
        assert!(
            !restored.disable_auto_updates
                && !restored.direct_wheel
                && !restored.mute_notifications
        );
    }

    #[test]
    fn recent_projects_are_bounded_and_persistence_is_opt_in() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("sessions.sqlite");
        let mut prefs = Preferences::load(&db);
        for i in 0..12 {
            prefs.opened(&dir.path().join(i.to_string()), &db);
        }
        let project = dir.path().join("5");
        prefs.opened(&project, &db);
        assert_eq!(prefs.recent[0], project);
        assert_eq!(prefs.recent.len(), 8);
        assert_eq!(prefs.recent[1], dir.path().join("11"));
        prefs.split_diff = true;
        prefs.save(&db);
        assert!(Preferences::load(&db).recent.is_empty());
        prefs.remember = true;
        prefs.save(&db);
        let saved = Preferences::load(&db);
        assert_eq!(saved.recent, prefs.recent);
        assert!(saved.split_diff);
        prefs.remember = false;
        prefs.save(&db);
        assert!(Preferences::load(&db).recent.is_empty());
        assert!(!db.exists());
    }

    #[test]
    fn unreadable_preferences_are_never_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("sessions.sqlite");
        let file = db.with_file_name("desktop.json");
        std::fs::write(&file, "broken").unwrap();
        let mut prefs = Preferences::load(&db);
        prefs.save(&db);
        assert!(prefs.error.is_some());
        assert_eq!(std::fs::read_to_string(file).unwrap(), "broken");
    }
}
