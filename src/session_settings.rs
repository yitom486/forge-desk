//! Per-session choices. No prompts, answers, commands, raw paths or approval payloads.
use crate::{
    Desk,
    interaction::{Choice, Controls, Role},
    profiles::Profile,
    report::Selection,
};
use gpui_kit::{App, BorrowAppContext, Context, Global};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, io::Write, path::Path};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum ApprovalMode {
    Ask,
    Temporary,
    Remember,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct Saved {
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    remember_auto: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub native: Option<(Selection, Vec<crate::interaction::Model>)>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub choices: Vec<Choice>,
}

impl Saved {
    fn empty(&self) -> bool {
        !self.remember_auto && self.native.is_none() && self.choices.is_empty()
    }
}

#[derive(Default)]
pub(crate) struct SessionSettings {
    entries: BTreeMap<String, Saved>,
    unreadable: bool,
}
impl Global for SessionSettings {}

impl SessionSettings {
    pub fn load(db: &Path) -> Self {
        match std::fs::read(db.with_file_name("session-preferences.json")) {
            Ok(bytes) => {
                if let Ok(entries) = serde_json::from_slice(&bytes) {
                    return Self {
                        entries,
                        unreadable: false,
                    };
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Self::default(),
            Err(_) => {}
        }
        Self {
            unreadable: true,
            ..Self::default()
        }
    }

    fn save(&self, db: &Path) -> anyhow::Result<()> {
        anyhow::ensure!(!self.unreadable, "无法读取会话偏好，已保留原文件");
        let mut tmp = tempfile::NamedTempFile::new_in(db.parent().unwrap_or(Path::new(".")))?;
        serde_json::to_writer(&mut tmp, &self.entries)?;
        tmp.flush()?;
        tmp.persist(db.with_file_name("session-preferences.json"))?;
        Ok(())
    }
}

// Bind explicit opt-in to the complete launch configuration, including MCP and account.
// Hash only in memory. A changed configuration must never inherit a previous grant.
fn key(root: &Path, topic: &str, profile: &Profile) -> Option<String> {
    if !profile.selectable() {
        return None;
    }
    let bytes = serde_json::to_vec(&(root.as_os_str().as_encoded_bytes(), topic, profile)).ok()?;
    Some(format!("{:x}", Sha256::digest(bytes)))
}

pub(crate) fn validated(controls: &Controls, choices: &[Choice]) -> Vec<Choice> {
    // Agent modes may change permissions. Let the agent report those on session/load.
    choices
        .iter()
        .filter(|choice| {
            controls.groups.iter().any(|group| {
                matches!(group.role, Role::Model | Role::Thinking)
                    && group
                        .values
                        .iter()
                        .any(|(_, offered, _)| offered == *choice)
            })
        })
        .cloned()
        .collect()
}

impl Desk {
    pub(crate) fn settings_key(&self, cx: &App) -> Option<String> {
        let root = &self.workspace.as_ref()?.root;
        let base = key(root, &self.selected, self.profile()?)?;
        let Some(grant) = crate::project_env::for_session(cx, root, &self.selected) else {
            return Some(base);
        };
        Some(format!(
            "{:x}",
            Sha256::digest(serde_json::to_vec(&(base, grant)).ok()?)
        ))
    }

    pub(crate) fn saved_settings<'a>(&self, cx: &'a App) -> Option<&'a Saved> {
        let store = cx.try_global::<SessionSettings>()?;
        if store.entries.is_empty() {
            return None;
        }
        store.entries.get(&self.settings_key(cx)?)
    }

    pub(crate) fn edit_settings(&mut self, cx: &mut Context<Self>, edit: impl FnOnce(&mut Saved)) {
        let Some(id) = self.settings_key(cx) else {
            return;
        };
        cx.update_global::<SessionSettings, _>(|store, _| {
            let value = store.entries.entry(id.clone()).or_default();
            let was_enabled = value.remember_auto;
            edit(value);
            let enabling = !was_enabled && value.remember_auto;
            if value.empty() {
                store.entries.remove(&id);
            }
            if store.save(&self.db).is_err() {
                if enabling && let Some(value) = store.entries.get_mut(&id) {
                    value.remember_auto = false;
                    self.notice = Some("无法保存自动审批偏好，已保留逐次询问。".into());
                } else {
                    self.notice = Some("会话偏好仅在本次运行中生效，重启后可能恢复旧设置。".into());
                }
            }
        });
    }

    pub(crate) fn approval_mode(&self, cx: &App) -> ApprovalMode {
        if self.agents.auto
            && self.agents.auto_grant
                == self
                    .workspace
                    .as_ref()
                    .and_then(|ws| crate::project_env::for_session(cx, &ws.root, &self.selected))
        {
            ApprovalMode::Temporary
        } else if !self.native() && self.saved_settings(cx).is_some_and(|v| v.remember_auto) {
            ApprovalMode::Remember
        } else {
            ApprovalMode::Ask
        }
    }

    pub(crate) fn auto_once(&self, cx: &App) -> bool {
        self.approval_mode(cx) != ApprovalMode::Ask
    }

    pub(crate) fn set_approval_mode(&mut self, mode: ApprovalMode, cx: &mut Context<Self>) {
        let remember = mode == ApprovalMode::Remember;
        self.agents.auto = mode == ApprovalMode::Temporary;
        self.agents.auto_grant = self
            .workspace
            .as_ref()
            .and_then(|ws| crate::project_env::for_session(cx, &ws.root, &self.selected));
        if remember || self.saved_settings(cx).is_some_and(|v| v.remember_auto) {
            self.edit_settings(cx, |saved| saved.remember_auto = remember);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::interaction::Group;

    #[test]
    fn persisted_auto_is_bound_to_the_launch_and_session() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("sessions.sqlite");
        let root = dir.path().join("private-workspace");
        let mut profile = crate::profiles::parse("{}")
            .unwrap()
            .into_iter()
            .find(|p| p.id == "opencode")
            .unwrap();
        profile.program = Some(root.join("test-agent.exe"));
        profile.args = vec!["secret-argument".into()];
        let id = key(&root, "my-topic", &profile).unwrap();
        let mut store = SessionSettings::load(&db);
        store.entries.insert(
            id.clone(),
            Saved {
                remember_auto: true,
                ..Saved::default()
            },
        );
        store.save(&db).unwrap();
        let store = SessionSettings::load(&db);
        assert!(store.entries[&id].remember_auto);
        assert_ne!(id, key(dir.path(), "my-topic", &profile).unwrap());
        assert_ne!(id, key(&root, "other", &profile).unwrap());
        profile.args.clear();
        assert_ne!(id, key(&root, "my-topic", &profile).unwrap());
        let raw = std::fs::read_to_string(dir.path().join("session-preferences.json")).unwrap();
        for private in [
            "secret-argument",
            "private-workspace",
            "my-topic",
            "test-agent.exe",
        ] {
            assert!(!raw.contains(private));
        }
    }

    #[test]
    fn corrupt_settings_fail_closed_and_are_not_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("sessions.sqlite");
        let file = dir.path().join("session-preferences.json");
        std::fs::write(&file, "{broken").unwrap();
        let store = SessionSettings::load(&db);
        assert!(store.entries.is_empty() && store.save(&db).is_err());
        assert_eq!(std::fs::read_to_string(file).unwrap(), "{broken");
    }

    #[test]
    fn only_current_model_and_effort_options_are_restored() {
        let model = Choice::Select("model".into(), "new".into());
        let effort = Choice::Select("effort".into(), "high".into());
        let mode = Choice::Mode("full".into());
        let controls = Controls {
            groups: [
                (Role::Model, model.clone()),
                (Role::Thinking, effort.clone()),
                (Role::Mode, mode.clone()),
            ]
            .into_iter()
            .map(|(role, value)| Group {
                role,
                label: String::new(),
                values: vec![(String::new(), value, false)],
            })
            .collect(),
            ..Default::default()
        };
        let choices = [
            model.clone(),
            effort.clone(),
            mode,
            Choice::Select("model".into(), "old".into()),
        ];
        assert_eq!(validated(&controls, &choices), [model, effort]);
    }
}
