//! Inspect or restore a saved workspace analysis using its original file identities.

use super::super::{CommandOutcome, Speaker, analysis_error_key};
use super::{
    AnalysisUnit, DIRECTORY, Directory, LiveCheckpoint, Measure, Model, ProgressiveSession,
    RangeFinding, RangeSpan, Record, State, Store, Workspace, WorkspaceRecoveryInfo,
    manifest_digest, regular_entry, valid_id,
};
use rc_core::original_text::TextTarget;
use std::io;
use std::sync::Arc;

impl Model {
    pub(crate) fn workspace_recoveries(&self) -> Result<Vec<WorkspaceRecoveryInfo>, String> {
        let folder = self.config_dir().join(DIRECTORY);
        let entries = match std::fs::read_dir(&folder) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(self.workspace_checkpoint_error(&error.to_string())),
        };
        let _directory = Directory::open(&folder)
            .map_err(|error| self.workspace_checkpoint_error(&error.to_string()))?;
        let mut records = Vec::new();
        for entry in entries {
            let path = entry
                .map_err(|error| self.workspace_checkpoint_error(&error.to_string()))?
                .path();
            if path.extension().and_then(|part| part.to_str()) != Some("json") {
                continue;
            }
            let Some(id) = path
                .file_stem()
                .and_then(|part| part.to_str())
                .filter(|id| valid_id(id))
            else {
                continue;
            };
            records.push(match Record::load(&path, id) {
                Ok(record) => {
                    let (unit, confirmed, total) = record.progress();
                    WorkspaceRecoveryInfo {
                        id: id.into(),
                        pending_notice: self.pending_range_notice(&record),
                        objective: record.objective,
                        confirmed,
                        total,
                        unit,
                        state_key: match record.state {
                            State::Paused => "workspace.checkpoint.paused",
                            State::Running | State::Interrupted => {
                                "workspace.checkpoint.interrupted"
                            }
                            State::Complete => "workspace.checkpoint.complete",
                        },
                        error: None,
                    }
                }
                Err(error) => WorkspaceRecoveryInfo {
                    id: id.into(),
                    objective: id.into(),
                    confirmed: 0,
                    total: 0,
                    unit: AnalysisUnit::Sources,
                    state_key: "workspace.checkpoint.error",
                    error: Some(error.to_string()),
                    pending_notice: None,
                },
            });
        }
        records.sort_by(|left, right| right.id.cmp(&left.id));
        Ok(records)
    }

    pub(crate) fn inspect_workspace_checkpoint(&self, id: &str) -> Result<String, String> {
        if !valid_id(id) {
            return Err(self.workspace_checkpoint_error("Invalid workspace identity."));
        }
        let folder = self.config_dir().join(DIRECTORY);
        let _directory = Directory::open(&folder)
            .map_err(|error| self.workspace_checkpoint_error(&error.to_string()))?;
        let record = Record::load(&folder.join(format!("{id}.json")), id)
            .map_err(|error| self.workspace_checkpoint_error(&error.to_string()))?;
        let pending = self.pending_range_notice(&record);
        let mut lines = vec![record.objective, self.t("workspace.checkpoint.historical")];
        lines.extend(pending);
        if !record.last_model.is_empty() {
            lines.push(self.tf(
                "workspace.checkpoint.model",
                &[("model", &record.last_model)],
            ));
        }
        for source in record.sources {
            let coverage = match source.measure.coverage(source.size) {
                Some((unit, total)) => self.tf(
                    AnalysisUnit::from(unit).detail_key(source.complete()),
                    &[
                        ("processed", &source.confirmed().to_string()),
                        ("total", &total.to_string()),
                    ],
                ),
                None => self.t("ai.chat.analysis_starting"),
            };
            lines.push(format!("{}\n{}", source.relative, coverage));
            for finding in &source.findings {
                let range = source
                    .document_range_label(self, finding.start, finding.end)
                    .unwrap_or_else(|| {
                        self.tf(
                            "workspace.read_range",
                            &[
                                ("start", &finding.start.to_string()),
                                ("end", &finding.end.to_string()),
                            ],
                        )
                    });
                lines.push(format!("{range}\n{}", finding.text));
            }
        }
        Ok(lines.join("\n\n"))
    }

    pub(crate) fn discard_workspace_checkpoint(&mut self, id: &str) -> Result<(), String> {
        let store = Store::open(&self.config_dir(), id)
            .map_err(|error| self.workspace_checkpoint_error(&error.to_string()))?;
        store
            .directory
            .recheck()
            .map_err(|error| self.workspace_checkpoint_error(&error.to_string()))?;
        std::fs::remove_file(store.path())
            .map_err(|error| self.workspace_checkpoint_error(&error.to_string()))?;
        rc_core::staged_output::sync_directory(store.directory.path());
        Ok(())
    }

    pub(crate) fn recover_workspace_analysis(&mut self, id: &str, restart: bool) -> CommandOutcome {
        let result = self.restore_workspace_analysis(id, restart);
        if let Err(reason) = result {
            let message = self.workspace_checkpoint_error(&reason);
            self.report_error(&message);
            return CommandOutcome::Failed(message);
        }
        self.chat_continue_original()
    }

    fn restore_workspace_analysis(&mut self, id: &str, restart: bool) -> Result<(), String> {
        use rc_runtime::analysis_sources::{AnalysisSourceSet, SourceLimits};
        use rc_runtime::document_analysis::UnitCheckpoint;
        use rc_runtime::original_analysis::AnalysisCheckpoint;
        if self.has_workspace() || self.chat_is_running() || self.chat_document_is_composing() {
            return Err(self.t("workspace.busy"));
        }
        let profile = self.config_dir();
        let store = Store::open(&profile, id).map_err(|error| error.to_string())?;
        let mut record = Record::load(&store.path(), id).map_err(|error| error.to_string())?;
        let directory = profile.join("agent-workspaces").join(id);
        let _directory = Directory::open(&directory).map_err(|error| error.to_string())?;
        if !regular_entry(&directory.join("workspace.toml")).map_err(|error| error.to_string())? {
            return Err("Workspace manifest is missing.".into());
        }
        let workspace = Workspace::load(&directory).map_err(|error| error.to_string())?;
        if workspace.directory != directory || manifest_digest(&workspace)? != record.manifest {
            return Err("The workspace manifest changed.".into());
        }

        let now = chrono::Utc::now().timestamp();
        let policy = self.workspace_text_policy(&workspace, now)?;
        let targets = workspace
            .files
            .iter()
            .map(|file| TextTarget::capture(&file.copy, &policy, now))
            .collect::<Result<Vec<_>, _>>()?;
        let mut sources = AnalysisSourceSet::new(SourceLimits {
            max_sources: workspace.files.len(),
            max_total_bytes: u64::MAX,
        });
        sources.add(targets);
        let mut progress = ProgressiveSession::new(
            sources.snapshot(),
            record.objective.clone(),
            self.chat_session.next_seq,
            None,
            Some(workspace.clone()),
            &policy,
            now,
        )?;
        progress.edits = record.edits;
        progress.pin.clone_from(&record.local_binding);
        progress.local_only = record.remote.is_none();
        if progress.sources.len() != record.sources.len() {
            return Err("The saved source set does not match the workspace.".into());
        }
        let pending_source = record.pending.as_ref().map(|range| range.source);
        for (index, (source, saved)) in progress
            .sources
            .iter_mut()
            .zip(&mut record.sources)
            .enumerate()
        {
            if source.name != saved.relative {
                return Err("The saved source order does not match the workspace.".into());
            }
            let measure = Measure::from(&*source);
            if !restart && saved.measure.is_bytes() != measure.is_bytes() {
                if saved.measure.is_bytes()
                    && saved.findings.is_empty()
                    && pending_source != Some(index)
                {
                    // Older journals recorded an unused byte slot for skipped documents.
                    saved.measure = measure;
                } else {
                    return Err(self.tf(
                        "workspace.read_source_failed",
                        &[
                            ("name", &source.name),
                            ("reason", &self.t("workspace.checkpoint.document_legacy")),
                        ],
                    ));
                }
            }

            let bytes = if !restart && saved.measure.is_bytes() {
                saved.confirmed()
            } else {
                0
            };
            let (digest, prefix) = source
                .target
                .checkpoint_identity(&policy, now, bytes)
                .map_err(|error| format!("{} · {error}", source.name))?;
            if restart {
                saved.size = source.target.total_bytes();
                saved.fingerprint = digest;
                saved.findings.clear();
                saved.changed = false;
                saved.encoding = None;
                saved.measure = measure;
                continue;
            }
            if saved.changed
                || digest != saved.fingerprint
                || source.target.total_bytes() != saved.size
            {
                return Err(self.tf("workspace.checkpoint.changed", &[("source", &source.name)]));
            }

            if !saved.measure.is_bytes() {
                sources.mark_document(source.id);
            }
            let last_report = saved.findings.last().map_or("", |last| last.text.as_str());
            match saved.measure {
                Measure::Bytes if !saved.findings.is_empty() => {
                    let checkpoint = AnalysisCheckpoint::restored(prefix, last_report);
                    source.restore_byte_checkpoint(checkpoint.clone());
                    sources.record_checkpoint(source.id, checkpoint);
                }
                Measure::Document {
                    layout: Some(layout),
                } => {
                    let covered = u32::try_from(saved.confirmed())
                        .map_err(|_| "The saved document range exceeds its layout.")?;
                    // The cursor is the exact byte beside the completed-unit count: a resume inside
                    // a long section continues at that byte rather than calling the section covered.
                    let fragment = saved.cursor.map(super::UnitFragment::span);
                    let checkpoint =
                        UnitCheckpoint::restored(layout.unit, covered, fragment, last_report)
                            .map_err(|error| self.t(analysis_error_key(error)))?;
                    source.restore_document_checkpoint(
                        checkpoint,
                        layout.total,
                        &saved.fingerprint,
                    );
                    sources.record_document_progress(source.id, layout.unit, covered, layout.total);
                }
                _ => {}
            }
            source.findings = saved
                .findings
                .iter()
                .map(|finding| RangeFinding {
                    span: RangeSpan {
                        start: finding.start,
                        end: finding.end,
                    },
                    report: finding.text.clone(),
                    model: finding.model.clone(),
                })
                .collect();
            source.reads = saved.findings.len() as u64;
            source.completed = saved.complete();
        }
        record.version = Record::version_for(&record.sources);
        if restart {
            record.cursor = 0;
            record.output_tokens = None;
            record.last_model.clear();
            record.pending = None;
        }
        progress.cursor = record.cursor;
        progress.preferred_output_tokens = record.output_tokens;
        let mut checkpoint = LiveCheckpoint {
            store: Arc::new(store),
            record,
        };
        checkpoint.set_state(State::Paused)?;
        self.open_recovered_workspace(workspace, progress, sources, checkpoint);
        Ok(())
    }

    fn open_recovered_workspace(
        &mut self,
        workspace: Workspace,
        progress: ProgressiveSession,
        sources: rc_runtime::analysis_sources::AnalysisSourceSet,
        checkpoint: LiveCheckpoint,
    ) {
        if self.has_developer_scope() {
            self.cancel_chat_job();
            self.end_developer_scope("a workspace conversation was restored");
        }
        self.chat_session.project_pin = None;
        self.exit_original_analysis();
        self.chat_session.lines.clear();
        self.chat_session.context_free = false;
        self.chat_session
            .system
            .clone_from(&checkpoint.record.system);
        self.chat_session.replace_draft(String::new());
        self.chat_session
            .privacy
            .note(crate::model::privacy::PrivateEvidence::LocalFile);
        let input = self.chat_session.push(Speaker::User, &progress.objective);
        self.chat_session.lines[input].local_context = true;
        self.chat_note(self.t("workspace.checkpoint.restored"));
        for source in &checkpoint.record.sources {
            for finding in &source.findings {
                let range = source
                    .document_range_label(self, finding.start, finding.end)
                    .unwrap_or_else(|| {
                        self.tf(
                            "workspace.read_range",
                            &[
                                ("start", &finding.start.to_string()),
                                ("end", &finding.end.to_string()),
                            ],
                        )
                    });
                let report = format!("{} · {range}\n\n{}", source.relative, finding.text);
                let line = self.chat_session.push(Speaker::Model, &report);
                self.chat_session.lines[line].local_context = true;
            }
        }
        self.chat_session.progressive = Some(progress);
        self.chat_session.sources = sources;
        self.chat_session
            .model
            .clone_from(&checkpoint.record.last_model);
        self.chat_session.workspace_checkpoint = Some(checkpoint);
        let side = self.focus.other();
        self.chat_session.workspace_ref = Some(crate::model::agentworkspace::workspace_reference(
            &workspace,
        ));
        self.agent_workspace = Some(crate::model::AgentWorkspaceState {
            workspace,
            skipped: Vec::new(),
            side,
        });
        self.set_panel_chat(side, true);
    }
}
