//! Native model state for CORE.UX.1 bidirectional shared previews (F3 viewer integration).

use super::Model;
use rc_runtime::capability_routing::RoutingAuthorization;
use rc_runtime::preview_sharing::{
    PreviewDestination, PreviewDisclosureSink, PreviewOpenTarget, PreviewSelection,
    PreviewShareDirection, PreviewShareRecord, PreviewShareRequest, PreviewSharingService,
    PreviewTransmission,
};

#[derive(Clone, Debug)]
pub struct DeliveredPreview {
    pub share_id: String,
    pub direction: PreviewShareDirection,
    pub recipient: String,
    pub destination: String,
    pub selection_label: String,
    pub summary: String,
    pub content_kind: String,
    pub payload_bytes: Vec<u8>,
    pub opened_in: PreviewOpenTarget,
}

impl DeliveredPreview {
    pub fn text(&self) -> Option<String> {
        if self.content_kind == "code_lines" {
            String::from_utf8(self.payload_bytes.clone()).ok()
        } else {
            None
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct PreviewShareUiState {
    /// Share dialog is open (opened from the F3 viewer or a context action).
    pub open: bool,
    pub source_path: String,
    pub workspace: String,
    pub source_kind: String,
    pub direction: String,
    pub agent_id: String,
    pub order_id: String,
    pub line_start: String,
    pub line_end: String,
    pub crop_x: String,
    pub crop_y: String,
    pub crop_width: String,
    pub crop_height: String,
    pub destination_remote: bool,
    pub remote_endpoint: String,
    pub allow_remote_disclosure: bool,
    pub status: Option<String>,
    pub shares: Vec<PreviewShareRecord>,
    /// Agent-to-user offer currently presented in the recipient dialog.
    pub pending_offer_dialog: Option<String>,
    pub accept_target: PreviewOpenTargetState,
    pub delivered: Vec<DeliveredPreview>,
    /// Last pre-disclosure summary shown before the user confirmed the share.
    pub last_disclosure_summary: Option<String>,
    pub last_error: Option<String>,
    pub last_refresh: Option<std::time::Instant>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum PreviewOpenTargetState {
    #[default]
    ViewerWindow,
    LeftPanel,
    RightPanel,
}

impl PreviewOpenTargetState {
    pub fn to_target(self) -> PreviewOpenTarget {
        match self {
            Self::ViewerWindow => PreviewOpenTarget::ViewerWindow,
            Self::LeftPanel => PreviewOpenTarget::LeftPanel,
            Self::RightPanel => PreviewOpenTarget::RightPanel,
        }
    }
    pub fn from_target(target: PreviewOpenTarget) -> Self {
        match target {
            PreviewOpenTarget::ViewerWindow => Self::ViewerWindow,
            PreviewOpenTarget::LeftPanel => Self::LeftPanel,
            PreviewOpenTarget::RightPanel => Self::RightPanel,
        }
    }
}

struct CaptureSink(Vec<PreviewTransmission>);
impl PreviewDisclosureSink for CaptureSink {
    fn transmit(&mut self, transmission: &PreviewTransmission) {
        self.0.push(transmission.clone());
    }
}

fn now_seconds() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0)
}

impl Model {
    pub fn preview_share_service(&self) -> Option<PreviewSharingService> {
        let store = self.durable_task_store.clone()?;
        Some(PreviewSharingService::new(
            store,
            rc_runtime::session_store::profile_identity(&self.config_dir()),
            Some(self.config_dir().join("orders")),
        ))
    }

    pub fn preview_share_owner_auth(&self) -> RoutingAuthorization {
        RoutingAuthorization::owner()
    }

    pub fn preview_share_refresh(&mut self) {
        let Some(service) = self.preview_share_service() else {
            return;
        };
        if let Ok(shares) = service.list_shares() {
            self.preview_share.shares = shares;
        }
        self.preview_share.pending_offer_dialog = self
            .preview_share
            .shares
            .iter()
            .find(|share| {
                share.direction == PreviewShareDirection::AgentToUser
                    && share.state == rc_runtime::preview_sharing::PreviewShareState::Offered
            })
            .map(|share| share.id.clone());
    }

    /// Calm 1 s poll so an external agent's preview offer appears without user action.
    pub fn poll_preview_share(&mut self) -> bool {
        if self.durable_task_store.is_none() {
            return false;
        }
        let due = self
            .preview_share
            .last_refresh
            .is_none_or(|at| at.elapsed() >= std::time::Duration::from_secs(1));
        if due {
            self.preview_share.last_refresh = Some(std::time::Instant::now());
            self.preview_share_refresh();
        }
        self.preview_share.pending_offer_dialog.is_some()
    }

    pub fn preview_share_can_invite(&self) -> bool {
        self.viewer.is_some()
    }

    /// Open the share form for the current F3 preview. The form defaults to a code-lines
    /// selection for text previews and an image-crop selection for image previews; the user
    /// must still choose an explicit range/crop before the exact content can be disclosed.
    pub fn preview_share_open_from_viewer(&mut self) -> bool {
        let Some(viewer) = self.viewer.as_ref() else {
            return false;
        };
        let path = std::path::PathBuf::from(&viewer.path);
        let extension = path
            .extension()
            .and_then(|value| value.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let image = matches!(
            extension.as_str(),
            "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp"
        );
        let workspace = path
            .parent()
            .map(|parent| parent.to_string_lossy().to_string())
            .unwrap_or_default();
        self.preview_share.open = true;
        self.preview_share.source_path = path.to_string_lossy().to_string();
        self.preview_share.workspace = workspace;
        self.preview_share.source_kind = if image { "image" } else { "code" }.into();
        self.preview_share.direction = "user_to_agent".into();
        if self.preview_share.agent_id.trim().is_empty() {
            self.preview_share.agent_id = "agent:qwen".into();
        }
        self.preview_share.line_start = "1".into();
        self.preview_share.line_end = "1".into();
        self.preview_share.crop_x = "0".into();
        self.preview_share.crop_y = "0".into();
        self.preview_share.crop_width = "64".into();
        self.preview_share.crop_height = "64".into();
        self.preview_share.destination_remote = false;
        self.preview_share.remote_endpoint.clear();
        self.preview_share.allow_remote_disclosure = false;
        self.preview_share.status = None;
        self.preview_share.last_error = None;
        self.preview_share.last_disclosure_summary = None;
        self.preview_share_refresh();
        true
    }

    fn preview_share_selection_from_form(&self) -> Result<PreviewSelection, String> {
        if self.preview_share.source_kind == "image" {
            let x = self
                .preview_share
                .crop_x
                .trim()
                .parse::<u32>()
                .map_err(|_| "preview_share.invalid_crop".to_string())?;
            let y = self
                .preview_share
                .crop_y
                .trim()
                .parse::<u32>()
                .map_err(|_| "preview_share.invalid_crop".to_string())?;
            let width = self
                .preview_share
                .crop_width
                .trim()
                .parse::<u32>()
                .map_err(|_| "preview_share.invalid_crop".to_string())?;
            let height = self
                .preview_share
                .crop_height
                .trim()
                .parse::<u32>()
                .map_err(|_| "preview_share.invalid_crop".to_string())?;
            Ok(PreviewSelection::ImageCrop {
                x,
                y,
                width,
                height,
            })
        } else {
            let start_line = self
                .preview_share
                .line_start
                .trim()
                .parse::<u32>()
                .map_err(|_| "preview_share.invalid_lines".to_string())?;
            let end_line = self
                .preview_share
                .line_end
                .trim()
                .parse::<u32>()
                .map_err(|_| "preview_share.invalid_lines".to_string())?;
            Ok(PreviewSelection::CodeLines {
                start_line,
                end_line,
            })
        }
    }

    pub fn preview_share_destination_from_form(&self) -> PreviewDestination {
        if self.preview_share.destination_remote {
            PreviewDestination::RemoteEndpoint {
                endpoint: self.preview_share.remote_endpoint.trim().to_string(),
            }
        } else {
            PreviewDestination::LocalProfile
        }
    }

    /// Live pre-disclosure summary shown before the user confirms: recipient, exact content and
    /// local/remote destination.
    pub fn preview_share_form_summary(&self) -> String {
        let content = match self.preview_share_selection_from_form() {
            Ok(selection) => selection.content_label(),
            Err(_) => self.t("preview_share.invalid_selection").to_string(),
        };
        let destination = match self.preview_share_destination_from_form() {
            PreviewDestination::LocalProfile => {
                self.t("preview_share.destination.local").to_string()
            }
            PreviewDestination::RemoteEndpoint { endpoint } => {
                format!("{} {endpoint}", self.t("preview_share.destination.remote"))
            }
        };
        format!(
            "{}: {} | {}: {} | {}: {}",
            self.t("preview_share.recipient"),
            self.preview_share.agent_id.trim(),
            self.t("preview_share.exact_content"),
            content,
            self.t("preview_share.destination_label"),
            destination
        )
    }

    /// Create a visible, revocable share offer from the current form. Nothing is transmitted by
    /// this call; the pre-disclosure summary is stored for the confirmation dialog.
    pub fn preview_share_submit_form(&mut self) -> bool {
        let Some(service) = self.preview_share_service() else {
            self.preview_share.last_error = Some("preview_share.storage_unavailable".into());
            return false;
        };
        let selection = match self.preview_share_selection_from_form() {
            Ok(selection) => selection,
            Err(code) => {
                self.preview_share.last_error = Some(code);
                return false;
            }
        };
        let destination = self.preview_share_destination_from_form();
        let request = PreviewShareRequest {
            direction: PreviewShareDirection::UserToAgent,
            agent_id: self.preview_share.agent_id.trim().to_string(),
            order_id: if self.preview_share.order_id.trim().is_empty() {
                None
            } else {
                Some(self.preview_share.order_id.trim().to_string())
            },
            assignment_revision: None,
            workspace: std::path::PathBuf::from(self.preview_share.workspace.trim()),
            source_path: std::path::PathBuf::from(self.preview_share.source_path.trim()),
            selection,
            destination,
            allow_remote_disclosure: self.preview_share.allow_remote_disclosure,
        };
        let summary = self.preview_share_form_summary();
        match service.create_share(&self.preview_share_owner_auth(), request, now_seconds()) {
            Ok(record) => {
                self.preview_share.last_disclosure_summary = Some(
                    rc_runtime::preview_sharing::PreviewSharingService::disclosure_summary(&record),
                );
                self.preview_share.last_error = None;
                self.preview_share.status = Some("preview_share.created".into());
                self.preview_share.open = false;
                let _ = summary;
                self.preview_share_refresh();
                true
            }
            Err(error) => {
                self.preview_share.last_error = Some(error.code().to_string());
                false
            }
        }
    }

    /// Local demonstration seam: an authenticated agent offers a preview to the user.
    pub fn preview_share_offer_as_agent(
        &mut self,
        agent_id: &str,
        workspace: &std::path::Path,
        source_path: &std::path::Path,
        selection: PreviewSelection,
    ) -> bool {
        let Some(service) = self.preview_share_service() else {
            return false;
        };
        let agent = RoutingAuthorization::external(agent_id, Default::default());
        let request = PreviewShareRequest {
            direction: PreviewShareDirection::AgentToUser,
            agent_id: agent_id.to_string(),
            order_id: None,
            assignment_revision: None,
            workspace: workspace.to_path_buf(),
            source_path: source_path.to_path_buf(),
            selection,
            destination: PreviewDestination::LocalProfile,
            allow_remote_disclosure: false,
        };
        match service.create_share(&agent, request, now_seconds()) {
            Ok(_) => {
                self.preview_share_refresh();
                true
            }
            Err(error) => {
                self.preview_share.last_error = Some(error.code().to_string());
                false
            }
        }
    }

    /// The user accepts an agent's preview offer, chooses where it opens, and the exact
    /// authorized payload is delivered (and recorded locally for display).
    pub fn preview_share_accept_offer(
        &mut self,
        share_id: &str,
        target: PreviewOpenTarget,
    ) -> bool {
        let Some(service) = self.preview_share_service() else {
            return false;
        };
        let owner = self.preview_share_owner_auth();
        let accepted = match service.accept_share(&owner, share_id, Some(target), now_seconds()) {
            Ok(record) => record,
            Err(error) => {
                self.preview_share.last_error = Some(error.code().to_string());
                return false;
            }
        };
        let mut sink = CaptureSink(Vec::new());
        let transmission = match service.transmit_share(&owner, share_id, &mut sink, now_seconds())
        {
            Ok(transmission) => transmission,
            Err(error) => {
                self.preview_share.last_error = Some(error.code().to_string());
                return false;
            }
        };
        let delivered = DeliveredPreview {
            share_id: accepted.id.clone(),
            direction: accepted.direction,
            recipient: accepted.recipient_principal.clone(),
            destination: accepted.destination.code(),
            selection_label: accepted.selection.content_label(),
            summary: transmission.content_summary.clone(),
            content_kind: transmission.content_kind.clone(),
            payload_bytes: transmission.payload_bytes.clone(),
            opened_in: target,
        };
        self.preview_share.delivered.push(delivered);
        if self.preview_share.delivered.len() > 8 {
            let drain = self.preview_share.delivered.len() - 8;
            self.preview_share.delivered.drain(0..drain);
        }
        match target {
            PreviewOpenTarget::ViewerWindow => {
                self.show_shared_preview_window = true;
                self.shared_preview_window_id = Some(accepted.id.clone());
            }
            PreviewOpenTarget::LeftPanel => {
                self.set_panel_shared_preview(super::Side::Left, Some(accepted.id.clone()));
            }
            PreviewOpenTarget::RightPanel => {
                self.set_panel_shared_preview(super::Side::Right, Some(accepted.id.clone()));
            }
        }
        self.preview_share.pending_offer_dialog = None;
        self.preview_share.status = Some("preview_share.opened".into());
        self.preview_share_refresh();
        true
    }

    /// For the local owner's own invitation demonstration: the invited agent accepts and receives
    /// the exact authorized content. This is an explicit demo action, never automatic.
    pub fn preview_share_agent_accept_demo(&mut self, share_id: &str) -> bool {
        let Some(record) = self
            .preview_share
            .shares
            .iter()
            .find(|share| share.id == share_id)
            .cloned()
        else {
            return false;
        };
        let Some(service) = self.preview_share_service() else {
            return false;
        };
        let agent = RoutingAuthorization::external(&record.agent_id, Default::default());
        if let Err(error) = service.accept_share(&agent, share_id, None, now_seconds()) {
            self.preview_share.last_error = Some(error.code().to_string());
            return false;
        }
        let mut sink = CaptureSink(Vec::new());
        match service.transmit_share(&agent, share_id, &mut sink, now_seconds()) {
            Ok(transmission) => {
                self.preview_share.delivered.push(DeliveredPreview {
                    share_id: record.id.clone(),
                    direction: record.direction,
                    recipient: record.recipient_principal.clone(),
                    destination: record.destination.code(),
                    selection_label: record.selection.content_label(),
                    summary: transmission.content_summary.clone(),
                    content_kind: transmission.content_kind.clone(),
                    payload_bytes: transmission.payload_bytes.clone(),
                    opened_in: PreviewOpenTarget::ViewerWindow,
                });
                self.preview_share.status = Some("preview_share.delivered".into());
                self.preview_share_refresh();
                true
            }
            Err(error) => {
                self.preview_share.last_error = Some(error.code().to_string());
                false
            }
        }
    }

    pub fn preview_share_revoke(&mut self, share_id: &str) -> bool {
        let Some(service) = self.preview_share_service() else {
            return false;
        };
        match service.revoke_share(&self.preview_share_owner_auth(), share_id, now_seconds()) {
            Ok(_) => {
                self.preview_share.status = Some("preview_share.revoked".into());
                self.preview_share_refresh();
                true
            }
            Err(error) => {
                self.preview_share.last_error = Some(error.code().to_string());
                false
            }
        }
    }

    pub fn preview_share_delivered(&self, share_id: &str) -> Option<&DeliveredPreview> {
        self.preview_share
            .delivered
            .iter()
            .rev()
            .find(|row| row.share_id == share_id)
    }

    pub fn set_panel_shared_preview(&mut self, side: super::Side, share_id: Option<String>) {
        let show = share_id.is_some();
        {
            let panel = match side {
                super::Side::Left => &mut self.left,
                super::Side::Right => &mut self.right,
            };
            panel.shared_preview_id = share_id;
            panel.shared_preview = show;
            if show {
                panel.chat = false;
                panel.workload = false;
                panel.providers = false;
                panel.billing = false;
                panel.library = false;
                panel.workplace = false;
                panel.activity = false;
                panel.activity_process = None;
            }
        }
        if show {
            self.focus = side;
        }
        self.report(self.t(if show {
            "preview_share.pane.opened"
        } else {
            "preview_share.pane.closed"
        }));
    }

    pub fn panel_shows_shared_preview(&self, side: super::Side) -> bool {
        self.panel(side).shared_preview
    }

    pub fn preview_share_close_library(&mut self, share_id: &str) {
        for side in [super::Side::Left, super::Side::Right] {
            if self.panel(side).shared_preview_id.as_deref() == Some(share_id) {
                self.set_panel_shared_preview(side, None);
            }
        }
        if self.shared_preview_window_id.as_deref() == Some(share_id) {
            self.show_shared_preview_window = false;
            self.shared_preview_window_id = None;
        }
    }
}
