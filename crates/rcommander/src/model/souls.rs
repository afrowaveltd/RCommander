//! Model-side SOUL profile editor actions (owner/agent-bound, provider/model-independent).
//!
//! The UI only edits profile data. No method here grants permissions, changes tool or
//! network policy, or touches private memory; the store lives inside the active profile
//! directory and rejects cross-owner access.

use super::Model;
use super::dialogs::SoulOptionsState;
use super::github_connections::profile_owner;
use rc_core::agent_soul::{AgentSoulStore, FACTORY_SOUL_ID, SoulProfile};

impl Model {
    pub(crate) fn soul_store(&self) -> Result<AgentSoulStore, String> {
        AgentSoulStore::for_profile(self.config_dir())
    }

    pub fn soul_owner(&self) -> String {
        profile_owner()
    }

    pub fn soul_profiles(&self, owner: &str) -> Vec<SoulProfile> {
        self.soul_store()
            .map(|store| store.list(owner))
            .unwrap_or_else(|_| vec![SoulProfile::factory()])
    }

    /// Load the editor state from disk on first open. The editor starts on the effective
    /// profile for the configured agent (selection/default/factory).
    pub fn soul_editor_ensure_loaded(&self, state: &mut SoulOptionsState) {
        if state.loaded {
            return;
        }
        state.owner = profile_owner();
        if state.agent.trim().is_empty() {
            state.agent = rc_core::agent_soul::CHAT_AGENT_ID.into();
        }
        let profile = self
            .soul_store()
            .map(|store| store.resolve(&state.owner, &state.agent))
            .unwrap_or_else(|_| SoulProfile::factory());
        state.load_profile(&profile);
        state.loaded = true;
    }

    pub fn soul_editor_select(&self, state: &mut SoulOptionsState, profile_id: &str) {
        state.owner = profile_owner();
        match self
            .soul_store()
            .ok()
            .and_then(|store| store.get(&state.owner, profile_id))
        {
            Some(profile) => {
                state.load_profile(&profile);
                state.status = self.t("soul.loaded");
                state.status_ok = true;
            }
            None => {
                state.status = self.t("soul.error");
                state.status_ok = false;
            }
        }
    }

    pub fn soul_editor_duplicate(&self, state: &mut SoulOptionsState) {
        state.owner = profile_owner();
        let Ok(mut store) = self.soul_store() else {
            state.status = self.t("soul.error");
            state.status_ok = false;
            return;
        };
        let name = if state.name.trim().is_empty() {
            "Custom profile"
        } else {
            state.name.trim()
        };
        match store.duplicate(&state.owner, &state.profile_id, name, now_seconds()) {
            Ok(profile) => {
                state.load_profile(&profile);
                state.status = self.t("soul.duplicated");
                state.status_ok = true;
            }
            Err(_) => {
                state.status = self.t("soul.error");
                state.status_ok = false;
            }
        }
    }

    pub fn soul_editor_save(&self, state: &mut SoulOptionsState) {
        state.owner = profile_owner();
        if state.profile_id == FACTORY_SOUL_ID {
            state.status = self.t("soul.factory_hint");
            state.status_ok = false;
            return;
        }
        let Ok(mut store) = self.soul_store() else {
            state.status = self.t("soul.error");
            state.status_ok = false;
            return;
        };
        match store.update(
            &state.owner,
            &state.profile_id,
            &state.name,
            &state.values,
            &state.personality,
            &state.professional_role,
            now_seconds(),
        ) {
            Ok(profile) => {
                state.load_profile(&profile);
                state.status = self.t("soul.saved");
                state.status_ok = true;
            }
            Err(error) => {
                state.status = if error == "soul.name_missing" {
                    self.t("soul.name_required")
                } else {
                    self.t("soul.error")
                };
                state.status_ok = false;
            }
        }
    }

    pub fn soul_editor_set_default(&self, state: &mut SoulOptionsState) {
        state.owner = profile_owner();
        let result = self.soul_store().and_then(|mut store| {
            store.set_default(&state.owner, &state.profile_id)?;
            Ok(())
        });
        match result {
            Ok(()) => {
                state.status = self.t("soul.default_set");
                state.status_ok = true;
            }
            Err(_) => {
                state.status = self.t("soul.error");
                state.status_ok = false;
            }
        }
    }

    pub fn soul_editor_select_for_agent(&self, state: &mut SoulOptionsState) {
        state.owner = profile_owner();
        let result = self.soul_store().and_then(|mut store| {
            store.select(&state.owner, state.agent.trim(), &state.profile_id)?;
            Ok(())
        });
        match result {
            Ok(()) => {
                state.status = self.t("soul.selected_for_agent");
                state.status_ok = true;
            }
            Err(_) => {
                state.status = if state.agent.trim().is_empty() {
                    self.t("soul.agent_required")
                } else {
                    self.t("soul.error")
                };
                state.status_ok = false;
            }
        }
    }

    pub fn soul_editor_restore_factory(&self, state: &mut SoulOptionsState) {
        state.owner = profile_owner();
        let result = self.soul_store().and_then(|mut store| {
            store.restore_factory_selection(&state.owner, state.agent.trim())?;
            store
                .resolve_explicit(&state.owner, state.agent.trim())
                .ok_or_else(|| "missing".to_string())
        });
        match result {
            Ok(profile) => {
                state.load_profile(&profile);
                state.status = self.t("soul.factory_restored");
                state.status_ok = true;
            }
            Err(_) => {
                state.status = self.t("soul.error");
                state.status_ok = false;
            }
        }
    }

    pub fn soul_editor_reset_values(&self, state: &mut SoulOptionsState) {
        state.owner = profile_owner();
        let result = self.soul_store().and_then(|mut store| {
            store.restore_factory_values(&state.owner, &state.profile_id, now_seconds())
        });
        match result {
            Ok(profile) => {
                state.load_profile(&profile);
                state.status = self.t("soul.values_restored");
                state.status_ok = true;
            }
            Err(_) => {
                state.status = self.t("soul.factory_hint");
                state.status_ok = false;
            }
        }
    }

    pub fn soul_editor_delete(&self, state: &mut SoulOptionsState) {
        state.owner = profile_owner();
        let result = self
            .soul_store()
            .and_then(|mut store| store.delete(&state.owner, &state.profile_id));
        match result {
            Ok(true) => {
                let fallback = self
                    .soul_store()
                    .map(|store| store.resolve(&state.owner, &state.agent))
                    .unwrap_or_else(|_| SoulProfile::factory());
                state.load_profile(&fallback);
                state.status = self.t("soul.deleted");
                state.status_ok = true;
            }
            Ok(false) | Err(_) => {
                state.status = self.t("soul.error");
                state.status_ok = false;
            }
        }
    }
}

fn now_seconds() -> i64 {
    chrono::Utc::now().timestamp()
}
