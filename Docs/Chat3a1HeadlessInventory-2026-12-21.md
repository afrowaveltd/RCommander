# CHAT.3a.1 — headless project inventory and fit decision (2026-12-21, first slice)

## Delivered

- `rc_runtime::project_transfer`: pure, network-free inventory and fit module.
  * `build_inventory` builds a revisioned, receiving-participant/account-scoped
    inventory of ordered project entries (requirements, corrections, decisions,
    rejected approaches, failed attempts, test results, artifact revisions,
    open questions, confirmed effects, pending operations, partial text,
    workspace revision). Private/other-audience entries never enter it, and
    original ids, revisions, authors, partial markers and attachment references
    are preserved.
  * Entry access distinguishes included content, reference-only, redacted and
    unavailable evidence. An essential missing source pauses continuation; a
    non-essential reference/redaction is an explicit omission.
  * `decide_transfer` remeasures the complete authorized request with
    `chat_context::project` (framing, instructions, active turn, tool schema,
    tool-result headroom, shared output budget with reasoning counted once).
    It returns `FullHistory`, `ReducedContextWithLookup` with an index of
    original entries/revisions and shortfall, or `Paused` with a typed reason.
    An unknown destination window is explicitly `UnknownContextWindow`, never
    unlimited. Excerpt-only disclosure cannot become full-history permission.
    Identity/conversation/task/delegation, language, reasoning, required tools,
    reasoning budget, price and budget checks are evaluated before fit.
- `rc_core::handover`: candidate window is `Option<u64>` and unknown is
  `handover.wait.context_unknown`; candidate languages no longer carry a fixed
  en/cs/ar list (empty means no verified restriction, and the requested
  language is carried separately).
- Recovery handover removes fixed values: `PendingRestart` and the durable
  `QueuedHandover` carry the frozen participant identity, turn sequence,
  requested language, requested reasoning and offered required tools. The chat
  turn records the participant identity (conversation id/owner), monotonic turn
  number, live `settings.language`, the requested reasoning preference from the
  generation plan, and offered tool names. The handover policy uses catalogue
  `effective_context_tokens()` without a `u64::MAX` fallback, effective
  ToolCalling/Reasoning capabilities, and the frozen requirements.

## Tests (mock/recording, no paid calls)

- 5 `project_transfer` tests: full authorized Czech history from a compressed
  source (correction, rejected approach, artifact revisions, write receipt,
  partial text), private marker absent, exact-fit boundary and one token over;
  unknown window explicit; reduced transfer with lookup and mandatory overflow
  pause; disclosure/identity/language/reasoning/tool/source gates; delegation
  identities, unknown price and budget.
- 1 `handover_queue` restart test preserving requested identity/language/
  thinking/tools without provider reasoning.
- 2 rcommander tests: a Czech turn with reasoning preference and offered tools
  freezes real requirements; handover preserves them and rejects an unknown
  destination window.
- Existing handover tests stay green with unknown-window policy.

## Remaining CHAT.3a.1 scope

Preview UI consent/dispatch wiring, indexed retrieval tool for reduced
transfers with per-read permission checks, changed-history/stale-preview
rejection, destination profile resolution and a live recording-provider
end-to-end test remain. CHAT.3a.1 stays partial; no history filter or
reviewed-remote restriction was weakened.
