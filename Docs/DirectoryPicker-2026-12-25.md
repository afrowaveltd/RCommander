# Shared directory picker (2026-12-25)

## Headless core (`rc-core::dir_picker`)

`DirPickerState` owns the current path, typed path input, folder listing,
selection, back/forward history, favorites, an in-memory cache with a 30 s TTL
and request-generation fencing. Rendering code never touches the disk:

- `list_directory(path)` runs on a worker thread, returns only subdirectories
  sorted case-insensitively, keeps `PathBuf` paths (spaces, Unicode, long paths),
  reads free/total space from `rc_core::drive::free_space`, and reports write
  permission from directory metadata (Unix write bits, Windows read-only flag).
- Typed errors map to stable keys: not found, not a directory, permission
  denied, unavailable, I/O, invalid path, invalid name, already exists, create
  failed. All have EN/CS/AR strings in both locale trees.
- `navigate`, `back`, `forward`, `up`, `refresh`, `navigate_input` (trims quotes,
  expands `~`, resolves relative paths against the current folder),
  `create_directory` (single safe path component, enters the new folder), and
  `finish(id, result)` ignores stale worker results.
- Cache hits return immediately with no disk request; `invalidate` /
  `refresh` force a re-read; invalidated or changed folders never show stale
  entries.

## Desktop component (`rcommander`)

`model::dir_picker::DirectoryPickerUi` + `ui::dir_picker::show` wrap the core
with worker threads and channels for folder reads and volume enumeration.
`dir_picker_poll()` drains results non-blockingly and schedules repaints while
loading, so a slow or disconnected volume cannot block the render loop.

The picker window offers:

- drive/volume buttons from `rc_core::drive::pickable_volumes()` (async),
- editable/pasteable path field with Enter/Open, long-path display and hints,
- back/forward/up/refresh, history navigation,
- left/right panel shortcut buttons only when the panel holds an existing local
  directory (`dir_picker_panel_path` returns `None` for remote/archive/plugin or
  missing paths),
- persistent favorites (`<config>/dir_favorites.json`, atomic write, seeded
  from existing home/Desktop/Documents/Downloads/root, toggle/remove, corrupt
  file falls back to standard locations),
- free/total space, writable/read-only indicator, localized errors,
- new subfolder input with validation,
- keyboard controls: Arrow Up/Down selection, Enter/double-click open folder,
  Backspace up, Alt+Left/Right history, Esc cancel,
- target-aware outcome (`Chosen { target, path }` / `Cancelled { target }`) so
  HF storage add and reattach fields are updated independently; cancel leaves
  existing paths untouched.

The inline synchronous folder browser previously inside `hf_storage_view` was
removed and both HF storage Browse buttons now open this shared component.

## Verification

- `cargo test --locked -p rc-core --lib dir_picker`: 6 passed, 0 failed.
- `cargo test --locked -p rcommander --lib model::dir_picker`: 4 passed, 0 failed.
- `cargo test --locked -p rcommander --lib model::hf_storage`: 4 passed, 0 failed.
- `cargo test --locked -p rcommander --test i18n_keys`: 5 passed, 0 failed.
- `cargo clippy --locked -p rc-core -p rcommander --lib --tests -- -D warnings`: clean.

## Still open

- Native GUI/Windows visual verification of the picker window and keyboard focus
  behaviour.
- Priority 1 token flow, Priority 2 standalone bootstrap runtime, Priority 3
  Agent Browser, Priority 4 fullscreen/RC Cube.
