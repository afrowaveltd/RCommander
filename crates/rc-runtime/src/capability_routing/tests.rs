//! KIT.2 capability routing, privacy fallback, workshop lifecycle and scope-isolation tests.

use super::*;
use crate::capability_workshop::*;
use crate::durable_tasks::{SqliteTaskStore, TaskStore};
use crate::orders::{
    AssignmentChangeRequest, CreateOrderRequest, InviteParticipantRequest, OrderActor, OrderRole,
    OrderService,
};
use crate::session_store::{SESSION_DATABASE_FILE, profile_identity};
use crate::toolkits::{
    ToolkitCatalogue, ToolkitContext, ToolkitScope, ToolkitService, ToolkitTaskOperation,
    ToolkitTaskRequest,
};
use rc_core::agent_tools::AgentToolPermission;
use rc_core::capabilities::Locality;
use rc_core::transaction::hash_bytes;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use tempfile::TempDir;

struct Fx {
    _dir: TempDir,
    profile_id: String,
    store: SqliteTaskStore,
    workshop_root: std::path::PathBuf,
    orders_root: std::path::PathBuf,
}

impl Fx {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let profile_dir = dir.path().join("profile");
        std::fs::create_dir_all(&profile_dir).unwrap();
        let profile_id = profile_identity(&profile_dir);
        let store =
            SqliteTaskStore::open_for_profile(profile_dir.join(SESSION_DATABASE_FILE), &profile_id)
                .unwrap();
        let workshop_root = profile_dir.join("workshops");
        let orders_root = profile_dir.join("orders");
        Self {
            _dir: dir,
            profile_id,
            store,
            workshop_root,
            orders_root,
        }
    }

    fn router(&self, providers: Vec<Arc<dyn CapabilityProvider>>) -> CapabilityRouter {
        CapabilityRouter::new(
            self.store.clone(),
            self.profile_id.clone(),
            providers,
            Some(self.orders_root.clone()),
        )
    }

    fn workshop(
        &self,
        providers: Vec<Arc<dyn CapabilityProvider>>,
    ) -> (Arc<CapabilityRouter>, CapabilityWorkshopService) {
        let router = Arc::new(self.router(providers));
        let service = CapabilityWorkshopService::new(
            self.store.clone(),
            self.profile_id.clone(),
            self.workshop_root.clone(),
            Some(self.orders_root.clone()),
            router.clone(),
        );
        (router, service)
    }

    fn task_service(&self) -> CapabilityTaskService {
        CapabilityTaskService::new(
            self.store.clone(),
            self.profile_id.clone(),
            self.workshop_root.clone(),
            Some(self.orders_root.clone()),
        )
    }

    fn orders(&self) -> OrderService {
        OrderService::new(self.store.clone(), self.orders_root.clone())
    }
}

fn translation_descriptor(
    provider_id: &str,
    locality: Locality,
    verified_local_only: bool,
) -> ProviderCapability {
    let mut descriptor = LocalLexiconTranslator.descriptor();
    descriptor.provider_id = provider_id.into();
    descriptor.binding.server = "fixture".into();
    descriptor.binding.tool = provider_id.replace('.', "_");
    descriptor.binding.executable_ref = None;
    descriptor.binding.artifact_digest = Some(hash_bytes(provider_id.as_bytes()));
    descriptor.provenance.kind = "test_fixture".into();
    descriptor.provenance.author = "KIT.2 fixture".into();
    descriptor.locality = locality;
    descriptor.verified_local_only = verified_local_only;
    descriptor.network_required = locality == Locality::Remote;
    descriptor.danger = Danger::ReadOnly;
    descriptor.cost = CostModel::Free;
    descriptor
}

fn fixture(
    provider_id: &str,
    locality: Locality,
    verified_local_only: bool,
    behavior: FixtureBehavior,
    calls: &Arc<Mutex<Vec<Value>>>,
) -> Arc<dyn CapabilityProvider> {
    Arc::new(FixtureProvider::new(
        translation_descriptor(provider_id, locality, verified_local_only),
        behavior,
        calls.clone(),
    ))
}

fn translation_request(text: &str, target: &str) -> CapabilityRequest {
    CapabilityRequest {
        capability_id: CAPABILITY_TRANSLATE_TEXT.into(),
        input: json!({"text": text, "source_language": "en", "target_language": target}),
        operation: Some("translate".into()),
        source_language: Some("en".into()),
        target_language: Some(target.into()),
        constraints: RouteConstraints {
            locality: Some(Locality::Local),
            allow_remote_disclosure: false,
            max_cost_micros: None,
            input_format: None,
            output_format: None,
        },
        preferred_provider_id: None,
        excluded_provider_ids: Vec::new(),
        allow_fallback: true,
        order_id: None,
        assignment_revision: None,
        activity_id: None,
        task_id: None,
        input_is_private: true,
    }
}

fn no_calls() -> Arc<Mutex<Vec<Value>>> {
    Arc::new(Mutex::new(Vec::new()))
}

#[test]
fn real_local_lexicon_translation_preserves_placeholders_and_pivots() {
    let fx = Fx::new();
    let router = fx.router(CapabilityRouter::default_providers());
    let auth = RoutingAuthorization::owner();
    let request = translation_request("Welcome to the workspace. {name}", "cs");
    let result = router.execute(&auth, &request, 1_800_000_000).unwrap();
    assert_eq!(result.status, ExecutionStatus::Executed);
    assert_eq!(
        result.provider_id.as_deref(),
        Some(LOCAL_LEXICON_PROVIDER_ID)
    );
    let output = result.output.unwrap();
    assert_eq!(output["text"], "Vítejte v pracovním prostoru. {name}");
    assert_eq!(output["translation_mode"], "direct");
    assert!(result.attempts[0].broker_receipt_id.is_some());
    assert!(result.attempts[0].called);
    // Placeholder/tag/URL protection.
    let protected = router
        .execute(
            &auth,
            &translation_request(
                "Welcome {name} to %s https://example.com <b>workspace</b>",
                "cs",
            ),
            1_800_000_001,
        )
        .unwrap();
    let text = protected.output.unwrap()["text"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(text.contains("{name}"));
    assert!(text.contains("%s"));
    assert!(text.contains("https://example.com"));
    assert!(text.contains("<b>"));
    assert!(text.contains("</b>"));
    // cs -> ar uses the known English pivot.
    let pivot_request = CapabilityRequest {
        capability_id: CAPABILITY_TRANSLATE_TEXT.into(),
        input: json!({"text": "Dobrý večer", "source_language": "cs", "target_language": "ar"}),
        operation: Some("translate".into()),
        source_language: Some("cs".into()),
        target_language: Some("ar".into()),
        constraints: RouteConstraints::default(),
        preferred_provider_id: None,
        excluded_provider_ids: Vec::new(),
        allow_fallback: true,
        order_id: None,
        assignment_revision: None,
        activity_id: None,
        task_id: None,
        input_is_private: false,
    };
    let pivot = router
        .execute(&auth, &pivot_request, 1_800_000_002)
        .unwrap();
    assert_eq!(pivot.status, ExecutionStatus::Executed);
    let output = pivot.output.unwrap();
    assert_eq!(output["translation_mode"], "pivot");
    assert_eq!(output["text"], "مساء الخير");
}

#[test]
fn preferred_local_unavailable_falls_back_locally_privately_and_refuses_remote_only() {
    let fx = Fx::new();
    let preferred_calls = no_calls();
    let fallback_calls = no_calls();
    let remote_calls = no_calls();
    let providers = vec![
        fixture(
            "local.preferred.translate",
            Locality::Local,
            true,
            FixtureBehavior::Unavailable,
            &preferred_calls,
        ),
        fixture(
            "local.fallback.translate",
            Locality::Local,
            true,
            FixtureBehavior::EchoTag {
                tag: "local-fallback".into(),
            },
            &fallback_calls,
        ),
        fixture(
            "remote.only.translate",
            Locality::Remote,
            false,
            FixtureBehavior::EchoTag {
                tag: "remote".into(),
            },
            &remote_calls,
        ),
    ];
    let router = fx.router(providers);
    let auth = RoutingAuthorization::owner();
    let mut request = translation_request("private local text", "cs");
    request.preferred_provider_id = Some("local.preferred.translate".into());
    let result = router.execute(&auth, &request, 1_800_000_010).unwrap();
    assert_eq!(result.status, ExecutionStatus::Executed);
    assert_eq!(
        result.provider_id.as_deref(),
        Some("local.fallback.translate")
    );
    assert!(result.fallback_used);
    assert_eq!(result.output.unwrap()["translated_by"], "local-fallback");
    assert!(preferred_calls.lock().unwrap().is_empty());
    assert_eq!(fallback_calls.lock().unwrap().len(), 1);
    assert!(remote_calls.lock().unwrap().is_empty());
    assert_eq!(
        result.attempts.len(),
        1,
        "unavailable provider was never called"
    );

    // Only unauthorized remote providers remain: refuse and call nothing.
    let remote_only = fx.router(vec![fixture(
        "remote.only.translate",
        Locality::Remote,
        false,
        FixtureBehavior::EchoTag {
            tag: "remote".into(),
        },
        &remote_calls,
    )]);
    let refused = remote_only.execute(&auth, &request, 1_800_000_011).unwrap();
    assert_eq!(refused.status, ExecutionStatus::NeedsDisclosureApproval);
    assert!(refused.requires_disclosure_approval);
    assert!(refused.output.is_none());
    assert!(remote_calls.lock().unwrap().is_empty());
    assert!(refused.explanation.eligible.is_empty());
    assert!(
        refused
            .explanation
            .disclosure_provider_ids
            .contains(&"remote.only.translate".to_string())
    );
    // A local executable that secretly forwards remotely is not classified local-only.
    let forwarding = fx.router(vec![fixture(
        "local.forwarding.translate",
        Locality::Local,
        false,
        FixtureBehavior::EchoTag {
            tag: "forwarded".into(),
        },
        &remote_calls,
    )]);
    let forward_refused = forwarding.execute(&auth, &request, 1_800_000_012).unwrap();
    assert_eq!(
        forward_refused.status,
        ExecutionStatus::NeedsDisclosureApproval
    );
    assert!(remote_calls.lock().unwrap().is_empty());
    // Decision records never contain the private input text.
    let records: Vec<String> = fx
        .store
        .database()
        .read(|conn| {
            let mut stmt = conn
                .prepare("SELECT record_json FROM capability_decisions ORDER BY created_at")
                .unwrap();
            let rows = stmt
                .query_map([], |row| row.get::<_, String>(0))
                .unwrap()
                .collect::<Result<Vec<_>, _>>()
                .unwrap();
            Ok(rows)
        })
        .unwrap();
    assert!(!records.is_empty());
    for record in records {
        assert!(!record.contains("private local text"));
    }
}

#[test]
fn explicit_preferences_no_fallback_budget_unknown_cost_and_deterministic_tie_break() {
    let fx = Fx::new();
    let calls_a = no_calls();
    let calls_b = no_calls();
    let calls_remote = no_calls();
    let make = || {
        vec![
            fixture(
                "b.local.translate",
                Locality::Local,
                true,
                FixtureBehavior::EchoTag { tag: "b".into() },
                &calls_b,
            ),
            fixture(
                "a.local.translate",
                Locality::Local,
                true,
                FixtureBehavior::EchoTag { tag: "a".into() },
                &calls_a,
            ),
        ]
    };
    let auth = RoutingAuthorization::owner();
    let router = fx.router(make());
    let mut request = translation_request("hello", "cs");
    let first = router.route(&auth, &request, 1_800_000_100).unwrap();
    let second = router.route(&auth, &request, 1_800_000_101).unwrap();
    assert_eq!(
        first.selected_provider_id.as_deref(),
        Some("a.local.translate")
    );
    assert_eq!(first.selected_provider_id, second.selected_provider_id);
    // Explicit preference wins over deterministic order.
    request.preferred_provider_id = Some("b.local.translate".into());
    let selected = router.route(&auth, &request, 1_800_000_102).unwrap();
    assert_eq!(
        selected.selected_provider_id.as_deref(),
        Some("b.local.translate")
    );
    assert!(
        selected
            .explanation_codes
            .contains(&"explicit_provider_preference".to_string())
    );
    // Explicit provider excluded by user cannot be selected.
    request.excluded_provider_ids = vec!["b.local.translate".into()];
    request.allow_fallback = false;
    let excluded = router.route(&auth, &request, 1_800_000_103).unwrap();
    assert!(excluded.selected_provider_id.is_none());
    assert!(
        excluded
            .explanation_codes
            .contains(&"explicit_provider_unavailable_no_fallback".to_string())
    );
    // Unknown cost with a budget constraint is ineligible; exhausted known budget too.
    let mut priced = translation_descriptor("priced.local.translate", Locality::Local, true);
    priced.cost = CostModel::PerCallMicros { amount_micros: 500 };
    let priced_calls = no_calls();
    let priced_router = fx.router(vec![Arc::new(FixtureProvider::new(
        priced.clone(),
        FixtureBehavior::EchoTag {
            tag: "priced".into(),
        },
        priced_calls.clone(),
    ))]);
    let mut budget = translation_request("hello", "cs");
    budget.constraints.max_cost_micros = Some(100);
    let decision = priced_router.route(&auth, &budget, 1_800_000_104).unwrap();
    assert!(decision.selected_provider_id.is_none());
    assert!(
        decision
            .excluded
            .iter()
            .any(|row| row.reason_code == "budget_exhausted")
    );
    budget.constraints.max_cost_micros = Some(1000);
    assert_eq!(
        priced_router
            .route(&auth, &budget, 1_800_000_105)
            .unwrap()
            .selected_provider_id
            .as_deref(),
        Some("priced.local.translate")
    );
    let mut unknown = priced;
    unknown.provider_id = "unknown.cost.translate".into();
    unknown.cost = CostModel::Unknown;
    let unknown_calls = no_calls();
    let unknown_router = fx.router(vec![Arc::new(FixtureProvider::new(
        unknown,
        FixtureBehavior::EchoTag {
            tag: "unknown".into(),
        },
        unknown_calls.clone(),
    ))]);
    let mut unknown_request = translation_request("hello", "cs");
    unknown_request.constraints.max_cost_micros = Some(1000);
    let decision = unknown_router
        .route(&auth, &unknown_request, 1_800_000_106)
        .unwrap();
    assert!(decision.selected_provider_id.is_none());
    assert!(
        decision
            .excluded
            .iter()
            .any(|row| row.reason_code == "unknown_cost")
    );
    assert!(unknown_calls.lock().unwrap().is_empty());
    // Remote disclosure explicitly allowed for non-private input can route.
    let remote = fixture(
        "remote.allowed.translate",
        Locality::Remote,
        false,
        FixtureBehavior::EchoTag {
            tag: "remote".into(),
        },
        &calls_remote,
    );
    let remote_router = fx.router(vec![remote]);
    let mut remote_request = translation_request("public text", "cs");
    remote_request.input_is_private = false;
    remote_request.constraints.locality = None;
    remote_request.constraints.allow_remote_disclosure = true;
    let result = remote_router
        .execute(&auth, &remote_request, 1_800_000_107)
        .unwrap();
    assert_eq!(result.status, ExecutionStatus::Executed);
    assert_eq!(calls_remote.lock().unwrap().len(), 1);
}

#[test]
fn timeout_uncertain_effect_stops_retry_and_revocation_stops_fallback() {
    struct RevokingFail {
        calls: Arc<Mutex<Vec<Value>>>,
        revoked: Arc<AtomicBool>,
    }
    impl CapabilityProvider for RevokingFail {
        fn descriptor(&self) -> ProviderCapability {
            translation_descriptor("local.revoking.translate", Locality::Local, true)
        }
        fn invoke(&self, input: &Value) -> Result<Value, ProviderExecutionError> {
            self.calls.lock().unwrap().push(input.clone());
            self.revoked.store(true, Ordering::Release);
            Err(ProviderExecutionError::failed(
                "simulated_failure",
                "failed",
            ))
        }
    }
    let fx = Fx::new();
    let auth = RoutingAuthorization::owner();
    let failing_calls = no_calls();
    let fallback_calls = no_calls();
    let mut request = translation_request("private text", "cs");
    request.preferred_provider_id = Some("local.uncertain.translate".into());
    // Uncertain timeout: no retry and no fallback.
    let uncertain = fx.router(vec![
        fixture(
            "local.uncertain.translate",
            Locality::Local,
            true,
            FixtureBehavior::Fail {
                code: "timeout".into(),
                uncertain: true,
            },
            &failing_calls,
        ),
        fixture(
            "local.fallback.translate",
            Locality::Local,
            true,
            FixtureBehavior::EchoTag {
                tag: "fallback".into(),
            },
            &fallback_calls,
        ),
    ]);
    let result = uncertain.execute(&auth, &request, 1_800_000_200).unwrap();
    assert_eq!(result.status, ExecutionStatus::Uncertain);
    assert!(result.uncertain);
    assert!(!result.fallback_used);
    assert_eq!(result.attempts.len(), 1);
    assert_eq!(failing_calls.lock().unwrap().len(), 1);
    assert!(fallback_calls.lock().unwrap().is_empty());
    // Revocation during execution prevents the fallback provider from being called.
    let revoked = Arc::new(AtomicBool::new(false));
    let auth_revoked = RoutingAuthorization::owner().with_revocation(revoked.clone());
    let revoking_calls = no_calls();
    let fallback_calls2 = no_calls();
    let router = fx.router(vec![
        Arc::new(RevokingFail {
            calls: revoking_calls.clone(),
            revoked: revoked.clone(),
        }),
        fixture(
            "local.fallback.translate",
            Locality::Local,
            true,
            FixtureBehavior::EchoTag {
                tag: "fallback".into(),
            },
            &fallback_calls2,
        ),
    ]);
    let mut request = translation_request("private text", "cs");
    request.preferred_provider_id = Some("local.revoking.translate".into());
    let result = router
        .execute(&auth_revoked, &request, 1_800_000_201)
        .unwrap();
    assert_eq!(result.status, ExecutionStatus::NotAuthorized);
    assert_eq!(result.error_code.as_deref(), Some("authorization_revoked"));
    assert_eq!(revoking_calls.lock().unwrap().len(), 1);
    assert!(fallback_calls2.lock().unwrap().is_empty());
    let already = RoutingAuthorization::owner().with_revocation(Arc::new(AtomicBool::new(true)));
    assert_eq!(
        router
            .execute(&already, &request, 1_800_000_202)
            .unwrap_err()
            .code(),
        "authorization_revoked"
    );
}

#[test]
fn permissions_delegation_cycles_depth_and_stale_definitions_are_enforced() {
    let fx = Fx::new();
    let calls = no_calls();
    let mut descriptor = translation_descriptor("protected.local.translate", Locality::Local, true);
    descriptor.required_permissions = vec![AgentToolPermission::ExternalTaskSubmit];
    let router = fx.router(vec![Arc::new(FixtureProvider::new(
        descriptor,
        FixtureBehavior::EchoTag {
            tag: "protected".into(),
        },
        calls.clone(),
    ))]);
    let request = translation_request("hello", "cs");
    let external_none = RoutingAuthorization::external("guest", BTreeSet::new());
    let denied = router
        .route(&external_none, &request, 1_800_000_300)
        .unwrap();
    assert!(denied.selected_provider_id.is_none());
    assert!(
        denied
            .excluded
            .iter()
            .any(|row| row.reason_code == "permission_required")
    );
    let mut granted = BTreeSet::new();
    granted.insert(AgentToolPermission::ExternalTaskSubmit);
    let external_granted = RoutingAuthorization::external("guest", granted);
    let allowed = router
        .route(&external_granted, &request, 1_800_000_301)
        .unwrap();
    assert_eq!(
        allowed.selected_provider_id.as_deref(),
        Some("protected.local.translate")
    );
    // Delegation cycle and depth limits.
    let mut cyclic = RoutingAuthorization::owner();
    cyclic.delegation_chain = vec!["protected.local.translate".into()];
    let decision = router.route(&cyclic, &request, 1_800_000_302).unwrap();
    assert!(decision.selected_provider_id.is_none());
    assert!(
        decision
            .excluded
            .iter()
            .any(|row| row.reason_code == "delegation_cycle")
    );
    let mut deep = RoutingAuthorization::owner();
    deep.delegation_depth = 5;
    let decision = router.route(&deep, &request, 1_800_000_303).unwrap();
    assert!(
        decision
            .excluded
            .iter()
            .any(|row| row.reason_code == "delegation_depth_exceeded")
    );
    // Stale definition fails binding validation and is never invoked.
    let stale_calls = no_calls();
    let mut stale = translation_descriptor("stale.local.translate", Locality::Local, true);
    stale.binding.schema_revision = "changed".into();
    let stale_router = fx.router(vec![Arc::new(FixtureProvider::new(
        stale,
        FixtureBehavior::EchoTag {
            tag: "stale".into(),
        },
        stale_calls.clone(),
    ))]);
    let mut no_fallback = translation_request("hello", "cs");
    no_fallback.allow_fallback = false;
    let result = stale_router
        .execute(&RoutingAuthorization::owner(), &no_fallback, 1_800_000_304)
        .unwrap();
    assert_eq!(result.status, ExecutionStatus::Unavailable);
    assert!(
        result
            .error_code
            .as_deref()
            .unwrap_or("")
            .starts_with("stale_provider_definition")
    );
    assert!(stale_calls.lock().unwrap().is_empty());
    // Incompatible platform provider is excluded before ranking and never called.
    let incompatible_calls = no_calls();
    let mut incompatible =
        translation_descriptor("incompatible.local.translate", Locality::Local, true);
    incompatible.compatibility.platforms = vec!["plan9".into()];
    let incompatible_router = fx.router(vec![Arc::new(FixtureProvider::new(
        incompatible,
        FixtureBehavior::EchoTag {
            tag: "incompatible".into(),
        },
        incompatible_calls.clone(),
    ))]);
    let decision = incompatible_router
        .route(
            &RoutingAuthorization::owner(),
            &translation_request("hello", "cs"),
            1_800_000_305,
        )
        .unwrap();
    assert!(decision.selected_provider_id.is_none());
    assert!(
        decision
            .excluded
            .iter()
            .any(|row| row.reason_code == "platform_incompatible")
    );
    assert!(incompatible_calls.lock().unwrap().is_empty());
}

fn order_fixture(fx: &Fx) -> (String, String) {
    let owner = OrderActor::owner();
    let created = fx
        .orders()
        .create_order(
            &owner,
            CreateOrderRequest {
                requester_id: Some("customer-a".into()),
                title: "KIT.2 privacy order".into(),
                description: "Order isolation fixture".into(),
                assignment: "Translate private text locally.".into(),
                acceptance_criteria: vec!["Private text stays local".into()],
            },
            1_800_000_400,
        )
        .unwrap();
    let order_id = created.order.id.clone();
    let orders = fx.orders();
    orders
        .activate_order(&owner, &order_id, 1_800_000_401)
        .unwrap();
    orders
        .invite_participant(
            &owner,
            &order_id,
            InviteParticipantRequest {
                principal_id: "customer-b".into(),
                role: OrderRole::Worker,
                capabilities: None,
            },
            1_800_000_403,
        )
        .unwrap();
    (order_id, "customer-a".into())
}

#[test]
fn order_scope_is_resolved_against_participation_and_assignment_revision_and_decisions_stay_scoped()
{
    let fx = Fx::new();
    let (order_id, customer_a) = order_fixture(&fx);
    let router = fx.router(CapabilityRouter::default_providers());
    let auth_a = RoutingAuthorization::external(customer_a.clone(), BTreeSet::new());
    let mut request = translation_request("private order text", "cs");
    request.order_id = Some(order_id.clone());
    request.assignment_revision = Some(1);
    let result = router.execute(&auth_a, &request, 1_800_000_410).unwrap();
    assert_eq!(result.status, ExecutionStatus::Executed);
    // Unrelated authenticated caller cannot use someone else's Order id.
    let auth_other = RoutingAuthorization::external("customer-x", BTreeSet::new());
    assert_eq!(
        router
            .route(&auth_other, &request, 1_800_000_411)
            .unwrap_err()
            .code(),
        "order_scope_not_authorized"
    );
    // Stale assignment revision is refused before routing.
    let mut stale = request.clone();
    stale.assignment_revision = Some(99);
    assert_eq!(
        router
            .route(&auth_a, &stale, 1_800_000_412)
            .unwrap_err()
            .code(),
        "order_assignment_revision_stale"
    );
    // Revision without an Order is refused.
    let mut orphan = request.clone();
    orphan.order_id = None;
    assert_eq!(
        router
            .route(&auth_a, &orphan, 1_800_000_413)
            .unwrap_err()
            .code(),
        "invalid_arguments"
    );
    // Decision rows preserve principal/order scoping and contain no private text.
    let rows: Vec<(String, Option<String>)> = fx
        .store
        .database()
        .read(|conn| {
            let mut stmt = conn
                .prepare("SELECT principal_id, order_id FROM capability_decisions WHERE principal_id = ?1")
                .unwrap();
            let rows = stmt
                .query_map([&customer_a], |row| Ok((row.get(0)?, row.get(1)?)))
                .unwrap()
                .collect::<Result<Vec<_>, _>>()
                .unwrap();
            Ok(rows)
        })
        .unwrap();
    assert!(
        rows.iter()
            .all(|(principal, order)| principal == &customer_a
                && order.as_deref() == Some(order_id.as_str()))
    );
    let other_count: i64 = fx
        .store
        .database()
        .read(|conn| {
            Ok(conn
                .query_row(
                    "SELECT COUNT(*) FROM capability_decisions WHERE principal_id = 'customer-x'",
                    [],
                    |row| row.get(0),
                )
                .unwrap())
        })
        .unwrap();
    assert_eq!(other_count, 0);
}

#[test]
fn existing_photo_capability_resolution_distinguishes_installed_offer_and_missing() {
    let fx = Fx::new();
    let (router, workshop) = fx.workshop(CapabilityRouter::default_providers());
    let auth = RoutingAuthorization::owner();
    let resolution = workshop
        .resolve_missing(&auth, CAPABILITY_IMAGE_EDIT, None)
        .unwrap();
    assert_eq!(resolution.status, "obtainable_through_installation");
    assert!(!resolution.workshop_recommended);
    let proposal = resolution.acquisition_proposal.as_ref().unwrap();
    assert_eq!(proposal.application, "PhotoCraft");
    assert!(!proposal.author.is_empty());
    assert!(!proposal.version.is_empty());
    assert!(!proposal.license.is_empty());
    assert!(proposal.project_url.contains("github.com"));
    assert!(proposal.download_bytes > 0);
    assert!(!proposal.verification_procedure.is_empty());
    assert!(!proposal.removal_or_rollback.is_empty());
    assert!(proposal.configuration_changes.contains("rediscover"));
    // Nothing was installed and no registered provider appeared.
    let inventory = router.inventory(&auth, None).unwrap();
    assert!(
        inventory
            .iter()
            .all(|provider| provider.capability_id != CAPABILITY_IMAGE_EDIT
                || provider.readiness != ProviderReadiness::Ready)
    );
    // Translation is already available through the real local binding.
    let ready = workshop
        .resolve_missing(&auth, CAPABILITY_TRANSLATE_TEXT, None)
        .unwrap();
    assert_eq!(ready.status, "available_ready");
    assert!(
        ready
            .existing_provider_ids
            .contains(&LOCAL_LEXICON_PROVIDER_ID.to_string())
    );
    assert!(!ready.workshop_recommended);
    // A fixture image provider makes the capability installed/ready instead of obtainable.
    let mut image = translation_descriptor("native.photo.edit", Locality::Local, true);
    image.capability_id = CAPABILITY_IMAGE_EDIT.into();
    image.operation = "resize".into();
    image.operations = vec!["resize".into()];
    image.input_schema =
        json!({"type":"object","properties":{"width":{"type":"integer"}},"required":["width"]});
    let calls = no_calls();
    let installed = fx.router(vec![Arc::new(FixtureProvider::new(
        image,
        FixtureBehavior::EchoTag {
            tag: "photo".into(),
        },
        calls.clone(),
    ))]);
    let installed_workshop = CapabilityWorkshopService::new(
        fx.store.clone(),
        fx.profile_id.clone(),
        fx.workshop_root.clone(),
        Some(fx.orders_root.clone()),
        Arc::new(installed),
    );
    let ready_image = installed_workshop
        .resolve_missing(&auth, CAPABILITY_IMAGE_EDIT, None)
        .unwrap();
    assert_eq!(ready_image.status, "available_ready");
    assert!(ready_image.acquisition_proposal.is_none());
    // Genuinely missing fixture -> workshop recommended.
    let missing = workshop
        .resolve_missing(&auth, CAPABILITY_TEXT_REVERSE_WORDS, None)
        .unwrap();
    assert_eq!(missing.status, "not_found_in_checked_sources");
    assert!(missing.workshop_recommended);
}

fn workshop_scope(capability: &str, distribution: DistributionScope) -> WorkshopCreateRequest {
    WorkshopCreateRequest {
        capability_id: capability.into(),
        desired_behavior: "Reverse words using a reviewed declarative workflow.".into(),
        transform: "reverse_words".into(),
        input_contract: json!({
            "type":"object",
            "properties":{"text":{"type":"string","minLength":1,"maxLength":4096}},
            "required":["text"],
            "additionalProperties":false
        }),
        output_contract: json!({"type":"object","properties":{"text":{"type":"string"}},"required":["text"]}),
        acceptance_criteria: vec!["Reversed words returned for sample input".into()],
        environment: "isolated temporary profile".into(),
        required_permissions: Vec::new(),
        dependencies: Vec::new(),
        privacy_constraints: vec!["local_only".into()],
        ownership: "owner".into(),
        distribution_scope: distribution,
        verification_requirements: vec!["functional_acceptance".into(), "permission_review".into()],
        order_id: None,
        assignment_revision: None,
        origin_task_id: Some("task:origin".into()),
    }
}

fn consent_for(record: &CapabilityWorkshopRecord) -> WorkshopConsent {
    WorkshopConsent {
        accepted: true,
        scope_accepted: true,
        accepted_by: "owner".into(),
        accepted_at: 1_800_000_500,
        note: Some("scope reviewed".into()),
        scope_digest: Some(crate::capability_workshop::workshop_scope_digest(record)),
    }
}

#[test]
fn missing_capability_workshop_requires_consent_verifies_rejects_registers_rediscovers_and_removes()
{
    let fx = Fx::new();
    let (router, workshop) = fx.workshop(CapabilityRouter::default_providers());
    let auth = RoutingAuthorization::owner();
    let now = 1_800_000_500;
    // Rejection path: no consent -> no task; explicit rejection -> no registration.
    let rejected = workshop
        .propose_workshop(
            &auth,
            workshop_scope(CAPABILITY_TEXT_REVERSE_WORDS, DistributionScope::Personal),
            now,
        )
        .unwrap();
    assert!(rejected.linked_task_id.is_none());
    assert_eq!(
        workshop
            .consent_workshop(
                &auth,
                &rejected.id,
                WorkshopConsent {
                    accepted: false,
                    ..consent_for(&rejected)
                },
                now + 1,
            )
            .unwrap_err()
            .code(),
        "workshop_consent_required"
    );
    let tasks_before: i64 = fx
        .store
        .database()
        .read(|conn| {
            Ok(conn
                .query_row(
                    "SELECT COUNT(*) FROM durable_tasks WHERE task_type = 'capability_workshop'",
                    [],
                    |row| row.get(0),
                )
                .unwrap())
        })
        .unwrap();
    assert_eq!(tasks_before, 0, "no linked Task exists before consent");
    let consent_task = workshop
        .consent_workshop(&auth, &rejected.id, consent_for(&rejected), now + 2)
        .unwrap();
    assert_eq!(consent_task.state, "in_progress");
    let linked_task_id = consent_task.linked_task_id.clone().unwrap();
    assert!(fx.store.load_task(&linked_task_id).unwrap().is_some());
    let artifact = workshop
        .create_workshop_artifact(&auth, &rejected.id, now + 3)
        .unwrap();
    assert_eq!(artifact.state, "artifact_ready");
    let verified = workshop
        .verify_workshop(&auth, &rejected.id, now + 4)
        .unwrap();
    assert_eq!(verified.state, "verified");
    assert!(verified.verification.as_ref().unwrap().passed);
    let rejected_final = workshop
        .reject_workshop(&auth, &rejected.id, "scope declined", now + 5)
        .unwrap();
    assert_eq!(rejected_final.state, "rejected");
    assert!(workshop.registrations(&auth).unwrap().is_empty());

    // Approval path.
    let proposed = workshop
        .propose_workshop(
            &auth,
            workshop_scope(CAPABILITY_TEXT_REVERSE_WORDS, DistributionScope::Personal),
            now + 10,
        )
        .unwrap();
    workshop
        .consent_workshop(&auth, &proposed.id, consent_for(&proposed), now + 11)
        .unwrap();
    workshop
        .create_workshop_artifact(&auth, &proposed.id, now + 12)
        .unwrap();
    let verified = workshop
        .verify_workshop(&auth, &proposed.id, now + 13)
        .unwrap();
    assert!(verified.verification.as_ref().unwrap().passed);
    let registration = workshop
        .approve_and_register(&auth, &proposed.id, false, None, now + 14)
        .unwrap();
    assert_eq!(registration.lifecycle_state, "active");
    // KIT.1 rediscovery through ordinary toolkit catalogue, no separate discovery system.
    let records = registered_capability_records(&fx.store, &fx.profile_id, "owner", None).unwrap();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].tool, registration.provider_id.replace('.', "_"));
    let catalogue = ToolkitCatalogue::runtime_default().with_records(records);
    let toolkit_service = ToolkitService::new(fx.store.clone(), catalogue);
    let ctx = ToolkitContext::new(
        ToolkitScope::new(fx.profile_id.clone(), "owner"),
        "workshop-eval",
    );
    let prepared = toolkit_service
        .execute(
            &ctx,
            &ToolkitTaskRequest {
                operation: Some(ToolkitTaskOperation::Prepare),
                tools: vec![format!(
                    "workshop_capability__{}",
                    registration.provider_id.replace('.', "_")
                )],
                ..Default::default()
            },
            now + 15,
        )
        .unwrap();
    assert!(
        prepared
            .toolkit
            .as_ref()
            .unwrap()
            .available_tools
            .contains(&format!(
                "workshop_capability__{}",
                registration.provider_id.replace('.', "_")
            ))
    );
    // Authorized invocation via router + broker.
    let request = CapabilityRequest {
        capability_id: CAPABILITY_TEXT_REVERSE_WORDS.into(),
        input: json!({"text": "one two three"}),
        operation: Some("reverse_words".into()),
        source_language: None,
        target_language: None,
        constraints: RouteConstraints::default(),
        preferred_provider_id: None,
        excluded_provider_ids: Vec::new(),
        allow_fallback: true,
        order_id: None,
        assignment_revision: None,
        activity_id: None,
        task_id: None,
        input_is_private: true,
    };
    let result = router.execute(&auth, &request, now + 16).unwrap();
    assert_eq!(result.status, ExecutionStatus::Executed);
    assert_eq!(result.output.unwrap()["text"], "three two one");
    // Invalid input is refused by registered schema validation.
    let mut invalid = request.clone();
    invalid.input = json!({});
    let refused = router.execute(&auth, &invalid, now + 17).unwrap();
    assert_eq!(refused.status, ExecutionStatus::Unavailable);
    // Changed implementation requires revalidation; approval binds the reviewed digest.
    let proposed2 = workshop
        .propose_workshop(
            &auth,
            workshop_scope(CAPABILITY_TEXT_REVERSE_WORDS, DistributionScope::Personal),
            now + 20,
        )
        .unwrap();
    workshop
        .consent_workshop(&auth, &proposed2.id, consent_for(&proposed2), now + 21)
        .unwrap();
    let created2 = workshop
        .create_workshop_artifact(&auth, &proposed2.id, now + 22)
        .unwrap();
    workshop
        .verify_workshop(&auth, &proposed2.id, now + 23)
        .unwrap();
    let implementation_path =
        std::path::Path::new(&created2.artifact.as_ref().unwrap().path).join("implementation.json");
    std::fs::write(
        &implementation_path,
        r#"{"kind":"declarative_workflow","transform":"uppercase","arbitrary_code":false}"#,
    )
    .unwrap();
    assert_eq!(
        workshop
            .approve_and_register(&auth, &proposed2.id, false, None, now + 24)
            .unwrap_err()
            .code(),
        "workshop_artifact_changed_revalidation_required"
    );
    // Disable then remove registration: no inventory, no toolkit discovery record.
    let disabled = workshop
        .set_registration_state(&auth, &registration.id, "disabled", now + 25)
        .unwrap();
    assert_eq!(disabled.lifecycle_state, "disabled");
    assert!(
        router
            .inventory(&auth, None)
            .unwrap()
            .iter()
            .all(|provider| provider.provider_id != registration.provider_id)
    );
    assert!(
        registered_capability_records(&fx.store, &fx.profile_id, "owner", None)
            .unwrap()
            .is_empty()
    );
    let removed = workshop
        .set_registration_state(&auth, &registration.id, "removed", now + 26)
        .unwrap();
    assert_eq!(removed.lifecycle_state, "removed");
    assert!(
        !workshop.registrations(&auth).unwrap().is_empty(),
        "historical registration remains inspectable"
    );
}

#[test]
fn registration_distribution_scope_is_isolated_per_personal_project_household_and_public() {
    let fx = Fx::new();
    let (order_id, _) = order_fixture(&fx);
    let (router_for_workshop, workshop) = fx.workshop(CapabilityRouter::default_providers());
    let _ = router_for_workshop;
    let owner = RoutingAuthorization::owner();
    let now = 1_800_000_600;
    let mut registrations = Vec::new();
    for (index, scope) in [
        DistributionScope::Personal,
        DistributionScope::Project,
        DistributionScope::Household,
        DistributionScope::Public,
    ]
    .into_iter()
    .enumerate()
    {
        let mut request = workshop_scope(CAPABILITY_TEXT_REVERSE_WORDS, scope);
        if scope == DistributionScope::Project {
            request.order_id = Some(order_id.clone());
            request.assignment_revision = Some(1);
        }
        let proposed = workshop
            .propose_workshop(&owner, request, now + index as i64 * 10)
            .unwrap();
        workshop
            .consent_workshop(
                &owner,
                &proposed.id,
                consent_for(&proposed),
                now + index as i64 * 10 + 1,
            )
            .unwrap();
        workshop
            .create_workshop_artifact(&owner, &proposed.id, now + index as i64 * 10 + 2)
            .unwrap();
        workshop
            .verify_workshop(&owner, &proposed.id, now + index as i64 * 10 + 3)
            .unwrap();
        if scope == DistributionScope::Public {
            assert_eq!(
                workshop
                    .approve_and_register(&owner, &proposed.id, false, None, now + 100)
                    .unwrap_err()
                    .code(),
                "public_distribution_requires_explicit_authorization"
            );
        }
        let scope_digest = crate::capability_workshop::workshop_scope_digest(&proposed);
        let registration = workshop
            .approve_and_register(
                &owner,
                &proposed.id,
                scope == DistributionScope::Public,
                Some(&scope_digest),
                now + index as i64 * 10 + 4,
            )
            .unwrap();
        registrations.push((scope, registration));
    }
    let personal = &registrations[0].1;
    let project = &registrations[1].1;
    let household = &registrations[2].1;
    let public = &registrations[3].1;
    let visible = |principal: &str, order: Option<&str>| -> Vec<String> {
        visible_registered_providers(&fx.store, &fx.profile_id, principal, order)
            .unwrap()
            .into_iter()
            .map(|provider| provider.descriptor().provider_id)
            .collect()
    };
    let owner_visible = visible("owner", None);
    assert!(owner_visible.contains(&personal.provider_id));
    assert!(
        !owner_visible.contains(&project.provider_id),
        "project registration requires its Order context"
    );
    assert!(owner_visible.contains(&household.provider_id));
    assert!(owner_visible.contains(&public.provider_id));
    let other_in_order = visible("customer-a", Some(&order_id));
    assert!(!other_in_order.contains(&personal.provider_id));
    assert!(other_in_order.contains(&project.provider_id));
    assert!(other_in_order.contains(&household.provider_id));
    assert!(other_in_order.contains(&public.provider_id));
    let other_no_order = visible("customer-a", None);
    assert!(!other_no_order.contains(&personal.provider_id));
    assert!(!other_no_order.contains(&project.provider_id));
    assert!(other_no_order.contains(&household.provider_id));
    assert!(other_no_order.contains(&public.provider_id));
    // Router honors visibility: customer-a without the project Order cannot route to project provider.
    let router = fx.router(CapabilityRouter::default_providers());
    let auth_other = RoutingAuthorization::external("customer-a", BTreeSet::new());
    let request = CapabilityRequest {
        capability_id: CAPABILITY_TEXT_REVERSE_WORDS.into(),
        input: json!({"text": "a b"}),
        operation: Some("reverse_words".into()),
        source_language: None,
        target_language: None,
        constraints: RouteConstraints::default(),
        preferred_provider_id: Some(project.provider_id.clone()),
        excluded_provider_ids: Vec::new(),
        allow_fallback: false,
        order_id: None,
        assignment_revision: None,
        activity_id: None,
        task_id: None,
        input_is_private: false,
    };
    let decision = router.route(&auth_other, &request, now + 200).unwrap();
    assert!(decision.selected_provider_id.is_none());
    assert!(
        decision
            .eligible
            .iter()
            .all(|candidate| candidate.provider_id != project.provider_id)
    );
}

#[test]
fn stale_assignment_refuses_publication_and_preserves_historical_workshop() {
    let fx = Fx::new();
    let (order_id, customer_a) = order_fixture(&fx);
    let (_router, workshop) = fx.workshop(CapabilityRouter::default_providers());
    let owner = RoutingAuthorization::owner();
    let now = 1_800_000_700;
    let mut scope = workshop_scope(CAPABILITY_TEXT_REVERSE_WORDS, DistributionScope::Project);
    scope.order_id = Some(order_id.clone());
    scope.assignment_revision = Some(1);
    let proposed = workshop.propose_workshop(&owner, scope, now).unwrap();
    assert_eq!(proposed.assignment_revision, Some(1));
    workshop
        .consent_workshop(&owner, &proposed.id, consent_for(&proposed), now + 1)
        .unwrap();
    workshop
        .create_workshop_artifact(&owner, &proposed.id, now + 2)
        .unwrap();
    workshop
        .verify_workshop(&owner, &proposed.id, now + 3)
        .unwrap();
    // Assignment changes while the workshop is being developed.
    let orders = fx.orders();
    let change = orders
        .request_assignment_change(
            &OrderActor::owner(),
            &order_id,
            AssignmentChangeRequest {
                title: "Narrow assignment".into(),
                description: "Assignment revision changed mid-workshop".into(),
                assignment: "Translate only public text.".into(),
                reason: "scope change".into(),
                acceptance_criteria: None,
            },
            now + 4,
        )
        .unwrap();
    let changed = orders
        .accept_assignment_change(&OrderActor::owner(), &order_id, &change.id, None, now + 5)
        .unwrap();
    assert!(changed.order.current_assignment_revision > 1);
    assert_eq!(
        workshop
            .approve_and_register(&owner, &proposed.id, false, None, now + 6)
            .unwrap_err()
            .code(),
        "order_assignment_revision_stale"
    );
    assert!(workshop.registrations(&owner).unwrap().is_empty());
    let historical = workshop.load_workshop(&proposed.id).unwrap().unwrap();
    assert_eq!(historical.state, "verified");
    assert_eq!(historical.assignment_revision, Some(1));
    assert!(
        historical.artifact.is_some(),
        "historical artifact preserved"
    );
    assert!(historical.verification.is_some());
    let _ = customer_a;
}

#[test]
fn capability_task_service_runs_route_execute_inventory_resolve_and_workshop_operations() {
    let fx = Fx::new();
    let service = fx.task_service();
    let auth = RoutingAuthorization::owner();
    let now = 1_800_000_800;
    let execute = CapabilityTaskRequest {
        operation: Some(CapabilityTaskOperation::Execute),
        capability_id: Some(CAPABILITY_TRANSLATE_TEXT.into()),
        input: Some(json!({"text": "Please", "source_language": "en", "target_language": "cs"})),
        source_language: Some("en".into()),
        target_language: Some("cs".into()),
        locality: Some("local".into()),
        input_is_private: true,
        allow_fallback: true,
        ..Default::default()
    };
    let result = service.execute(&auth, &execute, now).unwrap();
    assert!(result.ok);
    assert_eq!(result.execution.unwrap().output.unwrap()["text"], "Prosím");
    let inventory = service
        .execute(
            &auth,
            &CapabilityTaskRequest {
                operation: Some(CapabilityTaskOperation::Providers),
                ..Default::default()
            },
            now + 1,
        )
        .unwrap();
    let providers = inventory.providers.unwrap();
    assert!(
        providers
            .iter()
            .any(|provider| provider.provider_id == LOCAL_LEXICON_PROVIDER_ID)
    );
    assert!(
        providers
            .iter()
            .any(|provider| provider.provider_id.contains("argos")
                && provider.readiness == ProviderReadiness::Unavailable)
    );
    let resolution = service
        .execute(
            &auth,
            &CapabilityTaskRequest {
                operation: Some(CapabilityTaskOperation::ResolveMissing),
                capability_id: Some(CAPABILITY_IMAGE_EDIT.into()),
                ..Default::default()
            },
            now + 2,
        )
        .unwrap();
    assert_eq!(
        resolution.resolution.unwrap().status,
        "obtainable_through_installation"
    );
    // Workshop via typed task service.
    let proposed = service
        .execute(
            &auth,
            &CapabilityTaskRequest {
                operation: Some(CapabilityTaskOperation::WorkshopPropose),
                capability_id: Some(CAPABILITY_TEXT_REVERSE_WORDS.into()),
                workshop: Some(workshop_scope(
                    CAPABILITY_TEXT_REVERSE_WORDS,
                    DistributionScope::Personal,
                )),
                ..Default::default()
            },
            now + 3,
        )
        .unwrap();
    let proposed_record = proposed.workshop.unwrap();
    let workshop_id = proposed_record.id.clone();
    let consent_result = service
        .execute(
            &auth,
            &CapabilityTaskRequest {
                operation: Some(CapabilityTaskOperation::WorkshopConsent),
                workshop_id: Some(workshop_id.clone()),
                consent: Some(consent_for(&proposed_record)),
                ..Default::default()
            },
            now + 4,
        )
        .unwrap();
    assert!(consent_result.workshop.unwrap().linked_task_id.is_some());
    for (operation, at) in [
        (CapabilityTaskOperation::WorkshopArtifact, now + 5),
        (CapabilityTaskOperation::WorkshopVerify, now + 6),
        (CapabilityTaskOperation::WorkshopApprove, now + 7),
    ] {
        let result = service
            .execute(
                &auth,
                &CapabilityTaskRequest {
                    operation: Some(operation),
                    workshop_id: Some(workshop_id.clone()),
                    public_authorized: false,
                    ..Default::default()
                },
                at,
            )
            .unwrap();
        assert!(result.ok);
        if operation == CapabilityTaskOperation::WorkshopApprove {
            assert!(result.registration.is_some());
        }
    }
    // Mutations require explicit consent/owner: non-owner cannot register.
    let external = RoutingAuthorization::external("guest", BTreeSet::new());
    let denied = service.execute(
        &external,
        &CapabilityTaskRequest {
            operation: Some(CapabilityTaskOperation::WorkshopApprove),
            workshop_id: Some(workshop_id),
            ..Default::default()
        },
        now + 8,
    );
    assert_eq!(denied.unwrap_err().code(), "owner_approval_required");
}

#[test]
fn missing_resolution_reports_only_real_discovery_work_and_unchecked_sources() {
    let fx = Fx::new();
    let (router, workshop) = fx.workshop(CapabilityRouter::default_providers());
    let auth = RoutingAuthorization::owner();
    let missing = workshop
        .resolve_missing(&auth, CAPABILITY_TEXT_REVERSE_WORDS, None)
        .unwrap();
    assert_eq!(missing.status, "not_found_in_checked_sources");
    assert!(missing.workshop_recommended);
    assert!(
        missing
            .explanation_codes
            .contains(&"not_found_in_checked_sources".to_string())
    );
    assert!(
        missing
            .explanation_codes
            .contains(&"unchecked_sources_remain".to_string())
    );
    assert!(
        !missing
            .explanation_codes
            .iter()
            .any(|code| code == "genuinely_missing")
    );
    let step = |source: &str| {
        missing
            .discovery_steps
            .iter()
            .find(|step| step.source == source)
            .unwrap_or_else(|| panic!("missing step {source}"))
    };
    assert_eq!(step("registered_providers").outcome, "checked_no_match");
    assert_eq!(
        step("existing_native_catalogue").outcome,
        "checked_no_match"
    );
    assert_eq!(
        step("reviewed_acquisition_offers").outcome,
        "checked_no_match"
    );
    assert_eq!(step("open_source_alternatives").outcome, "not_checked");
    assert_eq!(step("installed_applications").outcome, "not_checked");
    assert_eq!(step("authorized_plugins").outcome, "not_configured");
    assert_eq!(step("registered_mcp_tools").outcome, "not_configured");
    assert!(
        !missing
            .steps
            .iter()
            .any(|step| step.ends_with(".checked") && step.contains("open_source"))
    );
    // Reviewed PhotoCraft offer is a real local table hit; unperformed sources stay unchecked.
    let photo = workshop
        .resolve_missing(&auth, CAPABILITY_IMAGE_EDIT, None)
        .unwrap();
    let offer_step = photo
        .discovery_steps
        .iter()
        .find(|step| step.source == "reviewed_acquisition_offers")
        .unwrap();
    assert_eq!(offer_step.outcome, "checked_with_matches");
    assert!(
        offer_step
            .matches
            .iter()
            .any(|name| name.contains("PhotoCraft"))
    );
    assert!(
        photo
            .explanation_codes
            .iter()
            .any(|code| code == "reviewed_acquisition_offer")
    );
    // Translation has the real local binding ready and Argos honestly unavailable.
    let translate = workshop
        .resolve_missing(&auth, CAPABILITY_TRANSLATE_TEXT, None)
        .unwrap();
    assert_eq!(translate.status, "available_ready");
    let providers = translate
        .discovery_steps
        .iter()
        .find(|step| step.source == "registered_providers")
        .unwrap();
    assert_eq!(providers.outcome, "checked_with_matches");
    assert!(
        providers
            .matches
            .iter()
            .any(|id| id.contains("local_lexicon"))
    );
    assert!(providers.matches.iter().any(|id| id.contains("argos")));
    // Router inventory failure is reported as failed, not converted into "no matches".
    let failed = workshop
        .resolve_missing(
            &auth,
            CAPABILITY_TRANSLATE_TEXT,
            Some("order:missing-order"),
        )
        .unwrap();
    assert_eq!(
        failed
            .discovery_steps
            .iter()
            .find(|step| step.source == "registered_providers")
            .unwrap()
            .outcome,
        "failed"
    );
    assert!(
        failed
            .explanation_codes
            .iter()
            .any(|code| code == "unchecked_sources_remain")
    );
    let _ = router;
}

#[test]
fn workshop_functional_acceptance_checks_expected_output_and_reports_manual_review() {
    let fx = Fx::new();
    let (router, workshop) = fx.workshop(CapabilityRouter::default_providers());
    let auth = RoutingAuthorization::owner();
    let now = 1_800_000_900;
    // Word-count expectation with a wrongly implemented reverse_words transform must fail.
    let mut wrong = workshop_scope("workshop.word_count", DistributionScope::Personal);
    wrong.transform = "reverse_words".into();
    wrong.acceptance_criteria = vec!["Count words in the input".into()];
    let proposed = workshop.propose_workshop(&auth, wrong, now).unwrap();
    workshop
        .consent_workshop(&auth, &proposed.id, consent_for(&proposed), now + 1)
        .unwrap();
    workshop
        .create_workshop_artifact(&auth, &proposed.id, now + 2)
        .unwrap();
    let failed = workshop
        .verify_workshop(&auth, &proposed.id, now + 3)
        .unwrap();
    assert_eq!(failed.state, "verification_failed");
    let check = failed
        .verification
        .as_ref()
        .unwrap()
        .checks
        .iter()
        .find(|check| check.name == "functional_acceptance")
        .unwrap();
    assert!(!check.passed);
    assert_eq!(check.code, "transform_expectation_mismatch");
    assert!(
        workshop
            .approve_and_register(&auth, &proposed.id, false, None, now + 4)
            .is_err()
    );
    assert!(workshop.registrations(&auth).unwrap().is_empty());
    workshop
        .reject_workshop(&auth, &proposed.id, "wrong transform", now + 5)
        .unwrap();
    // Correct word_count passes with expected-output and boundary cases.
    let mut right = workshop_scope("workshop.word_count", DistributionScope::Personal);
    right.transform = "word_count".into();
    right.acceptance_criteria = vec!["Count words in the input".into()];
    let proposed = workshop.propose_workshop(&auth, right, now + 10).unwrap();
    workshop
        .consent_workshop(&auth, &proposed.id, consent_for(&proposed), now + 11)
        .unwrap();
    workshop
        .create_workshop_artifact(&auth, &proposed.id, now + 12)
        .unwrap();
    let verified = workshop
        .verify_workshop(&auth, &proposed.id, now + 13)
        .unwrap();
    assert_eq!(verified.state, "verified");
    let verification = verified.verification.as_ref().unwrap();
    assert!(verification.passed);
    assert!(verification.acceptance_cases_checked >= 3);
    assert!(!verification.manual_review_required);
    // A non-machine-checkable acceptance criterion requires explicit manual review.
    let mut manual = workshop_scope("workshop.reverse_manual", DistributionScope::Personal);
    manual.transform = "reverse_words".into();
    manual.acceptance_criteria = vec![
        "Reverse words in the input".into(),
        "Tone must feel friendly to a human reviewer".into(),
    ];
    let proposed = workshop.propose_workshop(&auth, manual, now + 20).unwrap();
    workshop
        .consent_workshop(&auth, &proposed.id, consent_for(&proposed), now + 21)
        .unwrap();
    workshop
        .create_workshop_artifact(&auth, &proposed.id, now + 22)
        .unwrap();
    let verified = workshop
        .verify_workshop(&auth, &proposed.id, now + 23)
        .unwrap();
    assert_eq!(verified.state, "verified");
    let verification = verified.verification.as_ref().unwrap();
    assert!(verification.manual_review_required);
    assert!(
        verification
            .manual_review_criteria
            .iter()
            .any(|criterion| criterion.contains("friendly"))
    );
    let _ = router;
}

#[test]
fn local_lexicon_translates_multiple_terms_preserves_protected_spans_and_reports_coverage() {
    let provider = LocalLexiconTranslator;
    let translate = |text: &str, source: &str, target: &str| {
        provider
            .invoke(&json!({
                "text": text,
                "source_language": source,
                "target_language": target
            }))
            .unwrap()
    };
    let save_cancel = translate("Save Cancel", "en", "cs");
    assert_eq!(save_cancel["text"], "Uložit Zrušit");
    assert_eq!(save_cancel["translation_status"], "complete");
    assert_eq!(save_cancel["translation_mode"], "direct");
    let punctuation = translate("Save, Cancel!", "en", "cs");
    assert_eq!(punctuation["text"], "Uložit, Zrušit!");
    assert_eq!(punctuation["translation_status"], "complete");
    let whitespace = translate("  Save    Cancel  ", "en", "cs");
    assert_eq!(whitespace["text"], "  Uložit    Zrušit  ");
    let boundary = translate("SaveCancel", "en", "cs");
    assert_eq!(boundary["text"], "SaveCancel");
    assert_eq!(boundary["translation_status"], "unchanged");
    let mixed = translate("Save unknown Cancel", "en", "cs");
    assert_eq!(mixed["text"], "Uložit unknown Zrušit");
    assert_eq!(mixed["translation_status"], "partial");
    assert_eq!(mixed["untranslated_terms"], json!(["unknown"]));
    let protected = translate(
        "`Save Cancel` {Save} {{Cancel}} https://example.com/Save <Save> %s 123",
        "en",
        "cs",
    );
    assert_eq!(
        protected["text"],
        "`Save Cancel` {Save} {{Cancel}} https://example.com/Save <Save> %s 123"
    );
    assert_eq!(protected["translation_status"], "unchanged");
    let mixed_protected = translate("Hello {name}, Save {{value}} 42", "en", "cs");
    assert_eq!(mixed_protected["text"], "ahoj {name}, Uložit {{value}} 42");
    assert_eq!(mixed_protected["translation_status"], "complete");
    let multiple_phrases = translate("Good morning! Save Cancel.", "en", "cs");
    assert_eq!(multiple_phrases["text"], "Dobré ráno! Uložit Zrušit.");
    assert_eq!(multiple_phrases["translation_status"], "complete");
    let pivot = translate("Uložit Zrušit", "cs", "ar");
    assert_eq!(pivot["translation_mode"], "pivot");
    assert_eq!(pivot["translation_status"], "complete");
    assert_eq!(pivot["text"], "حفظ إلغاء");
    let back = translate("حفظ إلغاء", "ar", "cs");
    assert_eq!(back["translation_mode"], "pivot");
    assert_eq!(back["text"], "Uložit Zrušit");
    let unchanged = translate("foobar baz", "en", "cs");
    assert_eq!(unchanged["text"], "foobar baz");
    assert_eq!(unchanged["translation_status"], "unchanged");
}

#[test]
fn public_distribution_authorization_is_bound_to_the_reviewed_scope_and_cleared_after_approval() {
    let fx = Fx::new();
    let (_router, workshop) = fx.workshop(CapabilityRouter::default_providers());
    let auth = RoutingAuthorization::owner();
    let now = 1_800_001_100;
    let mut scope = workshop_scope("workshop.reverse_public", DistributionScope::Public);
    scope.transform = "reverse_words".into();
    scope.acceptance_criteria = vec!["Reverse words in the input".into()];
    let proposed = workshop.propose_workshop(&auth, scope, now).unwrap();
    workshop
        .consent_workshop(&auth, &proposed.id, consent_for(&proposed), now + 1)
        .unwrap();
    workshop
        .create_workshop_artifact(&auth, &proposed.id, now + 2)
        .unwrap();
    let verified = workshop
        .verify_workshop(&auth, &proposed.id, now + 3)
        .unwrap();
    assert_eq!(verified.state, "verified");
    let digest = crate::capability_workshop::workshop_scope_digest(&verified);
    // Public approval without the exact reviewed digest is refused even when the checkbox is true.
    assert_eq!(
        workshop
            .approve_and_register(&auth, &proposed.id, true, None, now + 4)
            .unwrap_err()
            .code(),
        "public_distribution_requires_explicit_authorization"
    );
    assert_eq!(
        workshop
            .approve_and_register(&auth, &proposed.id, true, Some("stale-digest"), now + 4)
            .unwrap_err()
            .code(),
        "workshop_consent_scope_mismatch"
    );
    assert!(workshop.registrations(&auth).unwrap().is_empty());
    let registration = workshop
        .approve_and_register(&auth, &proposed.id, true, Some(&digest), now + 5)
        .unwrap();
    assert!(registration.public_authorized);
    // A second approval after registration is rejected by state, so the authorization cannot be
    // replayed or retained as a live grant.
    assert!(
        workshop
            .approve_and_register(&auth, &proposed.id, true, Some(&digest), now + 6)
            .is_err()
    );
    // Non-public scopes never record a public authorization even if the caller passes the flag.
    let mut personal = workshop_scope("workshop.reverse_personal", DistributionScope::Personal);
    personal.transform = "reverse_words".into();
    personal.acceptance_criteria = vec!["Reverse words in the input".into()];
    let personal = workshop
        .propose_workshop(&auth, personal, now + 10)
        .unwrap();
    workshop
        .consent_workshop(&auth, &personal.id, consent_for(&personal), now + 11)
        .unwrap();
    workshop
        .create_workshop_artifact(&auth, &personal.id, now + 12)
        .unwrap();
    let personal = workshop
        .verify_workshop(&auth, &personal.id, now + 13)
        .unwrap();
    let personal_digest = crate::capability_workshop::workshop_scope_digest(&personal);
    let registration = workshop
        .approve_and_register(&auth, &personal.id, true, Some(&personal_digest), now + 14)
        .unwrap();
    assert!(!registration.public_authorized);
}

#[test]
fn missing_resolution_distinguishes_exact_native_candidates_keyword_matches_and_unchecked_sources()
{
    let fx = Fx::new();
    let (_router, workshop) = fx.workshop(CapabilityRouter::default_providers());
    let auth = RoutingAuthorization::owner();
    // Exact native catalogue match (record.tool == "read_text_file"): candidate requiring
    // verification, never immediately Workshop commissioning and never a verified binding.
    let exact = workshop
        .resolve_missing(&auth, "read_text_file", None)
        .unwrap();
    assert_eq!(exact.status, "native_candidate_requires_verification");
    assert!(!exact.workshop_recommended);
    assert!(exact.existing_provider_ids.is_empty());
    assert!(
        exact
            .candidate_native_ids
            .iter()
            .any(|id| id == "file_manager_mcp__read_text_file"),
        "candidates={:?}",
        exact.candidate_native_ids
    );
    assert!(
        exact
            .native_alternatives
            .contains(&"file_manager_mcp__read_text_file".to_string())
    );
    assert!(
        exact
            .explanation_codes
            .iter()
            .any(|code| code == "native_catalogue_match_requires_verification")
    );
    assert!(!exact.unchecked_sources.is_empty());
    let step = exact
        .discovery_steps
        .iter()
        .find(|step| step.source == "existing_native_catalogue")
        .unwrap();
    assert_eq!(step.outcome, "checked_exact_candidate");
    // Keyword-only match ("git status" matches normalized tool name but is not an exact id):
    // reported as unverified candidate, not as a functional capability.
    let keyword = workshop.resolve_missing(&auth, "git status", None).unwrap();
    assert!(
        keyword
            .keyword_only_native_ids
            .iter()
            .any(|id| id == "file_manager_mcp__git_status"),
        "keyword_only={:?}",
        keyword.keyword_only_native_ids
    );
    assert!(keyword.candidate_native_ids.is_empty());
    assert!(keyword.existing_provider_ids.is_empty());
    assert!(keyword.native_alternatives.is_empty());
    assert_ne!(keyword.status, "available_ready");
    assert!(
        keyword
            .explanation_codes
            .iter()
            .any(|code| code == "keyword_matches_require_verification")
    );
    // Genuine absence in checked sources keeps the unchecked-sources distinction.
    let missing = workshop
        .resolve_missing(&auth, CAPABILITY_TEXT_REVERSE_WORDS, None)
        .unwrap();
    assert!(missing.workshop_recommended);
    assert!(!missing.unchecked_sources.is_empty());
    assert!(missing.candidate_native_ids.is_empty());
}

#[test]
fn functional_acceptance_does_not_silently_verify_additional_requirements_in_the_same_sentence() {
    let fx = Fx::new();
    let (_router, workshop) = fx.workshop(CapabilityRouter::default_providers());
    let auth = RoutingAuthorization::owner();
    let now = 1_800_001_500;
    let mut scope = workshop_scope("workshop.reverse_whitespace", DistributionScope::Personal);
    scope.transform = "reverse_words".into();
    scope.acceptance_criteria = vec!["Reverse words and preserve all original whitespace.".into()];
    let proposed = workshop.propose_workshop(&auth, scope, now).unwrap();
    workshop
        .consent_workshop(&auth, &proposed.id, consent_for(&proposed), now + 1)
        .unwrap();
    workshop
        .create_workshop_artifact(&auth, &proposed.id, now + 2)
        .unwrap();
    let verified = workshop
        .verify_workshop(&auth, &proposed.id, now + 3)
        .unwrap();
    assert_eq!(verified.state, "verification_failed");
    let verification = verified.verification.as_ref().unwrap();
    let check = verification
        .checks
        .iter()
        .find(|check| check.name == "functional_acceptance")
        .unwrap();
    assert!(!check.passed);
    assert_eq!(check.code, "requirement_not_satisfied");
    assert!(verification.manual_review_required);
    assert!(
        verification
            .manual_review_criteria
            .iter()
            .any(|criterion| criterion.contains("preserve all original whitespace"))
    );
    assert!(
        workshop
            .approve_and_register(&auth, &proposed.id, false, None, now + 4)
            .is_err()
    );
    // A requirement the built-in transform really satisfies stays verified without manual review.
    let mut ok = workshop_scope(
        "workshop.reverse_whitespace_ok",
        DistributionScope::Personal,
    );
    ok.transform = "reverse_words".into();
    ok.acceptance_criteria = vec![
        "Reverse words in the input".into(),
        "Preserve letter case".into(),
    ];
    let proposed = workshop.propose_workshop(&auth, ok, now + 10).unwrap();
    workshop
        .consent_workshop(&auth, &proposed.id, consent_for(&proposed), now + 11)
        .unwrap();
    workshop
        .create_workshop_artifact(&auth, &proposed.id, now + 12)
        .unwrap();
    let verified = workshop
        .verify_workshop(&auth, &proposed.id, now + 13)
        .unwrap();
    assert_eq!(verified.state, "verified");
    assert!(
        !verified
            .verification
            .as_ref()
            .unwrap()
            .manual_review_required
    );
}
