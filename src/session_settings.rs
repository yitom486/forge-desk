//! Per-session and per-agent default choices.
//! No prompts, answers, commands, raw paths or approval payloads.
use crate::agent::NativeAccess;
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

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct NativePolicy {
    pub write: bool,
    pub ask: bool,
    pub plan: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    full: Option<uuid::Uuid>,
}
impl NativePolicy {
    fn new(access: NativeAccess, plan: bool, grant: Option<uuid::Uuid>) -> Self {
        Self {
            write: access.writes() && access != NativeAccess::Full,
            ask: access.asks(),
            plan,
            full: grant,
        }
    }
    pub(crate) fn access(self) -> NativeAccess {
        if self.full.is_some() {
            NativeAccess::Full
        } else {
            NativeAccess::restricted(self.write, self.ask)
        }
    }
}

// Never inherit a sandbox exception from another root, launch profile or
// project environment. Session-specific muted servers get their own scope.
fn project_key(root: &Path, topic: &str, profile: &Profile, cx: &App) -> Option<String> {
    let bytes = serde_json::to_vec(&(
        "native-project-v1",
        root.as_os_str().as_encoded_bytes(),
        agent_key(profile)?,
        crate::project_env::for_session(cx, root, topic),
    ))
    .ok()?;
    Some(format!("{:x}", Sha256::digest(bytes)))
}

// Snapshot the grant as well as its scope. A dialog opened before revocation
// cannot silently recreate an authorization that another window removed.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct ProjectScope(String, Option<uuid::Uuid>);

pub(crate) fn project_scope(
    root: &Path,
    topic: &str,
    profile: &Profile,
    cx: &App,
) -> Option<ProjectScope> {
    let key = project_key(root, topic, profile, cx)?;
    let grant = cx
        .try_global::<SessionSettings>()?
        .agents
        .get(&key)
        .and_then(|s| s.native_policy)
        .and_then(|p| p.full);
    Some(ProjectScope(key, grant))
}

pub(crate) fn project_policy(
    root: &Path,
    topic: &str,
    profile: &Profile,
    cx: &App,
) -> Option<NativePolicy> {
    let key = project_key(root, topic, profile, cx)?;
    cx.try_global::<SessionSettings>()?
        .agents
        .get(&key)?
        .native_policy
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct Saved {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remember_auto: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub native: Option<(Selection, Vec<crate::interaction::Model>)>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub native_policy: Option<NativePolicy>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub choices: Vec<Choice>,
}

impl Saved {
    fn empty(&self) -> bool {
        self.remember_auto.is_none()
            && self.native.is_none()
            && self.native_policy.is_none()
            && self.choices.is_empty()
    }
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Disk {
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    sessions: BTreeMap<String, Saved>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    agents: BTreeMap<String, Saved>,
}

#[derive(Default)]
pub(crate) struct SessionSettings {
    entries: BTreeMap<String, Saved>,
    agents: BTreeMap<String, Saved>,
    unreadable: bool,
}
impl Global for SessionSettings {}

impl SessionSettings {
    pub fn load(db: &Path) -> Self {
        match std::fs::read(db.with_file_name("session-preferences.json")) {
            Ok(bytes) => {
                if let Ok(disk) = serde_json::from_slice::<Disk>(&bytes) {
                    return Self {
                        entries: disk.sessions,
                        agents: disk.agents,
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

    pub(crate) fn agent_defaults(&self, profile: &Profile) -> Option<&Saved> {
        if self.agents.is_empty() {
            return None;
        }
        self.agents.get(&agent_key(profile)?)
    }

    fn save(&self, db: &Path) -> anyhow::Result<()> {
        anyhow::ensure!(!self.unreadable, "无法读取会话偏好，已保留原文件");
        let disk = Disk {
            sessions: self.entries.clone(),
            agents: self.agents.clone(),
        };
        let mut tmp = tempfile::NamedTempFile::new_in(db.parent().unwrap_or(Path::new(".")))?;
        serde_json::to_writer(&mut tmp, &disk)?;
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

// Per-agent default key bound to the complete launch profile (program, args, MCP, account).
fn agent_key(profile: &Profile) -> Option<String> {
    if !profile.selectable() {
        return None;
    }
    let bytes = serde_json::to_vec(&("agent-default", profile)).ok()?;
    Some(format!("{:x}", Sha256::digest(bytes)))
}

fn role_of(controls: &Controls, choice: &Choice) -> Option<Role> {
    controls
        .groups
        .iter()
        .find(|g| g.values.iter().any(|(_, offered, _)| offered == choice))
        .map(|g| g.role)
}

/// Keep all saved choices that are still offered by the agent (Model, Thinking, Mode, Other),
/// deduplicated by option key and ordered with Model first so dependent options resolve cleanly.
pub(crate) fn validated(controls: &Controls, choices: &[Choice]) -> Vec<Choice> {
    let mut out: Vec<Choice> = Vec::new();
    for choice in choices {
        if role_of(controls, choice).is_some() {
            out.retain(|existing| existing.key() != choice.key());
            out.push(choice.clone());
        }
    }
    out.sort_by_key(|choice| role_of(controls, choice).unwrap_or(Role::Other));
    out
}

/// Merge a single explicitly chosen ACP option into a saved choice list without wiping
/// unrelated keys. Changing Model clears any stale Thinking choice for the previous model.
pub(crate) fn merge_choice(target: &mut Vec<Choice>, choice: Choice, controls: &Controls) {
    let is_model = role_of(controls, &choice) == Some(Role::Model);
    target.retain(|existing| {
        existing.key() != choice.key()
            && !(is_model && role_of(controls, existing) == Some(Role::Thinking))
    });
    if is_model {
        target.insert(0, choice);
    } else {
        target.push(choice);
    }
}

/// Returns true when at least one validated choice differs from the active value reported
/// by `controls`, meaning we should sync it onto the live warm session.
pub(crate) fn needs_sync(controls: &Controls, choices: &[Choice]) -> bool {
    choices.iter().any(|choice| {
        controls.groups.iter().any(|group| {
            group
                .values
                .iter()
                .any(|(_, offered, active)| offered == choice && !*active)
        })
    })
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

    pub(crate) fn agent_settings_key(&self) -> Option<String> {
        agent_key(self.profile()?)
    }

    pub(crate) fn saved_settings<'a>(&self, cx: &'a App) -> Option<&'a Saved> {
        let store = cx.try_global::<SessionSettings>()?;
        if store.entries.is_empty() {
            return None;
        }
        store.entries.get(&self.settings_key(cx)?)
    }

    pub(crate) fn agent_default_settings<'a>(&self, cx: &'a App) -> Option<&'a Saved> {
        let store = cx.try_global::<SessionSettings>()?;
        store.agent_defaults(self.profile()?)
    }

    pub(crate) fn edit_settings(&mut self, cx: &mut Context<Self>, edit: impl FnOnce(&mut Saved)) {
        self.edit_settings_with_defaults(cx, edit, None::<fn(&mut Saved)>);
    }

    pub(crate) fn edit_settings_with_defaults(
        &mut self,
        cx: &mut Context<Self>,
        session_edit: impl FnOnce(&mut Saved),
        agent_edit: Option<impl FnOnce(&mut Saved)>,
    ) {
        let session_id = self.settings_key(cx);
        let agent_id = agent_edit.as_ref().and_then(|_| self.agent_settings_key());
        if session_id.is_none() && agent_id.is_none() {
            return;
        }
        cx.update_global::<SessionSettings, _>(|store, _| {
            let mut enabling = false;
            let prev_session = session_id
                .as_ref()
                .and_then(|id| store.entries.get(id).cloned());
            let prev_agent = agent_id
                .as_ref()
                .and_then(|id| store.agents.get(id).cloned());
            if let Some(id) = &session_id {
                let value = store.entries.entry(id.clone()).or_default();
                let was_enabled = value.remember_auto == Some(true);
                session_edit(value);
                if !was_enabled && value.remember_auto == Some(true) {
                    enabling = true;
                }
                if value.empty() {
                    store.entries.remove(id);
                }
            }
            if let (Some(id), Some(edit)) = (&agent_id, agent_edit) {
                let value = store.agents.entry(id.clone()).or_default();
                let was_enabled = value.remember_auto == Some(true);
                edit(value);
                if !was_enabled && value.remember_auto == Some(true) {
                    enabling = true;
                }
                if value.empty() {
                    store.agents.remove(id);
                }
            }
            if store.save(&self.db).is_err() {
                if enabling {
                    if let Some(id) = &session_id {
                        match prev_session {
                            Some(old) => {
                                store.entries.insert(id.clone(), old);
                            }
                            None => {
                                store.entries.remove(id);
                            }
                        }
                    }
                    if let Some(id) = &agent_id {
                        match prev_agent {
                            Some(old) => {
                                store.agents.insert(id.clone(), old);
                            }
                            None => {
                                store.agents.remove(id);
                            }
                        }
                    }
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
        } else if !self.native() {
            match self.saved_settings(cx).and_then(|v| v.remember_auto) {
                Some(true) => ApprovalMode::Remember,
                Some(false) => ApprovalMode::Ask,
                None if self.data.total_turns == 0
                    && self
                        .agent_default_settings(cx)
                        .and_then(|v| v.remember_auto)
                        == Some(true) =>
                {
                    ApprovalMode::Remember
                }
                None => ApprovalMode::Ask,
            }
        } else {
            ApprovalMode::Ask
        }
    }

    pub(crate) fn auto_once(&self, cx: &App) -> bool {
        self.approval_mode(cx) != ApprovalMode::Ask
    }

    pub(crate) fn auto_once_for_parked(
        &self,
        session_key: &crate::view::SessionKey,
        parked: &crate::view::ParkedSession,
        cx: &App,
    ) -> bool {
        let Some(profile) = crate::profiles::Profile::for_topic(&self.agents.all, &session_key.1)
        else {
            return false;
        };
        if profile.native() {
            return false;
        }
        let grant = crate::project_env::for_session(cx, &session_key.0, &session_key.1);
        if parked.agent.auto && parked.agent.auto_grant == grant {
            return true;
        }
        let Some(base) = key(&session_key.0, &session_key.1, profile) else {
            return false;
        };
        let lookup = match grant {
            Some(grant) => serde_json::to_vec(&(base, grant))
                .ok()
                .map(|bytes| format!("{:x}", Sha256::digest(bytes))),
            None => Some(base),
        };
        let Some(id) = lookup else {
            return false;
        };
        let Some(store) = cx.try_global::<SessionSettings>() else {
            return false;
        };
        match store.entries.get(&id).and_then(|saved| saved.remember_auto) {
            Some(v) => v,
            None if parked.data.total_turns == 0 => store
                .agent_defaults(profile)
                .and_then(|saved| saved.remember_auto)
                .unwrap_or(false),
            None => false,
        }
    }

    pub(crate) fn set_approval_mode(&mut self, mode: ApprovalMode, cx: &mut Context<Self>) {
        self.agents.auto = mode == ApprovalMode::Temporary;
        self.agents.auto_grant = self
            .workspace
            .as_ref()
            .and_then(|ws| crate::project_env::for_session(cx, &ws.root, &self.selected));
        match mode {
            ApprovalMode::Remember => {
                self.edit_settings_with_defaults(
                    cx,
                    |saved| saved.remember_auto = Some(true),
                    Some(|defaults: &mut Saved| defaults.remember_auto = Some(true)),
                );
            }
            ApprovalMode::Ask => {
                let had_session = self
                    .saved_settings(cx)
                    .is_some_and(|v| v.remember_auto.is_some());
                let had_agent = self
                    .agent_default_settings(cx)
                    .and_then(|v| v.remember_auto)
                    == Some(true);
                if had_session || had_agent {
                    self.edit_settings_with_defaults(
                        cx,
                        |saved| saved.remember_auto = Some(false),
                        Some(|defaults: &mut Saved| defaults.remember_auto = None),
                    );
                }
            }
            ApprovalMode::Temporary => {
                // Temporary mode stays in-memory only; never persist it as an agent default.
                if self
                    .saved_settings(cx)
                    .is_some_and(|v| v.remember_auto == Some(true))
                {
                    self.edit_settings(cx, |saved| saved.remember_auto = Some(false));
                }
            }
        }
    }

    fn project_policy(&self, cx: &App) -> Option<NativePolicy> {
        project_policy(
            &self.workspace.as_ref()?.root,
            &self.selected,
            self.profile()?,
            cx,
        )
    }

    pub(crate) fn native_access(&self, cx: &App) -> NativeAccess {
        if !self.native() {
            return NativeAccess::ReadOnly;
        }
        if self.agents.access == NativeAccess::Full {
            let saved = self
                .saved_settings(cx)
                .and_then(|s| s.native_policy)
                .and_then(|p| p.full);
            if saved.is_none() || saved != self.project_policy(cx).and_then(|p| p.full) {
                return NativeAccess::ReadOnly;
            }
        }
        self.agents.access
    }

    pub(crate) fn persist_native_policy(&mut self, cx: &mut Context<Self>) {
        self.set_native_access(self.native_access(cx), false, cx);
    }

    pub(crate) fn set_native_access(
        &mut self,
        access: NativeAccess,
        explicit: bool,
        cx: &mut Context<Self>,
    ) {
        if !self.native() || self.job.is_some() || self.data.background.is_some() {
            return;
        }
        let Some(root) = self.workspace.as_ref().map(|w| w.root.clone()) else {
            return;
        };
        let Some(profile) = self.profile() else {
            return;
        };
        let (Some(session), Some(project)) = (
            self.settings_key(cx),
            project_key(&root, &self.selected, profile, cx),
        ) else {
            self.notice = Some("无法确定授权范围，请检查智能体配置。".into());
            return;
        };
        let before = self.project_policy(cx);
        let grant = if access == NativeAccess::Full {
            let previous = before.and_then(|p| p.full);
            if previous.is_none() && !explicit {
                return;
            }
            Some(previous.unwrap_or_else(uuid::Uuid::new_v4))
        } else {
            None
        };
        let policy = NativePolicy::new(access, self.agents.plan, grant);
        let project_policy = if !explicit && let Some(previous) = before {
            NativePolicy {
                plan: self.agents.plan,
                ..previous
            }
        } else {
            policy
        };
        let changed = self.agents.access != access;
        let persist = cx.update_global::<SessionSettings, _>(|store, _| {
            let old = store.entries.get(&session).cloned();
            let old_project = store.agents.get(&project).cloned();
            store
                .entries
                .entry(session.clone())
                .or_default()
                .native_policy = Some(policy);
            store
                .agents
                .entry(project.clone())
                .or_default()
                .native_policy = Some(project_policy);
            if store.save(&self.db).is_ok() {
                return true;
            }
            if grant.is_some() {
                for (map, id, prior) in [
                    (&mut store.entries, session, old),
                    (&mut store.agents, project, old_project),
                ] {
                    if let Some(value) = prior {
                        map.insert(id, value);
                    } else {
                        map.remove(&id);
                    }
                }
            }
            false
        });
        if !persist {
            if grant.is_some() {
                self.notice = Some("无法保存项目授权，未开启新的完全访问权限。".into());
                return;
            }
            self.notice = Some("权限调整仅本次运行生效，重启后请检查项目授权。".into());
        }
        self.agents.access = access;
        if let Some(pool) = cx.try_global::<crate::AgentPool>() {
            if before.and_then(|p| p.full).is_some() && project_policy.full.is_none() {
                pool.0.evict_workspace(&root);
            } else if changed && let Some(ws) = &self.workspace {
                pool.0.evict_key(&ws.key(&self.selected));
            }
        }
    }

    pub(crate) fn restore_native_policy(&mut self, cx: &App) {
        if !self.native() {
            return;
        }
        if let Some(policy) = self.saved_settings(cx).and_then(|s| s.native_policy) {
            self.agents.access = policy.access();
            self.agents.access = self.native_access(cx);
            self.agents.plan = policy.plan;
        }
    }

    /// Snapshot inherited agent-level defaults onto a brand-new session before its first turn
    /// so later default changes in other sessions never retroactively mutate this session.
    pub(crate) fn freeze_inherited_settings(&mut self, cx: &mut Context<Self>) {
        if self.data.total_turns > 0 {
            return;
        }
        if self.native() {
            if self
                .saved_settings(cx)
                .is_none_or(|s| s.native_policy.is_none())
                && (self.native_access(cx) != NativeAccess::ReadOnly || self.agents.plan)
            {
                let policy = NativePolicy::new(self.native_access(cx), self.agents.plan, None);
                self.edit_settings(cx, |saved| saved.native_policy = Some(policy));
            }
        } else if self
            .saved_settings(cx)
            .is_none_or(|s| s.remember_auto.is_none())
            && self.approval_mode(cx) == ApprovalMode::Remember
        {
            self.edit_settings(cx, |saved| saved.remember_auto = Some(true));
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
        let aid = agent_key(&profile).unwrap();
        let mut store = SessionSettings::load(&db);
        store.entries.insert(
            id.clone(),
            Saved {
                remember_auto: Some(true),
                ..Saved::default()
            },
        );
        store.agents.insert(
            aid.clone(),
            Saved {
                remember_auto: Some(true),
                choices: vec![Choice::Mode("auto".into())],
                ..Saved::default()
            },
        );
        store.save(&db).unwrap();
        let store = SessionSettings::load(&db);
        assert_eq!(store.entries[&id].remember_auto, Some(true));
        assert_eq!(
            store.agent_defaults(&profile).and_then(|s| s.remember_auto),
            Some(true)
        );
        assert_eq!(
            store.agent_defaults(&profile).unwrap().choices,
            [Choice::Mode("auto".into())]
        );
        assert_ne!(id, key(dir.path(), "my-topic", &profile).unwrap());
        assert_ne!(id, key(&root, "other", &profile).unwrap());
        profile.args.clear();
        assert_ne!(id, key(&root, "my-topic", &profile).unwrap());
        assert_ne!(aid, agent_key(&profile).unwrap());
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
    fn validated_preserves_current_model_effort_mode_and_other_in_order() {
        let model = Choice::Select("model".into(), "new".into());
        let effort = Choice::Select("effort".into(), "high".into());
        let mode = Choice::Mode("auto".into());
        let other = Choice::Toggle("web".into(), true);
        let controls = Controls {
            groups: [
                (Role::Model, model.clone(), false),
                (Role::Thinking, effort.clone(), false),
                (Role::Mode, mode.clone(), true),
                (Role::Other, other.clone(), false),
            ]
            .into_iter()
            .map(|(role, value, active)| Group {
                role,
                label: String::new(),
                values: vec![(String::new(), value, active)],
            })
            .collect(),
            ..Default::default()
        };
        let choices = [
            other.clone(),
            mode.clone(),
            effort.clone(),
            model.clone(),
            Choice::Select("model".into(), "stale".into()),
            Choice::Mode("removed-mode".into()),
        ];
        assert_eq!(
            validated(&controls, &choices),
            [model.clone(), effort.clone(), mode.clone(), other.clone()]
        );
        assert!(needs_sync(&controls, &[model.clone(), mode.clone()]));
        assert!(!needs_sync(&controls, &[mode]));

        let mut merged = vec![effort.clone(), Choice::Mode("auto".into())];
        merge_choice(&mut merged, model.clone(), &controls);
        assert_eq!(merged, [model, Choice::Mode("auto".into())]);
    }
}
