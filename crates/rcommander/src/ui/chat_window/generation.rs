//! Shared generation editor for floating and embedded chat.

use crate::model::{Model, chat::generation::GenerationDiagnostics};
use egui::{Context, RichText};
use rc_core::generation::{
    ContextSource, GenerationBinding, GenerationCapabilities, GenerationPreferences,
    GenerationTask, PREFERRED_WORKING_CONTEXT, ReasoningControl, ReasoningSetting, ReasoningSource,
    Support, WorkingContextSource,
};
use rc_runtime::chat_context::WindowShortfall;
use std::num::NonZeroU64;
use std::sync::mpsc::{Receiver, TryRecvError};
use std::time::Duration;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Scope {
    #[default]
    Next,
    Model,
    Task,
}

#[derive(Default)]
pub(super) struct GenerationUi {
    pub open: bool,
    selection: Option<GenerationBinding>,
    scope: Scope,
    task: Option<GenerationTask>,
    form: GenerationPreferences,
    evidence: Option<GenerationCapabilities>,
    probe: Option<Receiver<Option<GenerationCapabilities>>>,
    feedback: Option<&'static str>,
}

impl GenerationUi {
    pub fn show(&mut self, ctx: &Context, model: &mut Model) {
        if !self.open {
            return;
        }
        let bindings = model.chat_generation_bindings();
        let task = model.chat_generation_task();
        if self
            .selection
            .as_ref()
            .is_none_or(|binding| !bindings.contains(binding))
            || self.task != Some(task)
        {
            self.selection = bindings.first().cloned();
            self.task = Some(task);
            self.evidence = None;
            self.probe = None;
            self.feedback = None;
            self.load(model, task);
        }
        if let Some(probe) = &self.probe {
            match probe.try_recv() {
                Ok(Some(capabilities)) => {
                    self.apply_probe(model, capabilities, chrono::Utc::now().timestamp())
                }
                Ok(None) | Err(TryRecvError::Disconnected) => {
                    self.evidence = None;
                    self.feedback = Some("ai.generation.probe_failed");
                    self.probe = None;
                }
                Err(TryRecvError::Empty) => ctx.request_repaint_after(Duration::from_millis(50)),
            }
        }
        let mut open = self.open;
        let mut close = false;
        let width = (ctx.content_rect().width() - 24.0).clamp(180.0, 460.0);
        egui::Window::new(model.t("ai.generation.title"))
            .id(egui::Id::unique("chat_generation_settings"))
            .open(&mut open)
            .collapsible(false)
            .default_width(width)
            .max_width(width)
            .vscroll(true)
            .show(ctx, |ui| {
                ui.with_layout(
                    egui::Layout::top_down(if model.direction().is_rtl() {
                        egui::Align::Max
                    } else {
                        egui::Align::Min
                    }),
                    |ui| {
                        close = self.controls(ui, model, bindings, task);
                    },
                );
            });
        self.open = open && !close;
    }

    /// Apply one finished check: keep the evidence beside the catalogue entry it describes, then
    /// show it in the dialog. Split out so the contract is testable without a window.
    fn apply_probe(&mut self, model: &mut Model, capabilities: GenerationCapabilities, now: i64) {
        if let Some(binding) = &self.selection {
            model.record_generation_probe(binding, &capabilities, now);
        }
        self.evidence = Some(capabilities);
        self.feedback = Some("ai.generation.checked");
        self.probe = None;
    }

    fn load(&mut self, model: &Model, task: GenerationTask) {
        self.form = self
            .selection
            .as_ref()
            .and_then(|binding| match self.scope {
                Scope::Next => model
                    .chat_generation_override()
                    .filter(|next| &next.binding == binding && next.task == task)
                    .map(|next| &next.preferences),
                Scope::Model => model.settings.agent.generation_profiles.get(binding, None),
                Scope::Task => model
                    .settings
                    .agent
                    .generation_profiles
                    .get(binding, Some(task)),
            })
            .cloned()
            .unwrap_or_default();
    }

    /// Clear the context overrides only, keeping output, reserve and reasoning preferences.
    /// Saving an empty context lets the automatic recommendation (or the next layer) apply.
    fn reset_context_to_recommended(
        &mut self,
        model: &mut Model,
        binding: &GenerationBinding,
        task: GenerationTask,
    ) {
        self.form.working_context = None;
        self.form.runtime_context = None;
        match self.scope {
            Scope::Next => {
                model.chat_set_generation_override(binding.clone(), task, self.form.clone())
            }
            Scope::Model => {
                model.chat_save_generation_preferences(binding.clone(), None, self.form.clone())
            }
            Scope::Task => model.chat_save_generation_preferences(
                binding.clone(),
                Some(task),
                self.form.clone(),
            ),
        }
        self.feedback = Some("ai.generation.recommended_restored");
    }

    fn controls(
        &mut self,
        ui: &mut egui::Ui,
        model: &mut Model,
        bindings: Vec<GenerationBinding>,
        task: GenerationTask,
    ) -> bool {
        request_context(ui, model);
        super::analysis::budget(ui, model);
        let Some(binding) = self.selection.clone() else {
            ui.label(model.t("ai.generation.no_binding"));
            return false;
        };
        let mut selection = binding.clone();
        super::row(ui, model.direction().is_rtl(), |ui| {
            let name = ui.label(model.t("ai.generation.binding_label"));
            egui::ComboBox::from_id_salt("generation_binding")
                .selected_text(binding_label(model, &selection))
                .show_ui(ui, |ui| {
                    for candidate in bindings {
                        let label = binding_label(model, &candidate);
                        ui.selectable_value(&mut selection, candidate, label);
                    }
                })
                .response
                .labelled_by(name.id);
        });
        if selection != binding {
            self.selection = Some(selection);
            self.evidence = None;
            self.probe = None;
            self.feedback = None;
            self.load(model, task);
            return false;
        }
        let old_scope = self.scope;
        super::row(ui, model.direction().is_rtl(), |ui| {
            let name = ui.label(model.t("ai.generation.scope"));
            egui::ComboBox::from_id_salt("generation_scope")
                .selected_text(scope_label(model, self.scope, task))
                .show_ui(ui, |ui| {
                    for scope in [Scope::Next, Scope::Model, Scope::Task] {
                        ui.selectable_value(
                            &mut self.scope,
                            scope,
                            scope_label(model, scope, task),
                        );
                    }
                })
                .response
                .labelled_by(name.id);
        });
        if self.scope != old_scope {
            self.load(model, task);
        }
        if ui
            .add_enabled(
                self.probe.is_none() && !model.chat_is_running(),
                egui::Button::new(model.t("ai.generation.check")),
            )
            .clicked()
        {
            self.probe = model.chat_probe_generation(&binding);
            self.feedback = if self.probe.is_some() {
                Some("ai.generation.checking")
            } else {
                Some("ai.generation.probe_denied")
            };
        }

        let last = model
            .chat_generation_diagnostics()
            .filter(|last| last.binding == binding);
        let capabilities = self
            .evidence
            .as_ref()
            .or(last.map(|last| &last.capabilities));
        let unknown = model.t("ai.generation.unknown");
        if let Some(cap) = capabilities {
            let effective = match cap.effective_context {
                Some(value) => format!(
                    "{} ({})",
                    value.tokens,
                    model.t(match value.source {
                        ContextSource::ProviderReported => "ai.generation.measured",
                        ContextSource::Configured => "ai.generation.configured",
                    }),
                ),
                None => unknown.clone(),
            };
            let architecture = cap
                .architecture_context
                .map_or(unknown.clone(), |value| value.to_string());
            ui.label(model.tf(
                "ai.generation.capacity",
                &[("effective", &effective), ("architecture", &architecture)],
            ));
        }
        if let Some(last) = last {
            diagnostics(ui, model, last);
        }
        provider_metrics(ui, model);
        if let Some(key) = self.feedback {
            ui.label(model.t(key));
        }

        let provider_window = model.chat_provider_window(&binding);
        let mut reset_context = false;
        let ready = ui
            .add_enabled_ui(!model.chat_is_running(), |ui| {
                if let Some(window) = provider_window {
                    let label = model.t("ai.generation.working");
                    ui.label(format!("{label}  {window}"));
                    self.form.working_context = None;
                    self.form.runtime_context = None;
                } else {
                    token_field(
                        ui,
                        model,
                        "ai.generation.working",
                        &mut self.form.working_context,
                        capabilities
                            .and_then(|caps| caps.effective_context)
                            .map_or(PREFERRED_WORKING_CONTEXT, |cap| cap.tokens.get()),
                        1..=u64::MAX,
                    );
                }
                token_field(
                    ui,
                    model,
                    "ai.generation.maximum",
                    &mut self.form.max_generated,
                    1024,
                    1..=u64::MAX,
                );
                token_field(
                    ui,
                    model,
                    "ai.generation.answer_reserve",
                    &mut self.form.answer_reserve,
                    256,
                    1..=u64::MAX,
                );
                let runtime_available = match capabilities.map(|caps| &caps.runtime_context) {
                    Some(Support::Available(range)) if provider_window.is_none() => {
                        token_field(
                            ui,
                            model,
                            "ai.generation.runtime",
                            &mut self.form.runtime_context,
                            capabilities
                                .and_then(|caps| caps.effective_context)
                                .map_or(PREFERRED_WORKING_CONTEXT, |cap| cap.tokens.get()),
                            range.start().get()..=range.end().get(),
                        );
                        if self.form.runtime_context.is_some() {
                            ui.add(egui::Label::new(model.t("ai.generation.runtime_hint")).wrap());
                        }
                        true
                    }
                    _ => false,
                };
                let custom =
                    self.form.working_context.is_some() || self.form.runtime_context.is_some();
                let reset = egui::Button::new(model.t("ai.generation.use_recommended"));
                if provider_window.is_none() && ui.add_enabled(custom, reset).clicked()
                {
                    reset_context = true;
                }
                let reasoning_supported =
                    reasoning(ui, model, capabilities, &mut self.form.reasoning);
                if self.form.runtime_context.is_some() && !runtime_available {
                    ui.label(model.t("ai.generation.unsupported_runtime"));
                    if ui.button(model.t("ai.generation.clear_runtime")).clicked() {
                        self.form.runtime_context = None;
                    }
                }
                reasoning_supported && (runtime_available || self.form.runtime_context.is_none())
            })
            .inner;
        if reset_context {
            self.reset_context_to_recommended(model, &binding, task);
            return true;
        }
        if ui
            .add_enabled(
                ready && !model.chat_is_running(),
                egui::Button::new(model.t(if self.scope == Scope::Next {
                    "ai.generation.apply"
                } else {
                    "ai.generation.save"
                })),
            )
            .clicked()
        {
            match self.scope {
                Scope::Next => model.chat_set_generation_override(binding, task, self.form.clone()),
                Scope::Model => {
                    model.chat_save_generation_preferences(binding, None, self.form.clone())
                }
                Scope::Task => {
                    model.chat_save_generation_preferences(binding, Some(task), self.form.clone())
                }
            }
            return true;
        }
        false
    }
}

fn binding_label(model: &Model, binding: &GenerationBinding) -> String {
    binding.connection().map_or_else(
        || binding.name().into(),
        |connection| {
            model.tf(
                "ai.generation.binding",
                &[("model", binding.name()), ("connection", connection)],
            )
        },
    )
}

fn scope_label(model: &Model, scope: Scope, task: GenerationTask) -> String {
    model.t(match (scope, task) {
        (Scope::Next, _) => "ai.generation.next",
        (Scope::Model, _) => "ai.generation.model",
        (Scope::Task, GenerationTask::Chat) => "ai.generation.chat_task",
        (Scope::Task, GenerationTask::Original) => "ai.generation.original_task",
    })
}

fn token_field(
    ui: &mut egui::Ui,
    model: &Model,
    key: &str,
    slot: &mut Option<NonZeroU64>,
    starting_value: u64,
    range: std::ops::RangeInclusive<u64>,
) {
    super::row(ui, model.direction().is_rtl(), |ui| {
        let mut enabled = slot.is_some();
        let checkbox = ui.checkbox(&mut enabled, model.t(key));
        if checkbox.changed() {
            *slot = enabled.then(|| {
                NonZeroU64::new(starting_value.clamp(*range.start(), *range.end())).unwrap()
            });
        }
        if let Some(value) = slot {
            let mut tokens = value.get();
            let response = ui
                .add(egui::DragValue::new(&mut tokens).range(range).speed(1))
                .labelled_by(checkbox.id);
            if response.changed() {
                *value = NonZeroU64::new(tokens).unwrap_or(NonZeroU64::MIN);
            }
        }
    });
}

fn reasoning_label(model: &Model, option: Option<&ReasoningSetting>) -> String {
    match option {
        None => model.t("ai.generation.inherit"),
        Some(ReasoningSetting::ProviderDefault) => model.t("ai.generation.provider_default"),
        Some(ReasoningSetting::Automatic) => model.t("ai.generation.automatic"),
        Some(ReasoningSetting::Off) => model.t("ai.generation.off"),
        Some(ReasoningSetting::On) => model.t("ai.generation.on"),
        Some(ReasoningSetting::Effort(name)) => name.clone(),
        Some(ReasoningSetting::Budget(_)) => model.t("ai.generation.reasoning_budget"),
    }
}

fn reasoning(
    ui: &mut egui::Ui,
    model: &Model,
    capabilities: Option<&GenerationCapabilities>,
    selection: &mut Option<ReasoningSetting>,
) -> bool {
    let mut choices = vec![
        None,
        Some(ReasoningSetting::ProviderDefault),
        Some(ReasoningSetting::Automatic),
    ];
    let support = capabilities.map(|caps| &caps.reasoning);
    let mut budget_range = None;
    if let Some(Support::Available(options)) = support {
        if options.off {
            choices.push(Some(ReasoningSetting::Off));
        }
        if options.on {
            choices.push(Some(ReasoningSetting::On));
        }
        choices.extend(
            options
                .efforts
                .iter()
                .cloned()
                .map(|name| Some(ReasoningSetting::Effort(name))),
        );
        if let Some(range) = &options.budget {
            let current = match selection {
                Some(ReasoningSetting::Budget(count)) => {
                    (*count).clamp(*range.start(), *range.end())
                }
                _ => *range.start(),
            };
            choices.push(Some(ReasoningSetting::Budget(current)));
            budget_range = Some(range);
        }
    }
    let mut label = reasoning_label(model, selection.as_ref());
    if !choices.contains(selection) {
        label = model.tf("ai.generation.unavailable_choice", &[("choice", &label)]);
    }
    super::row(ui, model.direction().is_rtl(), |ui| {
        let name = ui.label(model.t("ai.generation.reasoning"));
        egui::ComboBox::from_id_salt("generation_reasoning")
            .selected_text(label)
            .show_ui(ui, |ui| {
                for choice in &choices {
                    ui.selectable_value(
                        selection,
                        choice.clone(),
                        reasoning_label(model, choice.as_ref()),
                    );
                }
            })
            .response
            .labelled_by(name.id);
    });
    let supported = choices.contains(selection);
    if let (Some(ReasoningSetting::Budget(count)), Some(range)) = (selection, budget_range)
        && supported
    {
        let mut tokens = count.get();
        if ui
            .add(egui::DragValue::new(&mut tokens).range(range.start().get()..=range.end().get()))
            .changed()
        {
            *count = NonZeroU64::new(tokens).unwrap_or(NonZeroU64::MIN);
        }
    }
    match support {
        None | Some(Support::Unknown) => {
            ui.label(model.t("ai.generation.unknown_reasoning"));
        }
        Some(Support::Unavailable) => {
            ui.label(model.t("ai.generation.unsupported_reasoning"));
        }
        Some(Support::Available(options)) => {
            if let Some(choice) = &options.default {
                ui.label(model.tf(
                    "ai.generation.advertised_default",
                    &[("choice", &control_label(model, choice))],
                ));
            }
        }
    }
    supported
}

fn control_label(model: &Model, control: &ReasoningControl) -> String {
    let setting = match control {
        ReasoningControl::Off => ReasoningSetting::Off,
        ReasoningControl::On => ReasoningSetting::On,
        ReasoningControl::Effort(name) => ReasoningSetting::Effort(name.clone()),
        ReasoningControl::Budget(count) => return count.to_string(),
    };
    reasoning_label(model, Some(&setting))
}

fn provider_metrics(ui: &mut egui::Ui, model: &Model) {
    let metric = model.chat_session.provider_metrics;
    if metric != rc_llm::GenerationMetrics::default() {
        let missing = || model.t("ai.generation.unknown");
        let duration = |duration: Option<std::time::Duration>| {
            duration.map_or_else(missing, |duration| {
                format!("{:.1}", duration.as_secs_f64() * 1000.0)
            })
        };
        ui.add(
            egui::Label::new(
                model.tf(
                    "ai.strata.timings",
                    &[
                        ("prompt", &duration(metric.prompt_duration)),
                        ("generation", &duration(metric.generation_duration)),
                        (
                            "reasoning",
                            &metric
                                .reasoning_tokens
                                .map_or_else(missing, |tokens| tokens.to_string()),
                        ),
                    ],
                ),
            )
            .wrap(),
        );
    }
}

fn diagnostics(ui: &mut egui::Ui, model: &Model, latest: &GenerationDiagnostics) {
    let missing = || model.t("ai.generation.unknown");
    let working = latest
        .resolved
        .working_context
        .map_or_else(missing, |tokens| tokens.to_string());
    let generation = latest
        .requested_output
        .map_or_else(missing, |tokens| tokens.to_string());
    let reason = if latest.legacy_direct {
        model.t("ai.generation.legacy_direct")
    } else {
        latest.resolved.reasoning.as_ref().map_or_else(
            || model.t("ai.generation.provider_default"),
            |control| control_label(model, control),
        )
    };
    let source = model.t(match latest.resolved.reasoning_source {
        ReasoningSource::Request => "ai.generation.next",
        ReasoningSource::ModelTask => "ai.generation.task_source",
        ReasoningSource::Model => "ai.generation.model",
        ReasoningSource::TaskDefault => "ai.generation.task_default",
        ReasoningSource::ProviderDefault => "ai.generation.provider_default",
    });
    ui.add(
        egui::Label::new(
            RichText::new(model.tf(
                "ai.generation.last",
                &[
                    ("working", &working),
                    ("output", &generation),
                    ("reasoning", &reason),
                    ("source", &source),
                ],
            ))
            .small(),
        )
        .wrap(),
    );
    if let Some(receipt) = &model.chat_session.last_receipt {
        ui.label(model.tf(
            "ai.generation.reserved",
            &[("tokens", &receipt.reserved.to_string())],
        ));
    }
    if let Some(requested) = latest.resolved.requested_runtime_context {
        ui.label(model.tf(
            "ai.generation.requested",
            &[("tokens", &requested.to_string())],
        ));
    }
}

pub(super) fn context_heading(
    ui: &mut egui::Ui,
    model: &Model,
    name: &str,
    window: u64,
    limit_source: WorkingContextSource,
) {
    let source = model.t(match limit_source {
        WorkingContextSource::Provider => "ai.generation.measured",
        WorkingContextSource::Owner => "ai.generation.configured",
        WorkingContextSource::TaskDefault => "ai.generation.task_default",
        WorkingContextSource::Fallback => "ai.generation.context_fallback",
        WorkingContextSource::RuntimeAllocation => "ai.generation.context_runtime",
        WorkingContextSource::Architecture => "ai.generation.context_architecture",
    });
    ui.label(model.tf(
        "ai.generation.request_context",
        &[
            ("model", name),
            ("window", &window.to_string()),
            ("source", &source),
        ],
    ));
}

fn request_context(ui: &mut egui::Ui, model: &Model) {
    let Some(context) = model.chat_request_context() else {
        return;
    };
    let share = context.share;
    context_heading(ui, model, &context.model, share.window, context.source);
    ui.label(model.tf(
        "ai.generation.context_input",
        &[
            ("instructions", &share.instructions.to_string()),
            ("turn", &share.active_turn.to_string()),
            ("history", &share.history.to_string()),
            ("schemas", &share.tool_schema.to_string()),
        ],
    ));
    ui.label(model.tf(
        "ai.generation.context_reservations",
        &[
            ("output", &share.reserved_output.to_string()),
            ("results", &share.tool_result_reserve.to_string()),
            ("remaining", &share.remaining().to_string()),
        ],
    ));
    if let Some(shortfall) = context.shortfall {
        ui.label(model.t(match shortfall {
            WindowShortfall::Turn => "ai.generation.shortfall_turn",
            WindowShortfall::AnswerReserve => "ai.generation.shortfall_output",
            WindowShortfall::ToolSchema => "ai.generation.shortfall_tools",
        }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Model;
    use rc_core::config::Settings;
    use rc_core::location::Location;
    use rc_core::model_catalog::{ModelCatalog, ModelProfile, ProbedCapacity};
    use rc_core::providers::ProviderConnection;

    #[test]
    fn a_finished_probe_is_recorded_for_the_binding_that_was_checked() {
        // The dialog's check is one owner action: its evidence belongs to the catalogue entry the
        // selected binding names, and the dialog shows the same result it just stored.
        let dir = tempfile::tempdir().unwrap();
        let mut settings = Settings::default();
        settings.agent.model_catalog = ModelCatalog {
            connections: vec![ProviderConnection::new("local", "http://127.0.0.1:11434")],
            models: vec![ModelProfile {
                id: "m".into(),
                connection_id: "local".into(),
                model_id: "qwen3:8b".into(),
                enabled: true,
                ..ModelProfile::default()
            }],
            ..ModelCatalog::default()
        };
        let mut model = Model::for_test(
            settings,
            Location::local(dir.path()),
            Location::local(dir.path()),
        );
        model.settings_dirty = false;
        let binding = GenerationBinding::new(
            Some("local"),
            "Ollama",
            "http://127.0.0.1:11434",
            "qwen3:8b",
        )
        .unwrap();
        let mut ui = GenerationUi {
            selection: Some(binding),
            ..GenerationUi::default()
        };
        let capabilities = GenerationCapabilities {
            architecture_context: NonZeroU64::new(32_768),
            ..GenerationCapabilities::default()
        };
        ui.apply_probe(&mut model, capabilities.clone(), 1_766_000_900);
        assert_eq!(
            model.settings.agent.model_catalog.models[0].probed,
            Some(ProbedCapacity {
                architecture_context: Some(32_768),
                probed_at: 1_766_000_900,
                ..ProbedCapacity::default()
            })
        );
        assert_eq!(ui.evidence, Some(capabilities));
        assert_eq!(ui.feedback, Some("ai.generation.checked"));
        assert!(ui.probe.is_none());
        assert!(model.settings_dirty, "the recorded evidence is saved");
    }

    fn model(dir: &std::path::Path) -> Model {
        let mut model = Model::for_test(
            Settings::default(),
            Location::local(dir),
            Location::local(dir),
        );
        model.config_dir_override = Some(dir.to_path_buf());
        model
    }

    #[test]
    fn recommended_reset_clears_only_the_context_overrides() {
        let dir = tempfile::tempdir().unwrap();
        let mut model = model(dir.path());
        let binding =
            GenerationBinding::new(None, "ollama", "http://127.0.0.1:11434", "m").unwrap();
        let preferences = GenerationPreferences {
            working_context: NonZeroU64::new(4_096),
            runtime_context: NonZeroU64::new(4_096),
            max_generated: NonZeroU64::new(512),
            ..GenerationPreferences::default()
        };
        model.chat_save_generation_preferences(
            binding.clone(),
            Some(GenerationTask::Chat),
            preferences.clone(),
        );
        let mut ui = GenerationUi {
            selection: Some(binding.clone()),
            scope: Scope::Task,
            task: Some(GenerationTask::Chat),
            form: preferences,
            ..GenerationUi::default()
        };
        ui.reset_context_to_recommended(&mut model, &binding, GenerationTask::Chat);
        let saved = model
            .settings
            .agent
            .generation_profiles
            .get(&binding, Some(GenerationTask::Chat))
            .expect("other preferences survive");
        assert_eq!(saved.working_context, None);
        assert_eq!(saved.runtime_context, None);
        assert_eq!(saved.max_generated, NonZeroU64::new(512));
        assert_eq!(ui.feedback, Some("ai.generation.recommended_restored"));
    }

    #[test]
    fn recommended_reset_on_the_next_scope_drops_the_override_when_context_was_all() {
        let dir = tempfile::tempdir().unwrap();
        let mut model = model(dir.path());
        let binding =
            GenerationBinding::new(None, "ollama", "http://127.0.0.1:11434", "m").unwrap();
        let preferences = GenerationPreferences {
            working_context: NonZeroU64::new(4_096),
            ..GenerationPreferences::default()
        };
        model.chat_set_generation_override(
            binding.clone(),
            GenerationTask::Chat,
            preferences.clone(),
        );
        let mut ui = GenerationUi {
            selection: Some(binding.clone()),
            scope: Scope::Next,
            task: Some(GenerationTask::Chat),
            form: preferences,
            ..GenerationUi::default()
        };
        ui.reset_context_to_recommended(&mut model, &binding, GenerationTask::Chat);
        assert!(model.chat_generation_override().is_none());
    }
}
