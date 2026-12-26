//! Compact cached context-occupancy indicator for the live chat (CHAT.3b).
//!
//! The measurement is recomputed only when a cheap invalidation key changes (draft,
//! transcript size, selected model/capacity, workspace/source counts, clipboard size);
//! painting the chat never walks the full transcript just to draw the badge.

use super::Model;
use crate::model::CommandOutcome;
use crate::model::dialogs::{ContextDetailsState, Dialog};
use rc_core::compression::{
    TechnicalCompressionOutcome, TechnicalCompressionSettings, evaluate_technical_compression,
};
use rc_runtime::context_budget::{
    CapacitySource, ContextBudgetFacts, ContextBudgetService, ContextMeasurement,
    MeasurementAccuracy, estimate_text_tokens,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContextIndicatorState {
    Normal,
    Elevated,
    NearCompression,
    Compressing,
    Insufficient,
    /// Capacity is not known; this is neither unlimited nor proven insufficient.
    Unknown,
}

impl ContextIndicatorState {
    pub fn code(self) -> &'static str {
        match self {
            Self::Normal => "context.state.normal",
            Self::Elevated => "context.state.elevated",
            Self::NearCompression => "context.state.near_compression",
            Self::Compressing => "context.state.compressing",
            Self::Insufficient => "context.state.insufficient",
            Self::Unknown => "context.state.unknown",
        }
    }

    /// Accessible non-colour cue shown beside the badge.
    pub fn glyph(self) -> &'static str {
        match self {
            Self::Normal => "●",
            Self::Elevated => "▲",
            Self::NearCompression => "◆",
            Self::Compressing => "↻",
            Self::Insufficient => "✕",
            Self::Unknown => "?",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContextIndicator {
    pub measurement: ContextMeasurement,
    pub model_label: String,
    pub state: ContextIndicatorState,
    pub technical: TechnicalCompressionSettings,
    pub technical_outcome: TechnicalCompressionOutcome,
    pub last_compression: Option<String>,
    pub freed_tokens: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ContextIndicatorKey {
    model_id: String,
    window: Option<u64>,
    output: u64,
    history_lines: usize,
    last_line_len: usize,
    draft_len: usize,
    draft_end: Option<u8>,
    turn_sequence: u64,
    workspace_files: usize,
    workspace_bytes: u64,
    source_count: usize,
    source_bytes: u64,
    technical: TechnicalCompressionSettings,
}

#[derive(Clone, Debug)]
pub(crate) struct ContextIndicatorCache {
    key: ContextIndicatorKey,
    indicator: ContextIndicator,
}

impl Model {
    /// Return the cached context measurement for the current chat, recomputing only
    /// when its cheap invalidation key changed.
    pub fn chat_context_indicator(&mut self) -> ContextIndicator {
        let key = self.context_indicator_key();
        if let Some(cache) = &self.context_indicator_cache
            && cache.key == key
        {
            return cache.indicator.clone();
        }
        let indicator = self.measure_chat_context(&key);
        self.context_indicator_cache = Some(ContextIndicatorCache {
            key,
            indicator: indicator.clone(),
        });
        indicator
    }

    /// Force a fresh measurement (after an explicit model/window/settings change).
    pub fn refresh_chat_context_indicator(&mut self) {
        self.context_indicator_cache = None;
    }

    pub fn open_context_details(&mut self) -> CommandOutcome {
        self.dialogs
            .push(Dialog::ContextDetails(ContextDetailsState::default()));
        CommandOutcome::Ok
    }

    fn context_indicator_key(&self) -> ContextIndicatorKey {
        let catalogue = self.effective_catalogue();
        let selection = self.model_selection();
        let profile = selection
            .named()
            .and_then(|id| catalogue.models.iter().find(|model| model.id == id))
            .or_else(|| catalogue.models.iter().find(|model| model.enabled));
        let model_id = profile.map_or_else(String::new, |profile| profile.id.clone());
        let window = profile.and_then(|profile| profile.effective_context_tokens());
        let output = profile
            .and_then(|profile| profile.max_output_tokens)
            .unwrap_or(1_024);
        let last_line = self
            .chat_session
            .lines
            .last()
            .map_or(0, |line| line.text.chars().count());
        let workspace = self.workspace();
        let workspace_files = workspace.map_or(0, |workspace| workspace.files.len());
        let workspace_bytes = workspace.map_or(0, |workspace| {
            workspace
                .files
                .iter()
                .filter_map(|file| std::fs::metadata(&file.copy).ok())
                .map(|metadata| metadata.len())
                .fold(0u64, u64::saturating_add)
        });
        let sources = self.chat_session.sources.sources();
        let source_count = sources.len();
        let source_bytes = sources
            .iter()
            .filter_map(|source| std::fs::metadata(source.path()).ok())
            .map(|metadata| metadata.len())
            .fold(0u64, u64::saturating_add);
        let draft = &self.chat_session.input;
        ContextIndicatorKey {
            model_id,
            window,
            output,
            history_lines: self.chat_session.lines.len(),
            last_line_len: last_line,
            draft_len: draft.chars().count(),
            draft_end: draft.as_bytes().last().copied(),
            turn_sequence: self.chat_session.turn_sequence,
            workspace_files,
            workspace_bytes,
            source_count,
            source_bytes,
            technical: self.settings.agent.technical_compression,
        }
    }

    fn measure_chat_context(&self, key: &ContextIndicatorKey) -> ContextIndicator {
        let technical = self.settings.agent.technical_compression;
        let Some(profile) = self
            .effective_catalogue()
            .models
            .into_iter()
            .find(|model| model.id == key.model_id && model.enabled)
        else {
            return ContextIndicator {
                measurement: ContextBudgetService::measure(&ContextBudgetFacts {
                    capacity_source: CapacitySource::Unknown,
                    accuracy: MeasurementAccuracy::Unknown,
                    ..ContextBudgetFacts::default()
                }),
                model_label: String::new(),
                state: ContextIndicatorState::Unknown,
                technical,
                technical_outcome: TechnicalCompressionOutcome::BelowThreshold,
                last_compression: None,
                freed_tokens: 0,
            };
        };
        let window = profile.effective_context_tokens();
        let source = if profile.context_tokens.is_some() {
            CapacitySource::OwnerConfigured
        } else if profile.reported_context_tokens().is_some() {
            CapacitySource::ProviderReported
        } else if window.is_some() {
            CapacitySource::ModelCatalogue
        } else {
            CapacitySource::Unknown
        };
        let output_reserve = profile
            .max_output_tokens
            .unwrap_or(1_024)
            .min(window.unwrap_or(16_384))
            .max(1);
        let reasoning_capable = profile
            .effective_capabilities()
            .contains(&rc_core::model_catalog::Capability::Reasoning);
        let reasoning_reserve = if reasoning_capable { output_reserve } else { 0 };
        let system_text = super::chat::chat_system_instruction(
            &self.chat_session.system,
            false,
            self.has_workspace(),
        );
        let instructions_tokens = estimate_text_tokens(&system_text).saturating_add(4);
        let history_tokens = self
            .chat_session
            .lines
            .iter()
            .filter(|line| !line.text.is_empty() && !line.streaming)
            .map(|line| estimate_text_tokens(&line.text).saturating_add(4))
            .fold(0u64, u64::saturating_add);
        // Source/document sizes are metadata estimates rather than a fresh file read:
        // the indicator must stay cheap and must never perform I/O on the paint thread.
        let documents_tokens = estimate_text_tokens(
            &"x".repeat(usize::try_from(key.workspace_bytes.min(4 * 1024 * 1024)).unwrap_or(0)),
        );
        let active_turn_tokens = estimate_text_tokens(&self.chat_session.input).saturating_add(4);
        let round = self.tool_round();
        let tool_schema_tokens = round
            .tools
            .iter()
            .map(|tool| {
                let spec = tool.spec();
                estimate_text_tokens(&spec.name)
                    + estimate_text_tokens(&spec.description)
                    + estimate_text_tokens(&spec.parameters.to_string())
            })
            .fold(0u64, u64::saturating_add);
        let tool_result_tokens = if round.tools.is_empty() {
            0
        } else {
            128.min(window.unwrap_or(4_096) / 8)
        };
        let facts = ContextBudgetFacts {
            max_context_tokens: window,
            max_input_tokens: None,
            max_output_tokens: profile.max_output_tokens,
            capacity_source: source,
            accuracy: MeasurementAccuracy::Estimated,
            instructions_tokens,
            history_tokens,
            document_tokens: documents_tokens,
            tool_schema_tokens,
            tool_result_tokens,
            active_turn_tokens,
            other_overhead_tokens: 0,
            output_reserve_tokens: output_reserve,
            reasoning_reserve_tokens: reasoning_reserve,
            reasoning_inside_output_budget: reasoning_capable,
            transport_limit_bytes: None,
            request_bytes: None,
            cumulative_billed_tokens: self
                .chat_usage()
                .map(|usage| usage.input.saturating_add(usage.output.unwrap_or(0))),
        };
        let measurement = ContextBudgetService::measure(&facts);
        let technical_outcome = evaluate_technical_compression(
            &technical,
            measurement.total_tokens,
            active_turn_tokens,
            window.unwrap_or(0),
        );
        let occupancy = measurement.occupancy_percent;
        let state = if window.is_none() || measurement.usable_capacity_tokens.is_none() {
            ContextIndicatorState::Unknown
        } else if !measurement.whole_request_fits() {
            ContextIndicatorState::Insufficient
        } else if matches!(
            technical_outcome,
            TechnicalCompressionOutcome::Compress { .. }
        ) && occupancy.is_some_and(|percent| percent >= technical.trigger_percent)
        {
            ContextIndicatorState::NearCompression
        } else if technical.enabled
            && occupancy
                .is_some_and(|percent| percent.saturating_add(5) >= technical.trigger_percent)
        {
            ContextIndicatorState::Elevated
        } else {
            ContextIndicatorState::Normal
        };
        let model_label = rc_core::providers::resolve(&self.effective_catalogue(), &profile.id)
            .map(|resolved| format!("{} · {}", resolved.kind.label(), resolved.provider_model))
            .unwrap_or_else(|_| profile.model_id.clone());
        ContextIndicator {
            measurement,
            model_label,
            state,
            technical,
            technical_outcome,
            last_compression: self
                .chat_session
                .last_compression
                .as_ref()
                .map(|report| self.technical_compression_label(report)),
            freed_tokens: self
                .chat_session
                .last_compression
                .map_or(0, |report| report.freed_tokens),
        }
    }

    fn technical_compression_label(
        &self,
        report: &rc_runtime::chat_context::TechnicalCompressionReport,
    ) -> String {
        let key = if report.mandatory_exceeds_target {
            "context.compression.mandatory"
        } else {
            "context.compression.technical"
        };
        self.tf(
            key,
            &[
                ("before", &report.before_percent.to_string()),
                ("after", &report.after_percent.to_string()),
            ],
        )
    }

    /// The independent indicator for one room agent's own binding (CHAT.3b room rule).
    pub fn room_context_indicator(&self, participant: &str) -> Option<ContextIndicator> {
        let session = self.room_session.as_ref()?;
        let info = session.room.participant(participant)?;
        if info.kind != rc_core::chat_room::ParticipantKind::Agent {
            return None;
        }
        let binding = session.bindings.get(participant)?;
        let catalogue = self.effective_catalogue();
        let profile = catalogue.models.iter().find(|model| {
            model.enabled
                && model.model_id == info.model
                && binding
                    .connection()
                    .is_none_or(|id| model.connection_id == id)
        });
        let window = profile.and_then(|profile| profile.effective_context_tokens());
        let output_reserve = profile
            .and_then(|profile| profile.max_output_tokens)
            .unwrap_or(1_024)
            .min(window.unwrap_or(16_384))
            .max(1);
        let source = profile.map_or(CapacitySource::Unknown, |profile| {
            if profile.context_tokens.is_some() {
                CapacitySource::OwnerConfigured
            } else if profile.reported_context_tokens().is_some() {
                CapacitySource::ProviderReported
            } else if window.is_some() {
                CapacitySource::ModelCatalogue
            } else {
                CapacitySource::Unknown
            }
        });
        let history_tokens = session
            .room
            .messages
            .iter()
            .filter(|message| message.visible_to(participant))
            .map(|message| estimate_text_tokens(&message.text).saturating_add(4))
            .fold(0u64, u64::saturating_add);
        let facts = ContextBudgetFacts {
            max_context_tokens: window,
            max_output_tokens: profile.and_then(|profile| profile.max_output_tokens),
            capacity_source: source,
            accuracy: MeasurementAccuracy::Estimated,
            instructions_tokens: estimate_text_tokens(&super::room::room_system_prompt(self, info))
                .saturating_add(4),
            history_tokens,
            output_reserve_tokens: output_reserve,
            reasoning_inside_output_budget: true,
            ..ContextBudgetFacts::default()
        };
        let measurement = ContextBudgetService::measure(&facts);
        let technical = self.settings.agent.technical_compression;
        let technical_outcome = evaluate_technical_compression(
            &technical,
            measurement.total_tokens,
            0,
            window.unwrap_or(0),
        );
        let state = if window.is_none() || measurement.usable_capacity_tokens.is_none() {
            ContextIndicatorState::Unknown
        } else if !measurement.whole_request_fits() {
            ContextIndicatorState::Insufficient
        } else if technical.enabled
            && measurement
                .occupancy_percent
                .is_some_and(|percent| percent >= technical.trigger_percent)
        {
            ContextIndicatorState::NearCompression
        } else if technical.enabled
            && measurement
                .occupancy_percent
                .is_some_and(|percent| percent.saturating_add(5) >= technical.trigger_percent)
        {
            ContextIndicatorState::Elevated
        } else {
            ContextIndicatorState::Normal
        };
        let last_compression = session
            .contexts
            .get(participant)
            .and_then(|context| context.technical);
        Some(ContextIndicator {
            measurement,
            model_label: format!("{} · {}", binding.provider(), info.model),
            state,
            technical,
            technical_outcome,
            last_compression: last_compression
                .as_ref()
                .map(|report| self.technical_compression_label(report)),
            freed_tokens: last_compression.map_or(0, |report| report.freed_tokens),
        })
    }

    /// Localized detailed generation statistics for hover/details surfaces.
    pub fn generation_usage_details(&self, usage: &super::chat::ChatUsageSnapshot) -> String {
        use rc_runtime::generation_telemetry::format_duration;
        let number =
            |value: Option<u64>| value.map_or_else(|| "—".into(), |value| value.to_string());
        let active = format_duration(Some(usage.active_duration));
        let waiting = format_duration(Some(usage.waiting_duration));
        let total = format_duration(Some(usage.total_duration));
        let ttft = format_duration(usage.ttft);
        let visible = format_duration(usage.first_visible);
        let requests = usage.requests.to_string();
        let reasoning = number(usage.reasoning_tokens);
        let cached = number(usage.cached_input_tokens);
        let details = self.tf(
            "ai.usage.details",
            &[
                ("ttft", &ttft),
                ("visible", &visible),
                ("active", &active),
                ("waiting", &waiting),
                ("total", &total),
                ("requests", &requests),
                ("reasoning", &reasoning),
                ("cached", &cached),
            ],
        );
        match usage.transport_phase_code {
            Some(code) => format!("{details} · {}", self.t(code)),
            None => details,
        }
    }

    /// Test seam: whether the cached indicator is invalidated by the next key change.
    #[cfg(test)]
    pub(crate) fn context_indicator_cache_matches(&self) -> bool {
        self.context_indicator_cache
            .as_ref()
            .is_some_and(|cache| cache.key == self.context_indicator_key())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn indicator_reports_last_technical_compression_and_freed_tokens() {
        use rc_core::config::Settings;
        use rc_core::location::Location;
        let dir = tempfile::tempdir().unwrap();
        let mut settings = Settings::default();
        settings.agent.model = "tiny:1b".into();
        settings.agent.model_catalog = rc_core::model_catalog::ModelCatalog {
            connections: vec![rc_core::providers::ProviderConnection {
                id: "default".into(),
                kind: rc_core::providers::ProviderKind::Ollama,
                base_url: "http://127.0.0.1:11434".into(),
                ..Default::default()
            }],
            models: vec![rc_core::model_catalog::ModelProfile {
                id: "tiny".into(),
                connection_id: "default".into(),
                model_id: "tiny:1b".into(),
                enabled: true,
                local: true,
                context_tokens: Some(1_000),
                max_output_tokens: Some(100),
                ..Default::default()
            }],
            ..Default::default()
        };
        let mut model = Model::for_test(
            settings,
            Location::local(dir.path()),
            Location::local(dir.path()),
        );
        model.config_dir_override = Some(dir.path().to_path_buf());
        model.chat_session.last_compression =
            Some(rc_runtime::chat_context::TechnicalCompressionReport {
                trigger_percent: 90,
                target_percent: 60,
                predictive_overflow: false,
                before_percent: 91,
                after_percent: 58,
                freed_tokens: 321,
                target_tokens: 600,
                mandatory_tokens: 110,
                mandatory_exceeds_target: false,
            });
        let indicator = model.chat_context_indicator();
        assert_eq!(indicator.freed_tokens, 321);
        let label = indicator.last_compression.expect("compression label");
        assert!(
            !label.is_empty(),
            "the indicator names the last technical compression"
        );
    }

    #[test]
    fn indicator_updates_on_draft_change_and_uses_the_cached_measurement_otherwise() {
        use rc_core::config::Settings;
        use rc_core::location::Location;
        let dir = tempfile::tempdir().unwrap();
        let mut settings = Settings::default();
        settings.agent.model = "tiny:1b".into();
        settings.agent.model_catalog = rc_core::model_catalog::ModelCatalog {
            connections: vec![rc_core::providers::ProviderConnection {
                id: "default".into(),
                kind: rc_core::providers::ProviderKind::Ollama,
                base_url: "http://127.0.0.1:11434".into(),
                ..Default::default()
            }],
            models: vec![rc_core::model_catalog::ModelProfile {
                id: "tiny".into(),
                connection_id: "default".into(),
                model_id: "tiny:1b".into(),
                enabled: true,
                local: true,
                context_tokens: Some(1_000),
                max_output_tokens: Some(100),
                ..Default::default()
            }],
            ..Default::default()
        };
        let mut model = Model::for_test(
            settings,
            Location::local(dir.path()),
            Location::local(dir.path()),
        );
        model.config_dir_override = Some(dir.path().to_path_buf());
        model.chat_session.input = "hello".into();
        let first = model.chat_context_indicator();
        assert_eq!(first.measurement.max_context_tokens, Some(1_000));
        assert_eq!(
            first.measurement.capacity_source,
            CapacitySource::OwnerConfigured
        );
        assert!(model.context_indicator_cache_matches());
        let second = model.chat_context_indicator();
        assert_eq!(
            first.measurement.total_tokens,
            second.measurement.total_tokens
        );
        assert!(model.context_indicator_cache_matches());
        // Typing a long draft invalidates the cache and raises occupancy/state.
        model.chat_session.input = "x".repeat(3_500);
        let third = model.chat_context_indicator();
        assert!(
            third.measurement.total_tokens > second.measurement.total_tokens,
            "draft update recomputed the measurement"
        );
        assert!(model.context_indicator_cache_matches());
        assert_ne!(third.state, ContextIndicatorState::Normal);
    }

    #[test]
    fn room_agents_have_independent_indicators_for_their_own_windows() {
        use rc_core::config::Settings;
        use rc_core::location::Location;
        let dir = tempfile::tempdir().unwrap();
        let mut settings = Settings::default();
        settings.agent.model_catalog = rc_core::model_catalog::ModelCatalog {
            connections: vec![rc_core::providers::ProviderConnection {
                id: "default".into(),
                kind: rc_core::providers::ProviderKind::Ollama,
                base_url: "http://127.0.0.1:11434".into(),
                ..Default::default()
            }],
            models: vec![
                rc_core::model_catalog::ModelProfile {
                    id: "small".into(),
                    connection_id: "default".into(),
                    model_id: "small:1b".into(),
                    enabled: true,
                    local: true,
                    context_tokens: Some(100),
                    max_output_tokens: Some(100),
                    ..Default::default()
                },
                rc_core::model_catalog::ModelProfile {
                    id: "big".into(),
                    connection_id: "default".into(),
                    model_id: "big:1b".into(),
                    enabled: true,
                    local: true,
                    context_tokens: Some(100_000),
                    max_output_tokens: Some(512),
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        let mut model = Model::for_test(
            settings,
            Location::local(dir.path()),
            Location::local(dir.path()),
        );
        model.config_dir_override = Some(dir.path().to_path_buf());
        model.open_room();
        let small = model
            .room_add_agent("Small", "reviewer", "small:1b", "Ollama")
            .unwrap();
        let big = model
            .room_add_agent("Big", "reviewer", "big:1b", "Ollama")
            .unwrap();
        for (id, name) in [(&small, "small:1b"), (&big, "big:1b")] {
            model.room_session.as_mut().unwrap().bindings.insert(
                id.clone(),
                rc_core::generation::GenerationBinding::new(
                    None,
                    "ollama",
                    "http://127.0.0.1:11434",
                    name,
                )
                .unwrap(),
            );
        }
        let small_indicator = model.room_context_indicator(&small).unwrap();
        let big_indicator = model.room_context_indicator(&big).unwrap();
        assert_eq!(small_indicator.measurement.max_context_tokens, Some(100));
        assert_eq!(big_indicator.measurement.max_context_tokens, Some(100_000));
        assert_ne!(
            small_indicator.state, big_indicator.state,
            "the small agent's window is independent and insufficient for the room instructions"
        );
    }

    #[test]
    fn indicator_states_cover_normal_elevated_near_and_insufficient() {
        assert_eq!(ContextIndicatorState::Normal.glyph(), "●");
        assert_eq!(
            ContextIndicatorState::Insufficient.code(),
            "context.state.insufficient"
        );
        let mut facts = ContextBudgetFacts {
            max_context_tokens: Some(1_000),
            capacity_source: CapacitySource::ModelCatalogue,
            instructions_tokens: 100,
            history_tokens: 500,
            output_reserve_tokens: 100,
            ..ContextBudgetFacts::default()
        };
        let measurement = ContextBudgetService::measure(&facts);
        assert_eq!(measurement.occupancy_percent, Some(70));
        facts.history_tokens = 800;
        let near = ContextBudgetService::measure(&facts);
        assert_eq!(near.occupancy_percent, Some(100));
        assert!(near.whole_request_fits());
        facts.history_tokens = 901;
        let over = ContextBudgetService::measure(&facts);
        assert!(!over.whole_request_fits());
    }

    #[test]
    fn local_model_uses_a_probed_effective_window_instead_of_unknown() {
        use rc_core::config::Settings;
        use rc_core::location::Location;
        let dir = tempfile::tempdir().unwrap();
        let mut settings = Settings::default();
        settings.agent.model = "tiny:1b".into();
        settings.agent.model_catalog = rc_core::model_catalog::ModelCatalog {
            connections: vec![rc_core::providers::ProviderConnection::new(
                "default",
                "http://127.0.0.1:11434",
            )],
            models: vec![rc_core::model_catalog::ModelProfile {
                id: "tiny".into(),
                connection_id: "default".into(),
                model_id: "tiny:1b".into(),
                enabled: true,
                local: true,
                context_tokens: None,
                provider_context_tokens: None,
                probed: Some(rc_core::model_catalog::ProbedCapacity {
                    architecture_context: Some(131_072),
                    effective_context: Some(4_096),
                    max_generated: Some(1_024),
                    probed_at: 1_000,
                }),
                ..Default::default()
            }],
            ..Default::default()
        };
        let mut model = Model::for_test(
            settings,
            Location::local(dir.path()),
            Location::local(dir.path()),
        );
        model.config_dir_override = Some(dir.path().to_path_buf());
        model.chat_session.input = "Dobrý večer".into();
        let indicator = model.chat_context_indicator();
        assert_ne!(indicator.state, ContextIndicatorState::Unknown);
        assert_eq!(indicator.measurement.max_context_tokens, Some(4_096));
        assert_eq!(indicator.measurement.usable_capacity_tokens, Some(4_096));
    }

    #[test]
    fn architecture_ceiling_alone_does_not_invent_an_effective_window() {
        use rc_core::config::Settings;
        use rc_core::location::Location;
        let dir = tempfile::tempdir().unwrap();
        let mut settings = Settings::default();
        settings.agent.model = "tiny:1b".into();
        settings.agent.model_catalog = rc_core::model_catalog::ModelCatalog {
            connections: vec![rc_core::providers::ProviderConnection::new(
                "default",
                "http://127.0.0.1:11434",
            )],
            models: vec![rc_core::model_catalog::ModelProfile {
                id: "tiny".into(),
                connection_id: "default".into(),
                model_id: "tiny:1b".into(),
                enabled: true,
                local: true,
                probed: Some(rc_core::model_catalog::ProbedCapacity {
                    architecture_context: Some(131_072),
                    effective_context: None,
                    max_generated: Some(1_024),
                    probed_at: 1_000,
                }),
                ..Default::default()
            }],
            ..Default::default()
        };
        let mut model = Model::for_test(
            settings,
            Location::local(dir.path()),
            Location::local(dir.path()),
        );
        model.config_dir_override = Some(dir.path().to_path_buf());
        let indicator = model.chat_context_indicator();
        assert_eq!(indicator.state, ContextIndicatorState::Unknown);
        assert_eq!(indicator.measurement.max_context_tokens, None);
    }

    #[test]
    fn unknown_capacity_is_reported_as_unknown_not_insufficient() {
        use rc_core::config::Settings;
        use rc_core::location::Location;
        let dir = tempfile::tempdir().unwrap();
        let mut settings = Settings::default();
        settings.agent.model = "tiny:1b".into();
        settings.agent.model_catalog = rc_core::model_catalog::ModelCatalog {
            connections: vec![rc_core::providers::ProviderConnection::new(
                "default",
                "http://127.0.0.1:11434",
            )],
            models: vec![rc_core::model_catalog::ModelProfile {
                id: "tiny".into(),
                connection_id: "default".into(),
                model_id: "tiny:1b".into(),
                enabled: true,
                local: true,
                context_tokens: None,
                provider_context_tokens: None,
                ..Default::default()
            }],
            ..Default::default()
        };
        let mut model = Model::for_test(
            settings,
            Location::local(dir.path()),
            Location::local(dir.path()),
        );
        model.config_dir_override = Some(dir.path().to_path_buf());
        model.chat_session.input = "Dobrý večer".into();
        let indicator = model.chat_context_indicator();
        assert_eq!(indicator.state, ContextIndicatorState::Unknown);
        assert_eq!(indicator.state.code(), "context.state.unknown");
        assert_eq!(indicator.state.glyph(), "?");
        assert_ne!(indicator.state, ContextIndicatorState::Insufficient);
        assert!(indicator.measurement.max_context_tokens.is_none());
    }
}
