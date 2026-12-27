# Engineering review — future agent tools (Milestone 2C follow-up notes)

**27 December 2026 · Separate from the 2C implementation scope**

These are working notes from implementing the six passive agent tools. They are recorded
separately as requested and do not describe implemented scope beyond
[AgentProviderTools-2026-12-27.md](AgentProviderTools-2026-12-27.md).
Each item distinguishes **verified** behaviour (observed in this repository's tests/tooling),
**personal observation** (experience using agent tools in a working session) and
**architectural recommendation** (proposal for later milestones).

## 1. What an agent should receive immediately vs retrieve on demand

- **Verified**: the existing bounded projection (`chat_context::project`) counts the serialized
  tool schema into the context window, and `WindowShortfall::ToolSchema` refuses a request whose
  tool schemas do not fit. Adding six verbose provider tool schemas was enough to exceed a
  2048-token working context in existing tests. After shortening descriptions/schemas and
  offering a provider tool only when its permission is granted, the same tests pass unchanged.
- **Personal observation**: an agent deciding "why is this provider unavailable?" needs first a
  short inventory (names, ids, availability class, counts), then exactly one connection's
  diagnosis, then — only if asked — the per-operation evidence rows. Most answers never need
  the full operation table (each connection can list 40+ operations).
- **Recommendation**: keep a three-level contract for every tool: a compact default summary
  (≤ ~20 lines), an explicit `detail` expansion for one target, and references (`id`, revision,
  evidence timestamp) instead of repeated large blobs. Put the safety/permission sentence and
  the single most useful argument in the tool description; move everything else into the JSON
  schema or the capability description.

## 2. Tool discovery for small local models with limited context windows

- **Verified**: `chat_tools` already caps the offered list (`MAX_OFFERED_TOOLS`) and offers the
  two discovery tools only when the catalogue hides something or a server has no definitions.
  Gating provider tools on an active permission removed six schema blocks from every ordinary
  chat round in this repository (exact-list chat tests are back to the original two built-ins
  without grants).
- **Personal observation**: small models handle roughly 5–10 short tool descriptions reliably;
  long descriptions and nested JSON schemas cause them to call with invented argument names.
  Short enum-style descriptions ("summary|full", "connection id") were easier for scripted and
  small models than prose.
- **Recommendation**: offer at most the tools the owner authorized, keep each offered
  description under ~200 characters, name required arguments first, and prefer `additionalProperties: false`
  with few properties. Use the discovery pair (`find_capabilities` by purpose, then
  `describe_capability` for the exact schema) as the overflow path, and have the capability
  record state the required permission so the model can explain what is missing.

## 3. Discovering tools without loading hundreds of schemas

- **Verified**: the capability index (`crates/rcommander/src/model/capabilities.rs`) stores
  bounded summaries/keywords/categories and a schema per tool; `find_capabilities` pages
  results (default 8, max 20) with truncated summaries, and `describe_capability` returns one
  schema bounded by `MAX_SCHEMA_BYTES`. The six 2C tools are now records there, so they are
  searchable even when not offered.
- **Personal observation**: searching by purpose ("why unavailable", "model context", "repair")
  found the right tool faster than listing names; category and keyword entries matter more than
  exact name matching.
- **Recommendation**: keep search metadata authored per tool (purpose keywords, danger, required
  permission, locality, readiness) and treat the full JSON schema as a second step. Return
  stable tool ids plus a short "when to use / when not to use" line rather than raw schema
  dumps; let `describe_capability` accept one id per call.

## 4. Communicating missing permissions so the agent can ask for help

- **Verified**: denials in 2C are structured (`status: denied`, `reason_code`,
  `required_permission` code, localized `message_key`, actionable English `message`,
  `target_connection` when named already) and contain `data: null`. `revalidate` produces a
  distinct `grant_revoked` / `grant_expired` refusal for a result withheld mid-flight.
- **Personal observation**: a model can only relay a permission problem usefully if the
  refusal names (a) the exact permission code, (b) the target, (c) where the owner can grant it,
  and (d) that nothing happened. Vague "not allowed" responses make agents retry or invent
  workarounds.
- **Recommendation**: standardize a refusal envelope across all future tools with
  `required_permission`, `permission_help_key`, `owner_action` (e.g. "Options → Security"),
  `target`, and `retryable_after_grant: true`; include the same information in capability
  records so a model can tell the user before calling. Never include the protected values
  ("you are missing X") only; keep the refusal free of target existence leaks for other
  connections.

## 5. Setup Guide assistant recovery when its selected AI provider is unavailable

- **Verified**: 2C diagnosis is passive and works without contacting the selected provider;
  repair proposals distinguish configuration patches from action-only recommendations; the
  existing waiting/pending UI and `chat_stop`/job cancellation patterns exist for local jobs.
- **Personal observation**: a Guide assistant that depends on a remote model must fail visibly
  with a local, deterministic path: the chapters/checklists and manual steps are already local
  and should not require inference.
- **Recommendation** (for 2D, not implemented): always keep manual Setup Guide chapters and a
  "copy diagnosis" action available; if the assistant model's provider is unavailable, switch
  to a deterministic scripted guidance mode that uses `inspect_setup_guide`/`diagnose_provider`
  output templates without a model; offer an explicit list of configured alternative providers
  and a separate owner approval before using a remote one; never auto-switch providers or
  disclose local diagnostics to a remote model without the applicable disclosure permission;
  let the owner retry with a different model once the provider recovers.

## 6. Scoped MCP exposure to Hermes (future)

- **Verified**: the six tool descriptors are already pure typed definitions with JSON schemas
  and stable names; the service is independent of the GUI and of the chat worker; the existing
  MCP server path (`rcommander mcp --no-ask`) and the capability index already exist. No live
  Hermes–RC connection is implemented or tested in 2C.
- **Personal observation**: exposing the same six tools over MCP with a per-session permission
  grant and read-only annotations would let Hermes inspect providers without giving it
  configuration-write or engine-start capabilities.
- **Recommendation**: later expose only the 2C read-only tool family plus explicit,
  separately-granted proposal tools; map each `AgentToolPermission` to an MCP tool allow-list and
  return the same envelope/reason codes; include resource links/references to evidence rather
  than raw config; require owner confirmation for the MCP server identity and keep
  `content_trust: data_only` labelling; do not expose wallet/credential operations.

## 7. Generic architecture for future image/audio/video/translation tools

- **Verified**: 2C separates (a) typed request/response envelopes with stable reason codes and
  schema version, (b) a scoped permission store independent of the model and of the chat
  policy, (c) a passive service layer, (d) the audit note format, and (e) proposal binding to
  baseline revision/credential generation/target fingerprint. All are provider-agnostic.
- **Personal observation**: asynchronous tools (image/audio/video rendering/translation) share
  the same concerns as provider inference: resource admission, cancellation, progress, artifact
  identity and reviewable effects, not additional provider-specific logic.
- **Recommendation**: generalise the 2C patterns into shared primitives — versioned envelope +
  reason-code catalogue; permission grants with target scopes and revalidation; a job handle
  type with states (queued/running/waiting/cancelled/failed/finished) and deterministic
  continuations using the existing wait/coordination infrastructure; artifact references with
  content digests instead of inline payloads; proposal binding to a baseline revision; and
  audit events that name the permission/grant/target and never carry payload content. Keep
  provider-specific adapters thin, passive inspection separate from active execution, and make
  every new tool opt-in through the same security page and capability catalogue.
