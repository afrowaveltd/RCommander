# Bootstrap first-run multi-part GGUF support (2026-12-25)

* `DesktopBootstrapBackend::resolve_candidate` no longer refuses multi-shard GGUF
  variants. It chooses the first shard (deterministic path order) as the primary file
  passed to llama.cpp, sums all shard + optional projector sizes into the reviewed
  model size, and keeps the whole shard set in the ReviewReceipt (existing download
  pipeline already downloads every receipt file with verification and publication).
* Download tracking records every created shard/projector file; rollback removes only
  files created by this run and keeps pre-existing files, updating the descriptor only
  after any removal. Registration writes all shard paths into `relative_files` and the
  optional projector path into `projector`; launch passes `--mmproj` when a projector
  is present.
* Tests: bootstrap_backend tests 2/0 (existing rollback test extended to two shards
  removed together); rcommander strict clippy clean.

Still open: runtime distribution package installation/maintenance helper, chat routing
to the narrow Bootstrap Agent system prompt, and restart hydration of projector/shard
metadata from the binding when the in-memory variant was not yet resolved.
