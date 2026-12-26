//! Architectural acceptance: an independently packaged synthetic provider/management extension
//! is installed after the host was built, discovered, configured, inspected, authorized and
//! removed without recompiling RCommander; user configuration survives removal.

use rc_core::provider_operations::{
    AuthorizationDecision, Availability, CapabilityRegistry, OperationError, Provenance,
    ProviderOperation, ResolutionReason, SourceState, builtin,
};
use rc_core::provider_plugin::{
    CompatibilityVerdict, HostCompatibility, PROVIDER_PLUGIN_MANIFEST, ProviderPluginCatalog,
};
use std::path::{Path, PathBuf};

const MANIFEST: &str = r#"
schema_version = 1

[plugin]
id = "synthetic.context-tuner"
name = "Synthetic Context Tuner"
version = "1.2.0"
kind = "declarative"
description = "Fixture management extension for an OpenAI-compatible local endpoint"

[[plugin.credits]]
name = "Synthetic Protocol Kit"
author = "Afrowave community fixture"
url = "https://example.org/synthetic-protocol-kit"
license = "MIT"

[compatibility]
api_version = 1
min_app_version = "0.1.0"
provider_protocol = 1

[defines]
id = "synthetic-local"
display_name = "Synthetic Local Engine"
protocol = "openai_chat"
base_url = "http://127.0.0.1:47831/v1"
requires_auth = false
dynamic_models = true

[contribution]
priority = 40

[[contribution.operations]]
operation = "set_context_size"
note = "sets the working context through the synthetic adapter"

[[contribution.operations]]
operation = "apply_approved_repair"
requires_authorization = true
note = "applies a reviewed repair plan"
"#;

/// A user's saved provider connection; the plugin is optional management on top of it.
#[derive(Clone, Debug, PartialEq, Eq)]
struct SavedInstance {
    connection_id: String,
    definition_id: String,
    endpoint: String,
    enabled: bool,
}

fn install_manifest(profile: &Path, folder: &str, body: &str) -> PathBuf {
    let directory = profile.join("plugins").join("providers").join(folder);
    std::fs::create_dir_all(&directory).unwrap();
    let path = directory.join(PROVIDER_PLUGIN_MANIFEST);
    std::fs::write(&path, body).unwrap();
    path
}

fn registry_for(
    instance: &SavedInstance,
    catalog: &ProviderPluginCatalog,
    host: &HostCompatibility,
    plugin_enabled: bool,
) -> CapabilityRegistry {
    let mut registry = CapabilityRegistry::new(
        instance.connection_id.clone(),
        instance.definition_id.clone(),
    );
    // The protocol family RCommander already ships: ordinary inference needs no plugin.
    registry.add_builtin(builtin::openai_compatible()).unwrap();
    for plugin in catalog.for_definition(&instance.definition_id) {
        let verdict = plugin.compatibility_against(host);
        let state = match verdict {
            CompatibilityVerdict::Incompatible(reason) => SourceState::Incompatible(reason),
            CompatibilityVerdict::Compatible if plugin_enabled => SourceState::Active,
            CompatibilityVerdict::Compatible => SourceState::Disabled,
        };
        // Incompatible API versions are represented by the catalog verdict; skip direct
        // registration so the reason is preserved verbatim.
        if plugin.compatibility.api_version == host.api_version {
            registry
                .add_source(plugin.capability_source(), state)
                .unwrap();
        }
    }
    registry
}

#[test]
fn synthetic_extension_installed_after_build_is_discovered_used_and_removed_without_recompile() {
    let profile = tempfile::tempdir().unwrap();
    let host = HostCompatibility::new("0.1.0");
    let instance = SavedInstance {
        connection_id: "synthetic-local-1".into(),
        definition_id: "synthetic-local".into(),
        endpoint: "http://127.0.0.1:47831/v1".into(),
        enabled: true,
    };
    let plugins_root = profile.path().join("plugins");

    // 1. Nothing installed: ordinary inference works through the built-in protocol adapter;
    //    the management operation is simply unsupported (no plugin is required for chat).
    let empty_catalog = ProviderPluginCatalog::discover_in(&plugins_root);
    assert!(empty_catalog.plugins.is_empty());
    let registry = registry_for(&instance, &empty_catalog, &host, true);
    assert!(registry.resolve(ProviderOperation::Generate).is_supported());
    assert_eq!(
        registry
            .resolve(ProviderOperation::SetContextSize)
            .availability,
        Availability::Unsupported
    );

    // 2. Install the externally packaged extension (plain files in the profile, host unchanged).
    let manifest_path = install_manifest(profile.path(), "synthetic.context-tuner", MANIFEST);
    let catalog = ProviderPluginCatalog::discover_in(&plugins_root);
    assert!(catalog.problems.is_empty(), "{:?}", catalog.problems);
    assert_eq!(catalog.plugins.len(), 1);
    let plugin = catalog.find("synthetic.context-tuner").unwrap();
    assert_eq!(plugin.source_id(), "plugin:synthetic.context-tuner@1.2.0");
    assert_eq!(plugin.credits[0].name, "Synthetic Protocol Kit");
    assert_eq!(
        plugin.compatibility_against(&host),
        CompatibilityVerdict::Compatible
    );

    // 3. Discovered but disabled: inactive, and its offered operation is named honestly.
    let disabled = registry_for(&instance, &catalog, &host, false);
    let waiting = disabled.resolve(ProviderOperation::SetContextSize);
    assert_eq!(waiting.availability.code(), "requires_optional_extension");
    assert!(
        waiting
            .availability
            .detail()
            .unwrap()
            .contains("synthetic.context-tuner")
    );
    assert!(disabled.resolve(ProviderOperation::Generate).is_supported());

    // 4. Enabled and compatible: configuration + capability inspection show the supplier,
    //    provenance and unverified declaration status.
    let enabled = registry_for(&instance, &catalog, &host, true);
    assert_eq!(enabled.connection_id(), "synthetic-local-1");
    assert_eq!(enabled.definition_id(), "synthetic-local");
    let context = enabled.resolve(ProviderOperation::SetContextSize);
    assert_eq!(context.reason, ResolutionReason::ExtensionContribution);
    assert!(context.is_supported());
    assert_eq!(context.provenance, Provenance::PluginReported);
    assert!(!context.verified);
    let supplier = context.supplier.as_ref().unwrap();
    assert_eq!(supplier.source_id, "plugin:synthetic.context-tuner@1.2.0");
    assert_eq!(supplier.version, "1.2.0");
    // The built-in protocol still supplies inference: no implicit takeover.
    assert_eq!(
        enabled
            .resolve(ProviderOperation::Generate)
            .supplier
            .unwrap()
            .source_id,
        "builtin:openai-compatible"
    );

    // 5. Authorized use: the repair operation requires explicit owner approval; the host gates
    //    it and an unloaded/unapproved request never proceeds.
    assert!(matches!(
        enabled.resolve_authorized(
            ProviderOperation::ApplyApprovedRepair,
            AuthorizationDecision::NotRequested
        ),
        Err(OperationError::RequiresAuthorization(_))
    ));
    let approved = enabled
        .resolve_authorized(
            ProviderOperation::ApplyApprovedRepair,
            AuthorizationDecision::Approved,
        )
        .unwrap();
    assert_eq!(
        approved.supplier.unwrap().source_id,
        "plugin:synthetic.context-tuner@1.2.0"
    );
    // Cancellation/denial path: a denied request performs nothing.
    assert!(matches!(
        enabled.resolve_authorized(
            ProviderOperation::ApplyApprovedRepair,
            AuthorizationDecision::Denied
        ),
        Err(OperationError::Denied)
    ));

    // 6. Incompatible plugin package: rejected with a reason, never loaded, inference intact.
    let incompatible_body = MANIFEST
        .replace(
            "id = \"synthetic.context-tuner\"",
            "id = \"synthetic.future-tuner\"",
        )
        .replace("version = \"1.2.0\"", "version = \"2.0.0\"")
        .replace("min_app_version = \"0.1.0\"", "min_app_version = \"9.0.0\"");
    let _future = install_manifest(profile.path(), "synthetic.future-tuner", &incompatible_body);
    let catalog = ProviderPluginCatalog::discover_in(&plugins_root);
    assert_eq!(catalog.plugins.len(), 2);
    let future = catalog.find("synthetic.future-tuner").unwrap();
    assert!(matches!(
        future.compatibility_against(&host),
        CompatibilityVerdict::Incompatible(_)
    ));
    let with_incompatible = registry_for(&instance, &catalog, &host, true);
    assert_eq!(
        with_incompatible
            .resolve(ProviderOperation::Generate)
            .supplier
            .unwrap()
            .source_id,
        "builtin:openai-compatible"
    );

    // 7. Removal: deleting the package directory leaves the user's connection configuration
    //    untouched and recoverable; inference continues through the built-in protocol.
    std::fs::remove_file(&manifest_path).unwrap();
    std::fs::remove_dir_all(
        profile
            .path()
            .join("plugins")
            .join("providers")
            .join("synthetic.context-tuner"),
    )
    .ok();
    let _ = std::fs::remove_dir_all(
        profile
            .path()
            .join("plugins")
            .join("providers")
            .join("synthetic.future-tuner"),
    );
    let after_removal = ProviderPluginCatalog::discover_in(&plugins_root);
    assert!(after_removal.plugins.is_empty());
    assert_eq!(instance.endpoint, "http://127.0.0.1:47831/v1");
    assert!(instance.enabled);
    let rebuilt = registry_for(&instance, &after_removal, &host, true);
    assert!(rebuilt.resolve(ProviderOperation::Generate).is_supported());
    assert_eq!(
        rebuilt
            .resolve(ProviderOperation::SetContextSize)
            .availability,
        Availability::Unsupported
    );

    // 8. Recovery: reinstalling the same package restores its capabilities with the same id
    //    and the preserved instance.
    install_manifest(profile.path(), "synthetic.context-tuner", MANIFEST);
    let reinstalled = ProviderPluginCatalog::discover_in(&plugins_root);
    let recovered = registry_for(&instance, &reinstalled, &host, true);
    assert_eq!(
        recovered
            .resolve(ProviderOperation::SetContextSize)
            .supplier
            .unwrap()
            .source_id,
        "plugin:synthetic.context-tuner@1.2.0"
    );
}

#[test]
fn cli_lists_provider_plugins_and_resolves_operations_per_connection() {
    use std::process::Command;

    let profile = tempfile::tempdir().unwrap();
    let manifest = r#"
schema_version = 1

[plugin]
id = "synthetic.ollama-tuner"
name = "Synthetic Ollama context tuner"
version = "1.0.0"
kind = "declarative"

[compatibility]
api_version = 1

[defines]
id = "synthetic-ollama"
display_name = "Synthetic Ollama management extension"
protocol = "ollama"
base_url = "http://127.0.0.1:11434"
requires_auth = false

[contribution]
priority = 10

[[contribution.operations]]
operation = "set_context_size"
note = "sets the working context"
"#;
    let plugin_dir = profile
        .path()
        .join("plugins")
        .join("providers")
        .join("synthetic.ollama-tuner");
    std::fs::create_dir_all(&plugin_dir).unwrap();
    std::fs::write(plugin_dir.join(PROVIDER_PLUGIN_MANIFEST), manifest).unwrap();

    let mut settings = rc_core::config::Settings::default();
    settings
        .agent
        .model_catalog
        .connections
        .push(rc_core::providers::ProviderConnection {
            definition_id: Some("synthetic-ollama".into()),
            ..rc_core::providers::ProviderConnection::new("ollama-local", "http://127.0.0.1:11434")
        });
    std::fs::write(
        profile.path().join("settings.toml"),
        settings.to_toml().unwrap(),
    )
    .unwrap();

    let run = |args: &[&str]| -> serde_json::Value {
        let output = Command::new(env!("CARGO_BIN_EXE_rcommander"))
            .args(args)
            .env("RCOMMANDER_CONFIG_DIR", profile.path())
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice(&output.stdout).unwrap()
    };

    let plugins = run(&["providers", "plugins", "--json"]);
    assert_eq!(plugins["ok"], true);
    let list = plugins["plugins"].as_array().unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0]["source_id"], "plugin:synthetic.ollama-tuner@1.0.0");
    assert_eq!(list[0]["compatible"], true);
    assert_eq!(list[0]["enabled"], true);
    assert_eq!(list[0]["definition_id"], "synthetic-ollama");
    assert_eq!(
        list[0]["operations"],
        serde_json::json!(["set_context_size"])
    );

    let operations = run(&["providers", "operations", "ollama-local", "--json"]);
    assert_eq!(operations["ok"], true);
    assert_eq!(operations["definition"], "synthetic-ollama");
    let ops = operations["operations"].as_array().unwrap();
    let context = ops
        .iter()
        .find(|entry| entry["operation"] == "set_context_size")
        .unwrap();
    assert_eq!(
        context["supplier"]["source_id"],
        "plugin:synthetic.ollama-tuner@1.0.0"
    );
    assert_eq!(context["provenance"], "plugin_reported");
    assert_eq!(context["verified"], false);
    assert_eq!(context["reason"], "extension_contribution");
    // Built-in inference is untouched by the installed extension.
    let generate = ops
        .iter()
        .find(|entry| entry["operation"] == "generate")
        .unwrap();
    assert_eq!(generate["supplier"]["source_id"], "builtin:ollama");
    assert_eq!(generate["reason"], "builtin_default");

    // Disabling the plugin keeps it inactive: the operation names the missing extension and
    // inference still works.
    settings
        .plugins
        .set_enabled("synthetic.ollama-tuner", false);
    std::fs::write(
        profile.path().join("settings.toml"),
        settings.to_toml().unwrap(),
    )
    .unwrap();
    let plugins = run(&["providers", "plugins", "--json"]);
    assert_eq!(plugins["plugins"][0]["enabled"], false);
    let operations = run(&["providers", "operations", "ollama-local", "--json"]);
    let ops = operations["operations"].as_array().unwrap();
    let context = ops
        .iter()
        .find(|entry| entry["operation"] == "set_context_size")
        .unwrap();
    assert_eq!(
        context["availability"]["requires_optional_extension"]["extension"],
        "plugin:synthetic.ollama-tuner@1.0.0"
    );
    assert!(context["supplier"].is_null());
    let generate = ops
        .iter()
        .find(|entry| entry["operation"] == "generate")
        .unwrap();
    assert_eq!(generate["supplier"]["source_id"], "builtin:ollama");
}
