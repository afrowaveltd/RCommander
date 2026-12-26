//! Reusable desktop directory picker backed by the headless state in `rc-core`.
//!
//! Folder reads, volume enumeration and free-space probes run on worker threads
//! and report through channels; rendering only reads cached state.

use super::{Model, Side};
use rc_core::dir_picker::{DirListing, DirPickerError, DirPickerState, LoadRequest};
use rc_core::drive::{Volume, pickable_volumes};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DirPickerTarget {
    HfStorageAdd,
    HfStorageReattach,
    RuntimePackage,
    BootstrapStorage,
    SetupLocalMaxxerModels,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DirPickerOutcome {
    Chosen {
        target: DirPickerTarget,
        path: PathBuf,
    },
    Cancelled {
        target: DirPickerTarget,
    },
}

#[derive(Default)]
pub struct DirectoryPickerUi {
    pub open: bool,
    pub target: Option<DirPickerTarget>,
    pub state: Option<DirPickerState>,
    pub outcome: Option<DirPickerOutcome>,
    pub volumes: Vec<Volume>,
    pub volumes_loading: bool,
    pub new_folder_name: String,
    pub show_new_folder: bool,
    pub favorites_error: Option<String>,
    load_rx: Option<Receiver<(u64, Result<DirListing, DirPickerError>)>>,
    volumes_rx: Option<Receiver<Vec<Volume>>>,
}

impl Model {
    pub fn dir_picker_favorites_path(&self) -> PathBuf {
        self.config_dir().join("dir_favorites.json")
    }

    fn dir_picker_load_favorites(&self) -> Vec<PathBuf> {
        let path = self.dir_picker_favorites_path();
        match std::fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Vec<String>>(&bytes).ok())
        {
            Some(list) => list
                .into_iter()
                .filter(|text| !text.trim().is_empty())
                .map(PathBuf::from)
                .collect(),
            None => rc_core::dir_picker::standard_favorites(),
        }
    }

    fn dir_picker_save_favorites(&mut self, favorites: &[PathBuf]) -> Result<(), String> {
        let strings: Vec<String> = favorites
            .iter()
            .map(|path| rc_core::dir_picker::display_path(path))
            .collect();
        let bytes = serde_json::to_vec_pretty(&strings)
            .map_err(|_| "dir.picker.err.favorites".to_string())?;
        let path = self.dir_picker_favorites_path();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|_| "dir.picker.err.favorites".to_string())?;
        }
        let tmp = path.with_extension("json.tmp");
        if std::fs::write(&tmp, bytes).is_err() {
            let _ = std::fs::remove_file(&tmp);
            return Err("dir.picker.err.favorites".into());
        }
        if std::fs::rename(&tmp, &path).is_err() {
            let _ = std::fs::remove_file(&tmp);
            return Err("dir.picker.err.favorites".into());
        }
        Ok(())
    }

    pub fn dir_picker_open(&mut self, initial: &Path, target: DirPickerTarget) {
        let favorites = self.dir_picker_load_favorites();
        let start = if initial.is_dir() {
            initial.to_path_buf()
        } else if initial.parent().is_some_and(Path::is_dir) {
            initial.parent().unwrap_or(initial).to_path_buf()
        } else if let Some(home) = rc_core::drive::home_dir().filter(|path| path.is_dir()) {
            home
        } else {
            self.config_dir()
        };
        let mut state = DirPickerState::new(start, favorites);
        let request = state.open();
        let volumes = std::mem::take(&mut self.directory_picker.volumes);
        self.directory_picker = DirectoryPickerUi {
            open: true,
            target: Some(target),
            state: Some(state),
            volumes,
            volumes_loading: true,
            ..DirectoryPickerUi::default()
        };
        self.dir_picker_spawn(request);
        self.dir_picker_spawn_volumes();
    }

    fn dir_picker_spawn(&mut self, request: Option<LoadRequest>) {
        let Some(request) = request else {
            return;
        };
        let (tx, rx) = mpsc::channel();
        let path = request.path.clone();
        std::thread::spawn(move || {
            let result = rc_core::dir_picker::list_directory(&path);
            let _ = tx.send((request.id, result));
        });
        self.directory_picker.load_rx = Some(rx);
    }

    fn dir_picker_spawn_volumes(&mut self) {
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(pickable_volumes());
        });
        self.directory_picker.volumes_rx = Some(rx);
        self.directory_picker.volumes_loading = true;
    }

    /// Drain worker results without blocking. Returns true when a state change
    /// or in-flight load means the UI should schedule another frame.
    pub fn dir_picker_poll(&mut self) -> bool {
        let mut changed = false;
        if let Some(rx) = self.directory_picker.volumes_rx.take() {
            match rx.try_recv() {
                Ok(volumes) => {
                    self.directory_picker.volumes = volumes;
                    self.directory_picker.volumes_loading = false;
                    changed = true;
                }
                Err(mpsc::TryRecvError::Empty) => {
                    self.directory_picker.volumes_rx = Some(rx);
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.directory_picker.volumes_loading = false;
                    changed = true;
                }
            }
        }
        if let Some(rx) = self.directory_picker.load_rx.take() {
            match rx.try_recv() {
                Ok((id, result)) => {
                    if let Some(state) = self.directory_picker.state.as_mut() {
                        state.finish(id, result);
                    }
                    changed = true;
                }
                Err(mpsc::TryRecvError::Empty) => {
                    self.directory_picker.load_rx = Some(rx);
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    if let Some(state) = self.directory_picker.state.as_mut() {
                        state.fail_loading(DirPickerError::Io);
                    }
                    changed = true;
                }
            }
        }
        changed || self.dir_picker_loading()
    }

    pub fn dir_picker_loading(&self) -> bool {
        self.directory_picker.volumes_loading
            || self
                .directory_picker
                .state
                .as_ref()
                .is_some_and(DirPickerState::is_loading)
    }

    pub fn dir_picker_navigate(&mut self, path: PathBuf) {
        let request = self
            .directory_picker
            .state
            .as_mut()
            .and_then(|state| state.navigate(path));
        self.dir_picker_spawn(request);
    }

    pub fn dir_picker_go_input(&mut self) {
        let outcome = match self.directory_picker.state.as_mut() {
            Some(state) => state.navigate_input(),
            None => return,
        };
        match outcome {
            Ok(request) => self.dir_picker_spawn(request),
            Err(error) => {
                if let Some(state) = self.directory_picker.state.as_mut() {
                    state.set_error(error);
                }
            }
        }
    }

    pub fn dir_picker_back(&mut self) {
        let request = self
            .directory_picker
            .state
            .as_mut()
            .and_then(DirPickerState::back);
        self.dir_picker_spawn(request);
    }

    pub fn dir_picker_forward(&mut self) {
        let request = self
            .directory_picker
            .state
            .as_mut()
            .and_then(DirPickerState::forward);
        self.dir_picker_spawn(request);
    }

    pub fn dir_picker_up(&mut self) {
        let request = self
            .directory_picker
            .state
            .as_mut()
            .and_then(DirPickerState::up);
        self.dir_picker_spawn(request);
    }

    pub fn dir_picker_refresh(&mut self) {
        let request = self
            .directory_picker
            .state
            .as_mut()
            .and_then(DirPickerState::refresh);
        self.dir_picker_spawn(request);
    }

    pub fn dir_picker_enter_selected(&mut self) {
        let request = self
            .directory_picker
            .state
            .as_mut()
            .and_then(DirPickerState::activate_selected);
        self.dir_picker_spawn(request);
    }

    pub fn dir_picker_move_selection(&mut self, delta: isize) {
        if let Some(state) = self.directory_picker.state.as_mut() {
            state.move_selection(delta);
        }
    }

    pub fn dir_picker_select(&mut self, index: usize) {
        if let Some(state) = self.directory_picker.state.as_mut() {
            state.select(index);
        }
    }

    pub fn dir_picker_create_folder(&mut self) {
        let name = std::mem::take(&mut self.directory_picker.new_folder_name);
        let result = match self.directory_picker.state.as_mut() {
            Some(state) => state.create_directory(&name),
            None => return,
        };
        match result {
            Ok(request) => {
                self.directory_picker.show_new_folder = false;
                self.dir_picker_spawn(request);
            }
            Err(error) => {
                self.directory_picker.new_folder_name = name;
                if let Some(state) = self.directory_picker.state.as_mut() {
                    state.set_error(error);
                }
            }
        }
    }

    pub fn dir_picker_toggle_favorite(&mut self) {
        let Some(state) = self.directory_picker.state.as_mut() else {
            return;
        };
        let current = state.current().to_path_buf();
        state.toggle_favorite(&current);
        let favorites = state.favorites().to_vec();
        match self.dir_picker_save_favorites(&favorites) {
            Ok(()) => self.directory_picker.favorites_error = None,
            Err(key) => self.directory_picker.favorites_error = Some(key),
        }
    }

    pub fn dir_picker_remove_favorite(&mut self, path: &Path) {
        let Some(state) = self.directory_picker.state.as_mut() else {
            return;
        };
        state.remove_favorite(path);
        let favorites = state.favorites().to_vec();
        match self.dir_picker_save_favorites(&favorites) {
            Ok(()) => self.directory_picker.favorites_error = None,
            Err(key) => self.directory_picker.favorites_error = Some(key),
        }
    }

    pub fn dir_picker_confirm(&mut self) {
        let Some(target) = self.directory_picker.target else {
            return;
        };
        let Some(path) = self
            .directory_picker
            .state
            .as_ref()
            .map(|state| state.current().to_path_buf())
        else {
            return;
        };
        self.directory_picker.outcome = Some(DirPickerOutcome::Chosen { target, path });
        self.directory_picker.open = false;
        self.directory_picker.state = None;
        self.directory_picker.load_rx = None;
    }

    pub fn dir_picker_cancel(&mut self) {
        if let Some(target) = self.directory_picker.target {
            self.directory_picker.outcome = Some(DirPickerOutcome::Cancelled { target });
        }
        self.directory_picker.open = false;
        self.directory_picker.state = None;
        self.directory_picker.load_rx = None;
    }

    pub fn dir_picker_take_outcome(&mut self) -> Option<DirPickerOutcome> {
        self.directory_picker.outcome.take()
    }

    /// Either window may render first. Route by the opening action, not draw order.
    pub fn route_directory_picker_outcome(&mut self) {
        let Some(outcome) = self.dir_picker_take_outcome() else {
            return;
        };
        match outcome {
            DirPickerOutcome::Chosen {
                target: DirPickerTarget::BootstrapStorage,
                path,
            } => self.hf_bootstrap_pick_folder(path),
            DirPickerOutcome::Chosen {
                target: DirPickerTarget::RuntimePackage,
                ..
            } => {
                self.bootstrap_runtime_apply_picker_outcome(outcome);
            }
            DirPickerOutcome::Chosen {
                target: DirPickerTarget::SetupLocalMaxxerModels,
                path,
            } => {
                self.setup_guide_localmaxxer_edit("models_dir", path.to_string_lossy().to_string());
                self.setup_guide.message = self.t("setup.localmaxxer.models_dir_set").to_string();
            }
            DirPickerOutcome::Chosen { .. } => {
                self.hf_storage_apply_picker_outcome(outcome);
            }
            DirPickerOutcome::Cancelled { .. } => {}
        }
    }

    /// The local folder open in a panel, when that location is a supported
    /// local directory on disk (archives, remotes and plugins return None).
    pub fn dir_picker_panel_path(&self, side: Side) -> Option<PathBuf> {
        let path = self.panel(side).location().as_path()?;
        path.is_dir().then(|| path.to_path_buf())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Side;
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

    fn wait_loaded(model: &mut Model) -> DirPickerState {
        for _ in 0..400 {
            model.dir_picker_poll();
            let ready = model
                .directory_picker
                .state
                .as_ref()
                .is_some_and(|state| !state.is_loading());
            if ready && !model.directory_picker.volumes_loading {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        model
            .directory_picker
            .state
            .as_ref()
            .expect("picker state")
            .clone()
    }

    #[test]
    fn open_returns_before_disk_read_and_lists_unicode_folders_after_polling() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("cfg");
        let root = dir.path().join("výběr složky");
        std::fs::create_dir_all(root.join("Beta")).unwrap();
        std::fs::create_dir_all(root.join("alfa")).unwrap();
        std::fs::create_dir_all(root.join("česká")).unwrap();
        let mut app = model(&cfg, dir.path());
        app.dir_picker_open(&root, DirPickerTarget::HfStorageAdd);
        // The caller returns immediately; the read is on a worker thread.
        let state = app.directory_picker.state.as_ref().unwrap();
        assert!(app.directory_picker.open);
        assert!(state.is_loading());
        assert!(state.listing().is_none());

        let state = wait_loaded(&mut app);
        let names: Vec<&str> = state.entries().iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, vec!["alfa", "Beta", "česká"]);
        assert!(state.listing().unwrap().free_bytes.is_some());
        assert_eq!(state.current(), root.as_path());
    }

    #[test]
    fn choose_enter_create_folder_and_cancel_flow_through_targets() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("cfg");
        let root = dir.path().join("root");
        std::fs::create_dir_all(root.join("child")).unwrap();
        let mut app = model(&cfg, dir.path());
        app.dir_picker_open(&root, DirPickerTarget::HfStorageAdd);
        let state = wait_loaded(&mut app);
        assert_eq!(state.entries()[0].name, "child");

        app.dir_picker_select(0);
        app.dir_picker_enter_selected();
        let state = wait_loaded(&mut app);
        assert_eq!(state.current(), root.join("child").as_path());
        app.dir_picker_confirm();
        assert_eq!(
            app.dir_picker_take_outcome(),
            Some(DirPickerOutcome::Chosen {
                target: DirPickerTarget::HfStorageAdd,
                path: root.join("child"),
            })
        );
        assert!(!app.directory_picker.open);
        assert_eq!(app.dir_picker_take_outcome(), None);

        // Create a subfolder with invalid and valid names.
        app.dir_picker_open(&root, DirPickerTarget::HfStorageReattach);
        wait_loaded(&mut app);
        app.directory_picker.new_folder_name = "../escape".into();
        app.dir_picker_create_folder();
        assert_eq!(
            app.directory_picker.state.as_ref().unwrap().error(),
            Some(DirPickerError::InvalidName)
        );
        app.directory_picker.new_folder_name = "nová složka".into();
        app.dir_picker_create_folder();
        let state = wait_loaded(&mut app);
        assert_eq!(state.current(), root.join("nová složka").as_path());
        assert!(root.join("nová složka").is_dir());

        app.dir_picker_cancel();
        assert_eq!(
            app.dir_picker_take_outcome(),
            Some(DirPickerOutcome::Cancelled {
                target: DirPickerTarget::HfStorageReattach,
            })
        );
    }

    #[test]
    fn favorites_persist_across_restart_and_corrupt_file_falls_back() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("cfg");
        let root = dir.path().join("library root");
        std::fs::create_dir_all(&root).unwrap();
        let mut app = model(&cfg, dir.path());
        app.dir_picker_open(&root, DirPickerTarget::HfStorageAdd);
        wait_loaded(&mut app);
        app.dir_picker_toggle_favorite();
        assert!(app.dir_picker_favorites_path().is_file());
        let state = app.directory_picker.state.as_ref().unwrap();
        assert!(state.is_favorite(&root));

        let mut restarted = model(&cfg, dir.path());
        restarted.dir_picker_open(&root, DirPickerTarget::HfStorageAdd);
        wait_loaded(&mut restarted);
        assert!(
            restarted
                .directory_picker
                .state
                .as_ref()
                .unwrap()
                .is_favorite(&root)
        );
        restarted.dir_picker_remove_favorite(&root);
        let mut again = model(&cfg, dir.path());
        again.dir_picker_open(&root, DirPickerTarget::HfStorageAdd);
        wait_loaded(&mut again);
        assert!(
            !again
                .directory_picker
                .state
                .as_ref()
                .unwrap()
                .is_favorite(&root)
        );

        std::fs::write(app.dir_picker_favorites_path(), b"{broken").unwrap();
        let mut fallback = model(&cfg, dir.path());
        fallback.dir_picker_open(&root, DirPickerTarget::HfStorageAdd);
        wait_loaded(&mut fallback);
        assert!(fallback.directory_picker.state.as_ref().is_some());
        assert!(fallback.directory_picker.outcome.is_none());
    }

    #[test]
    fn panel_shortcuts_only_offer_existing_local_directories() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("cfg");
        let left_dir = dir.path().join("levý panel");
        let right_dir = dir.path().join("pravý panel");
        std::fs::create_dir_all(&left_dir).unwrap();
        std::fs::create_dir_all(&right_dir).unwrap();
        let mut app = model(&cfg, dir.path());
        app.left.listing.set_location(Location::local(&left_dir));
        app.right.listing.set_location(Location::local(&right_dir));
        assert_eq!(
            app.dir_picker_panel_path(Side::Left),
            Some(left_dir.clone())
        );
        assert_eq!(
            app.dir_picker_panel_path(Side::Right),
            Some(right_dir.clone())
        );
        app.left
            .listing
            .set_location(Location::remote("sftp", "example.test", None, "/pub"));
        assert_eq!(app.dir_picker_panel_path(Side::Left), None);
        app.right
            .listing
            .set_location(Location::local(dir.path().join("missing")));
        assert_eq!(app.dir_picker_panel_path(Side::Right), None);
    }
}
