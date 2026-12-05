//! The Providers view (priority 7, Phase 39.3).
//!
//! One place that answers "which connection do I have, what does it offer, and what is missing?".
//! Every fact comes from [`rc_runtime::provider_view`], which derives it from the owner's catalogue and
//! the *presence* of stored credentials; this file only decides how to draw it.
//!
//! Two rules are visible in the drawing code. A capability the application does not implement is
//! absent rather than greyed out or shown as "N/A", and a capability whose state is unknown says so in
//! those words instead of implying it works. Nothing here performs an action of its own: the view
//! reports, and the owner changes configuration in the options page where the change is saved and
//! audited.

use crate::model::Model;
use crate::theme::Palette;
use egui::RichText;
use rc_runtime::provider_view::{CapabilityLine, ProviderRow, State};

/// Draw the provider view in its own window; returns true when the window should close.
pub fn show(ctx: &egui::Context, model: &mut Model, palette: &Palette) -> bool {
    let mut open = true;
    egui::Window::new(model.t("providers.title"))
        .open(&mut open)
        .resizable(true)
        .default_size([720.0, 460.0])
        .show(ctx, |ui| {
            body(ui, model, palette);
        });
    !open
}

/// Draw the provider view inside a panel.
///
/// The panel keeps its listing, selection and history while this is shown, so hiding the view returns
/// the owner to exactly the directory they were looking at.
pub fn embedded(ui: &mut egui::Ui, model: &mut Model, palette: &Palette) {
    egui::Frame::new()
        .fill(palette.background)
        .stroke(egui::Stroke::new(1.0, palette.panel_border))
        .inner_margin(egui::Margin::same(4))
        .show(ui, |ui| {
            body(ui, model, palette);
        });
}

/// The shared drawing, used by all three hosts.
fn body(ui: &mut egui::Ui, model: &mut Model, palette: &Palette) {
    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new(model.t("providers.title")).strong());
        ui.label(
            RichText::new(model.t("providers.subtitle"))
                .small()
                .color(palette.hidden),
        );
    });
    ui.separator();
    let rows = model.provider_rows();
    if rows.is_empty() {
        ui.label(RichText::new(model.t("providers.empty")).color(palette.hidden));
        return;
    }
    egui::ScrollArea::vertical()
        .auto_shrink([false, false])
        .show(ui, |ui| {
            for row in &rows {
                draw_row(ui, model, palette, row);
            }
        });
}

/// Draw one connection.
fn draw_row(ui: &mut egui::Ui, model: &Model, palette: &Palette, row: &ProviderRow) {
    egui::CollapsingHeader::new(RichText::new(&row.id).strong())
        .id_salt(("provider", &row.id))
        .default_open(true)
        .show(ui, |ui| {
            // Identity: the implementation, the endpoint and how this machine reaches it.
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new(model.t("providers.field.kind")).small());
                ui.label(RichText::new(&row.kind));
                ui.label(RichText::new(model.t("providers.field.endpoint")).small());
                ui.label(RichText::new(&row.base_url).monospace().small());
            });
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new(model.t("providers.field.locality")).small());
                ui.label(RichText::new(model.t(row.locality.label_key())));
                ui.label(RichText::new(model.t("providers.field.credential")).small());
                let credential = model.t(row.credential.label_key());
                ui.label(RichText::new(credential).color(
                    if row.credential == rc_runtime::provider_view::Credential::Missing {
                        palette.warning
                    } else {
                        palette.foreground
                    },
                ));
                if !row.enabled {
                    ui.label(
                        RichText::new(model.t("providers.state.disabled")).color(palette.warning),
                    );
                }
            });
            // The owner's own labels: account, billing group and capacity group are three separate
            // declarations, and the view keeps them apart.
            let mut labels: Vec<(&str, &String)> = Vec::new();
            if let Some(account) = &row.account {
                labels.push(("providers.field.account", account));
            }
            if let Some(group) = &row.account_group {
                labels.push(("providers.field.account_group", group));
            }
            if let Some(group) = &row.quota_group {
                labels.push(("providers.field.quota_group", group));
            }
            for (key, value) in labels {
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new(model.t(key)).small());
                    ui.label(RichText::new(value));
                });
            }
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new(model.t("providers.field.models")).small());
                ui.label(
                    RichText::new(model.tf(
                        "providers.field.model_count",
                        &[
                            ("enabled", &row.enabled_models.to_string()),
                            ("total", &row.models.to_string()),
                        ],
                    ))
                    .small(),
                );
            });
            ui.separator();
            draw_capabilities(ui, model, palette, row);
        });
}

/// Draw the capabilities this connection actually offers.
///
/// An unsupported capability is not in the list at all — the view model removed it — so nothing here
/// has to render a placeholder.
fn draw_capabilities(ui: &mut egui::Ui, model: &Model, palette: &Palette, row: &ProviderRow) {
    ui.label(RichText::new(model.t("providers.field.capabilities")).small());
    for line in &row.capabilities {
        draw_capability(ui, model, palette, line);
    }
}

/// One capability line, with its state in words.
fn draw_capability(ui: &mut egui::Ui, model: &Model, palette: &Palette, line: &CapabilityLine) {
    let (colour, state_key) = match line.state {
        State::Ready => (palette.directory, "providers.state.ready"),
        State::Unconfigured => (palette.warning, "providers.state.unconfigured"),
        State::Unknown => (palette.hidden, "providers.state.unknown"),
        // The view model never emits an unsupported line; drawing one would be the mistake this
        // whole design exists to prevent.
        State::Unsupported => return,
    };
    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new("•").color(palette.hidden));
        ui.label(RichText::new(model.t(line.key)).small());
        ui.label(RichText::new(model.t(state_key)).small().color(colour));
        if let Some(detail) = &line.detail {
            ui.label(RichText::new(detail).small().color(palette.hidden));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use rc_core::config::Settings;
    use rc_core::location::Location;
    use rc_core::model_catalog::{Capability, ModelCatalog, ModelProfile};
    use rc_core::providers::{ProviderConnection, ProviderKind};

    fn model(fixture: &std::path::Path) -> Model {
        let mut settings = Settings::default();
        settings.agent.model_catalog = ModelCatalog {
            connections: vec![
                ProviderConnection::new("local", "http://127.0.0.1:11434"),
                ProviderConnection {
                    id: "hosted".into(),
                    kind: ProviderKind::DeepSeek,
                    base_url: "https://api.deepseek.com".into(),
                    account: Some("team".into()),
                    ..ProviderConnection::default()
                },
            ],
            models: vec![
                ModelProfile {
                    id: "tiny".into(),
                    connection_id: "local".into(),
                    model_id: "tiny:1b".into(),
                    enabled: true,
                    local: true,
                    capabilities: [Capability::Text].into_iter().collect(),
                    ..ModelProfile::default()
                },
                ModelProfile {
                    id: "hosted-chat".into(),
                    connection_id: "hosted".into(),
                    model_id: "deepseek-flash".into(),
                    enabled: true,
                    capabilities: [Capability::Text].into_iter().collect(),
                    ..ModelProfile::default()
                },
            ],
            ..ModelCatalog::default()
        };
        let locale_dir =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../rc-i18n/locales");
        let strings = crate::i18n::TranslatorStrings::discover(&locale_dir, "en");
        // Both panels show the fixture directory, so the test can prove the listing survives the
        // panel being handed to the view.
        let mut model = Model::boot(
            settings,
            Box::new(strings),
            Location::local(fixture),
            Location::local(fixture),
        );
        model.config_dir_override = Some(fixture.to_path_buf());
        model
    }

    #[test]
    fn the_view_shows_either_panel_and_its_own_window_and_keeps_the_listing() {
        let fixture = tempfile::tempdir().unwrap();
        std::fs::write(fixture.path().join("kept.txt"), b"kept").unwrap();
        let mut model = model(fixture.path());
        let before = model.panel(crate::model::Side::Left).location().clone();
        for side in [crate::model::Side::Left, crate::model::Side::Right] {
            assert_eq!(
                model.set_panel_providers(side, true),
                crate::model::CommandOutcome::Ok
            );
            assert!(model.panel_shows_providers(side));
            assert_eq!(
                model.focus, side,
                "the pane the owner asked for takes focus"
            );
            // The listing survived: the view is a surface over the panel, not a replacement.
            assert_eq!(model.panel(side).location(), &before);
            assert!(
                model
                    .panel(side)
                    .listing
                    .entries()
                    .iter()
                    .any(|entry| entry.name == "kept.txt")
            );
            assert_eq!(
                model.set_panel_providers(side, false),
                crate::model::CommandOutcome::Ok
            );
            assert!(!model.panel_shows_providers(side));
        }
        assert_eq!(
            model.open_providers_window(),
            crate::model::CommandOutcome::Ok
        );
        assert!(model.show_providers_window);
        assert_eq!(
            model.open_providers_window(),
            crate::model::CommandOutcome::None
        );
    }

    #[test]
    fn the_three_panel_surfaces_are_mutually_exclusive() {
        let fixture = tempfile::tempdir().unwrap();
        let mut model = model(fixture.path());
        let side = crate::model::Side::Left;
        model.set_panel_chat(side, true);
        assert!(model.panel_shows_chat(side));
        model.set_panel_providers(side, true);
        assert!(model.panel_shows_providers(side));
        assert!(!model.panel_shows_chat(side), "one pane, one surface");
        model.set_panel_workload(side, true);
        assert!(model.panel_shows_workload(side));
        assert!(!model.panel_shows_providers(side));
        model.set_panel_providers(side, true);
        assert!(model.panel_shows_providers(side));
        assert!(!model.panel_shows_workload(side));
    }

    #[test]
    fn the_rows_come_from_the_configuration_and_omit_what_is_not_supported() {
        let fixture = tempfile::tempdir().unwrap();
        let model = model(fixture.path());
        let rows = model.provider_rows();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].id, "local");
        // A local server's balance and percentage are absent rather than shown as unavailable rows.
        assert!(
            rows[0]
                .capabilities
                .iter()
                .all(|line| line.key != rc_runtime::provider_view::CAPABILITY_BALANCE)
        );
        // The hosted connection offers a balance and needs a credential it does not have yet.
        assert!(
            rows[1]
                .capabilities
                .iter()
                .any(|line| line.key == rc_runtime::provider_view::CAPABILITY_BALANCE)
        );
        assert_eq!(
            rows[1].credential,
            rc_runtime::provider_view::Credential::Missing
        );
    }
}
