use super::*;
use crate::model::{DocumentPlacement, Model, ViewerMode, ViewerState};
use rc_core::config::Settings;
use rc_core::location::Location;
use rc_runtime::preview_sharing::{PreviewDestination, PreviewSelection};
use rc_runtime::session_store::{SESSION_DATABASE_FILE, profile_identity};

fn fixture() -> (tempfile::TempDir, Model) {
    let dir = tempfile::tempdir().unwrap();
    let files = dir.path().join("files");
    let other = dir.path().join("other");
    std::fs::create_dir_all(&files).unwrap();
    std::fs::create_dir_all(&other).unwrap();
    let source = files.join("main.rs");
    std::fs::write(&source, "fn main() {\n    let a = 1;\n    let b = 2;\n}\n").unwrap();
    let locale_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../rc-i18n/locales");
    let mut model = Model::boot(
        Settings::default(),
        Box::new(crate::i18n::TranslatorStrings::discover(&locale_dir, "en")),
        Location::local(&files),
        Location::local(&other),
    );
    let profile = dir.path().join("profile");
    std::fs::create_dir_all(&profile).unwrap();
    model.config_dir_override = Some(profile.clone());
    let store = rc_runtime::durable_tasks::SqliteTaskStore::open_for_profile(
        profile.join(SESSION_DATABASE_FILE),
        &profile_identity(&profile),
    )
    .unwrap();
    model.durable_task_store = Some(store);
    model.viewer = Some(ViewerState {
        placement: DocumentPlacement::Floating,
        path: source.to_string_lossy().to_string(),
        mode: ViewerMode::Text,
        title: "main.rs".into(),
        ..Default::default()
    });
    (dir, model)
}

#[test]
fn user_invites_agent_to_selected_code_lines_from_viewer_and_share_is_visible_revocable() {
    let (dir, mut model) = fixture();
    let files = dir.path().join("files");
    assert!(model.preview_share_open_from_viewer());
    assert!(model.preview_share.open);
    assert_eq!(model.preview_share.source_kind, "code");
    model.preview_share.agent_id = "agent:qwen".into();
    model.preview_share.line_start = "2".into();
    model.preview_share.line_end = "2".into();
    let summary = model.preview_share_form_summary();
    assert!(summary.contains("agent:qwen"));
    assert!(summary.contains("source lines 2-2"));
    assert!(summary.contains(&model.t("preview_share.destination.local")));
    dispatch_action(&mut model, Action::SubmitForm);
    assert!(!model.preview_share.open);
    assert_eq!(model.preview_share.shares.len(), 1);
    let share = model.preview_share.shares[0].clone();
    assert_eq!(
        share.direction,
        rc_runtime::preview_sharing::PreviewShareDirection::UserToAgent
    );
    assert_eq!(share.state, PreviewShareState::Offered);
    assert_eq!(share.recipient_principal, "agent:qwen");
    let before = model.preview_share.delivered.len();
    assert_eq!(before, 0);
    let disclosure = model.preview_share.last_disclosure_summary.clone().unwrap();
    assert!(disclosure.contains("agent:qwen"));
    assert!(disclosure.contains("source lines 2-2"));
    // The invited agent accepts (local demo seam) and receives ONLY line 2.
    dispatch_action(&mut model, Action::AcceptOfferDemo(share.id.clone()));
    let delivered = model.preview_share_delivered(&share.id).unwrap();
    assert_eq!(delivered.text().as_deref(), Some("    let a = 1;"));
    assert!(!delivered.text().unwrap().contains("fn main"));
    assert_eq!(delivered.destination, "local");
    // Visible state: delivered, then revocable through the dispatcher; revoking stops new access.
    let updated = model
        .preview_share
        .shares
        .iter()
        .find(|row| row.id == share.id)
        .unwrap();
    assert_eq!(updated.state, PreviewShareState::Delivered);
    dispatch_action(&mut model, Action::Revoke(share.id.clone()));
    let revoked = model
        .preview_share
        .shares
        .iter()
        .find(|row| row.id == share.id)
        .unwrap();
    assert_eq!(revoked.state, PreviewShareState::Revoked);
    let _ = files;
    // Remote form summary shows the exact destination before disclosure.
    assert!(model.preview_share_open_from_viewer());
    model.preview_share.destination_remote = true;
    model.preview_share.remote_endpoint = "https://remote.example/agent".into();
    model.preview_share.line_start = "1".into();
    model.preview_share.line_end = "1".into();
    let summary = model.preview_share_form_summary();
    assert!(summary.contains("https://remote.example/agent"));
    assert!(summary.contains(&model.t("preview_share.destination.remote")));
    dispatch_action(&mut model, Action::CloseForm);
    assert!(!model.preview_share.open);
}

#[test]
fn agent_offers_image_crop_to_user_who_chooses_panel_and_sees_only_crop() {
    let (dir, mut model) = fixture();
    let files = dir.path().join("files");
    let image_path = files.join("chart.png");
    let mut img = image::RgbaImage::new(24, 12);
    for (x, y, pixel) in img.enumerate_pixels_mut() {
        *pixel = image::Rgba([(x * 8) as u8, (y * 16) as u8, 99, 255]);
    }
    img.save(&image_path).unwrap();
    assert!(model.preview_share_offer_as_agent(
        "agent:qwen",
        &files,
        &image_path,
        PreviewSelection::ImageCrop {
            x: 4,
            y: 3,
            width: 5,
            height: 4,
        },
    ));
    model.preview_share_refresh();
    let offer = model.preview_share.pending_offer_dialog.clone().unwrap();
    let share = model
        .preview_share
        .shares
        .iter()
        .find(|row| row.id == offer)
        .cloned()
        .unwrap();
    assert_eq!(
        share.direction,
        rc_runtime::preview_sharing::PreviewShareDirection::AgentToUser
    );
    assert_eq!(share.recipient_principal, "owner");
    assert_eq!(share.selection.content_label(), "image crop x=4 y=3 5x4 px");
    // The user selects the left panel as the place to open the preview.
    dispatch_action(
        &mut model,
        Action::SetTarget(PreviewOpenTargetState::LeftPanel),
    );
    dispatch_action(&mut model, Action::AcceptOffer(offer.clone()));
    assert_eq!(
        model.panel_surface(Side::Left),
        Some(PanelSurface::SharedPreview)
    );
    assert_eq!(
        model.panel(Side::Left).shared_preview_id.as_deref(),
        Some(offer.as_str())
    );
    let delivered = model.preview_share_delivered(&offer).unwrap();
    assert_eq!(delivered.opened_in, PreviewOpenTarget::LeftPanel);
    let decoded = image::load_from_memory(&delivered.payload_bytes)
        .unwrap()
        .to_rgba8();
    assert_eq!(decoded.dimensions(), (5, 4));
    // Closing the preview returns the panel to its file listing state.
    dispatch_action(&mut model, Action::ClosePreview(offer.clone()));
    assert_eq!(model.panel_surface(Side::Left), None);
    assert_eq!(model.panel(Side::Left).location(), &Location::local(&files));
    // Another offer opened in the viewer window.
    assert!(model.preview_share_offer_as_agent(
        "agent:qwen",
        &files,
        &image_path,
        PreviewSelection::ImageCrop {
            x: 0,
            y: 0,
            width: 3,
            height: 3,
        },
    ));
    model.preview_share_refresh();
    let offer2 = model.preview_share.pending_offer_dialog.clone().unwrap();
    dispatch_action(
        &mut model,
        Action::SetTarget(PreviewOpenTargetState::ViewerWindow),
    );
    dispatch_action(&mut model, Action::AcceptOffer(offer2.clone()));
    assert!(model.show_shared_preview_window);
    assert_eq!(
        model.shared_preview_window_id.as_deref(),
        Some(offer2.as_str())
    );
    dispatch_action(&mut model, Action::ClosePreview(offer2.clone()));
    assert!(!model.show_shared_preview_window);
}

#[test]
fn preview_share_validation_is_explicit_and_remote_destination_is_shown_in_summary() {
    let (_dir, mut model) = fixture();
    assert!(model.preview_share_open_from_viewer());
    model.preview_share.line_start = "0".into();
    model.preview_share.line_end = "2".into();
    dispatch_action(&mut model, Action::SubmitForm);
    assert!(model.preview_share.last_error.is_some());
    assert!(model.preview_share.shares.is_empty());
    // A remote share form requires an endpoint and explicit remote authorization checkbox; the
    // destination is displayed before confirmation.
    model.preview_share.line_start = "1".into();
    model.preview_share.line_end = "1".into();
    model.preview_share.destination_remote = true;
    model.preview_share.remote_endpoint = "".into();
    dispatch_action(&mut model, Action::SubmitForm);
    assert!(model.preview_share.last_error.is_some());
    assert!(model.preview_share.shares.is_empty());
    model.preview_share.remote_endpoint = "https://remote.example/agent".into();
    model.preview_share.allow_remote_disclosure = true;
    let summary = model.preview_share_form_summary();
    assert!(summary.contains("https://remote.example/agent"));
    dispatch_action(&mut model, Action::SubmitForm);
    assert_eq!(model.preview_share.shares.len(), 1);
    let share = &model.preview_share.shares[0];
    assert_eq!(
        share.destination,
        PreviewDestination::RemoteEndpoint {
            endpoint: "https://remote.example/agent".into()
        }
    );
    assert!(share.allow_remote_disclosure);
    let _ = PreviewDestination::LocalProfile;
}

#[test]
fn user_invites_agent_with_image_crop_and_stale_source_is_rejected_before_delivery() {
    let (dir, mut model) = fixture();
    let files = dir.path().join("files");
    let image_path = files.join("diagram.png");
    let mut img = image::RgbaImage::new(20, 10);
    for (x, y, pixel) in img.enumerate_pixels_mut() {
        *pixel = image::Rgba([(x * 5) as u8, (y * 10) as u8, 7, 255]);
    }
    img.save(&image_path).unwrap();
    // User -> agent with an explicit image crop.
    model.viewer = Some(ViewerState {
        placement: DocumentPlacement::Floating,
        path: image_path.to_string_lossy().to_string(),
        mode: ViewerMode::Image,
        title: "diagram.png".into(),
        ..Default::default()
    });
    assert!(model.preview_share_open_from_viewer());
    assert_eq!(model.preview_share.source_kind, "image");
    model.preview_share.agent_id = "agent:qwen".into();
    model.preview_share.crop_x = "3".into();
    model.preview_share.crop_y = "2".into();
    model.preview_share.crop_width = "5".into();
    model.preview_share.crop_height = "4".into();
    let summary = model.preview_share_form_summary();
    assert!(summary.contains("image crop x=3 y=2 5x4 px"));
    dispatch_action(&mut model, Action::SubmitForm);
    let share = model.preview_share.shares[0].clone();
    dispatch_action(&mut model, Action::AcceptOfferDemo(share.id.clone()));
    let delivered = model.preview_share_delivered(&share.id).unwrap();
    let decoded = image::load_from_memory(&delivered.payload_bytes)
        .unwrap()
        .to_rgba8();
    assert_eq!(decoded.dimensions(), (5, 4));
    // Stale code selection: the source changes after the offer; transmission is refused and the
    // recording/display path receives nothing new.
    let code_path = files.join("main.rs");
    model.viewer = Some(ViewerState {
        placement: DocumentPlacement::Floating,
        path: code_path.to_string_lossy().to_string(),
        mode: ViewerMode::Text,
        title: "main.rs".into(),
        ..Default::default()
    });
    assert!(model.preview_share_open_from_viewer());
    model.preview_share.agent_id = "agent:qwen".into();
    model.preview_share.line_start = "2".into();
    model.preview_share.line_end = "2".into();
    dispatch_action(&mut model, Action::SubmitForm);
    let stale = model
        .preview_share
        .shares
        .iter()
        .find(|row| row.state == PreviewShareState::Offered)
        .cloned()
        .unwrap();
    std::fs::write(&code_path, "fn main() {\n    let a = 99;\n}\n").unwrap();
    let delivered_before = model.preview_share.delivered.len();
    assert!(!model.preview_share_agent_accept_demo(&stale.id));
    assert_eq!(
        model.preview_share.last_error.as_deref(),
        Some("stale_selection")
    );
    assert_eq!(model.preview_share.delivered.len(), delivered_before);
    assert!(
        model
            .preview_share
            .delivered
            .iter()
            .all(|row| row.share_id != stale.id)
    );
}
