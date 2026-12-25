//! Desktop Hugging Face catalogue browser (HF.2): anonymous search, account token,
//! filters/pagination, sanitized model card, variants and storage target.

use crate::model::Model;
use crate::model::hf_browser::HfAccountState;
use crate::model::hf_storage::HfStorageMode;
use crate::theme::Palette;
use egui::RichText;

#[derive(Clone, Debug)]
enum Action {
    Search,
    Back,
    Next,
    OpenRepo(String),
    Connect,
    VerifyStored,
    Logout,
    Wallet,
    Mode(HfStorageMode),
    ToggleAccount,
    RefreshStorage,
}

pub fn show(ctx: &egui::Context, model: &mut Model, palette: &Palette) -> bool {
    let mut open = true;
    let mut actions: Vec<Action> = Vec::new();
    let title = model.t("hf.browser.title");
    let mode = model.hf_browser.mode;
    let busy = model.hf_browser.busy;
    let connected = model.hf_has_account();
    let wallet_action_label = model.t(model.wallet_action_key());
    let account_state = model.hf_browser.account_state.clone();
    let account_verifying = model.hf_browser.account_verifying;
    let account_error = model.hf_browser.account_error.clone();
    let wallet_locked_file = model.wallet_locked();
    let page = model.hf_browser.page.clone();
    let info = model.hf_browser.info.clone();
    let card = model.hf_browser.card.clone();
    let variants = model.hf_browser.variants.clone();
    let incomplete = model.hf_browser.incomplete_shards.clone();
    let files_count = model.hf_browser.files.len();
    let selected_variant = model.hf_browser.selected_variant;
    let storage_views = model.hf_storage.views.clone();
    let status = model.hf_browser.status.clone();
    let error = model.hf_browser.error.clone();
    let page_next = page.as_ref().and_then(|p| p.next.clone());

    egui::Window::new(title)
        .open(&mut open)
        .resizable(true)
        .default_size([900.0, 640.0])
        .show(ctx, |ui| {
            egui::ScrollArea::vertical()
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        if ui
                            .selectable_label(
                                mode == HfStorageMode::Simple,
                                model.t("hf.storage.simple"),
                            )
                            .clicked()
                        {
                            actions.push(Action::Mode(HfStorageMode::Simple));
                        }
                        if ui
                            .selectable_label(
                                mode == HfStorageMode::Advanced,
                                model.t("hf.storage.advanced"),
                            )
                            .clicked()
                        {
                            actions.push(Action::Mode(HfStorageMode::Advanced));
                        }
                        ui.separator();
                        let account_label = model.t(account_state.key());
                        if ui.button(account_label).clicked() {
                            actions.push(Action::ToggleAccount);
                        }
                        if ui.button(model.t("hf.browser.storage_refresh")).clicked() {
                            actions.push(Action::RefreshStorage);
                        }
                        if ui.button(model.t("bootstrap.open")).clicked() {
                            model.hf_bootstrap.visible = !model.hf_bootstrap.visible;
                        }
                    });
                    if model.hf_bootstrap.visible {
                        crate::ui::bootstrap_view::show(ui, model, palette);
                    }
                    if let Some(status) = &status {
                        ui.label(RichText::new(model.t(status)).small().color(palette.hidden));
                    }
                    if let Some(error) = &error {
                        ui.label(RichText::new(model.t(error)).color(ui.visuals().error_fg_color));
                    }
                    if model.hf_browser.show_account {
                        ui.group(|ui| {
                            ui.label(RichText::new(model.t("hf.account.title")).strong());
                            ui.label(
                                RichText::new(model.t("hf.account.explain"))
                                    .small()
                                    .color(palette.hidden),
                            );
                            ui.label(RichText::new(model.t(account_state.key())).strong().color(
                                if matches!(account_state, HfAccountState::Verified { .. }) {
                                    palette.accent
                                } else {
                                    ui.visuals().text_color()
                                },
                            ));
                            if account_verifying {
                                ui.horizontal(|ui| {
                                    ui.spinner();
                                    ui.label(
                                        RichText::new(model.t("hf.account.verifying"))
                                            .small()
                                            .color(palette.hidden),
                                    );
                                });
                            }
                            if let Some(username) = account_state.username() {
                                ui.label(
                                    RichText::new(
                                        model.tf("hf.account.verified_as", &[("name", username)]),
                                    )
                                    .strong(),
                                );
                            }
                            if let Some(key) = &account_error {
                                ui.label(
                                    RichText::new(model.t(key))
                                        .small()
                                        .color(ui.visuals().error_fg_color),
                                );
                            }
                            if matches!(account_state, HfAccountState::WalletLocked) {
                                ui.label(
                                    RichText::new(model.t("hf.account.wallet_locked_hint"))
                                        .small()
                                        .color(ui.visuals().warn_fg_color),
                                );
                                if ui.button(&wallet_action_label).clicked() {
                                    actions.push(Action::Wallet);
                                }
                            }
                            let token_hint = model.t("hf.account.token_hint").to_string();
                            let connect_label = if connected {
                                model.t("hf.account.replace")
                            } else {
                                model.t("hf.account.connect")
                            };
                            ui.horizontal(|ui| {
                                ui.add(
                                    egui::TextEdit::singleline(&mut model.hf_browser.token_input)
                                        .password(true)
                                        .desired_width(360.0)
                                        .hint_text(token_hint),
                                );
                                if ui
                                    .add_enabled(
                                        !account_verifying,
                                        egui::Button::new(connect_label),
                                    )
                                    .clicked()
                                {
                                    actions.push(Action::Connect);
                                }
                                if connected
                                    && !account_verifying
                                    && !matches!(account_state, HfAccountState::Verified { .. })
                                    && ui.button(model.t("hf.account.verify_button")).clicked()
                                {
                                    actions.push(Action::VerifyStored);
                                }
                                if connected
                                    && ui.button(model.t("hf.account.disconnect")).clicked()
                                {
                                    actions.push(Action::Logout);
                                }
                            });
                            if wallet_locked_file
                                && matches!(account_state, HfAccountState::WalletLocked)
                            {
                                ui.label(
                                    RichText::new(model.t("hf.account.wallet_refuse_logout"))
                                        .small()
                                        .color(palette.hidden),
                                );
                            }
                            ui.label(
                                RichText::new(model.t("hf.account.no_global_import"))
                                    .small()
                                    .color(palette.hidden),
                            );
                            if ui.button(model.t("hf.account.token_help_button")).clicked() {
                                model.hf_browser.show_token_help =
                                    !model.hf_browser.show_token_help;
                            }
                            if model.hf_browser.show_token_help {
                                ui.group(|ui| {
                                    ui.label(
                                        RichText::new(model.t("hf.account.token_help_title"))
                                            .strong(),
                                    );
                                    for line in [
                                        "hf.account.token_help.step1",
                                        "hf.account.token_help.step2",
                                        "hf.account.token_help.step3",
                                        "hf.account.token_help.step4",
                                        "hf.account.token_help.step5",
                                    ] {
                                        ui.label(model.t(line));
                                    }
                                    ui.label(
                                        RichText::new(model.t("hf.account.token_help.minimal"))
                                            .small()
                                            .color(palette.hidden),
                                    );
                                    ui.hyperlink_to(
                                        model.t("hf.account.token_help_link"),
                                        "https://huggingface.co/settings/tokens",
                                    );
                                });
                            }
                        });
                    }
                    ui.separator();
                    let query_hint = model.t("hf.search.hint").to_string();
                    ui.horizontal_wrapped(|ui| {
                        ui.add(
                            egui::TextEdit::singleline(&mut model.hf_browser.query)
                                .desired_width(340.0)
                                .hint_text(query_hint),
                        );
                        if ui.button(model.t("hf.search.button")).clicked() {
                            actions.push(Action::Search);
                        }
                        if busy {
                            ui.spinner();
                        }
                    });
                    let task_hint = model.t("hf.filter.task_hint").to_string();
                    let format_hint = model.t("hf.filter.format_hint").to_string();
                    let quant_hint = model.t("hf.filter.quant_hint").to_string();
                    ui.horizontal_wrapped(|ui| {
                        ui.label(model.t("hf.filter.task"));
                        ui.add(
                            egui::TextEdit::singleline(&mut model.hf_browser.task_filter)
                                .desired_width(130.0)
                                .hint_text(task_hint),
                        );
                        ui.label(model.t("hf.filter.format"));
                        ui.add(
                            egui::TextEdit::singleline(&mut model.hf_browser.format_filter)
                                .desired_width(90.0)
                                .hint_text(format_hint),
                        );
                        ui.label(model.t("hf.filter.quantization"));
                        ui.add(
                            egui::TextEdit::singleline(&mut model.hf_browser.quant_filter)
                                .desired_width(90.0)
                                .hint_text(quant_hint),
                        );
                    });
                    ui.label(
                        RichText::new(model.t("hf.search.privacy"))
                            .small()
                            .color(palette.hidden),
                    );

                    egui::ScrollArea::vertical()
                        .auto_shrink([false, false])
                        .id_salt("hf-browser-body")
                        .show(ui, |ui| {
                            if let Some(page) = &page {
                                ui.separator();
                                ui.horizontal_wrapped(|ui| {
                                    ui.label(RichText::new(model.t("hf.results.title")).strong());
                                    if ui
                                        .add_enabled(
                                            model.hf_browser.cursor_index > 0,
                                            egui::Button::new(model.t("hf.results.back")),
                                        )
                                        .clicked()
                                    {
                                        actions.push(Action::Back);
                                    }
                                    if ui
                                        .add_enabled(
                                            page_next.is_some(),
                                            egui::Button::new(model.t("hf.results.next")),
                                        )
                                        .clicked()
                                    {
                                        actions.push(Action::Next);
                                    }
                                });
                                if page.models.is_empty() {
                                    ui.label(
                                        RichText::new(model.t("hf.results.empty"))
                                            .color(palette.hidden),
                                    );
                                }
                                for row in &page.models {
                                    ui.horizontal_wrapped(|ui| {
                                        if ui.button(row.repo_id()).clicked() {
                                            actions
                                                .push(Action::OpenRepo(row.repo_id().to_string()));
                                        }
                                        if let Some(task) = &row.pipeline_tag {
                                            ui.label(
                                                RichText::new(task).small().color(palette.accent),
                                            );
                                        }
                                        if row.gated {
                                            ui.label(
                                                RichText::new(model.t("hf.badge.gated"))
                                                    .small()
                                                    .color(ui.visuals().warn_fg_color),
                                            );
                                        }
                                        if row.private {
                                            ui.label(
                                                RichText::new(model.t("hf.badge.private"))
                                                    .small()
                                                    .color(ui.visuals().warn_fg_color),
                                            );
                                        }
                                        ui.label(
                                            RichText::new(model.tf(
                                                "hf.row.popularity",
                                                &[
                                                    ("downloads", &row.downloads.to_string()),
                                                    ("likes", &row.likes.to_string()),
                                                ],
                                            ))
                                            .small()
                                            .color(palette.hidden),
                                        );
                                    });
                                }
                            }
                            if let Some(info) = &info {
                                ui.separator();
                                ui.label(RichText::new(&info.id).strong());
                                let details = model.tf(
                                    "hf.detail.identity",
                                    &[
                                        ("commit", &info.sha.chars().take(12).collect::<String>()),
                                        (
                                            "license",
                                            info.license
                                                .as_deref()
                                                .unwrap_or(&model.t("hf.detail.unknown")),
                                        ),
                                        ("downloads", &info.downloads.to_string()),
                                    ],
                                );
                                ui.label(details);
                                if info.gated {
                                    ui.label(
                                        RichText::new(model.t("hf.detail.gated"))
                                            .color(ui.visuals().warn_fg_color),
                                    );
                                }
                                if info.private {
                                    ui.label(
                                        RichText::new(model.t("hf.detail.private"))
                                            .color(ui.visuals().warn_fg_color),
                                    );
                                }
                                if let Some(task) = &info.pipeline_tag {
                                    ui.label(model.tf("hf.detail.task", &[("task", task)]));
                                }
                                if info.files.is_empty() {
                                    ui.label(
                                        RichText::new(model.t("hf.detail.no_files_loaded"))
                                            .small()
                                            .color(palette.hidden),
                                    );
                                }
                                ui.label(RichText::new(model.t("hf.detail.card_title")).strong());
                                if card.is_empty() {
                                    ui.label(
                                        RichText::new(model.t("hf.detail.no_card"))
                                            .small()
                                            .color(palette.hidden),
                                    );
                                } else {
                                    let preview: String = card
                                        .chars()
                                        .take(if mode == HfStorageMode::Advanced {
                                            4000
                                        } else {
                                            900
                                        })
                                        .collect();
                                    ui.label(RichText::new(preview).small());
                                }
                                ui.label(
                                    RichText::new(model.tf(
                                        "hf.detail.files_count",
                                        &[("count", &files_count.to_string())],
                                    ))
                                    .small()
                                    .color(palette.hidden),
                                );

                                ui.label(RichText::new(model.t("hf.variants.title")).strong());
                                ui.label(
                                    RichText::new(model.t("hf.variants.explain"))
                                        .small()
                                        .color(palette.hidden),
                                );
                                for (index, variant) in variants.iter().enumerate() {
                                    let label = if let Some(quant) = &variant.quantization {
                                        model.tf(
                                            "hf.variant.row",
                                            &[
                                                ("name", quant),
                                                ("size", &bytes(variant.total_bytes)),
                                                ("shards", &variant.shards.len().to_string()),
                                            ],
                                        )
                                    } else {
                                        format!("{} ({})", variant.name, bytes(variant.total_bytes))
                                    };
                                    if ui
                                        .selectable_label(selected_variant == Some(index), label)
                                        .clicked()
                                    {
                                        model.hf_browser.selected_variant = Some(index);
                                        model.hf_browser.terms_accepted = false;
                                        model.hf_download.review = None;
                                    }
                                    if mode == HfStorageMode::Advanced {
                                        let names: Vec<&str> = variant
                                            .shards
                                            .iter()
                                            .map(|f| f.path.as_str())
                                            .collect();
                                        ui.label(
                                            RichText::new(names.join(", "))
                                                .small()
                                                .color(palette.hidden),
                                        );
                                        if let Some(projector) = &variant.projector {
                                            ui.label(
                                                RichText::new(model.tf(
                                                    "hf.variant.projector",
                                                    &[("path", &projector.path)],
                                                ))
                                                .small()
                                                .color(palette.hidden),
                                            );
                                        }
                                    }
                                }
                                if variants.is_empty() {
                                    ui.label(
                                        RichText::new(model.t("hf.variants.none"))
                                            .color(palette.hidden),
                                    );
                                }
                                for base in &incomplete {
                                    ui.label(
                                        RichText::new(
                                            model.tf("hf.variants.incomplete", &[("name", base)]),
                                        )
                                        .color(ui.visuals().warn_fg_color),
                                    );
                                }
                                if let Some(variant) =
                                    selected_variant.and_then(|index| variants.get(index))
                                {
                                    ui.label(
                                        RichText::new(model.tf(
                                            "hf.variants.selected_size",
                                            &[("size", &bytes(variant.total_bytes))],
                                        ))
                                        .strong(),
                                    );
                                }

                                ui.separator();
                                ui.label(
                                    RichText::new(model.t("hf.download.destination")).strong(),
                                );
                                let current_target =
                                    model.hf_browser.selected_target.clone().unwrap_or_default();
                                egui::ComboBox::from_id_salt("hf-browser-target")
                                    .selected_text(if current_target.is_empty() {
                                        model.t("hf.download.no_target")
                                    } else {
                                        current_target.clone()
                                    })
                                    .show_ui(ui, |ui| {
                                        for view in &storage_views {
                                            if view.available {
                                                let selected = current_target == view.name;
                                                if ui
                                                    .selectable_label(
                                                        selected,
                                                        format!("{} — {}", view.name, view.root),
                                                    )
                                                    .clicked()
                                                {
                                                    model.hf_browser.selected_target =
                                                        Some(view.name.clone());
                                                    model.hf_download.review = None;
                                                }
                                            }
                                        }
                                    });
                                if storage_views.is_empty() {
                                    ui.label(
                                        RichText::new(model.t("hf.download.no_library"))
                                            .small()
                                            .color(palette.hidden),
                                    );
                                }
                                if let Some(license) = &info.license {
                                    let terms_label =
                                        model.tf("hf.download.terms", &[("license", license)]);
                                    if ui
                                        .checkbox(&mut model.hf_browser.terms_accepted, terms_label)
                                        .changed()
                                    {
                                        model.hf_download.review = None;
                                    }
                                } else {
                                    ui.label(
                                        RichText::new(model.t("hf.download.license_unknown"))
                                            .small()
                                            .color(palette.hidden),
                                    );
                                }
                                crate::ui::hf_download_view::show_review_and_jobs(
                                    ui, model, palette, mode,
                                );
                            }
                        });
                });
        });

    for action in actions {
        match action {
            Action::Search => {
                if let Err(key) = model.hf_search(None, true) {
                    model.hf_browser.error = Some(key);
                }
            }
            Action::Back => {
                if let Err(key) = model.hf_search_back() {
                    model.hf_browser.error = Some(key);
                }
            }
            Action::Next => {
                if let Err(key) = model.hf_search_next() {
                    model.hf_browser.error = Some(key);
                }
            }
            Action::OpenRepo(repo) => {
                if let Err(key) = model.hf_open_repo(&repo) {
                    model.hf_browser.error = Some(key);
                }
            }
            Action::Connect => {
                let token = model.hf_browser.token_input.clone();
                if let Err(key) = model.hf_connect_token(&token) {
                    model.hf_browser.error = Some(key);
                }
            }
            Action::VerifyStored => {
                if model.secrets_unlocked() {
                    if let Err(key) = model.hf_verify_stored_token() {
                        model.hf_browser.error = Some(key);
                    }
                } else {
                    model.open_wallet_dialog(Some("wallet.reason.hf_token"));
                }
            }
            Action::Logout => {
                if let Err(key) = model.hf_logout() {
                    if key == "hf.error.wallet_locked" {
                        model.open_wallet_dialog(Some("wallet.reason.hf_token"));
                    }
                    model.hf_browser.error = Some(key);
                }
            }
            Action::Wallet => {
                model.open_wallet_dialog(Some("wallet.reason.hf_token"));
            }
            Action::Mode(next) => {
                model.hf_browser.mode = next;
                model.hf_storage_mode = Some(next);
            }
            Action::ToggleAccount => {
                model.hf_browser.show_account = !model.hf_browser.show_account;
            }
            Action::RefreshStorage => {
                model.hf_storage_refresh();
            }
        }
    }
    if !open {
        model.hf_browser_dismiss();
        return true;
    }
    false
}

fn bytes(value: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut size = value as f64;
    let mut unit = 0;
    while size >= 1024.0 && unit + 1 < UNITS.len() {
        size /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{value} B")
    } else {
        format!("{size:.1} {}", UNITS[unit])
    }
}
