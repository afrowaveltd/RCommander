use rc_core::config::Settings;
use rc_core::routing;

const LEGACY_CATALOGUE: &str = include_str!("fixtures/legacy-catalogue.toml");

#[test]
fn a_legacy_catalogue_keeps_its_connection_id_decisions_and_quotas() {
    let original: Settings = toml::from_str(LEGACY_CATALOGUE).unwrap();
    let migrated = Settings::from_toml(LEGACY_CATALOGUE).unwrap();
    let catalogue = &migrated.agent.model_catalog;
    assert_eq!(catalogue.connections.len(), 1);
    assert_eq!(catalogue.connections[0].id, "ollama-home");
    assert_eq!(
        catalogue.connections[0].base_url,
        original.agent.provider_url
    );
    assert_eq!(catalogue.models, original.agent.model_catalog.models);
    assert_eq!(catalogue.quotas, original.agent.model_catalog.quotas);
    assert_eq!(catalogue.routes[0], original.agent.model_catalog.routes[0]);
    assert_eq!(catalogue.routes[1].task, "chat");
    assert_eq!(catalogue.routes[1].model_ids, ["selected"]);
    assert_eq!(migrated.agent.model, original.agent.model);
    assert_eq!(migrated.agent.deny_paths, original.agent.deny_paths);
    assert!(!migrated.agent.allow_remote_models);
    assert_eq!(routing::chat_catalogue(catalogue), *catalogue);
    assert_eq!(
        Settings::from_toml(&migrated.to_toml().unwrap()).unwrap(),
        migrated
    );
}

#[test]
fn migration_leaves_remote_ambiguous_and_disabled_legacy_bindings_alone() {
    for text in [
        LEGACY_CATALOGUE.replace("127.0.0.1", "remote.example"),
        LEGACY_CATALOGUE.replacen("enabled = true", "enabled = false", 1),
        LEGACY_CATALOGUE.replacen(
            "connection_id = \"ollama-home\"",
            "connection_id = \"other\"",
            1,
        ),
    ] {
        let parsed: Settings = toml::from_str(&text).unwrap();
        assert_eq!(Settings::from_toml(&text).unwrap(), parsed);
    }
}

#[test]
fn an_explicitly_disabled_binding_cannot_be_reached_through_the_old_picker() {
    use rc_core::ai_configuration::uses_routed_chat;
    use rc_core::model_catalog::ModelProfile;
    use rc_core::providers::ProviderConnection;
    let mut settings =
        Settings::from_toml(include_str!("fixtures/legacy-single-model.toml")).unwrap();
    let agent = &mut settings.agent;
    agent.model = "tulip".into();
    agent
        .model_catalog
        .connections
        .push(ProviderConnection::new("home", &agent.provider_url));
    assert!(
        !uses_routed_chat(agent),
        "a bare connection cannot take over chat"
    );
    agent.model_catalog.models.push(ModelProfile {
        id: "existing".into(),
        connection_id: "home".into(),
        model_id: "tulip:latest".into(),
        local: true,
        ..ModelProfile::default()
    });
    assert!(
        uses_routed_chat(agent),
        "the registry's disabled model must govern this binding"
    );
    assert!(
        routing::chat_catalogue(&agent.model_catalog)
            .routes
            .is_empty()
    );
    assert!(!agent.model_catalog.models[0].enabled);
}
