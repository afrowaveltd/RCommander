//! The Model Library view (Phase 39.3–39.5): one place that answers "which models can I use, what for,
//! and what would fix the ones I cannot".
//!
//! Every fact is decided by [`rc_runtime::model_library`], which reads the catalogue, the last lifecycle
//! observation and one memory figure. This file only decides how to draw it, and it follows the owner's
//! progressive-disclosure rule: a row leads with its name, where it runs and what it is good for, and the
//! technical evidence — provider ids, context breakdown, capability confidence, resource estimates,
//! listing time — appears only when the owner asks for it.
//!
//! Three rules are visible in the drawing code:
//!
//! * **Only implemented operations appear.** A row's actions come from the row itself, and a kind with no
//!   installation adapter has no install control, so nothing here can fail when pressed.
//! * **Every unavailable row names its repair.** "Not available" is not an answer a person can act on, so
//!   the reason and the way out are drawn together.
//! * **The library does not start or spend.** Opening it reads settings, one memory figure and the
//!   already-recorded service states; a start happens only when the owner presses the reviewed start and
//!   answers its dialog, and inference is never requested from here.

use crate::model::{Model, PanelSurface, Side};
use crate::theme::Palette;
use crate::ui::panel_bar;
use egui::RichText;
use rc_runtime::model_library::{
    Action, Availability, Filter, Library, LocalityFact, Repair, Row, Section, Sort,
};

/// Draw the Model Library in its own window; returns true when the window should close.
pub fn show(ctx: &egui::Context, model: &mut Model, palette: &Palette) -> bool {
    let mut open = true;
    let mut restored = false;
    egui::Window::new(model.t("library.title"))
        .open(&mut open)
        .resizable(true)
        .default_size([820.0, 560.0])
        .show(ctx, |ui| {
            restored = body(ui, model, palette, None);
        });
    !open || restored
}

/// Draw the Model Library inside a panel.
///
/// The panel keeps its listing, selection and history while this is shown, so hiding the view returns the
/// owner to exactly the directory they were looking at.
pub fn embedded(ui: &mut egui::Ui, model: &mut Model, palette: &Palette, side: Side) {
    egui::Frame::new()
        .fill(palette.background)
        .stroke(egui::Stroke::new(1.0, palette.panel_border))
        .inner_margin(egui::Margin::same(4))
        .show(ui, |ui| {
            let _ = body(ui, model, palette, Some(side));
        });
}

/// The shared drawing, used by all three hosts. Returns true when a detached window asked to be
/// restored into a panel.
fn body(ui: &mut egui::Ui, model: &mut Model, palette: &Palette, place: Option<Side>) -> bool {
    let bar = panel_bar::surface_header(ui, model, palette, place, PanelSurface::Library);
    if panel_bar::apply(model, place, PanelSurface::Library, bar) {
        return place.is_none();
    }
    let library = model.model_library();
    let mut pending: Option<Pending> = None;
    header(ui, model, palette, &library, &mut pending);
    ui.separator();
    if library.rows.is_empty() {
        empty(ui, model, palette);
        return false;
    }
    controls(ui, model, palette);
    ui.add_space(4.0);
    let rows = model.library_rows(&library);
    if rows.is_empty() {
        ui.label(RichText::new(model.t("library.empty_filter")).color(palette.hidden));
        return false;
    }
    egui::ScrollArea::vertical()
        .auto_shrink([false, false])
        .id_salt("library-rows")
        .show(ui, |ui| {
            let mut section: Option<Section> = None;
            for row in &rows {
                if section != Some(row.section) {
                    section = Some(row.section);
                    heading(ui, model, palette, row.section);
                }
                draw_row(ui, model, palette, row, &mut pending);
            }
        });
    if let Some(pending) = pending {
        apply(model, pending);
    }
    false
}

/// What a click asked for, applied after the rows are drawn so the model is not borrowed twice.
enum Pending {
    Toggle { model_id: String, enabled: bool },
    UseForChat(String),
    Repair { repair: Repair, connection: String },
    AssignAutomatically,
    Discover(String),
    Providers,
    Install,
    Remove(String),
}

fn header(
    ui: &mut egui::Ui,
    model: &mut Model,
    palette: &Palette,
    library: &Library,
    pending: &mut Option<Pending>,
) {
    // The summary line: what the library holds, in the owner's words, with the counts that matter.
    let counts = library.counts;
    let summary = model.tf(
        "library.summary",
        &[
            ("total", &counts.total().to_string()),
            ("ready", &counts.ready.to_string()),
            ("start", &counts.needs_start.to_string()),
            ("help", &counts.needs_help.to_string()),
            ("off", &counts.switched_off.to_string()),
        ],
    );
    ui.label(RichText::new(summary).small().color(palette.hidden));
    // Where the memory figure came from, so the resource estimates beside it are judgeable.
    memory_line(ui, model, palette, library);
    ui.horizontal_wrapped(|ui| {
        // The primary action the owner asked for: let the application decide, then review it.
        if ui
            .button(model.t("library.action.assign"))
            .on_hover_text(model.t("library.action.assign.hint"))
            .clicked()
        {
            *pending = Some(Pending::AssignAutomatically);
        }
        if ui.button(model.t("library.action.providers")).clicked() {
            *pending = Some(Pending::Providers);
        }
        if ui
            .button(model.t("hf.storage.open"))
            .on_hover_text(model.t("hf.storage.open.hint"))
            .clicked()
        {
            model.open_hf_storage();
        }
        if ui
            .button(model.t("hf.browser.open"))
            .on_hover_text(model.t("hf.browser.open.hint"))
            .clicked()
        {
            model.open_hf_browser();
        }
        // Installation is offered only where a provider actually implements it, which is the same
        // `operations` rule the rows follow.
        if !model.installable_connections().is_empty()
            && ui
                .button(model.t("library.action.install"))
                .on_hover_text(model.t("library.action.install.hint"))
                .clicked()
        {
            *pending = Some(Pending::Install);
        }
    });
}

fn memory_line(ui: &mut egui::Ui, model: &Model, palette: &Palette, library: &Library) {
    let text = match (library.memory.available_bytes, library.memory.total_bytes) {
        (Some(available), Some(total)) => model.tf(
            "library.memory.known",
            &[("available", &gib(available)), ("total", &gib(total))],
        ),
        (None, Some(total)) => model.tf("library.memory.total_only", &[("total", &gib(total))]),
        _ => model.tf(
            "library.memory.unknown",
            &[("reason", library.memory.source.detail().unwrap_or_default())],
        ),
    };
    ui.label(RichText::new(text).small().color(palette.hidden));
}

/// Filter, order and the single disclosure switch.
fn controls(ui: &mut egui::Ui, model: &mut Model, palette: &Palette) {
    ui.horizontal_wrapped(|ui| {
        for filter in [Filter::All, Filter::Ready, Filter::SwitchedOff] {
            let selected = model.library_filter == filter;
            if ui
                .selectable_label(selected, model.t(filter.label_key()))
                .clicked()
            {
                model.set_library_filter(filter);
            }
        }
        ui.separator();
        ui.label(
            RichText::new(model.t("library.sort"))
                .small()
                .color(palette.hidden),
        );
        let mut sort = model.library_sort;
        egui::ComboBox::from_id_salt("library-sort")
            .selected_text(model.t(sort.label_key()))
            .width(160.0)
            .show_ui(ui, |ui| {
                for option in [
                    Sort::Group,
                    Sort::Name,
                    Sort::Context,
                    Sort::Size,
                    Sort::Locality,
                ] {
                    ui.selectable_value(&mut sort, option, model.t(option.label_key()));
                }
            });
        if sort != model.library_sort {
            model.set_library_sort(sort);
        }
        ui.separator();
        // The disclosure switch: off means the row stays an ordinary sentence.
        let mut advanced = model.library_show_advanced;
        if ui
            .checkbox(&mut advanced, model.t("library.show_details"))
            .on_hover_text(model.t("library.show_details.hint"))
            .changed()
        {
            model.set_library_show_advanced(advanced);
        }
    });
}

fn heading(ui: &mut egui::Ui, model: &Model, palette: &Palette, section: Section) {
    ui.add_space(6.0);
    ui.horizontal_wrapped(|ui| {
        ui.label(
            RichText::new(model.t(section.label_key()))
                .strong()
                .color(palette.accent),
        );
        ui.label(
            RichText::new(model.t(section.hint_key()))
                .small()
                .color(palette.hidden),
        );
    });
}

fn empty(ui: &mut egui::Ui, model: &mut Model, palette: &Palette) {
    ui.label(RichText::new(model.t("library.empty")).color(palette.hidden));
    ui.label(
        RichText::new(model.t("library.empty.hint"))
            .small()
            .color(palette.hidden),
    );
}

fn draw_row(
    ui: &mut egui::Ui,
    model: &Model,
    palette: &Palette,
    row: &Row,
    pending: &mut Option<Pending>,
) {
    egui::Frame::new()
        .inner_margin(egui::Margin::symmetric(4, 4))
        .show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new(&row.provider_model).strong());
                ui.label(
                    RichText::new(&row.provider_kind)
                        .small()
                        .monospace()
                        .color(palette.hidden),
                );
                locality_chip(ui, model, palette, &row.locality);
                availability_chip(ui, model, palette, row.availability);
            });
            // What it is good for, in the same words the automatic assignment uses.
            if !row.purposes.is_empty() {
                let names: Vec<String> = row
                    .purposes
                    .iter()
                    .take(4)
                    .map(|responsibility| model.t(responsibility.label_key()))
                    .collect();
                // The panel can be narrow; a bounded list with a count keeps it readable.
                let shown = if names.len() < row.purposes.len() {
                    model.tf(
                        "library.purposes.more",
                        &[
                            ("purposes", &names.join(", ")),
                            ("count", &row.purposes.len().to_string()),
                        ],
                    )
                } else {
                    model.tf("library.purposes", &[("purposes", &names.join(", "))])
                };
                ui.label(RichText::new(shown).small().color(palette.hidden));
            } else {
                ui.label(
                    RichText::new(model.t("library.purposes.none"))
                        .small()
                        .color(palette.hidden),
                );
            }
            // Why it is where it is, and what would fix it.
            if !row.is_ready() {
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        RichText::new(model.t(row.availability.label_key()))
                            .small()
                            .color(palette.warning),
                    );
                    if let Some(repair) = row.repair
                        && ui.small_button(model.t(repair.label_key())).clicked()
                    {
                        *pending = Some(Pending::Repair {
                            repair,
                            connection: row.connection_id.clone(),
                        });
                    }
                });
            }
            // The row's own actions: only what this build implements, and only what makes sense here.
            ui.horizontal_wrapped(|ui| {
                for action in &row.actions {
                    match action {
                        Action::ToggleEnabled => {
                            let label = if row.enabled {
                                model.t("library.action.disable")
                            } else {
                                model.t("library.action.enable")
                            };
                            if ui.small_button(label).clicked() {
                                *pending = Some(Pending::Toggle {
                                    model_id: row.model_id.clone(),
                                    enabled: !row.enabled,
                                });
                            }
                        }
                        Action::UseForChat => {
                            if ui
                                .small_button(model.t("library.action.use_for_chat"))
                                .on_hover_text(model.t("library.action.use_for_chat.hint"))
                                .clicked()
                            {
                                *pending = Some(Pending::UseForChat(row.model_id.clone()));
                            }
                        }
                        Action::StartProvider => {
                            if ui.small_button(model.t("library.action.start")).clicked() {
                                *pending = Some(Pending::Repair {
                                    repair: Repair::StartProvider,
                                    connection: row.connection_id.clone(),
                                });
                            }
                        }
                        Action::Discover => {
                            if ui
                                .small_button(model.t("library.action.discover"))
                                .clicked()
                            {
                                *pending = Some(Pending::Discover(row.connection_id.clone()));
                            }
                        }
                        Action::OpenProviders => {
                            if ui
                                .small_button(model.t("library.action.providers"))
                                .clicked()
                            {
                                *pending = Some(Pending::Providers);
                            }
                        }
                        Action::RemoveModel => {
                            if ui
                                .small_button(model.t("library.action.remove"))
                                .on_hover_text(model.t("library.action.remove.hint"))
                                .clicked()
                            {
                                *pending = Some(Pending::Remove(row.model_id.clone()));
                            }
                        }
                        Action::AssignAutomatically => {
                            if ui.small_button(model.t("library.action.assign")).clicked() {
                                *pending = Some(Pending::AssignAutomatically);
                            }
                        }
                    }
                }
            });
            if model.library_show_advanced {
                advanced(ui, model, palette, row);
            }
        });
}

fn locality_chip(ui: &mut egui::Ui, model: &Model, palette: &Palette, locality: &LocalityFact) {
    // The same derived answer the runtime acts on, plus whether it was confirmed — the distinction the
    // owner asked for, kept visible but small.
    let text = if locality.confirmed {
        model.tf(
            "library.locality.confirmed",
            &[("where", &model.t(locality.locality.label_key()))],
        )
    } else {
        model.t(locality.locality.label_key())
    };
    ui.label(
        RichText::new(text)
            .small()
            .color(if locality.is_on_device() {
                palette.accent
            } else {
                palette.hidden
            }),
    )
    .on_hover_text(match &locality.detail {
        Some(detail) => detail.clone(),
        None => model.t(locality.source.label_key()),
    });
}

fn availability_chip(
    ui: &mut egui::Ui,
    model: &Model,
    palette: &Palette,
    availability: Availability,
) {
    let (text, color) = if availability.is_ready() {
        (model.t("library.state.ready"), palette.accent)
    } else if matches!(
        availability,
        Availability::StartableAuthorized | Availability::StartableWithReview
    ) {
        (model.t("library.state.needs_start"), palette.warning)
    } else if matches!(
        availability,
        Availability::ModelDisabled | Availability::ProviderDisabled
    ) {
        (model.t("library.state.off"), palette.hidden)
    } else {
        (model.t("library.state.needs_help"), palette.warning)
    };
    ui.label(RichText::new(text).small().color(color))
        .on_hover_text(model.t(availability.label_key()));
}

/// The advanced section: the evidence behind the ordinary sentence.
fn advanced(ui: &mut egui::Ui, model: &Model, palette: &Palette, row: &Row) {
    let line = |ui: &mut egui::Ui, text: String| {
        ui.label(RichText::new(text).small().color(palette.hidden));
    };
    line(
        ui,
        model.tf(
            "library.detail.origin",
            &[
                ("origin", &model.t(row.origin.label_key())),
                ("connection", &row.connection_id),
                ("model", &row.model_id),
            ],
        ),
    );
    // Capabilities, with the confidence of each. This is the verified/declared/unknown distinction.
    if !row.capabilities.is_empty() {
        let facts: Vec<String> = row
            .capabilities
            .iter()
            .map(|fact| {
                model.tf(
                    "library.detail.capability",
                    &[
                        ("capability", &model.t(fact.label_key())),
                        ("confidence", &model.t(fact.state.label_key())),
                    ],
                )
            })
            .collect();
        line(
            ui,
            model.tf(
                "library.detail.capabilities",
                &[("list", &facts.join(" · "))],
            ),
        );
    }
    if !row.unverified_capabilities.is_empty() {
        let names: Vec<String> = row
            .unverified_capabilities
            .iter()
            .map(|capability| {
                rc_runtime::model_library::CapabilityFact {
                    capability: *capability,
                    state: rc_runtime::model_library::CapabilityState::Unknown,
                }
                .label_key()
            })
            .map(|key| model.t(key))
            .collect();
        line(
            ui,
            model.tf("library.detail.unverified", &[("list", &names.join(", "))]),
        );
    }
    let context = model.tf(
        "library.detail.context",
        &[
            ("configured", &tokens(row.context.configured)),
            ("reported", &tokens(row.context.reported)),
            ("effective", &tokens(row.context.effective)),
            ("output", &tokens(row.context.output_tokens)),
        ],
    );
    line(ui, context);
    line(
        ui,
        model.tf(
            "library.detail.reasoning",
            &[("state", &model.t(row.reasoning.label_key()))],
        ),
    );
    line(
        ui,
        model.tf(
            "library.detail.performance",
            &[("state", &model.t(row.performance.label_key()))],
        ),
    );
    // The estimate, with what it covers and what was available when it was made.
    line(
        ui,
        model.tf(
            "library.detail.need",
            &[
                ("weights", &bytes(row.resources.need.weights_bytes)),
                ("estimate", &bytes(row.resources.need.estimated_need_bytes)),
                ("basis", &model.t(row.resources.need.basis.code())),
            ],
        ),
    );
    line(
        ui,
        model.tf(
            "library.detail.fit",
            &[
                ("fit", &model.t(row.resources.fit.code())),
                ("available", &bytes(row.resources.available_bytes)),
            ],
        ),
    );
    if let Some(parameters) = &row.parameters {
        line(
            ui,
            model.tf("library.detail.parameters", &[("parameters", parameters)]),
        );
    }
    if let Some(listed) = row.listed_at {
        line(
            ui,
            model.tf("library.detail.listed", &[("at", &timestamp(listed))]),
        );
    }
    // What the provider can be asked to do at all, so a missing control is explained rather than absent.
    let operations = [
        ("discover", row.operations.discover),
        ("install", row.operations.install),
        ("remove", row.operations.remove),
        ("start", row.operations.start),
        ("credential", row.operations.credential),
        ("balance", row.operations.balance),
    ];
    let supported: Vec<String> = operations
        .iter()
        .filter(|(_, supported)| *supported)
        .map(|(name, _)| (*name).to_string())
        .collect();
    line(
        ui,
        model.tf(
            "library.detail.operations",
            &[("list", &supported.join(", "))],
        ),
    );
}

fn apply(model: &mut Model, pending: Pending) {
    match pending {
        Pending::Toggle { model_id, enabled } => {
            let _ = model.library_set_enabled(&model_id, enabled);
        }
        Pending::UseForChat(model_id) => {
            let _ = model.library_use_for_chat(&model_id);
        }
        Pending::Repair { repair, connection } => {
            let _ = model.library_repair(repair, &connection);
        }
        Pending::AssignAutomatically => {
            let _ = model.open_assignment_review();
        }
        Pending::Discover(connection) => {
            let _ = model.discover_models_background(&connection);
        }
        Pending::Providers => {
            let _ = model.open_providers_beside_files();
        }
        Pending::Install => {
            let _ = model.open_install_review();
        }
        Pending::Remove(model_id) => {
            let _ = model.open_remove_review(&model_id);
        }
    }
}

/// Bytes as gibibytes, so a size reads as a size.
fn gib(bytes: u64) -> String {
    format!("{:.1} GB", bytes as f64 / 1_073_741_824.0)
}

fn bytes(bytes: Option<u64>) -> String {
    match bytes {
        Some(bytes) => gib(bytes),
        None => "—".to_string(),
    }
}

fn tokens(tokens: Option<u64>) -> String {
    match tokens {
        Some(tokens) => tokens.to_string(),
        None => "—".to_string(),
    }
}

fn timestamp(at: i64) -> String {
    chrono::DateTime::from_timestamp(at, 0)
        .map(|when| {
            when.with_timezone(&chrono::Local)
                .format("%Y-%m-%d %H:%M")
                .to_string()
        })
        .unwrap_or_else(|| at.to_string())
}
