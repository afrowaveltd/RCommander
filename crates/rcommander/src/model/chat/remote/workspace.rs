//! Capture and check the exact workspace versions reviewed for remote ranges.

use super::Model;
use rc_core::content_identity::ContentFingerprint;
use rc_core::original_text::TextTarget;
use rc_core::workspace::Workspace;

pub(in crate::model::chat) struct WorkspaceVersion {
    pub digest: String,
    pub fingerprint: ContentFingerprint,
}

impl Model {
    pub(super) fn remote_workspace_versions(
        &self,
        workspace: &Workspace,
        include_ranges: bool,
    ) -> Result<Vec<WorkspaceVersion>, String> {
        let current = Workspace::load(&workspace.directory).map_err(|error| error.to_string())?;
        if &current != workspace || self.workspace() != Some(workspace) {
            return Err(self.t("ai.remote.scope_changed"));
        }
        let now = chrono::Utc::now().timestamp();
        let policy = self.workspace_text_policy(workspace, now)?;
        workspace
            .files
            .iter()
            .map(|file| {
                let target = TextTarget::capture(&file.copy, &policy, now)?;
                let span = if include_ranges {
                    target.total_bytes()
                } else {
                    0
                };
                let (digest, fingerprint) = target.checkpoint_identity(&policy, now, span)?;
                Ok(WorkspaceVersion {
                    digest,
                    fingerprint,
                })
            })
            .collect()
    }
}
