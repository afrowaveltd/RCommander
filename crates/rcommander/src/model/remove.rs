//! Removing a model through the provider's own interface, from the application (Phase 39.4).
//!
//! The headless rules live in [`rc_runtime::model_remove`]: what evidence a removal needs, when a review is
//! stale, and how an outcome is verified. This file is the application's half:
//!
//! * **Evidence gathering** that asks the provider what it has and what it has loaded, and reads the
//!   catalogue for the routes, locks and manual selection that reference the model.
//! * **A guard** that refuses to start a workload on a model whose removal is in flight, and refuses a
//!   removal while a run is using it — the two halves of the same race, closed from both ends.
//! * **A revalidated submission**: the review is compared against the world again immediately before the
//!   request, so an artifact that changed under the owner is not deleted.
//! * **Afterwards**: the catalogue entry is kept (history and the owner's configuration survive) and
//!   switched off, so nothing routes to a model that is no longer there, and the affected routes are
//!   reported with the repair path — never silently rewritten.

use super::{CommandOutcome, Model};
use rc_core::model_catalog::ModelProfile;
use rc_runtime::model_remove::{
    self, Known, RemovalEvidence, RemovalOutcome, RemovalRefusal, RouteUse,
};
use std::collections::BTreeSet;

/// What the owner is looking at before confirming a removal.
#[derive(Clone, Debug, PartialEq)]
pub struct RemovalDraft {
    /// The catalogue model the removal would act on.
    pub model_id: String,
    pub evidence: RemovalEvidence,
    /// A sentence about the last thing that happened here.
    pub status: String,
}

impl RemovalDraft {
    /// True when the reviewed state still permits the removal.
    pub fn can_remove(&self) -> bool {
        self.evidence.workloads.is_empty()
    }
}

impl Model {
    /// Open the removal review for one catalogue model.
    ///
    /// The evidence is gathered by asking the provider what it has and what it has loaded, and by reading
    /// this application's own routes and runs. It is an explicit action with a consequence, so unlike merely
    /// opening the library it does contact the provider.
    pub fn open_remove_review(&mut self, model_id: &str) -> CommandOutcome {
        let Some(profile) = self
            .settings
            .agent
            .model_catalog
            .models
            .iter()
            .find(|profile| profile.id == model_id)
            .cloned()
        else {
            let text = self.t("remove.refused.no_model");
            self.report_error(text.clone());
            return CommandOutcome::Failed(text);
        };
        let Some(connection) = self
            .settings
            .agent
            .model_catalog
            .connections
            .iter()
            .find(|connection| connection.id == profile.connection_id)
            .cloned()
        else {
            let text = self.t("remove.refused.unsupported");
            self.report_error(text.clone());
            return CommandOutcome::Failed(text);
        };
        let provider = match self.provider_for_connection(&connection) {
            Ok(provider) => provider,
            Err(message) => {
                self.report_error(message.clone());
                return CommandOutcome::Failed(message);
            }
        };
        let listing = provider.list_models();
        // Loaded and installed are different questions, and this is where they are asked separately: a
        // model in memory may be idle, so it is reported rather than treated as busy.
        let loaded = provider.model_loaded(&profile.model_id).ok().flatten();
        let known = self.removal_known(&profile);
        match model_remove::gather(&connection, &profile.model_id, listing, loaded, known) {
            Ok(evidence) => {
                self.removal_draft = Some(RemovalDraft {
                    model_id: profile.id.clone(),
                    evidence,
                    status: String::new(),
                });
                self.show_remove_window = true;
                let text = self.t("remove.opened");
                self.report(text);
                CommandOutcome::Ok
            }
            Err(refusal) => {
                let text = self.t(refusal.code());
                self.report_error(text.clone());
                CommandOutcome::Failed(text)
            }
        }
    }

    /// True while the removal window is open.
    pub fn remove_window_open(&self) -> bool {
        self.show_remove_window
    }

    /// The removal review currently shown.
    pub fn removal_draft(&self) -> Option<&RemovalDraft> {
        self.removal_draft.as_ref()
    }

    /// What this application knows about one model's use, for the removal evidence.
    fn removal_known(&self, profile: &ModelProfile) -> Known {
        let routes =
            model_remove::route_uses(&self.settings.agent.model_catalog.routes, &profile.id);
        let chat = rc_core::routing::chat_catalogue(&self.settings.agent.model_catalog);
        let selected_for_chat = chat.routes.iter().any(|route| {
            matches!(route.task.as_str(), "chat" | "default")
                && route.model_ids.first() == Some(&profile.id)
        });
        // The identifiers the board shows, so the owner can act on them.
        let workloads = self.workload_ids_using(&profile.id);
        let other_models = self
            .settings
            .agent
            .model_catalog
            .models
            .iter()
            .filter(|candidate| candidate.connection_id == profile.connection_id)
            .filter(|candidate| candidate.id != profile.id)
            .count();
        Known {
            routes,
            selected_for_chat,
            workloads,
            other_models,
        }
    }

    /// The live workloads whose recorded provider is this catalogue model.
    ///
    /// The board's own entry says which model a workload is on, and `running` is the one fact its durable
    /// record cannot hold — so the two are combined rather than a second registry being consulted.
    fn workload_ids_using(&self, model_id: &str) -> Vec<String> {
        let (entries, _) = self.workload_entries();
        entries
            .into_iter()
            .filter(|entry| entry.running)
            .filter(|entry| entry.status.provider.as_deref() == Some(model_id))
            .map(|entry| entry.status.workload)
            .collect()
    }

    /// True when a removal of this catalogue model is in flight.
    pub fn removal_in_flight(&self, model_id: &str) -> bool {
        self.removal_in_flight.contains(model_id)
    }

    /// Confirm the reviewed removal.
    ///
    /// Nothing is deleted until the evidence is revalidated against the world as it is *now*: a changed
    /// artifact, a started workload or a different connection refuses the removal rather than destroying
    /// something the owner did not read about.
    pub fn remove_approve(&mut self) -> CommandOutcome {
        let Some(draft) = self.removal_draft.clone() else {
            return CommandOutcome::None;
        };
        let Some(connection) = self
            .settings
            .agent
            .model_catalog
            .connections
            .iter()
            .find(|candidate| candidate.id == draft.evidence.connection_id)
            .cloned()
        else {
            let text = self.t(RemovalRefusal::StaleReview {
                reason: "the connection is gone".to_string(),
            }
            .code());
            self.report_error(text.clone());
            return CommandOutcome::Failed(text);
        };
        let provider = match self.provider_for_connection(&connection) {
            Ok(provider) => provider,
            Err(message) => {
                self.report_error(message.clone());
                return CommandOutcome::Failed(message);
            }
        };
        // Live workloads, freshly read: a run may have started while the review was open.
        let workloads = self.removal_workloads(&draft.model_id);
        if let Err(refusal) = model_remove::plan(
            &draft.evidence,
            &connection,
            provider.list_models(),
            &workloads,
        ) {
            let text = self.t(refusal.code());
            if let Some(draft) = self.removal_draft.as_mut() {
                draft.status = text.clone();
            }
            self.report_error(text.clone());
            return CommandOutcome::Failed(text);
        }
        // The guard closes the other half of the race: a workload cannot start on this model while the
        // request is in flight.
        self.removal_in_flight.insert(draft.model_id.clone());
        if let Ok(mut log) = self.audit.lock() {
            log.record(
                "ui",
                "model.remove",
                &format!("{}/{}", connection.base_url, draft.evidence.model),
                "",
                rc_core::audit::Verdict::Approved,
                &format!(
                    "{} bytes reported; {} route(s) reference it",
                    draft
                        .evidence
                        .reported_bytes
                        .map(|bytes| bytes.to_string())
                        .unwrap_or_else(|| "unknown".to_string()),
                    draft.evidence.routes.len()
                ),
            );
        }
        let outcome = model_remove::remove(provider.as_ref(), &connection, &draft.evidence.model);
        self.removal_in_flight.remove(&draft.model_id);
        match outcome {
            RemovalOutcome::Removed { model } => {
                self.removal_succeeded(&draft, &connection.base_url, &model);
                CommandOutcome::Ok
            }
            RemovalOutcome::StillPresent { .. } => {
                let text = self.t("remove.still_present");
                self.audit_removal(
                    &connection.base_url,
                    &draft.evidence.model,
                    "refused",
                    &text,
                );
                if let Some(draft) = self.removal_draft.as_mut() {
                    draft.status = text.clone();
                }
                self.report_error(text.clone());
                CommandOutcome::Failed(text)
            }
            RemovalOutcome::Refused { reason } => {
                let text = self.tf("remove.failed", &[("reason", &reason)]);
                self.audit_removal(
                    &connection.base_url,
                    &draft.evidence.model,
                    "refused",
                    &reason,
                );
                if let Some(draft) = self.removal_draft.as_mut() {
                    draft.status = text.clone();
                }
                self.report_error(text.clone());
                CommandOutcome::Failed(text)
            }
            RemovalOutcome::Unknown { reason } => {
                // The request left this process; claiming nothing changed would be a guess.
                let text = self.tf("remove.unknown_outcome", &[("reason", &reason)]);
                self.audit_removal(
                    &connection.base_url,
                    &draft.evidence.model,
                    "unknown",
                    &reason,
                );
                if let Some(draft) = self.removal_draft.as_mut() {
                    draft.status = text.clone();
                }
                self.report_error(text.clone());
                CommandOutcome::Failed(text)
            }
        }
    }

    /// The live workloads whose starting model is this catalogue model.
    fn removal_workloads(&self, model_id: &str) -> Vec<String> {
        self.workload_ids_using(model_id)
    }

    /// Write a verified removal into the catalogue and report what it affected.
    fn removal_succeeded(&mut self, draft: &RemovalDraft, endpoint: &str, model: &str) {
        let now = chrono::Local::now().timestamp();
        // The entry stays: it holds the owner's price, quota, capability and route decisions, and a later
        // reinstall must not have to rediscover them. It is switched off and stamped, so nothing routes to
        // a model that is no longer there.
        {
            let catalogue = &mut self.settings.agent.model_catalog;
            if let Some(profile) = catalogue
                .models
                .iter_mut()
                .find(|profile| profile.id == draft.model_id)
            {
                profile.enabled = false;
                profile.removed_at = Some(now);
            }
        }
        self.mark_settings_dirty();
        // Refresh the provider's observed metadata so the listing and the catalogue agree again.
        let mut catalogue = std::mem::take(&mut self.settings.agent.model_catalog);
        let _ = self.discover_connection_in(&mut catalogue, &draft.evidence.connection_id);
        self.settings.agent.model_catalog = catalogue;
        let affected = self.removal_affected_routes(&draft.evidence.routes);
        let text = self.tf("remove.removed", &[("model", model), ("routes", &affected)]);
        self.audit_removal(endpoint, model, "removed", &text);
        if let Some(draft) = self.removal_draft.as_mut() {
            draft.status = text.clone();
        }
        self.report(text);
        if !draft.evidence.routes.is_empty() {
            // The repair path is offered, not taken: replacing a model the owner chose is their decision.
            let hint = self.t("remove.routes.hint");
            self.report(hint);
        }
    }

    /// A sentence naming the routes the removal affected, with their locks.
    fn removal_affected_routes(&self, routes: &[RouteUse]) -> String {
        if routes.is_empty() {
            return self.t("remove.routes.none");
        }
        let names: Vec<String> = routes
            .iter()
            .map(|route| {
                let name = match rc_core::model_assignment::Responsibility::from_code(&route.task) {
                    Some(role) => self.t(role.label_key()),
                    None => route.task.clone(),
                };
                if route.locked {
                    format!("{name} ({})", self.t("remove.routes.locked"))
                } else {
                    name
                }
            })
            .collect();
        names.join(", ")
    }

    fn audit_removal(&self, endpoint: &str, model: &str, verdict: &str, detail: &str) {
        if let Ok(mut log) = self.audit.lock() {
            log.record(
                "ui",
                "model.remove_outcome",
                &format!("{endpoint}/{model}"),
                "",
                match verdict {
                    "removed" => rc_core::audit::Verdict::Allowed,
                    "unknown" => rc_core::audit::Verdict::NeedsApproval,
                    _ => rc_core::audit::Verdict::Refused,
                },
                detail,
            );
        }
    }

    /// Catalogue models this build could remove a model from, for the library's actions.
    pub fn removable_connections(&self) -> BTreeSet<String> {
        self.settings
            .agent
            .model_catalog
            .connections
            .iter()
            .filter(|connection| model_remove::can_remove(connection))
            .map(|connection| connection.id.clone())
            .collect()
    }
}
