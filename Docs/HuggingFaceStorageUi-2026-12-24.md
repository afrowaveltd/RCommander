# Hugging Face desktop model storage window (2026-12-24)

## Implemented

* New Model Library action **Hugging Face & storage** opens a dedicated desktop window
  (`ui/hf_storage_view.rs`) drawn from cached model state; no disk scan or free-space
  probe happens during ordinary rendering — readings refresh only on open, explicit
  action or **Refresh**.
* First-run onboarding: plain-language size warning (few MB to over 100 GB), recommended
  default library (profile `models/` directory created only on explicit click), use an
  existing library, create a new library in a chosen folder, reconnect after OS reinstall,
  or skip without changes/downloads.
* Storage management: multiple named libraries, default marker/switch, available vs
  disconnected status with real free/total capacity, existing GGUF file detection,
  read-only detection of the machine's Ollama GGUF store (never modified), remove from
  profile list without deleting files, explicit refresh.
* **Simple / Advanced** views share all capabilities; advanced additionally shows the
  local folder, portable library UUID and read-only file list.
* Local config persists in the profile (`hf_storage.json`); absolute roots remain local.
  Errors map to localized messages; all strings added in EN/CS/AR in both locale trees.
* Model tests (`model::hf_storage`) 3/0: explicit default creation + restart persistence,
  multiple named roots/default switch/reattach with existing GGUF detection and
  non-destructive forget, typed invalid/duplicate input without config writes.

## Verified / not done

* This slice makes storage onboarding and portable library management usable in the
  desktop Model Library window.
* **Not yet implemented:** actual Hugging Face network search/account UI, real
  EgressBroker transport wiring, background download manager and HF.4 registration.
  Those remain the next slices; no claim of a complete Hugging Face download flow.
