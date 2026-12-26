# Agent SOUL profiles — implementation (2026-12-26)

Implements the headless and desktop-editor part of `Docs/AfrowaveSoulPlan.md`.

## Model and storage (`crates/rc-core/src/agent_soul.rs`)
- `SoulProfile` keeps four concerns separate: shared `values` (factory text is the
  exact default from the plan), `personality`, `professional_role`; private memory is
  only a namespace reference (`memory:<owner>:<agent>`) and never stored/rendered.
- Profiles live in `<profile>/agent_souls.json`; another owner's profiles are not listed
  or usable. Selection is keyed by owner + agent only — provider/model are not part of
  the binding.
- Factory profile is immutable. Editing means `duplicate` into an owner-owned custom
  profile; `update` keeps the previous version in bounded history (20 revisions).
- Owner actions: `list`, `get`, `duplicate`, `update`, `select` (per agent),
  `set_default` (personal default per owner), `resolve`, `selected`,
  `resolve_explicit`, `restore_factory_selection`, `restore_factory_values`,
  `restore_revision`, `clear_selection`, `delete` (custom only).
- Restoring factory values on a custom profile keeps the custom profile and its old
  revision in history; restoring factory selection leaves every custom profile intact.
- Effective prompt rendering: full and compact variants, estimated token/character cost
  (`SoulPromptCost`). `compose_system_prompt` preserves the runtime protocol verbatim,
  appends personality exactly once and includes an explicit authority boundary; a
  protocol already containing a personality block is never duplicated.
- Migration-safe explicit resolution: chats receive a profile only after the owner
  selects one or sets a default (existing conversations/custom prompts unchanged until
  then). Scheduler tasks resolve agent selection → owner default → factory.

## Scheduler integration
- `TaskBinding` carries `soul_prompt` captured at submission for owner+agent.
- `AgentTaskRecord.soul_prompt` is durable (serde default for old records) and
  `TaskView.soul_prompt` passes it to the provider adapter.
- `DispatchSchedulerProvider::protocol_messages` sends the runtime protocol as the first
  system message, then the personality block as a separate system message when present,
  then the untrusted task-context user message. Two agents on the same model binding can
  therefore have distinct personalities; the protocol remains intact and personality is
  included once.
- `context_regeneration` preserves `soul_prompt` in `Handoff` / `RegenerationInput`,
  renders it outside the untrusted-data fence as `SOUL_PROFILE[data-only]`, and verifies
  it before accepting the handoff; regeneration cannot promote personality text to
  authority or change permissions.

## Desktop UI and chat
- Settings ▸ Agent now includes an **Agent personality (SOUL)** section
  (`ui/dialogs.rs::soul_page`): owner/agent binding fields, profile picker, name, role,
  personality, values, Duplicate as custom, Save, Set as my default, Use for this agent,
  Restore factory selection, Reset to factory values, Delete custom profile, compact
  preview toggle, effective prompt preview and estimated full/compact token cost with
  memory-scope note. All controls are localized in EN, CS and AR in both locale trees.
- Desktop chat (`model/chat.rs`) appends the explicitly selected SOUL prompt (owner+`chat`
  selection or explicit owner default) to the existing system instruction, preserving
  custom prompts and `specialization` text; it skips injection if a personality block is
  already present.

## Tests added
- `rc-core::agent_soul`: 6 tests — exact factory values/sections, protocol composition
  uniqueness/cost/compact, owner scoping and per-agent selection/restart, edit/duplicate/
  default/restore/history/delete, migration-safe explicit resolution, malicious
  personality cannot change protocol.
- `rc-runtime`: scheduler prompt test (two agents on one binding, protocol intact),
  task soul persistence across rounds/reopen, context-regeneration soul preservation
  (7 context regeneration tests total).
- `rcommander` UI smoke: SOUL section renders in Settings ▸ Agent, effective preview/cost
  exist, duplicating creates custom profile while factory stays listed, saving persists
  `agent_souls.json` under the isolated config dir; i18n key tests pass in all locales.

## Honest gaps
- Existing conversations are intentionally not rewritten; only new turns after explicit
  selection/default receive personality (migration-safe). No bulk migration tool was added.
- The desktop agent task board does not yet have a dedicated per-agent SOUL picker; it
  uses the store resolution (selection/default/factory) from Settings ▸ Agent.
- MolmoWeb2 live visual inference remains untested as documented separately.
