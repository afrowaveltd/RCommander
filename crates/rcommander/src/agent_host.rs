//! MCP host adapter: exposes the file manager through `rc-agent`.

use crate::model::Model;
use std::sync::{Arc, Mutex};

/// Shared model handed to the MCP server.
pub type SharedModel = Arc<Mutex<Model>>;

/// Serve the Model Context Protocol on stdin/stdout with no approval source.
///
/// Destructive tools then fail closed: the server answers that the action needs approval, and
/// nothing is changed. Use [`serve_stdio_with`] to supply one.
pub fn serve_stdio(model: Model) -> Result<(), String> {
    serve_stdio_with(model, None)
}

/// Serve the Model Context Protocol on stdin/stdout, asking `confirmer` before destructive tools.
pub fn serve_stdio_with(
    model: Model,
    confirmer: Option<Arc<dyn rc_agent::Confirmer>>,
) -> Result<(), String> {
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    serve_streams(model, confirmer, stdin.lock(), stdout.lock())
}

/// The server over any pair of streams; `serve_stdio_with` and the tests both use this.
pub fn serve_streams<R: std::io::BufRead, W: std::io::Write>(
    model: Model,
    confirmer: Option<Arc<dyn rc_agent::Confirmer>>,
    input: R,
    output: W,
) -> Result<(), String> {
    let shared: SharedModel = Arc::new(Mutex::new(model));
    let research = {
        let current = lock(&shared);
        current.settings.agent.research.clone().and_then(|config| {
            let audit = rc_core::audit::AuditLog::new(
                crate::research_host::audit_path(&current.config_dir()),
                current.settings.agent.audit,
            );
            let secrets: Arc<dyn rc_core::secrets::SecretStore> = Arc::new(ModelSecrets {
                model: shared.clone(),
            });
            match crate::research_host::AppResearch::new_for_owner_with_gate(
                &config,
                current.policy().clone(),
                current.settings.proxy.clone(),
                audit,
                Some(secrets),
                current.github_connection_owner(),
                current.github_connection_gate(),
            ) {
                Ok(host) => Some(Arc::new(host) as Arc<dyn rc_agent::ResearchHost>),
                Err(error) => {
                    eprintln!("rcommander: research registration failed: {error}");
                    None
                }
            }
        })
    };
    let host = Arc::new(HostBridge {
        model: shared.clone(),
    });
    let config = rc_agent::ServerConfig {
        name: "rcommander".to_string(),
        version: crate::VERSION.to_string(),
        ..Default::default()
    };
    // The bridge also switches the UI language, which publishes `set_language`.
    let language_host: Arc<dyn rc_agent::LanguageHost> = host.clone();
    let git_host: Arc<dyn rc_agent::GitHost> = host.clone();
    let server = rc_agent::McpServer::new(host, config)
        .with_language_host(language_host)
        .with_git_host(git_host);
    let server = if let Some(research) = research {
        server.with_research(research)
    } else {
        server
    };
    if let Some(confirmer) = confirmer {
        server.set_confirmer(Some(confirmer));
    }
    server.serve_stdio(input, output).map_err(|e| e.to_string())
}

/// A read-through wallet accessor for the research host, so an account replacement or
/// revocation takes effect without rebuilding the MCP server. Writes go through Model's
/// wallet UI/service, never through this read-only accessor.
struct ModelSecrets {
    model: SharedModel,
}

impl rc_core::secrets::SecretStore for ModelSecrets {
    fn get(&self, account: &str) -> rc_core::CoreResult<Option<String>> {
        lock(&self.model).secrets.get(account)
    }

    fn set(&mut self, _account: &str, _secret: &str) -> rc_core::CoreResult<()> {
        Err(rc_core::CoreError::Config(
            "the research host wallet accessor is read-only".into(),
        ))
    }

    fn delete(&mut self, _account: &str) -> rc_core::CoreResult<()> {
        Err(rc_core::CoreError::Config(
            "the research host wallet accessor is read-only".into(),
        ))
    }

    fn source(&self) -> rc_core::secrets::SecretSource {
        lock(&self.model).secrets.source()
    }

    fn accounts(&self) -> Vec<String> {
        lock(&self.model).secrets.accounts()
    }
}

/// Bridge between the MCP tool calls and the application model.
pub struct HostBridge {
    pub model: SharedModel,
}

static MCP_TRANSFER_WAIT_TIMEOUT: std::sync::Mutex<Option<std::time::Duration>> =
    std::sync::Mutex::new(None);

/// Test-only override for the MCP copy wait deadline so timeout behavior can be exercised without
/// waiting two minutes.
#[cfg(test)]
pub(crate) fn set_mcp_transfer_wait_timeout_for_test(timeout: Option<std::time::Duration>) {
    *MCP_TRANSFER_WAIT_TIMEOUT
        .lock()
        .unwrap_or_else(|p| p.into_inner()) = timeout;
}

fn mcp_transfer_wait_timeout() -> std::time::Duration {
    MCP_TRANSFER_WAIT_TIMEOUT
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .unwrap_or(std::time::Duration::from_secs(120))
}

fn lock(model: &SharedModel) -> std::sync::MutexGuard<'_, Model> {
    model
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl HostBridge {
    fn side(side: rc_agent::PanelSide) -> crate::model::Side {
        match side {
            rc_agent::PanelSide::Left => crate::model::Side::Left,
            rc_agent::PanelSide::Right => crate::model::Side::Right,
        }
    }

    fn panel(model: &Model, side: Option<rc_agent::PanelSide>) -> crate::model::Side {
        match side {
            Some(side) => Self::side(side),
            None => model.focus,
        }
    }
}

fn host_op_result_from_job(
    job: &rc_runtime::file_transfers::FileTransferJob,
) -> rc_agent::HostOpResult {
    let succeeded = |item: &&rc_runtime::file_transfers::FileTransferItem| {
        item.state == rc_runtime::file_transfers::TransferItemState::Succeeded
    };
    let files = job
        .items
        .iter()
        .filter(|item| item.kind != "dir")
        .filter(succeeded)
        .count() as u64;
    let dirs = job
        .items
        .iter()
        .filter(|item| item.kind == "dir")
        .filter(succeeded)
        .count() as u64;
    let bytes = job
        .items
        .iter()
        .filter(|item| item.kind != "dir")
        .filter(succeeded)
        .map(|item| item.size_bytes)
        .sum();
    let skipped = job
        .items
        .iter()
        .filter(|item| item.state == rc_runtime::file_transfers::TransferItemState::Skipped)
        .count() as u64;
    rc_agent::HostOpResult {
        files,
        dirs,
        bytes,
        skipped,
    }
}

impl rc_agent::FileManagerHost for HostBridge {
    fn panels(&self) -> Vec<rc_agent::HostPanel> {
        let model = lock(&self.model);
        [crate::model::Side::Left, crate::model::Side::Right]
            .into_iter()
            .map(|side| {
                let panel = model.panel(side);
                rc_agent::HostPanel {
                    side: match side {
                        crate::model::Side::Left => rc_agent::PanelSide::Left,
                        crate::model::Side::Right => rc_agent::PanelSide::Right,
                    },
                    path: panel.location().display(),
                    active: model.focus == side,
                    view_mode: panel.view_mode.as_str().to_string(),
                    selected: panel.selection.len(),
                    entries: panel.entries().len(),
                }
            })
            .collect()
    }

    fn active_panel(&self) -> rc_agent::HostPanel {
        self.panels()
            .into_iter()
            .find(|p| p.active)
            .unwrap_or_else(|| rc_agent::HostPanel {
                side: rc_agent::PanelSide::Left,
                path: String::new(),
                active: true,
                view_mode: "full".to_string(),
                selected: 0,
                entries: 0,
            })
    }

    fn list_directory(
        &self,
        panel: Option<rc_agent::PanelSide>,
        path: Option<&str>,
    ) -> Result<Vec<rc_core::entry::Entry>, String> {
        let mut model = lock(&self.model);
        let side = Self::panel(&model, panel);
        if let Some(path) = path {
            let location = rc_core::location::Location::parse(path).map_err(|e| e.to_string())?;
            model.open_in(side, location).map_err(|e| e.to_string())?;
        }
        Ok(model.panel(side).entries().to_vec())
    }

    fn open_directory(&self, panel: rc_agent::PanelSide, path: &str) -> Result<(), String> {
        let mut model = lock(&self.model);
        let location = rc_core::location::Location::parse(path).map_err(|e| e.to_string())?;
        model
            .open_in(Self::side(panel), location)
            .map_err(|e| e.to_string())
    }

    fn selection(&self, panel: Option<rc_agent::PanelSide>) -> Result<Vec<String>, String> {
        let model = lock(&self.model);
        let side = Self::panel(&model, panel);
        Ok(model.panel(side).selected_names())
    }

    fn select(
        &self,
        panel: Option<rc_agent::PanelSide>,
        mask: &str,
        mode: rc_agent::SelectMode,
    ) -> Result<usize, String> {
        let mut model = lock(&self.model);
        let side = Self::panel(&model, panel);
        let entries: Vec<rc_core::entry::Entry> = model.panel(side).entries().to_vec();
        let mask_set = rc_core::mask::MaskSet::parse_or_all(mask).map_err(|e| e.to_string())?;
        let count = match mode {
            rc_agent::SelectMode::Set => {
                model.panel_mut(side).selection.clear();
                model
                    .panel_mut(side)
                    .selection
                    .select_by_mask(&entries, &mask_set, true)
            }
            rc_agent::SelectMode::Add => model
                .panel_mut(side)
                .selection
                .select_by_mask(&entries, &mask_set, true),
            rc_agent::SelectMode::Remove => model
                .panel_mut(side)
                .selection
                .deselect_by_mask(&entries, &mask_set, true),
            rc_agent::SelectMode::InvertAll => {
                model.panel_mut(side).selection.invert(&entries, true)
            }
        };
        Ok(count)
    }

    fn copy(
        &self,
        sources: &[String],
        dest: &str,
        move_it: bool,
        overwrite: bool,
    ) -> Result<rc_agent::HostOpResult, String> {
        let state = crate::model::dialogs::TransferDialogState {
            ask_overwrite: false,
            overwrite: if overwrite {
                rc_core::ops::OverwriteMode::Overwrite
            } else {
                rc_core::ops::OverwriteMode::Fail
            },
            ..crate::model::dialogs::TransferDialogState::new(
                move_it,
                sources.to_vec(),
                dest.to_string(),
            )
        };
        let crate::model::file_transfers::PreparedExternalTransfer {
            service,
            owner,
            request,
            now,
        } = {
            let mut model = lock(&self.model);
            model.prepare_external_transfer(&state)?
        };
        let job = service
            .create_job(&owner, request, now)
            .map_err(|error| error.to_string())?;
        let id = job.record.id;
        if !job.record.state.is_terminal() {
            service
                .start_job(&owner, id, now)
                .map_err(|error| error.to_string())?;
        }
        {
            let mut model = lock(&self.model);
            model.note_external_transfer_started();
        }
        let wait_timeout = mcp_transfer_wait_timeout();
        let finished = match service
            .wait_for_job_timeout(id, wait_timeout)
            .map_err(|error| error.to_string())?
        {
            rc_runtime::file_transfers::TransferWaitOutcome::Finished(job) => job,
            rc_runtime::file_transfers::TransferWaitOutcome::TimedOut { job, .. } => {
                // A caller timeout is not proof of failure or cancellation. Keep the job
                // discoverable by its exact id and never resubmit/duplicate it.
                let mut model = lock(&self.model);
                model.note_external_transfer_started();
                return Err(format!(
                    "transfer job #{} is still {} (wait timed out after {}s); it was not stopped, failed or duplicated",
                    id,
                    job.record.state.code(),
                    wait_timeout.as_secs()
                ));
            }
        };
        crate::model::file_transfers::call_transfer_after_wait_hook(id, &finished);
        let outcome = {
            let mut model = lock(&self.model);
            model.finish_external_transfer(id, &finished)
        };
        if !matches!(outcome, crate::model::CommandOutcome::Ok) {
            let message = match outcome {
                crate::model::CommandOutcome::Failed(message) => message,
                _ => "transfer did not complete".to_string(),
            };
            return Err(message);
        }
        Ok(host_op_result_from_job(&finished))
    }

    fn delete(&self, paths: &[String], use_trash: bool) -> Result<rc_agent::HostOpResult, String> {
        let mut model = lock(&self.model);
        let state = crate::model::dialogs::DeleteState::new(paths.to_vec(), !use_trash);
        model.run_delete(&state);
        Ok(rc_agent::HostOpResult {
            files: paths.len() as u64,
            dirs: 0,
            bytes: 0,
            skipped: 0,
        })
    }

    fn create_directory(&self, path: &str) -> Result<(), String> {
        rc_core::ops::create_dir(std::path::Path::new(path)).map_err(|e| e.to_string())
    }

    fn rename(&self, from: &str, to: &str) -> Result<(), String> {
        rc_core::ops::rename(std::path::Path::new(from), std::path::Path::new(to))
            .map_err(|e| e.to_string())
    }

    fn read_text(&self, path: &str, max_bytes: usize) -> Result<String, String> {
        let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
        let slice = &bytes[..bytes.len().min(max_bytes)];
        Ok(String::from_utf8_lossy(slice).to_string())
    }

    fn write_text(&self, path: &str, content: &str) -> Result<u64, String> {
        std::fs::write(path, content.as_bytes()).map_err(|e| e.to_string())?;
        Ok(content.len() as u64)
    }

    fn disk_space(&self, path: &str) -> Result<Option<rc_core::drive::Space>, String> {
        Ok(rc_core::drive::free_space(std::path::Path::new(path)))
    }

    fn search(&self, request: &rc_agent::SearchRequest) -> Result<Vec<String>, String> {
        let mask =
            rc_core::mask::MaskSet::parse_or_all(&request.name_mask).map_err(|e| e.to_string())?;
        let mut results = Vec::new();
        let root = std::path::Path::new(&request.root);
        let mut stack = vec![root.to_path_buf()];
        while let Some(dir) = stack.pop() {
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                if results.len() >= request.max_results {
                    return Ok(results);
                }
                let path = entry.path();
                let name = entry.file_name().to_string_lossy().to_string();
                let is_dir = entry.file_type().map(|t| t.is_dir()).unwrap_or(false);
                if is_dir {
                    if request.recursive {
                        stack.push(path);
                    }
                    continue;
                }
                if !mask.is_match(&name) {
                    continue;
                }
                if let Some(needle) = &request.content {
                    if let Ok(bytes) = std::fs::read(&path) {
                        let text = String::from_utf8_lossy(&bytes);
                        let (haystack, needle_cmp) = if request.case_sensitive {
                            (text.to_string(), needle.clone())
                        } else {
                            (text.to_lowercase(), needle.to_lowercase())
                        };
                        if !haystack.contains(&needle_cmp) {
                            continue;
                        }
                    } else {
                        continue;
                    }
                }
                results.push(path.to_string_lossy().to_string());
            }
        }
        Ok(results)
    }

    fn help_topics(&self) -> Vec<(String, String)> {
        let index = rc_help::HelpIndex::load(&crate::paths::docs_dir());
        match index {
            Ok(index) => index
                .topics()
                .iter()
                .map(|t| {
                    (
                        t.id.clone(),
                        t.title_for("en", "en").unwrap_or(&t.id).to_string(),
                    )
                })
                .collect(),
            Err(_) => Vec::new(),
        }
    }

    fn help_body(&self, topic: &str, language: &str) -> Option<String> {
        let index = rc_help::HelpIndex::load(&crate::paths::docs_dir()).ok()?;
        let document = index.body(topic, language, "en")?;
        Some(rc_help::to_plain_text(&document.blocks))
    }

    fn current_language(&self) -> String {
        lock(&self.model).settings.language.clone()
    }

    fn available_languages(&self) -> Vec<String> {
        rc_i18n::Translator::load_dir(&crate::paths::locales_dir())
            .map(|locales| locales.iter().map(|l| l.code().to_string()).collect())
            .unwrap_or_else(|_| vec!["en".to_string()])
    }
}

impl rc_agent::LanguageHost for HostBridge {
    fn set_language(&self, language: &str) -> Result<(), String> {
        let available = rc_agent::FileManagerHost::available_languages(self);
        if !available.iter().any(|code| code == language) {
            return Err(format!(
                "unknown language {language:?}; available: {}",
                available.join(", ")
            ));
        }
        let mut model = lock(&self.model);
        model.set_language(language);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rc_agent::FileManagerHost;

    fn fixture() -> (tempfile::TempDir, HostBridge) {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), "hello").unwrap();
        std::fs::write(dir.path().join("b.log"), "world").unwrap();
        std::fs::create_dir(dir.path().join("sub")).unwrap();
        let settings = rc_core::config::Settings::default();
        let model = Model::for_test(
            settings,
            rc_core::location::Location::local(dir.path()),
            rc_core::location::Location::local("/tmp"),
        );
        (
            dir,
            HostBridge {
                model: Arc::new(Mutex::new(model)),
            },
        )
    }

    #[test]
    fn panels_and_active_panel_are_reported() {
        let (_dir, host) = fixture();
        let panels = host.panels();
        assert_eq!(panels.len(), 2);
        assert!(panels[0].active);
        assert_eq!(host.active_panel().side, rc_agent::PanelSide::Left);
    }

    #[test]
    fn listing_and_selection_tools_work() {
        let (_dir, host) = fixture();
        let entries = host.list_directory(None, None).unwrap();
        assert!(entries.iter().any(|e| e.name == "a.txt"));
        let selected = host
            .select(None, "*.txt", rc_agent::SelectMode::Set)
            .unwrap();
        assert_eq!(selected, 1);
        assert_eq!(host.selection(None).unwrap(), vec!["a.txt".to_string()]);
    }

    #[test]
    fn mcp_copy_host_reports_real_counts_and_collision_errors() {
        let (dir, host) = fixture();
        let out = dir.path().join("mcp-out");
        std::fs::create_dir_all(&out).unwrap();
        let source = dir.path().join("a.txt").to_string_lossy().to_string();
        let result = host
            .copy(
                std::slice::from_ref(&source),
                &out.to_string_lossy(),
                false,
                false,
            )
            .unwrap();
        assert_eq!(result.files, 1);
        assert_eq!(result.dirs, 0);
        assert_eq!(result.bytes, 5);
        assert_eq!(std::fs::read(out.join("a.txt")).unwrap(), b"hello");
        let error = host
            .copy(
                std::slice::from_ref(&source),
                &out.to_string_lossy(),
                false,
                false,
            )
            .expect_err("collision without overwrite must be reported");
        assert!(!error.is_empty());
        assert_eq!(std::fs::read(out.join("a.txt")).unwrap(), b"hello");
    }

    #[test]
    fn text_read_and_write_round_trip() {
        let (dir, host) = fixture();
        let path = dir.path().join("new.txt").to_string_lossy().to_string();
        let written = host.write_text(&path, "content").unwrap();
        assert_eq!(written, 7);
        assert_eq!(host.read_text(&path, 1024).unwrap(), "content");
        assert_eq!(host.read_text(&path, 3).unwrap(), "con");
    }

    #[test]
    fn search_finds_by_mask_and_content() {
        let (dir, host) = fixture();
        let request = rc_agent::SearchRequest {
            root: dir.path().to_string_lossy().to_string(),
            name_mask: "*.txt".into(),
            content: Some("hell".into()),
            recursive: true,
            case_sensitive: false,
            max_results: 10,
        };
        let results = host.search(&request).unwrap();
        assert_eq!(results.len(), 1);
        assert!(results[0].ends_with("a.txt"));
    }

    #[test]
    fn mkdir_and_rename_work() {
        let (dir, host) = fixture();
        let new_dir = dir.path().join("made");
        host.create_directory(&new_dir.to_string_lossy()).unwrap();
        assert!(new_dir.is_dir());
        let from = dir.path().join("a.txt");
        let to = dir.path().join("c.txt");
        host.rename(&from.to_string_lossy(), &to.to_string_lossy())
            .unwrap();
        assert!(to.exists() && !from.exists());
    }

    #[test]
    fn help_and_language_tools_report_something() {
        let (_dir, host) = fixture();
        assert!(!host.current_language().is_empty());
        assert!(!host.available_languages().is_empty());
        let topics = host.help_topics();
        if crate::paths::docs_dir().is_dir() {
            assert!(!topics.is_empty());
            let (id, _) = topics.first().cloned().unwrap();
            assert!(host.help_body(&id, "en").is_some());
        }
    }

    #[test]
    fn disk_space_is_reported_for_the_root() {
        let (_dir, host) = fixture();
        let space = host.disk_space("/").unwrap();
        assert!(space.map(|s| s.total > 0).unwrap_or(false));
    }

    static MCP_HOOK_TEST_LOCK: Mutex<()> = Mutex::new(());

    struct ResetMcpHooks;

    impl Drop for ResetMcpHooks {
        fn drop(&mut self) {
            crate::model::file_transfers::set_transfer_after_wait_hook_for_test(None);
            rc_runtime::file_transfers::set_cleanup_hook_for_test(None);
            rc_core::ops::set_publication_hook_for_test(None);
            crate::agent_host::set_mcp_transfer_wait_timeout_for_test(None);
        }
    }

    #[test]
    fn mcp_copy_result_is_bound_to_submitted_job_not_highest_id() {
        let _guard = MCP_HOOK_TEST_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _reset = ResetMcpHooks;
        let (dir, host) = fixture();
        let out = dir.path().join("mcp-bound-out");
        std::fs::create_dir_all(&out).unwrap();
        let b_src = dir.path().join("mcp-b-src");
        std::fs::create_dir_all(&b_src).unwrap();
        std::fs::write(b_src.join("one.bin"), vec![b'1'; 20]).unwrap();
        std::fs::write(b_src.join("two.bin"), vec![b'2'; 30]).unwrap();
        std::fs::write(b_src.join("three.bin"), vec![b'3'; 40]).unwrap();
        let b_dest = dir.path().join("mcp-b-dest");
        std::fs::create_dir_all(&b_dest).unwrap();
        let missing_dest = dir.path().join("mcp-missing-dest");
        let service = lock(&host.model).transfer_service().unwrap();
        let owner = lock(&host.model).transfer_owner();
        let fired = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let seen = fired.clone();
        let service_for_hook = service.clone();
        let owner_for_hook = owner.clone();
        let b_src_queued = b_src.clone();
        let b_dest_queued = b_dest.clone();
        let b_src_failed = b_src.join("one.bin");
        let b_dest_failed = missing_dest.clone();
        crate::model::file_transfers::set_transfer_after_wait_hook_for_test(Some(Arc::new(
            move |_id, _finished| {
                if !seen.swap(true, std::sync::atomic::Ordering::SeqCst) {
                    let _ = service_for_hook
                        .create_job(
                            &owner_for_hook,
                            rc_runtime::file_transfers::TransferRequest::new(
                                rc_runtime::file_transfers::TransferKind::Copy,
                                vec![b_src_queued.clone()],
                                b_dest_queued.clone(),
                            ),
                            1_981_400_000,
                        )
                        .unwrap();
                    let _ = service_for_hook
                        .create_job(
                            &owner_for_hook,
                            rc_runtime::file_transfers::TransferRequest::new(
                                rc_runtime::file_transfers::TransferKind::Copy,
                                vec![b_src_failed.clone()],
                                b_dest_failed.clone(),
                            ),
                            1_981_400_001,
                        )
                        .unwrap();
                }
            },
        )));
        let sources = vec![
            dir.path().join("a.txt").to_string_lossy().to_string(),
            dir.path().join("b.log").to_string_lossy().to_string(),
        ];
        let result = host
            .copy(&sources, &out.to_string_lossy(), false, false)
            .expect("MCP copy A succeeds");
        assert!(fired.load(std::sync::atomic::Ordering::SeqCst));
        assert_eq!(result.files, 2, "must report job A's file count");
        assert_eq!(result.dirs, 0);
        assert_eq!(result.bytes, 10, "must report job A's byte count");
        assert_eq!(result.skipped, 0);
    }

    #[test]
    fn mcp_failed_copy_reports_its_own_error_with_later_jobs_present() {
        let _guard = MCP_HOOK_TEST_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _reset = ResetMcpHooks;
        let (dir, host) = fixture();
        let out = dir.path().join("mcp-failed-out");
        std::fs::create_dir_all(&out).unwrap();
        // Pre-create the target so copy A fails with a collision error.
        write_file_bytes(&out.join("a.txt"), b"existing destination");
        let b_src = dir.path().join("mcp-fail-b-src.txt");
        write_file_bytes(&b_src, b"later data");
        let b_dest = dir.path().join("mcp-fail-b-dest");
        std::fs::create_dir_all(&b_dest).unwrap();
        let service = lock(&host.model).transfer_service().unwrap();
        let owner = lock(&host.model).transfer_owner();
        let fired = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let seen = fired.clone();
        let service_for_hook = service.clone();
        let owner_for_hook = owner.clone();
        let b_src = b_src.clone();
        let b_dest = b_dest.clone();
        crate::model::file_transfers::set_transfer_after_wait_hook_for_test(Some(Arc::new(
            move |_id, _finished| {
                if !seen.swap(true, std::sync::atomic::Ordering::SeqCst) {
                    let _ = service_for_hook
                        .create_job(
                            &owner_for_hook,
                            rc_runtime::file_transfers::TransferRequest::new(
                                rc_runtime::file_transfers::TransferKind::Copy,
                                vec![b_src.clone()],
                                b_dest.clone(),
                            ),
                            1_981_400_010,
                        )
                        .unwrap();
                }
            },
        )));
        let sources = vec![dir.path().join("a.txt").to_string_lossy().to_string()];
        let error = host
            .copy(&sources, &out.to_string_lossy(), false, false)
            .expect_err("job A must fail because the destination exists");
        assert!(fired.load(std::sync::atomic::Ordering::SeqCst));
        assert!(
            error.contains("a.txt") || error.contains("exist"),
            "{error}"
        );
        assert_eq!(
            std::fs::read(out.join("a.txt")).unwrap(),
            b"existing destination"
        );
    }

    fn write_file_bytes(path: &std::path::Path, bytes: &[u8]) {
        std::fs::write(path, bytes).unwrap();
    }

    #[test]
    fn mcp_copy_result_survives_failed_model_refresh() {
        let (dir, host) = fixture();
        let out = dir.path().join("mcp-refresh-fail-out");
        std::fs::create_dir_all(&out).unwrap();
        lock(&host.model).set_file_transfers_refresh_fail_for_test(true);
        let sources = vec![
            dir.path().join("a.txt").to_string_lossy().to_string(),
            dir.path().join("b.log").to_string_lossy().to_string(),
        ];
        let result = host
            .copy(&sources, &out.to_string_lossy(), false, false)
            .expect("exact finished job is returned even when display refresh fails");
        assert_eq!(result.files, 2);
        assert_eq!(result.bytes, 10);
    }

    #[test]
    fn mcp_copy_releases_model_lock_during_wait_and_can_be_cancelled() {
        let _guard = MCP_HOOK_TEST_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _reset = ResetMcpHooks;
        let (dir, host) = fixture();
        let source_root = dir.path().join("mcp-lock-src");
        std::fs::create_dir_all(&source_root).unwrap();
        std::fs::write(source_root.join("one.txt"), b"lock-data").unwrap();
        let dest = dir.path().join("mcp-lock-dest");
        std::fs::create_dir_all(&dest).unwrap();
        let entered = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
        let release = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
        let fired = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let hook_root = source_root.clone();
        let hook_entered = entered.clone();
        let hook_release = release.clone();
        let hook_fired = fired.clone();
        rc_runtime::file_transfers::set_cleanup_hook_for_test(Some(Arc::new(move |path| {
            if path.starts_with(&hook_root)
                && !hook_fired.swap(true, std::sync::atomic::Ordering::SeqCst)
            {
                let (lock, cv) = &*hook_entered;
                *lock.lock().unwrap_or_else(|p| p.into_inner()) = true;
                cv.notify_all();
                let (lock, cv) = &*hook_release;
                let mut released = lock.lock().unwrap_or_else(|p| p.into_inner());
                while !*released {
                    released = cv.wait(released).unwrap_or_else(|p| p.into_inner());
                }
            }
        })));
        let service = lock(&host.model).transfer_service().unwrap();
        let owner = lock(&host.model).transfer_owner();
        let host_for_thread = HostBridge {
            model: host.model.clone(),
        };
        let source_string = source_root.to_string_lossy().to_string();
        let dest_string = dest.to_string_lossy().to_string();
        let handle = std::thread::spawn(move || {
            host_for_thread.copy(&[source_string], &dest_string, true, false)
        });
        {
            let (lock, cv) = &*entered;
            let mut seen = lock.lock().unwrap_or_else(|p| p.into_inner());
            while !*seen {
                seen = cv.wait(seen).unwrap_or_else(|p| p.into_inner());
            }
        }
        let jobs = service.list_jobs(&owner).unwrap();
        let running_id = jobs
            .iter()
            .find(|job| job.record.state == rc_runtime::file_transfers::TransferJobState::Running)
            .expect("job is running at cleanup barrier")
            .record
            .id;
        let lock_result = host.model.try_lock();
        let lock_available = lock_result.is_ok();
        if let Ok(mut model) = lock_result {
            assert!(model.cancel_transfer(running_id));
        }
        {
            let (lock, cv) = &*release;
            *lock.lock().unwrap_or_else(|p| p.into_inner()) = true;
            cv.notify_all();
        }
        let outcome = handle.join().unwrap();
        assert!(
            lock_available,
            "MCP copy must not hold the shared model lock while waiting"
        );
        assert!(fired.load(std::sync::atomic::Ordering::SeqCst));
        assert!(outcome.is_err(), "cancelled MCP move must report failure");
        assert!(
            source_root.join("one.txt").exists(),
            "cancelled cleanup keeps the source entry"
        );
    }

    #[test]
    fn mcp_copy_timeout_keeps_job_discoverable_without_duplicate_or_failure() {
        use rc_core::ops::PublicationPoint;
        let _guard = MCP_HOOK_TEST_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _reset = ResetMcpHooks;
        let (dir, host) = fixture();
        let service = lock(&host.model).transfer_service().unwrap();
        let owner = lock(&host.model).transfer_owner();
        service.set_dispatch_limits_for_test(1, 1);
        let block_src = dir.path().join("mcp-block.bin");
        write_file_bytes(&block_src, b"blocker");
        let block_dest = dir.path().join("mcp-block-dest");
        std::fs::create_dir_all(&block_dest).unwrap();
        let mut request = rc_runtime::file_transfers::TransferRequest::new(
            rc_runtime::file_transfers::TransferKind::Copy,
            vec![block_src],
            block_dest.clone(),
        );
        request.options.max_attempts = 1;
        let blocker = service
            .create_job(&owner, request, 1_984_000_000)
            .unwrap()
            .id();
        let gate = Arc::new((Mutex::new((false, false)), std::sync::Condvar::new()));
        let gate_hook = gate.clone();
        let target = block_dest.join("mcp-block.bin");
        rc_core::ops::set_publication_hook_for_test(Some(Arc::new(move |point, path| {
            if point == PublicationPoint::AfterFinalExistenceCheck && path == target.as_path() {
                let (lock, cv) = &*gate_hook;
                let mut state = lock.lock().unwrap_or_else(|p| p.into_inner());
                state.0 = true;
                cv.notify_all();
                while !state.1 {
                    let (guard, _) = cv
                        .wait_timeout(state, std::time::Duration::from_millis(100))
                        .unwrap_or_else(|p| p.into_inner());
                    state = guard;
                }
            }
        })));
        service.start_job(&owner, blocker, 1_984_000_001).unwrap();
        {
            let (lock, cv) = &*gate;
            let mut state = lock.lock().unwrap_or_else(|p| p.into_inner());
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while !state.0 && std::time::Instant::now() < deadline {
                let (guard, _) = cv
                    .wait_timeout(state, std::time::Duration::from_millis(50))
                    .unwrap_or_else(|p| p.into_inner());
                state = guard;
            }
            assert!(state.0, "blocker reached publication barrier");
        }
        set_mcp_transfer_wait_timeout_for_test(Some(std::time::Duration::from_millis(150)));
        let doc_src = dir.path().join("mcp-doc.txt");
        write_file_bytes(&doc_src, b"urgent-doc");
        let out = dir.path().join("mcp-timeout-out");
        std::fs::create_dir_all(&out).unwrap();
        let out_string = out.to_string_lossy().to_string();
        let doc_string = doc_src.to_string_lossy().to_string();
        let host_for_thread = HostBridge {
            model: host.model.clone(),
        };
        let handle = std::thread::spawn(move || {
            host_for_thread.copy(&[doc_string], &out_string, false, false)
        });
        // Wait until the queued MCP job exists, then prove the model lock is free while it waits.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let lock_available = loop {
            if service
                .list_jobs(&owner)
                .map(|jobs| jobs.len())
                .unwrap_or(0)
                >= 2
                && let Ok(mut model) = host.model.try_lock()
            {
                model.poll_transfers();
                break true;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "MCP job should be queued behind blocker"
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
        };
        let outcome = handle.join().unwrap();
        assert!(
            lock_available,
            "waiting MCP copy must not hold the shared model lock"
        );
        let error = outcome.expect_err("queued copy times out without claiming success");
        assert!(error.contains("transfer job #"), "{error}");
        assert!(error.contains("not stopped"), "{error}");
        let jobs = service.list_jobs(&owner).unwrap();
        assert_eq!(jobs.len(), 2, "timeout must not duplicate or fail the job");
        let doc_job = jobs
            .iter()
            .find(|job| job.record.id != blocker)
            .expect("doc job");
        assert_eq!(
            doc_job.record.state,
            rc_runtime::file_transfers::TransferJobState::Queued
        );
        assert!(doc_job.record.submitted);
        assert!(!out.join("mcp-doc.txt").exists());
        {
            let (lock, cv) = &*gate;
            lock.lock().unwrap_or_else(|p| p.into_inner()).1 = true;
            cv.notify_all();
        }
        let finished = service.wait_for_job(doc_job.record.id).unwrap();
        assert_eq!(
            finished.record.state,
            rc_runtime::file_transfers::TransferJobState::Completed
        );
        assert_eq!(
            std::fs::read(out.join("mcp-doc.txt")).unwrap(),
            b"urgent-doc"
        );
        assert_eq!(service.list_jobs(&owner).unwrap().len(), 2);
    }

    #[test]
    fn concurrent_gui_and_mcp_submissions_report_correct_counts_per_job() {
        use crate::model::dialogs::TransferDialogState;
        use rc_core::ops::OverwriteMode;
        let _guard = MCP_HOOK_TEST_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _reset = ResetMcpHooks;
        let (dir, host) = fixture();
        let service = lock(&host.model).transfer_service().unwrap();
        let owner = lock(&host.model).transfer_owner();
        service.set_dispatch_limits_for_test(2, 1);
        let out = dir.path().join("mcp-gui-out");
        std::fs::create_dir_all(&out).unwrap();
        let state = {
            let mut model = lock(&host.model);
            model.left.selection.set(["a.txt"]);
            let destination = out.to_string_lossy().to_string();
            TransferDialogState {
                ask_overwrite: false,
                background: true,
                overwrite: OverwriteMode::Overwrite,
                ..TransferDialogState::new(false, model.selected_paths(), destination)
            }
        };
        {
            let mut model = lock(&host.model);
            assert!(model.start_transfer_async(&state, false));
        }
        let mcp_source = dir.path().join("b.log").to_string_lossy().to_string();
        let out_string = out.to_string_lossy().to_string();
        let host_for_thread = HostBridge {
            model: host.model.clone(),
        };
        let handle = std::thread::spawn(move || {
            host_for_thread.copy(&[mcp_source], &out_string, false, false)
        });
        let mcp_result = handle.join().unwrap().expect("MCP copy succeeds");
        assert_eq!(mcp_result.files, 1);
        assert_eq!(mcp_result.bytes, 5);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
        loop {
            let (pending, busy) = {
                let mut model = lock(&host.model);
                model.poll_transfers();
                (model.has_pending_transfer_plans(), model.is_busy())
            };
            if !pending && !busy && out.join("a.txt").exists() {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "GUI job should finish"
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(std::fs::read(out.join("a.txt")).unwrap(), b"hello");
        assert_eq!(std::fs::read(out.join("b.log")).unwrap(), b"world");
        let jobs = service.list_jobs(&owner).unwrap();
        assert_eq!(jobs.len(), 2);
        for job in &jobs {
            assert_eq!(
                job.record.state,
                rc_runtime::file_transfers::TransferJobState::Completed
            );
            assert_eq!(job.succeeded_items, 1);
            let source = job.items[0]
                .source_path
                .file_name()
                .unwrap()
                .to_string_lossy();
            let expected = if source == "a.txt" {
                b"hello"
            } else {
                b"world"
            };
            assert_eq!(job.bytes_done, expected.len() as u64);
            assert_eq!(job.failed_items, 0);
        }
    }
}

#[cfg(test)]
mod language_tests {
    use super::*;
    use rc_agent::LanguageHost;

    fn host() -> HostBridge {
        let settings = rc_core::config::Settings::default();
        let model = Model::for_test(
            settings,
            rc_core::location::Location::local("/tmp"),
            rc_core::location::Location::local("/tmp"),
        );
        HostBridge {
            model: Arc::new(Mutex::new(model)),
        }
    }

    #[test]
    fn known_languages_can_be_switched() {
        let host = host();
        let available = rc_agent::FileManagerHost::available_languages(&host);
        assert!(
            available.contains(&"en".to_string()),
            "available: {available:?}"
        );
        assert!(host.set_language("en").is_ok());
        assert_eq!(rc_agent::FileManagerHost::current_language(&host), "en");
    }

    #[test]
    fn unknown_languages_are_rejected_with_the_list() {
        let host = host();
        let error = host.set_language("klingon").unwrap_err();
        assert!(error.contains("klingon"), "error: {error}");
        assert!(error.contains("available"), "error: {error}");
    }

    #[test]
    fn the_server_publishes_the_language_tool_when_the_host_supports_it() {
        let host = Arc::new(host());
        let config = rc_agent::ServerConfig {
            name: "t".into(),
            version: "0".into(),
            ..Default::default()
        };
        let without = rc_agent::McpServer::new(host.clone(), config.clone());
        let with = rc_agent::McpServer::new(host.clone(), config).with_language_host(host);
        let names_without: Vec<String> = without.tools().into_iter().map(|t| t.name).collect();
        let names_with: Vec<String> = with.tools().into_iter().map(|t| t.name).collect();
        assert!(!names_without.contains(&"set_language".to_string()));
        assert!(
            names_with.contains(&"set_language".to_string()),
            "tools: {names_with:?}"
        );
        assert_eq!(names_with.len(), names_without.len() + 1);
    }
}

/// The Git capability as the MCP server sees it.
///
/// Every mutating call goes through [`Model::evaluate`], so the agent gets the same three
/// answers a human would: allowed, refused with a reason, or "the user must approve this
/// first". Nothing here widens the policy to make a tool convenient.
impl rc_agent::GitHost for HostBridge {
    fn git_status(&self, path: &str) -> Result<Vec<rc_agent::HostGitFile>, String> {
        let repo = open_repo(path)?;
        let status = repo.status().map_err(|error| error.to_string())?;
        let mut files: Vec<rc_agent::HostGitFile> = status
            .entries
            .iter()
            .map(|(path, entry)| rc_agent::HostGitFile {
                path: path.clone(),
                codes: entry.codes(),
                state: describe_status(*entry),
            })
            .collect();
        files.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(files)
    }

    fn git_log(&self, path: &str, limit: usize) -> Result<Vec<(String, String, String)>, String> {
        let repo = open_repo(path)?;
        Ok(repo
            .commits(limit.clamp(1, 200))
            .into_iter()
            .map(|commit| (commit.short, commit.summary, commit.author))
            .collect())
    }

    fn git_branches(&self, path: &str) -> Result<(Vec<String>, String), String> {
        let repo = open_repo(path)?;
        let branches: Vec<String> = repo.branches().into_iter().map(|b| b.name).collect();
        Ok((branches, repo.head_branch().unwrap_or_default()))
    }

    fn git_stage(&self, path: &str, files: &[String]) -> Result<usize, String> {
        let repo = open_repo(path)?;
        let root = repo.root().to_path_buf();
        let mut model = lock(&self.model);
        for file in files {
            model.evaluate(&rc_core::policy::Request {
                operation: rc_core::policy::Operation::Write,
                resource: Some(root.join(file)),
                destination: Some(rc_core::policy::Destination::Local(root.join(file))),
                origin: "agent".to_string(),
            })?;
        }
        repo.stage_paths(files).map_err(|error| error.to_string())
    }

    fn git_commit(&self, path: &str, message: &str, files: &[String]) -> Result<String, String> {
        let repo = open_repo(path)?;
        let root = repo.root().to_path_buf();
        let mut model = lock(&self.model);
        // Committing is a change to the repository, so it asks like any other write.
        model.evaluate(&rc_core::policy::Request {
            operation: rc_core::policy::Operation::Write,
            resource: Some(root.clone()),
            destination: Some(rc_core::policy::Destination::Local(root.clone())),
            origin: "agent".to_string(),
        })?;
        let paths: Vec<String> = if files.is_empty() {
            repo.status()
                .map_err(|error| error.to_string())?
                .entries
                .into_iter()
                .map(|(path, _)| path)
                .collect()
        } else {
            files.to_vec()
        };
        if !paths.is_empty() {
            repo.stage_paths(&paths)
                .map_err(|error| error.to_string())?;
        }
        let identity = model
            .git_identity()
            .map(|id| (id.name.clone(), id.email.clone()));
        let commit = repo
            .commit_staged(
                message,
                identity
                    .as_ref()
                    .map(|(name, email)| (name.as_str(), email.as_str())),
            )
            .map_err(|error| error.to_string())?;
        Ok(commit.short)
    }

    fn git_checkout(&self, path: &str, branch: &str) -> Result<(), String> {
        let repo = open_repo(path)?;
        let root = repo.root().to_path_buf();
        let mut model = lock(&self.model);
        model.evaluate(&rc_core::policy::Request {
            operation: rc_core::policy::Operation::Write,
            resource: Some(root),
            destination: None,
            origin: "agent".to_string(),
        })?;
        repo.checkout_branch(branch, false)
            .map_err(|error| error.to_string())
    }

    fn git_pull(&self, path: &str) -> Result<usize, String> {
        let repo = open_repo(path)?;
        let root = repo.root().to_path_buf();
        let mut model = lock(&self.model);
        model.evaluate(&rc_core::policy::Request {
            operation: rc_core::policy::Operation::Network,
            resource: Some(root),
            destination: None,
            origin: "agent".to_string(),
        })?;
        let remote = repo
            .remotes()
            .into_iter()
            .next()
            .ok_or_else(|| "this repository has no remote".to_string())?;
        repo.fetch(&remote, None)
            .map_err(|error| error.to_string())?;
        repo.pull_fast_forward().map_err(|error| error.to_string())
    }

    fn git_push(&self, path: &str) -> Result<(), String> {
        let repo = open_repo(path)?;
        let root = repo.root().to_path_buf();
        let mut model = lock(&self.model);
        // Publishing is the one operation that always needs its own approval.
        model.evaluate(&rc_core::policy::Request {
            operation: rc_core::policy::Operation::Publish,
            resource: Some(root),
            destination: None,
            origin: "agent".to_string(),
        })?;
        let request = repo.push_request().map_err(|error| error.to_string())?;
        repo.push(&request, None).map_err(|error| error.to_string())
    }
}

/// Open the repository containing `path`.
fn open_repo(path: &str) -> Result<rc_git::GitRepo, String> {
    rc_git::GitRepo::open(path).map_err(|error| error.to_string())
}

/// A short human-readable state for a status entry.
fn describe_status(entry: rc_git::StatusEntry) -> String {
    match (entry.staged, entry.unstaged) {
        (Some(staged), Some(unstaged)) => format!("{staged:?} (staged) + {unstaged:?}"),
        (Some(staged), None) => format!("{staged:?} (staged)"),
        (None, Some(unstaged)) => format!("{unstaged:?}"),
        (None, None) => "clean".to_string(),
    }
}

#[cfg(test)]
mod git_host_tests {
    use super::*;
    use rc_core::config::Settings;
    use rc_core::location::Location;

    /// A bridge over a model whose policy grants the temporary directory.
    fn bridge(dir: &std::path::Path, profile: &str) -> (HostBridge, std::path::PathBuf) {
        let root = dir.join("repo");
        std::fs::create_dir_all(&root).unwrap();
        let mut options = git2::RepositoryInitOptions::new();
        options.initial_head("main");
        let repo = git2::Repository::init_opts(&root, &options).unwrap();
        {
            let mut config = repo.config().unwrap();
            config.set_str("user.name", "Test").unwrap();
            config.set_str("user.email", "t@example.com").unwrap();
        }
        std::fs::write(root.join("code.rs"), "fn main() {}\n").unwrap();
        let mut index = repo.index().unwrap();
        index
            .add_all(["*"].iter(), git2::IndexAddOption::DEFAULT, None)
            .unwrap();
        index.write().unwrap();
        let tree_id = index.write_tree().unwrap();
        let tree = repo.find_tree(tree_id).unwrap();
        let signature = git2::Signature::now("Test", "t@example.com").unwrap();
        repo.commit(Some("HEAD"), &signature, &signature, "first", &tree, &[])
            .unwrap();

        let mut model = Model::for_test(
            Settings::default(),
            Location::local(&root),
            Location::local(&root),
        );
        model.config_dir_override = Some(dir.to_path_buf());
        model.set_audit(rc_core::audit::AuditLog::new(dir.join("audit.log"), true));
        model.settings.agent.profile = profile.to_string();
        model.settings.agent.sandbox_roots = vec![root.to_string_lossy().to_string()];
        model.refresh_policy();
        let bridge = HostBridge {
            model: Arc::new(Mutex::new(model)),
        };
        (bridge, root)
    }

    #[test]
    fn the_read_tools_work_without_any_grant() {
        let dir = tempfile::tempdir().unwrap();
        let (bridge, root) = bridge(dir.path(), "sandbox");
        let path = root.to_string_lossy().to_string();
        let branches = rc_agent::GitHost::git_branches(&bridge, &path).unwrap();
        assert_eq!(branches.1, "main");
        let log = rc_agent::GitHost::git_log(&bridge, &path, 5).unwrap();
        assert_eq!(log[0].1, "first");
        // A clean tree reports no changes.
        assert!(
            rc_agent::GitHost::git_status(&bridge, &path)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn a_commit_inside_the_sandbox_goes_through_the_policy_and_the_audit() {
        let dir = tempfile::tempdir().unwrap();
        let (bridge, root) = bridge(dir.path(), "sandbox");
        let path = root.to_string_lossy().to_string();
        std::fs::write(root.join("code.rs"), "fn main() { changed }\n").unwrap();
        let id =
            rc_agent::GitHost::git_commit(&bridge, &path, "agent edit", &["code.rs".to_string()])
                .expect("the sandbox grant covers the write");
        assert_eq!(id.len(), 8);
        let model = lock(&bridge.model);
        let events = model.audit().read();
        assert!(
            events
                .iter()
                .any(|event| event.verdict == rc_core::audit::Verdict::Allowed)
        );
        assert!(model.audit_state().is_intact());
    }

    #[test]
    fn a_commit_outside_the_granted_folder_is_refused_with_a_reason() {
        let dir = tempfile::tempdir().unwrap();
        let (bridge, root) = bridge(dir.path(), "sandbox");
        // Narrow the sandbox to something else, so the repository is not covered.
        {
            let mut model = lock(&bridge.model);
            model.settings.agent.sandbox_roots =
                vec![dir.path().join("elsewhere").to_string_lossy().to_string()];
            model.refresh_policy();
        }
        std::fs::write(root.join("code.rs"), "fn main() { changed }\n").unwrap();
        let error = rc_agent::GitHost::git_commit(
            &bridge,
            &root.to_string_lossy(),
            "should not happen",
            &["code.rs".to_string()],
        )
        .unwrap_err();
        assert!(
            error.contains("grant") || error.contains("covers"),
            "the refusal explains itself: {error}"
        );
    }

    #[test]
    fn pushing_always_asks_for_an_approval_and_never_runs_silently() {
        let dir = tempfile::tempdir().unwrap();
        let (bridge, root) = bridge(dir.path(), "privileged");
        let error = rc_agent::GitHost::git_push(&bridge, &root.to_string_lossy()).unwrap_err();
        assert!(error.contains("approval"), "{error}");
        // And the attempt is in the audit trail.
        let model = lock(&bridge.model);
        assert!(
            model
                .audit()
                .read()
                .iter()
                .any(|event| event.operation == "publish"),
            "the publish attempt was recorded"
        );
    }
}
