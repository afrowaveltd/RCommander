//! Desktop Hugging Face model storage management (HF.3 UI bridge).

use crate::model::dir_picker::{DirPickerOutcome, DirPickerTarget};
use crate::model::{CommandOutcome, Model};
use rc_huggingface::library::{
    LibraryError, LocalStorageConfig, OnboardingSummary, ScannedFile, onboarding_summary,
    scan_existing_store_read_only,
};
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HfStorageMode {
    Simple,
    Advanced,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HfLibraryView {
    pub name: String,
    pub root: String,
    pub library_id: String,
    pub default: bool,
    pub available: bool,
    pub free_bytes: Option<u64>,
    pub total_bytes: Option<u64>,
    pub models: Vec<ScannedFile>,
    pub models_bytes: u64,
}

#[derive(Clone, Debug, Default)]
pub struct HfStorageUi {
    pub loaded: bool,
    pub mode: Option<HfStorageMode>,
    pub name_input: String,
    pub path_input: String,
    pub reattach_name: String,
    pub reattach_path: String,
    pub message: Option<String>,
    pub error: Option<String>,
    pub views: Vec<HfLibraryView>,
    pub external: Option<HfLibraryView>,
    pub scanned: bool,
}

/// Local profile file for named model libraries (absolute paths stay local).
pub fn config_path(config_dir: &Path) -> PathBuf {
    config_dir.join("hf_storage.json")
}

impl Model {
    pub fn hf_storage_config_path(&self) -> PathBuf {
        config_path(&self.config_dir())
    }

    pub fn hf_storage_load(&mut self) -> Result<LocalStorageConfig, String> {
        if !self.hf_storage.loaded {
            self.hf_storage_mode = Some(
                self.hf_storage_mode
                    .unwrap_or(crate::model::hf_storage::HfStorageMode::Simple),
            );
            self.hf_storage.loaded = true;
        }
        LocalStorageConfig::load(&self.hf_storage_config_path())
            .map_err(|error| library_error_key(&error).to_string())
    }

    fn save_hf_storage(&mut self, config: &LocalStorageConfig) -> Result<(), String> {
        config
            .save(&self.hf_storage_config_path())
            .map_err(|error| library_error_key(&error).to_string())
    }

    pub fn hf_storage_summary(&mut self) -> Result<OnboardingSummary, String> {
        let config = self.hf_storage_load()?;
        Ok(onboarding_summary(&config))
    }

    /// Create the profile-default library after explicit owner confirmation.
    pub fn hf_storage_create_default(&mut self) -> Result<String, String> {
        let mut config = self.hf_storage_load()?;
        let root = self.config_dir().join("models");
        std::fs::create_dir_all(&root).map_err(|_| "hf.storage.err.unavailable".to_string())?;
        let id = config
            .attach("default", &root, None, true)
            .map_err(|error| library_error_key(&error).to_string())?;
        self.save_hf_storage(&config)?;
        self.hf_storage.message = Some("hf.storage.status.created".into());
        Ok(id.0)
    }

    /// Attach or initialize a named root. `create` is true only when the owner
    /// explicitly asked to create a new library at the chosen folder.
    pub fn hf_storage_attach(
        &mut self,
        name: &str,
        path: &str,
        create: bool,
    ) -> Result<String, String> {
        let name = name.trim();
        let path = path.trim();
        if name.is_empty() || path.is_empty() {
            return Err("hf.storage.err.input".into());
        }
        let mut config = self.hf_storage_load()?;
        let fingerprint = std::fs::canonicalize(Path::new(path))
            .ok()
            .and_then(|canonical| rc_core::drive::volume_identity(&canonical));
        let id = config
            .attach(name, Path::new(path), fingerprint, create)
            .map_err(|error| library_error_key(&error).to_string())?;
        self.save_hf_storage(&config)?;
        self.hf_storage.message = Some(
            if create {
                "hf.storage.status.created"
            } else {
                "hf.storage.status.attached"
            }
            .into(),
        );
        Ok(id.0)
    }

    /// Reattach an existing physical library (after reinstall or a changed mount).
    pub fn hf_storage_reattach(&mut self, name: &str, path: &str) -> Result<String, String> {
        let name = name.trim();
        let path = path.trim();
        if name.is_empty() || path.is_empty() {
            return Err("hf.storage.err.input".into());
        }
        let mut config = self.hf_storage_load()?;
        let id = config
            .reattach(name, Path::new(path), None, None)
            .map_err(|error| library_error_key(&error).to_string())?;
        self.save_hf_storage(&config)?;
        self.hf_storage.message = Some("hf.storage.status.reattached".into());
        Ok(id.0)
    }

    pub fn hf_storage_set_default(&mut self, name: &str) -> Result<(), String> {
        let mut config = self.hf_storage_load()?;
        if !config.libraries.iter().any(|library| library.name == name) {
            return Err("hf.storage.err.unknown".into());
        }
        config.default_library = Some(name.to_string());
        self.save_hf_storage(&config)
    }

    /// Remove a root from this profile only; model files on disk are never deleted.
    pub fn hf_storage_forget(&mut self, name: &str) -> Result<(), String> {
        let mut config = self.hf_storage_load()?;
        let before = config.libraries.len();
        config.libraries.retain(|library| library.name != name);
        if config.libraries.len() == before {
            return Err("hf.storage.err.unknown".into());
        }
        if config.default_library.as_deref() == Some(name) {
            config.default_library = config.libraries.first().map(|l| l.name.clone());
        }
        self.save_hf_storage(&config)
    }

    /// Build the view with real free-space readings and read-only detection of
    /// existing GGUF files and the machine's Ollama store (never modified).
    pub fn hf_storage_libraries(
        &mut self,
    ) -> Result<(Vec<HfLibraryView>, Option<HfLibraryView>), String> {
        let config = self.hf_storage_load()?;
        let libraries = config
            .libraries
            .iter()
            .map(|library| {
                let available = library.root.is_dir();
                let space = available
                    .then(|| rc_core::drive::free_space(&library.root))
                    .flatten();
                let models = if available {
                    scan_existing_store_read_only(&library.root, ".gguf").unwrap_or_default()
                } else {
                    Vec::new()
                };
                HfLibraryView {
                    name: library.name.clone(),
                    root: library.root.to_string_lossy().to_string(),
                    library_id: library.library_id.0.clone(),
                    default: config.default_library.as_deref() == Some(library.name.as_str()),
                    available,
                    free_bytes: space.map(|s| s.available),
                    total_bytes: space.map(|s| s.total),
                    models_bytes: models.iter().map(|m| m.size).sum(),
                    models,
                }
            })
            .collect();
        let ollama_root = std::env::var_os("OLLAMA_MODELS")
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".ollama/models"))
            });
        let external = ollama_root.and_then(|root| {
            let models = scan_existing_store_read_only(&root, ".gguf").ok()?;
            if models.is_empty() {
                return None;
            }
            Some(HfLibraryView {
                name: "Ollama (read-only)".into(),
                root: root.to_string_lossy().to_string(),
                library_id: String::new(),
                default: false,
                available: true,
                free_bytes: None,
                total_bytes: None,
                models_bytes: models.iter().map(|m| m.size).sum(),
                models,
            })
        });
        Ok((libraries, external))
    }

    pub fn hf_storage_dismiss(&mut self) {
        self.show_hf_storage = false;
        self.hf_storage.message = None;
        self.hf_storage.error = None;
    }

    /// Open the storage management window (also used by Model Library button).
    pub fn open_hf_storage(&mut self) {
        self.show_hf_storage = true;
        self.hf_storage.loaded = true;
        self.hf_storage.error = None;
        self.hf_storage_refresh();
    }

    /// Open the shared directory picker for the chosen field.
    pub fn hf_storage_browse(&mut self, reattach: bool) {
        let current = if reattach {
            &self.hf_storage.reattach_path
        } else {
            &self.hf_storage.path_input
        };
        let start = PathBuf::from(current.trim());
        let target = if reattach {
            DirPickerTarget::HfStorageReattach
        } else {
            DirPickerTarget::HfStorageAdd
        };
        self.dir_picker_open(&start, target);
    }

    /// Apply a picker decision to the field it was opened for.
    pub fn hf_storage_apply_picker_outcome(&mut self, outcome: DirPickerOutcome) -> bool {
        match outcome {
            DirPickerOutcome::Chosen { target, path } => {
                let text = rc_core::dir_picker::display_path(&path);
                match target {
                    DirPickerTarget::HfStorageAdd => self.hf_storage.path_input = text,
                    DirPickerTarget::HfStorageReattach => self.hf_storage.reattach_path = text,
                    DirPickerTarget::RuntimePackage
                    | DirPickerTarget::BootstrapStorage
                    | DirPickerTarget::SetupLocalMaxxerModels => {
                        return false;
                    }
                }
                true
            }
            DirPickerOutcome::Cancelled { .. } => false,
        }
    }

    /// Refresh cached storage readings only on explicit open/action/rescan, never
    /// during ordinary rendering (no disk scan or free-space probe per frame).
    pub fn hf_storage_refresh(&mut self) {
        match self.hf_storage_libraries() {
            Ok((views, external)) => {
                self.hf_storage.views = views;
                self.hf_storage.external = external;
                self.hf_storage.scanned = true;
            }
            Err(error) => {
                self.hf_storage.error = Some(error);
                self.hf_storage.scanned = true;
            }
        }
    }
}

pub fn library_error_key(error: &LibraryError) -> &'static str {
    match error {
        LibraryError::VolumeUnavailable => "hf.storage.err.unavailable",
        LibraryError::InvalidIdentity | LibraryError::IdentityMismatch => "hf.storage.err.identity",
        LibraryError::InvalidDescriptor(_) => "hf.storage.err.descriptor",
        LibraryError::DuplicateIdentity => "hf.storage.err.duplicate",
        LibraryError::VolumeChanged => "hf.storage.err.volume",
        LibraryError::ReadOnly => "hf.storage.err.readonly",
        LibraryError::NoLibrary => "hf.storage.err.none",
        LibraryError::DuplicateName => "hf.storage.err.name",
        LibraryError::InsufficientSpace { .. } => "hf.storage.err.space",
        LibraryError::UnsafePath => "hf.storage.err.path",
        LibraryError::CaseCollision(_) => "hf.storage.err.collision",
        LibraryError::ConfigIo => "hf.storage.err.io",
    }
}

/// Handle one command outcome from the storage window without blocking rendering.
pub fn report_storage_result(model: &mut Model, result: Result<(), String>) -> CommandOutcome {
    match result {
        Ok(()) => CommandOutcome::Ok,
        Err(key) => {
            model.hf_storage.error = Some(key.clone());
            CommandOutcome::Failed(key)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rc_core::config::Settings;
    use rc_core::location::Location;

    fn model(config: &Path, home: &Path) -> Model {
        let mut model = Model::for_test(
            Settings::default(),
            Location::local(home),
            Location::local(home),
        );
        model.config_dir_override = Some(config.to_path_buf());
        model
    }

    #[test]
    fn default_library_is_explicit_persisted_and_survives_restart_without_writes_to_native_store() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("cfg");
        let mut app = model(&cfg, dir.path());
        assert!(app.hf_storage_libraries().unwrap().0.is_empty());
        let id = app.hf_storage_create_default().unwrap();
        assert!(rc_huggingface::library::LibraryId::parse(&id).is_ok());
        assert!(
            cfg.join("models")
                .join(rc_huggingface::library::DESCRIPTOR_NAME)
                .is_file()
        );
        assert!(app.hf_storage_config_path().is_file());
        let libs = app.hf_storage_libraries().unwrap().0;
        assert_eq!(libs.len(), 1);
        assert!(libs[0].default && libs[0].available);
        assert!(libs[0].free_bytes.is_some());
        // Restart over same profile.
        let mut restarted = model(&cfg, dir.path());
        let libs = restarted.hf_storage_libraries().unwrap().0;
        assert_eq!(libs.len(), 1);
        assert_eq!(libs[0].library_id, id);
        let summary = restarted.hf_storage_summary().unwrap();
        assert_eq!(summary.default_library.as_deref(), Some("default"));
        assert!(summary.estimated_size_note.contains("hundreds of GB"));
    }

    #[test]
    fn multiple_named_roots_default_switch_reattach_and_existing_models_detected() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("cfg");
        let shared = dir.path().join("shared-models");
        std::fs::create_dir_all(&shared).unwrap();
        // Simulate shared library created previously on another OS install.
        let descriptor = rc_huggingface::library::initialize_library(&shared, "shared").unwrap();
        std::fs::create_dir_all(shared.join("Q8_0")).unwrap();
        std::fs::write(shared.join("Q8_0/model-Q8_0.gguf"), b"gguf-bytes").unwrap();

        let mut app = model(&cfg, dir.path());
        app.hf_storage_create_default().unwrap();
        let other = dir.path().join("other-models");
        std::fs::create_dir_all(&other).unwrap();
        app.hf_storage_attach("other", other.to_str().unwrap(), true)
            .unwrap();
        let libs = app.hf_storage_libraries().unwrap().0;
        assert_eq!(libs.len(), 2);
        app.hf_storage_set_default("other").unwrap();
        app.hf_storage_reattach("shared", shared.to_str().unwrap())
            .unwrap();
        let libs = app.hf_storage_libraries().unwrap().0;
        let shared_view = libs.iter().find(|l| l.name == "shared").unwrap();
        assert_eq!(shared_view.library_id, descriptor.library_id.0);
        assert_eq!(shared_view.models.len(), 1);
        assert_eq!(shared_view.models_bytes, 10);
        // Forgetting the root removes only the profile entry.
        app.hf_storage_forget("shared").unwrap();
        assert!(shared.join("Q8_0/model-Q8_0.gguf").exists());
        assert!(
            shared
                .join(rc_huggingface::library::DESCRIPTOR_NAME)
                .exists()
        );
        // Restart shows the same configured roots without re-download.
        let mut restarted = model(&cfg, dir.path());
        let libs = restarted.hf_storage_libraries().unwrap().0;
        assert_eq!(libs.len(), 2);
        assert!(libs.iter().any(|l| l.name == "other" && l.default));
    }

    #[test]
    fn invalid_inputs_and_duplicate_names_are_typed_and_do_not_write_config() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("cfg");
        let mut app = model(&cfg, dir.path());
        assert_eq!(
            app.hf_storage_attach("", "/tmp/x", true),
            Err("hf.storage.err.input".into())
        );
        assert_eq!(
            app.hf_storage_reattach("x", dir.path().join("missing").to_str().unwrap()),
            Err("hf.storage.err.unavailable".into())
        );
        assert!(!app.hf_storage_config_path().exists());
        let root = dir.path().join("lib");
        std::fs::create_dir_all(&root).unwrap();
        let mut app2 = model(&cfg, dir.path());
        app2.hf_storage_attach("lib", root.to_str().unwrap(), true)
            .unwrap();
        assert_eq!(
            app2.hf_storage_attach("lib", root.to_str().unwrap(), false),
            Err("hf.storage.err.name".into())
        );
        // Folder without descriptor is not adopted unless create was explicit.
        let plain = dir.path().join("plain");
        std::fs::create_dir_all(&plain).unwrap();
        assert_eq!(
            app2.hf_storage_attach("plain", plain.to_str().unwrap(), false),
            Err("hf.storage.err.descriptor".into())
        );
    }

    #[test]
    fn shared_picker_applies_chosen_path_only_to_its_target_field() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("cfg");
        let chosen = dir.path().join("model library");
        std::fs::create_dir_all(&chosen).unwrap();
        let mut app = model(&cfg, dir.path());
        app.hf_storage.path_input = "/old/add".into();
        app.hf_storage.reattach_path = "/old/reattach".into();

        app.hf_storage_browse(false);
        for _ in 0..200 {
            app.dir_picker_poll();
            if app
                .directory_picker
                .state
                .as_ref()
                .is_some_and(|state| !state.is_loading())
            {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        app.dir_picker_navigate(chosen.clone());
        for _ in 0..200 {
            app.dir_picker_poll();
            if app
                .directory_picker
                .state
                .as_ref()
                .is_some_and(|state| !state.is_loading())
            {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        app.dir_picker_confirm();
        let outcome = app.dir_picker_take_outcome().unwrap();
        assert!(app.hf_storage_apply_picker_outcome(outcome));
        assert_eq!(
            app.hf_storage.path_input,
            rc_core::dir_picker::display_path(&chosen)
        );
        assert_eq!(app.hf_storage.reattach_path, "/old/reattach");

        app.hf_storage_browse(true);
        for _ in 0..200 {
            app.dir_picker_poll();
            if app
                .directory_picker
                .state
                .as_ref()
                .is_some_and(|state| !state.is_loading())
            {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        app.dir_picker_cancel();
        let outcome = app.dir_picker_take_outcome().unwrap();
        assert!(!app.hf_storage_apply_picker_outcome(outcome));
        assert_eq!(app.hf_storage.reattach_path, "/old/reattach");
        assert_eq!(
            app.hf_storage.path_input,
            rc_core::dir_picker::display_path(&chosen)
        );
    }
}
