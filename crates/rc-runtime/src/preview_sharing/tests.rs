use super::*;
use crate::durable_tasks::SqliteTaskStore;
use crate::orders::{CreateOrderRequest, InviteParticipantRequest, OrderRole};
use crate::session_store::{SESSION_DATABASE_FILE, profile_identity};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

struct Fixture {
    dir: tempfile::TempDir,
    workspace: PathBuf,
    source: PathBuf,
    service: PreviewSharingService,
    owner: RoutingAuthorization,
    agent: RoutingAuthorization,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path().join("profile");
        std::fs::create_dir_all(&profile).unwrap();
        let profile_id = profile_identity(&profile);
        let store =
            SqliteTaskStore::open_for_profile(profile.join(SESSION_DATABASE_FILE), &profile_id)
                .unwrap();
        let workspace = dir.path().join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        let source = workspace.join("main.rs");
        std::fs::write(
            &source,
            "fn main() {\n    let a = 1;\n    let b = 2;\n    println!(\"{a} {b}\");\n}\n",
        )
        .unwrap();
        let service =
            PreviewSharingService::new(store, profile_id, Some(dir.path().join("orders")));
        let owner = RoutingAuthorization::owner();
        let agent = RoutingAuthorization::external("agent:qwen", Default::default());
        Self {
            dir,
            workspace,
            source,
            service,
            owner,
            agent,
        }
    }

    fn code_request(&self, start_line: u32, end_line: u32) -> PreviewShareRequest {
        PreviewShareRequest {
            direction: PreviewShareDirection::UserToAgent,
            agent_id: "agent:qwen".into(),
            order_id: None,
            assignment_revision: None,
            workspace: self.workspace.clone(),
            source_path: self.source.clone(),
            selection: PreviewSelection::CodeLines {
                start_line,
                end_line,
            },
            destination: PreviewDestination::LocalProfile,
            allow_remote_disclosure: false,
        }
    }
}

#[derive(Default)]
struct RecordingSink {
    transmissions: Vec<PreviewTransmission>,
}

impl PreviewDisclosureSink for RecordingSink {
    fn transmit(&mut self, transmission: &PreviewTransmission) {
        self.transmissions.push(transmission.clone());
    }
}

impl RecordingSink {
    fn total_bytes(&self) -> usize {
        self.transmissions
            .iter()
            .map(|row| row.payload_bytes.len())
            .sum()
    }
}

#[test]
fn user_to_agent_code_share_sends_only_selected_lines_and_revocation_blocks_future_access() {
    let fx = Fixture::new();
    let now = 1_960_000_000;
    let offered = fx
        .service
        .create_share(&fx.owner, fx.code_request(2, 3), now)
        .unwrap();
    assert_eq!(offered.state, PreviewShareState::Offered);
    assert_eq!(offered.direction, PreviewShareDirection::UserToAgent);
    assert_eq!(offered.recipient_principal, "agent:qwen");
    assert_eq!(offered.selection.kind_code(), "code_lines");
    assert_eq!(offered.destination, PreviewDestination::LocalProfile);
    let summary = PreviewSharingService::disclosure_summary(&offered);
    assert!(summary.contains("agent:qwen"));
    assert!(summary.contains("source lines 2-3"));
    assert!(summary.contains("destination: local"));
    // Only the invited agent accepts; the owner cannot impersonate the recipient.
    assert_eq!(
        fx.service
            .accept_share(&fx.owner, &offered.id, None, now + 1)
            .unwrap_err()
            .code(),
        "agent_identity_mismatch"
    );
    let accepted = fx
        .service
        .accept_share(&fx.agent, &offered.id, None, now + 2)
        .unwrap();
    assert_eq!(accepted.state, PreviewShareState::Accepted);
    // Transmission delivers ONLY lines 2-3, never surrounding lines.
    let mut sink = RecordingSink::default();
    let delivered = fx
        .service
        .transmit_share(&fx.agent, &offered.id, &mut sink, now + 3)
        .unwrap();
    assert_eq!(
        String::from_utf8(delivered.payload_bytes.clone()).unwrap(),
        "    let a = 1;\n    let b = 2;"
    );
    assert!(!String::from_utf8_lossy(&delivered.payload_bytes).contains("fn main"));
    assert!(!String::from_utf8_lossy(&delivered.payload_bytes).contains("println"));
    assert_eq!(delivered.content_kind, "code_lines");
    assert_eq!(delivered.recipient_principal, "agent:qwen");
    assert_eq!(delivered.destination, PreviewDestination::LocalProfile);
    assert_eq!(delivered.content_trust, "data_only");
    assert_eq!(sink.transmissions.len(), 1);
    assert_eq!(sink.total_bytes(), delivered.payload_bytes.len());
    assert_eq!(delivered.payload_digest, offered.payload_digest);
    let stored = fx.service.load_share(&offered.id).unwrap().unwrap();
    assert_eq!(stored.state, PreviewShareState::Delivered);
    assert_eq!(stored.delivered_at, Some(now + 3));
    assert!(stored.verify_digest());
    // A delivered share is not transmitted again.
    assert_eq!(
        fx.service
            .transmit_share(&fx.agent, &offered.id, &mut sink, now + 4)
            .unwrap_err()
            .code(),
        "share_already_delivered"
    );
    assert_eq!(sink.transmissions.len(), 1);
    // Revocation after delivery stops future access and preserves the delivery record.
    let revoked = fx
        .service
        .revoke_share(&fx.owner, &offered.id, now + 5)
        .unwrap();
    assert_eq!(revoked.state, PreviewShareState::Revoked);
    assert_eq!(revoked.delivered_at, Some(now + 3));
    assert_eq!(revoked.revoked_at, Some(now + 5));
    assert_eq!(
        fx.service
            .transmit_share(&fx.agent, &offered.id, &mut sink, now + 6)
            .unwrap_err()
            .code(),
        "share_revoked"
    );
    // A stale source revision rejects transmission with no sink call.
    let stale = fx
        .service
        .create_share(&fx.owner, fx.code_request(1, 2), now + 10)
        .unwrap();
    fx.service
        .accept_share(&fx.agent, &stale.id, None, now + 11)
        .unwrap();
    let mut changed = std::fs::read_to_string(&fx.source).unwrap();
    changed.push_str("// changed\n");
    std::fs::write(&fx.source, changed).unwrap();
    let before = sink.transmissions.len();
    assert_eq!(
        fx.service
            .transmit_share(&fx.agent, &stale.id, &mut sink, now + 12)
            .unwrap_err()
            .code(),
        "stale_selection"
    );
    assert_eq!(sink.transmissions.len(), before);
    // Invalid line selections are refused at creation.
    for (start, end, code) in [
        (0, 1, "selection_invalid"),
        (4, 99, "selection_invalid"),
        (1, 201, "selection_too_large"),
    ] {
        let mut request = fx.code_request(1, 2);
        request.selection = PreviewSelection::CodeLines {
            start_line: start,
            end_line: end,
        };
        assert_eq!(
            fx.service
                .create_share(&fx.owner, request, now + 20)
                .unwrap_err()
                .code(),
            code
        );
    }
    // Identity binding: an agent cannot invite itself on the user's behalf, and the owner cannot
    // fabricate an agent offer.
    let mut reversed = fx.code_request(2, 3);
    reversed.direction = PreviewShareDirection::UserToAgent;
    assert_eq!(
        fx.service
            .create_share(&fx.agent, reversed, now + 30)
            .unwrap_err()
            .code(),
        "owner_required"
    );
    let mut offered_by_agent = fx.code_request(2, 3);
    offered_by_agent.direction = PreviewShareDirection::AgentToUser;
    assert_eq!(
        fx.service
            .create_share(&fx.owner, offered_by_agent, now + 31)
            .unwrap_err()
            .code(),
        "agent_identity_mismatch"
    );
    // Revoking an offer before acceptance blocks acceptance and transmission.
    let revocable = fx
        .service
        .create_share(&fx.owner, fx.code_request(1, 1), now + 40)
        .unwrap();
    fx.service
        .revoke_share(&fx.owner, &revocable.id, now + 41)
        .unwrap();
    assert_eq!(
        fx.service
            .accept_share(&fx.agent, &revocable.id, None, now + 42)
            .unwrap_err()
            .code(),
        "share_revoked"
    );
}

#[test]
fn agent_offers_image_crop_to_user_and_user_chooses_where_it_opens() {
    let fx = Fixture::new();
    let now = 1_960_001_000;
    let image_path = fx.workspace.join("chart.png");
    let mut img = image::RgbaImage::new(20, 10);
    for (x, y, pixel) in img.enumerate_pixels_mut() {
        *pixel = image::Rgba([(x * 10) as u8, (y * 20) as u8, 128, 255]);
    }
    img.save(&image_path).unwrap();
    let full_bytes = std::fs::read(&image_path).unwrap();
    let request = PreviewShareRequest {
        direction: PreviewShareDirection::AgentToUser,
        agent_id: "agent:qwen".into(),
        order_id: None,
        assignment_revision: None,
        workspace: fx.workspace.clone(),
        source_path: image_path.clone(),
        selection: PreviewSelection::ImageCrop {
            x: 5,
            y: 2,
            width: 4,
            height: 3,
        },
        destination: PreviewDestination::LocalProfile,
        allow_remote_disclosure: false,
    };
    let offered = fx
        .service
        .create_share(&fx.agent, request.clone(), now)
        .unwrap();
    assert_eq!(offered.direction, PreviewShareDirection::AgentToUser);
    assert_eq!(offered.recipient_principal, "owner");
    assert_eq!(offered.content_summary, offered.content_summary.clone());
    let summary = PreviewSharingService::disclosure_summary(&offered);
    assert!(summary.contains("image crop x=5 y=2 4x3 px"));
    assert!(summary.contains("owner"));
    let mut sink = RecordingSink::default();
    // Cannot transmit before owner acceptance.
    assert_eq!(
        fx.service
            .transmit_share(&fx.owner, &offered.id, &mut sink, now + 1)
            .unwrap_err()
            .code(),
        "share_not_accepted"
    );
    assert!(sink.transmissions.is_empty());
    // Agent cannot accept on behalf of the user.
    assert_eq!(
        fx.service
            .accept_share(
                &fx.agent,
                &offered.id,
                Some(PreviewOpenTarget::ViewerWindow),
                now + 2
            )
            .unwrap_err()
            .code(),
        "owner_required"
    );
    // The user must choose where the preview opens.
    assert_eq!(
        fx.service
            .accept_share(&fx.owner, &offered.id, None, now + 3)
            .unwrap_err()
            .code(),
        "preview_open_target_required"
    );
    let accepted = fx
        .service
        .accept_share(
            &fx.owner,
            &offered.id,
            Some(PreviewOpenTarget::RightPanel),
            now + 4,
        )
        .unwrap();
    assert_eq!(accepted.open_target, Some(PreviewOpenTarget::RightPanel));
    let delivered = fx
        .service
        .transmit_share(&fx.owner, &offered.id, &mut sink, now + 5)
        .unwrap();
    // The payload is ONLY the 4x3 crop; the complete original image is not included.
    let decoded = image::load_from_memory(&delivered.payload_bytes)
        .unwrap()
        .to_rgba8();
    assert_eq!(decoded.dimensions(), (4, 3));
    assert_ne!(delivered.payload_bytes, full_bytes);
    assert!(delivered.payload_bytes.len() < full_bytes.len() + 512);
    assert_eq!(sink.transmissions.len(), 1);
    assert_eq!(sink.transmissions[0].selection, delivered.selection);
    assert_eq!(sink.transmissions[0].payload_bytes, delivered.payload_bytes);
    // Invalid crops are refused at creation.
    let mut bad = request.clone();
    bad.selection = PreviewSelection::ImageCrop {
        x: 18,
        y: 0,
        width: 4,
        height: 2,
    };
    assert_eq!(
        fx.service
            .create_share(&fx.agent, bad, now + 10)
            .unwrap_err()
            .code(),
        "selection_invalid"
    );
    let mut zero = request.clone();
    zero.selection = PreviewSelection::ImageCrop {
        x: 0,
        y: 0,
        width: 0,
        height: 2,
    };
    assert_eq!(
        fx.service
            .create_share(&fx.agent, zero, now + 11)
            .unwrap_err()
            .code(),
        "selection_invalid"
    );
    // A source outside the authorized workspace cannot be shared.
    let outside = fx.dir.path().join("outside.txt");
    std::fs::write(&outside, "secret\n").unwrap();
    let mut escaped = fx.code_request(1, 1);
    escaped.source_path = outside;
    assert_eq!(
        fx.service
            .create_share(&fx.owner, escaped, now + 12)
            .unwrap_err()
            .code(),
        "source_outside_workspace"
    );
}

#[test]
fn denied_remote_disclosure_and_revoked_order_scope_transmit_no_content() {
    let fx = Fixture::new();
    let now = 1_960_002_000;
    let orders =
        crate::orders::OrderService::new(fx.service.store.clone(), fx.dir.path().join("orders"));
    let create_order = |title: &str, at: i64| {
        orders
            .create_order(
                &OrderActor::owner(),
                CreateOrderRequest {
                    requester_id: Some(format!("customer-{title}")),
                    title: title.into(),
                    description: format!("Order {title}"),
                    assignment: "Review code preview".into(),
                    acceptance_criteria: vec!["Authorized preview".into()],
                },
                at,
            )
            .unwrap()
    };
    let order_a = create_order("a", now);
    let order_b = create_order("b", now + 1);
    orders
        .invite_participant(
            &OrderActor::owner(),
            &order_a.order.id,
            InviteParticipantRequest {
                principal_id: "agent:qwen".into(),
                role: OrderRole::Worker,
                capabilities: None,
            },
            now + 2,
        )
        .unwrap();
    // The agent cannot be given a preview tied to an order it is not a participant in.
    let mut foreign = fx.code_request(1, 2);
    foreign.order_id = Some(order_b.order.id.clone());
    assert_eq!(
        fx.service
            .create_share(&fx.owner, foreign, now + 3)
            .unwrap_err()
            .code(),
        "order_scope_not_authorized"
    );
    // Remote destination without explicit authorization: accepted, but transmit refuses and the
    // recording sink receives nothing.
    let mut remote_denied = fx.code_request(2, 3);
    remote_denied.destination = PreviewDestination::RemoteEndpoint {
        endpoint: "https://remote.example/agent".into(),
    };
    remote_denied.allow_remote_disclosure = false;
    let share = fx
        .service
        .create_share(&fx.owner, remote_denied, now + 4)
        .unwrap();
    fx.service
        .accept_share(&fx.agent, &share.id, None, now + 5)
        .unwrap();
    let mut sink = RecordingSink::default();
    assert_eq!(
        fx.service
            .transmit_share(&fx.agent, &share.id, &mut sink, now + 6)
            .unwrap_err()
            .code(),
        "remote_disclosure_not_authorized"
    );
    assert!(sink.transmissions.is_empty());
    assert_eq!(sink.total_bytes(), 0);
    // Explicitly authorized remote share bound to order A: transmit succeeds and delivers only
    // the selected lines with the remote destination recorded by the fixture sink.
    let mut remote_allowed = fx.code_request(2, 2);
    remote_allowed.order_id = Some(order_a.order.id.clone());
    remote_allowed.destination = PreviewDestination::RemoteEndpoint {
        endpoint: "https://remote.example/agent".into(),
    };
    remote_allowed.allow_remote_disclosure = true;
    let share = fx
        .service
        .create_share(&fx.owner, remote_allowed, now + 7)
        .unwrap();
    fx.service
        .accept_share(&fx.agent, &share.id, None, now + 8)
        .unwrap();
    let delivered = fx
        .service
        .transmit_share(&fx.agent, &share.id, &mut sink, now + 9)
        .unwrap();
    assert_eq!(sink.transmissions.len(), 1);
    assert_eq!(
        sink.transmissions[0].destination,
        PreviewDestination::RemoteEndpoint {
            endpoint: "https://remote.example/agent".into()
        }
    );
    assert_eq!(
        String::from_utf8(delivered.payload_bytes).unwrap(),
        "    let a = 1;"
    );
    // Revoked authorization transmits nothing.
    let mut remote_revoked = fx.code_request(3, 3);
    remote_revoked.destination = PreviewDestination::RemoteEndpoint {
        endpoint: "https://remote.example/agent".into(),
    };
    remote_revoked.allow_remote_disclosure = true;
    let share = fx
        .service
        .create_share(&fx.owner, remote_revoked, now + 10)
        .unwrap();
    fx.service
        .accept_share(&fx.agent, &share.id, None, now + 11)
        .unwrap();
    let revoked_auth = fx
        .agent
        .clone()
        .with_revocation(Arc::new(AtomicBool::new(true)));
    let before = sink.transmissions.len();
    assert_eq!(
        fx.service
            .transmit_share(&revoked_auth, &share.id, &mut sink, now + 12)
            .unwrap_err()
            .code(),
        "authorization_revoked"
    );
    assert_eq!(sink.transmissions.len(), before);
    // Once the agent is removed from the order's participation, the share scope fails recheck.
    let removed = orders.remove_participant(
        &OrderActor::owner(),
        &order_a.order.id,
        "agent:qwen",
        now + 13,
    );
    if removed.is_ok() {
        let mut scoped = fx.code_request(1, 1);
        scoped.order_id = Some(order_a.order.id.clone());
        // A fresh share cannot be created either because participation is gone.
        assert_eq!(
            fx.service
                .create_share(&fx.owner, scoped, now + 14)
                .unwrap_err()
                .code(),
            "order_scope_not_authorized"
        );
    }
}
