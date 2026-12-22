# CHAT.3a.1 — preview, consent, dispatch and indexed lookup (2026-12-22, headless)

## Delivered

`rc_runtime::project_transfer` now carries the complete headless transfer protocol
after `prepare_transfer`'s fit decision:

- **Preview binding**: `TransferPreviewRecord` contains a stable SHA-256 digest
  over the authorized inventory (ids, revisions, contents, audience), destination
  identity/account/endpoint/provider/model, disclosure, language, reasoning,
  required tools, reserves, fit decision, preview and exact payload messages.
  Any history, destination, reserve or capacity change invalidates the preview.
  The preview includes stored history size, projected outgoing tokens, usable
  space, reserves, omissions, included entry ids/revisions, estimated cost and
  source compressed-view flag.
- **Consent**:
  * `TransferConsent::Manual { preview_digest, approved_at }` or
    `TransferConsent::Automatic { scope_id, preview_digest, approved_at }`.
  * Manual and automatic consent refuse a paused decision.
  * Automatic takeover requires a matching `PreapprovedTransferScope`: same
    conversation/task/participants, account, endpoint, provider, model,
    transfer mode (`FullHistory` or `ReducedContextWithLookup`), full-history
    disclosure, cost/budget (unknown price cannot match a budget), outgoing
    token ceiling and expiry. A remembered route preference is not a scope and
    cannot authorize; a scope cannot widen consent to another route.
- **Dispatch revalidation**: `dispatch_transfer` reprepares the current request
  and refuses a stale preview (`StalePreview`), missing/mismatched consent
  digest, missing/inactive/mismatched single-writer claim, or paused decision.
  It then records a serializable receipt and returns the exact payload plan.
  A duplicate dispatch for the same preview digest returns
  `AlreadyDispatched(receipt)` without a second plan.
- **Crash recovery**: `TransferJournal` is serializable and has atomic
  save/load (`*.json.tmp` + rename) with a version check. It carries receipts
  (transfer id, preview digest, inventory revision, identities, mode, counts,
  cost, time, carried evidence ids) and no credentials, grants, private
  markers or provider reasoning. Reloading after restart prevents duplicate
  dispatch; a crash before any dispatch leaves an empty journal and permits one
  dispatch.
- **Reduced context with look-up**: the reduced decision now retains a
  projected payload containing the exact system instructions, every essential
  entry and the active turn; non-essential entries omitted by capacity are
  listed as omissions and reachable through the lookup index.
  `lookup_original` and `lookup_neighbors` recheck receiving
  participant/account and full-history disclosure on every read, require the
  exact revision, and refuse reference-only/redacted/unavailable originals
  instead of silently returning them.

## Tests

`project_transfer` now has 11 tests (6 new): exact preview digest/stale preview
after history or destination change, duplicate refusal, refusal/missing
consent/writer-claim failures leave source and journal intact, automatic scope
route/mode/budget/expiry/permission checks, reduced dispatch mandatory payload
plus per-read lookup permission/redaction/unavailable/neighbour checks, crash
journal atomic persistence and duplicate prevention with no secret leakage, and
paused unknown-window/excerpt-only/missing-essential cases never produce
consent or dispatch. No provider/network call or paid test is used.

## Boundaries

This is the headless preview/consent/dispatch contract. The desktop
conversation/room UI that builds the inventory from live transcripts, presents
the preview and records owner consent, and the actual chat dispatch wiring that
feeds `dispatch_transfer`'s payload into a provider, remain next. CHAT.3a.1
stays partial; reviewed remote and history-filter restrictions are unchanged.
