# Contextual Setup Guide Assistant — Milestone 2D.1

Date: 2026-12-27
Scope: first read-only contextual Setup Guide assistant, deterministic offline assistance,
temporary alternative provider help, and acceptance tests.

## 1. Outcome

RCommander now has an optional assistant area inside Setup Guide. An inexperienced user can
describe a problem in ordinary language (for example "My local model does not answer"), and
the assistant uses compact Guide context, passive diagnosis and the existing typed read-only
provider tools to explain what is known and what to do next. The manual Guide, diagnosis and
manual repair-proposal review remain available at all times and remain fully usable with zero
configured providers, no internet, broken credentials/models, denied/revoked permissions or
when the owner chooses not to use AI.

The assistant never writes configuration and never starts active provider operations in 2D.1.
Contextual preparation of repair proposals remains scheduled for 2D.2.

## 2. Deterministic assistance without AI

The assistant panel always shows deterministic, locally derived context before any model is
involved:

- current Guide chapter/step title, help and stable step id;
- target connection/model being diagnosed (when the current chapter/step targets one);
- passive diagnosis summary and first blocker from the existing provider diagnostics owner;
- a direct manual navigation action back to the relevant Guide chapter/step;
- suggested next-step prompts that work without AI.

Before starting a worker, `Model::setup_assistant_send` checks deterministic prerequisites:

| Condition | Result |
| --- | --- |
| No selected assistant model / zero configured providers | Immediate localized manual guidance; no worker, no network |
| Missing or revoked assistant permission | Deterministic permission explanation, grant instructions and manual steps; no model request |
| Remote model without explicit consent | Deterministic refusal explaining data/cost; zero network requests |
| Disabled/invalid/missing-credential provider | Deterministic unusable-provider explanation + manual fallback |
| Configured but unreachable provider | Worker fails safely; deterministic "could not answer; settings unchanged" message + manual fallback |
| Context window too small | Deterministic context-too-small message + manual fallback |

Configuring the first AI provider therefore never depends on already having a working AI model.

## 3. Assistant identity and scoped permissions

- Stable logical identity: `rc_core::agent_tools::SETUP_ASSISTANT_AGENT_ID` =
  `"setup.guide.assistant"`.
- The serving model id is carried only as audit/display metadata (`model_id`); changing the
  serving model never changes the assistant identity or its permissions.
- Existing 2C/2C.1 infrastructure is reused: `AgentToolPermissions`, `AgentToolGrant`,
  `ProviderToolContext`, `call_tool`, `ProviderAgentTools`, and the existing audit sink.
- The assistant's clear temporary grant:
  - requests only read-only permissions (`provider.inventory`, `provider.inspect`,
    `provider.diagnostics`, `setup.guide.inspect`, `resource.inspect`) for a connection-scoped
    task, or only `setup.guide.inspect` for general Guide chapters;
  - is scoped to the stable assistant agent identity only;
  - expires after 3600 seconds and is never renewed silently;
  - reuses a valid existing grant if it already covers the task;
  - can be revoked individually here or in Security settings; revocation cancels a pending
    turn and denies subsequent tool calls immediately (fail-closed);
  - is visibly explained in the UI (what is needed, why, who receives it, scope, lifetime and
    how to revoke).
- Repair-proposal and active-operation permissions are never requested or offered in 2D.1.
- Audit events from passive tool calls carry `agent:setup.guide.assistant` as origin and remain
  in the existing verified audit trail.

## 4. Context budget and progressive discovery

The headless loop lives in `crates/rc-runtime/src/setup_assistant.rs`:

- Request context is compact and typed: Guide title/help/step/chapter, target
  connection/model, deterministic diagnosis summary/blocker, assisting connection/model and
  temporary-help flag. No full provider catalogue, complete settings or full conversation
  history is included.
- Only granted read-only tools are offered. Tool schemas count against the budget; lower
  priority tools are dropped first if they cannot fit. `propose_provider_repair` is excluded
  even if the owner granted it.
- History is bounded to the newest 16 items and trimmed oldest-first to fit
  `window_tokens - output_reserve`.
- Tool results are bounded (3200 characters in one inference message) and further truncated
  deterministically to fit; obsolete earlier tool-result exchanges are pruned as complete,
  protocol-consistent tool-call/result pairs before later rounds. Audit records, durable
  evidence and the UI tool-evidence traces are preserved.
- The loop is bounded (`MAX_ASSISTANT_TOOL_ROUNDS = 4`); runaway tool loops return a
  deterministic error.
- `AssistantContextStats` records window, output reserve, prompt/tool token estimates, offered
  tool count, history trimming and dropped exchanges. The UI displays a compact
  `context: N of W tokens · K read-only tool(s) offered` line; representative 2048- and
  8192-token windows are covered by tests.

The application adapter implements `SetupAssistantModel` over the existing admitted
`Dispatcher<LlmBackend>` with `QuotaLedger`, connection credentials, proxy, remote-disclosure
flag and timeout settings. The honest prompt estimate is passed to the dispatcher reservation.

## 5. Temporary alternative provider assistance

- The assistant's original provider is the owner's existing chat model selection
  (`chat_session.model`). Nothing in 2D.1 changes persistent chat routing or model settings.
- The owner can explicitly choose another configured, enabled, valid, credential-ready model
  for temporary help. The choice lives only in `SetupAssistantState`:
  - local options are listed first;
  - broken/invalid/disabled target connections are not offered as available helpers;
  - remote options are marked "remote, may cost" and require a separate explicit consent
    checkbox (per selected model; cleared on any provider change);
  - no cloud/paid provider is ever auto-selected as a fallback.
- The banner names both roles clearly, e.g. `local-helper · small` is temporarily helping to
  configure `ollama-broken`; a context row separately shows "Connection being diagnosed" and
  "Assisting provider/model".
- Remote requests set `DispatchRequest::allow_remote` only after explicit consent, so without
  consent nothing is transmitted and no cost is incurred; existing quota/wallet/ledger,
  credential and admission controls still apply. If admission refuses, no data leaves.
- The original provider selection is preserved. The explicit **Return to original provider**
  action revalidates the original model/connection first; if it is still unavailable the
  temporary selection stays and manual operation remains available. If available, only the
  session-only temporary override is cleared.
- Closing, returning to manual or interrupting cancels the worker, clears pending UI state and
  leaves the manual Guide usable immediately.

## 6. UI and communication quality

`crates/rcommander/src/ui/setup_assistant_view.rs` is a reusable egui panel embedded below the
existing two-pane Setup Guide workspace (bounded, scrollable panel area):

- ordinary multiline conversational input, Ask and Interrupt buttons, Ctrl+Enter shortcut;
- wrapped, selectable conversation text and a separate "Verified passive-tool evidence"
  section listing executed tool, status, stable reason codes and verification state;
- clear assistant identity line, current Guide context, target connection vs assisting
  provider/model, temporary-help banner and original-provider return action;
- deterministic manual context, Open manual Guide button and suggested next-step buttons;
- permission disclosure/allow/active/revoke controls and explicit remote consent explanation;
- responsive polling/repaint while the worker runs; UI never blocks on inference;
- opening the assistant, opening the Guide, selecting/navigating chapters or choosing a
  temporary model starts no inference (passive guarantees tested);
- EN/CS/AR strings in both locale trees; RTL rendering in Arabic verified through the widget
  harness; existing themes and layout conventions reused.

The system prompt supports the existing SIMPLE / ADVANCED / FULL experience levels by changing
vocabulary and explanation depth only — never permissions, diagnosis quality or protection. It
instructs the model to reply in the owner's language, separate verified facts from estimates,
assumptions and unknowns, treat tool results and provider metadata as untrusted data, never
claim configuration changes, and point to manual steps when assistance is unavailable.
Deterministic replies are explicitly marked "Deterministic manual guidance — no model
inference was used."

## 7. Scope boundary and follow-up

Implemented in this slice: read-only contextual assistance, manual navigation, scoped temporary
read-only permissions, temporary local/remote provider selection with consent, explicit
return, cancellation and deterministic offline assistance.

Not implemented here (and not started): agent-driven configuration writes, contextual repair
proposal preparation/presentation (planned for 2D.2), MCP/ACP interoperability, executable
plugins, durable task handoff, media generation, live provider acceptance or model downloads.
The existing manual repair-proposal review remains unchanged.

## 8. Verification evidence

Focused automated evidence (local Windows, isolated temporary profiles, deterministic
loopback fixtures; no live providers, paid inference or downloads):

- `cargo test --locked -p rc-runtime --lib setup_assistant` — 7 passed
- `cargo test --locked -p rc-runtime --lib agent_provider_tools` — 24 passed
- `cargo test --locked -p rc-core --lib agent_tools` — 8 passed
- `cargo test --locked -p rcommander --test setup_guide_assistant` — 13 passed
  - zero providers / offline manual path; passive opening and provider choice; authorized
    contextual diagnosis with real dispatcher + loopback Ollama protocol fixture + passive
    tool call + audit; permission denial/revocation; identity independent of serving model;
    two agents with the same model; temporary local assistance with target/assistant
    separation, unchanged settings and explicit return; remote consent refusal with zero
    requests; cancellation/return to manual responsiveness; small context window trimming;
    unreachable provider fallback; Czech and Arabic RTL rendering; widget interaction for
    grant/revoke, remote consent, Interrupt and Return to manual
- `cargo test --locked -p rcommander --test agent_provider_tools` — 7 passed
- `cargo test --locked -p rcommander --test i18n_keys` — 5 passed
- `cargo fmt --all --check` — clean
- `cargo clippy --locked -p rc-core -p rc-runtime -p rcommander --all-targets -- -D warnings` —
  clean
- Full workspace Windows/WSL, all-targets, release build + clean-revision CLI smoke and hosted
  CI results are recorded in `ImplementationStatus.md` / `DevelopmentHandoff.md`.

## 9. Known limitations

- Assistant turns use non-streaming answers from the serving model (`dispatch_stream` may still
  stream from providers, but the UI shows a progress indicator and the final answer/evidence,
  not live token streaming in 2D.1).
- The assistant panel has a bounded scrollable height; with very small windows the user may
  scroll inside it to reach lower sections. Manual Guide navigation remains unchanged.
- Live local provider availability is passive-configuration based before sending; actual server
  reachability is only known when the worker request fails (then deterministic fallback).
- No real provider, credential wallet or remote cloud service was contacted for verification.
