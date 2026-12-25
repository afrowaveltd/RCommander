# Bootstrap Agent profile scoping and enforcement (2026-12-25)

## Stored profile

`crates/rcommander/src/model/hf_bootstrap.rs` persists the Bootstrap Agent
profile in `<config>/bootstrap-agent.json` as `{ owner, conversation_id, profile }`.
Saving validates the profile (qualification, exact narrow system prompt, model
alias, binding id, allowed task vocabulary) and the conversation id, writes a
temporary file and renames it atomically. Write and rename failures are reported
as typed keys (`bootstrap.err.profile_save`, `bootstrap.err.profile_rename`,
`bootstrap.err.profile_invalid`) and the temporary file is removed; the current
chat is not modified when saving fails.

## Opening and preserving conversations

`hf_bootstrap_open_agent_conversation` verifies the active local binding and an
idle chat, then:

1. If the current chat has any real work (lines, draft, clipboard, document,
   workspace, project pin, pending interactive state, specialization), it saves
   the rolling recovery record and a named snapshot (`before-bootstrap-*`). A
   missing recovery store returns `bootstrap.err.history_unsaved` instead of
   discarding history.
2. Saves the new profile atomically for a fresh conversation id. A failure here
   leaves the current conversation, prompt and draft untouched.
3. Only then replaces the conversation with a clean one, applies the narrow
   system prompt and model alias, and stores the specialization on that
   conversation only.

If a setup finishes while the current chat is still answering, the profile is
held as pending and the scoped conversation opens after the current answer ends
(`bootstrap.run.waiting_chat`), never interrupting the running chat.

## Restoring after restart

`hf_bootstrap_apply_saved_profile` is called at application start and after chat
recovery. It refuses missing, corrupt, foreign-owner, invalid or binding-less
profiles. A valid profile is applied only to its recorded conversation id: if
that conversation is already active the specialization is reapplied; otherwise
it restores that conversation only into an empty chat. Any other active chat is
left untouched. The binding check requires a still-active `llama.cpp` binding
owned by this profile whose registered model matches the profile alias. Removing
a binding or changing its owner clears the specialization and the narrow
system prompt/model it had applied, without touching ordinary chat prompts.

## Application-level specialization enforcement

Before a chat request is built, `bootstrap_send_pin`:

- refuses when the approved binding is no longer active, clearing the profile;
- refuses sources, workspace, documents, remote models/projects, review and
  continuation turns (`bootstrap.error.scope_limited`);
- deterministically refuses requests classified as out of scope with the fixed
  refusal text, without building or sending any model request;
- resolves the approved catalogue entry as on-device with the matching provider
  model, otherwise refuses (`bootstrap.error.model_not_ready`);
- forces `local_only` and a routed pin to that binding, ignoring any stored chat
  preference.

This enforces the narrow qualification with application permissions rather than
relying on the model to obey its system prompt.

## Verification

- `cargo test --locked -p rcommander --lib model::hf_bootstrap`: 6 passed, 0 failed
  (write/rename failures, preserved history, restart restore only its own chat,
  corrupt/foreign/removed binding, gate scope and forced local pin).
- `cargo test --locked -p rcommander --test i18n_keys`: 5 passed, 0 failed.
- `cargo clippy --locked -p rcommander --lib --tests -- -D warnings`: clean.
- `cargo test --locked -p rc-runtime --lib bootstrap_run`: 8 passed, 0 failed.

## Still open

- Native Windows verification of the profile/enforcement tests.
- Remaining plan items: Priority 1 HF folder picker/token flow, Priority 2
  standalone Bootstrap runtime flow, Priority 3 Agent Browser, Priority 4
  fullscreen/RC Cube.
