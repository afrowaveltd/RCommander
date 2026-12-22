# CHAT.3a.1 stabilization — review findings and verified fixes (2026-12-22)

This stabilization pass addresses the owner's source-code review of CHAT.3a.1
(`7595e1b`, `44339bb`, `afdf372`) before automatic hand-off between providers is
enabled. Scope remains the explicit preview/consent transfer path; no paid provider
calls were made and no production Ollama configuration was changed.

## 1. P0 — Revalidation before dispatch

* **Verified and fixed.** `Model::confirm_pending_transfer` no longer trusts the
  request stored by the preview. It rebuilds the complete request from the current
  chat transcript plus the current draft (or the current room transcript and public
  addressee), including participants, conversation/task identity, live provider
  binding, context window, reserve values and a two-pass price estimate based on the
  actual outgoing request.
* The rebuilt `PreparedTransfer` digest is compared with the approved preview digest.
  Any relevant change discards the old consent, keeps the draft, stores a fresh
  `Prepared` record, replaces `pending_transfer` with the new preview and reports
  `transfer.error.stale`; the preview dialog stays open on the updated digest.
* The dispatch itself then re-enters `TransferSession::open`, which independently
  re-runs `begin_dispatch_transfer` validation (consent digest, disclosure, language,
  tools, window, mandatory sources, budget, real writer claim). No provider request
  leaves on a stale consent.
* `TransferPreview` now exposes remaining window capacity and the original
  shortfall for reduced transfers; preview UI shows both.

## 2. P0 — Single-writer claim through the whole provider turn

* **Verified and fixed for the live path.** `rc-runtime::project_transfer::live`
  adds `TransferSession`: acquires the existing `HandoverQueueStore` lease for the
  conversation under a fresh token, verifies the exact lease token/deadline in
  `begin`, persists `Dispatching` under that lease with a unique temporary file +
  `fsync` + rename + directory sync, and starts the existing `LeaseHeartbeat` for the
  long provider turn.
* Lifecycle phases now distinguish `Prepared`, `Approved`, `Dispatching` (accepted
  internally), `ProviderStarted` (actual provider request started) and `Dispatched`
  (confirmed provider result), plus `Cancelled`. Chat `RoundStarted` and room
  `ProviderStarted` events advance the session. `Dispatched` is written only from the
  chat/room terminal result after the provider actually returned, never merely from
  worker spawn.
* A provider failure before the request started closes `Dispatching` safely as
  `Cancelled`. A failure after `ProviderStarted`, an owner stop (`chat_stop`,
  `room_interrupt`) and a crash leave the record unresolved; no automatic recovery,
  provider retry or handover branch runs for a transfer turn (`transfer_turn_fenced`).
* A late provider reply after the lease was lost is withheld (not committed to the
  transcript) and leaves the record unresolved.
* Journal writes: per-conversation hashed path under `transfers/`; validation that all
  records match the conversation; atomic save with lease ownership recheck before and
  after write; failures abort before any provider request. `TransferSession::open`
  refuses an unresolved conversation record and concurrent lease acquisition returns
  `Claim`.

## 3. P0 — Group-room privacy

* **Verified and fixed.** `room_turn_view` now enforces the current turn's privacy
  scope: a public turn uses only public history, even when the addressed agent may
  privately read earlier messages; a private turn may use its authorized private
  history plus public history; other participants' private messages stay isolated.
* Existing participant digests are invalidated for a public turn when any digest entry
  is not authorized by the current turn's public-only view, so a previously created
  digest cannot carry a private aside into a public answer.
* `room_inventory` for transfer previews includes only public messages visible to the
  addressed participant. Tests cover the same-agent private-then-public scenario at
  both room-turn provider request level and transfer-inventory level.

## 4. P1 — Delegation and accuracy

* Valid `delegated_from` identity remains separate from independent checks: runtime
  regression test `valid_delegation_still_checks_every_independent_authorization_and_fit_rule`
  covers receiving participant/account, disclosure, language, reasoning, tools,
  context capacity, price/budget and mandatory source availability with valid delegation
  combined with each invalid/missing permission.
* Reduced preview structurally reports stored original history tokens, actual
  outgoing/payload size, exact included `(id, revision)` pairs, omissions, remaining
  capacity, shortfall and actual-request price estimate; reserves are counted once in
  `WindowShare::occupied`. The 300k-token history / 1M-window and one-token shortfall
  cases are pinned by runtime tests.

## 5. P1 — Live lookup permission and original revision binding

* **Verified and fixed.** Every `lookup_transfer_original` and every neighbour read
  rebuilds the live destination/transcript request, rechecks selected
  provider/model/account/endpoint, receiving participant binding, full-history
  disclosure and conversation identity, and refuses when the live destination or
  history changed.
* The dispatch receipt now carries a content-free manifest with exact
  `(id, revision, author, role, kind, included, omission reason, content SHA-256)`.
  Lookup refuses changed content even under the same message id/revision; pending
  preview lookup similarly requires the freshly rebuilt digest to match the preview.
* Historical receipts/manifests are metadata only and never grant authority: restart
  lookup rebuilds live permission and matches the recipient-bound receipt manifest;
  clearing conversation/room binding or changing destination revokes the next read.
  Tests cover restart lookup, changed content, wrong revision, neighbour lookup and
  live revocation.

## 6. P2 — Interrupted-transfer resolution and history browser

* Added `Dialog::TransferUncertain` with transfer id, target model/provider/account/
  endpoint, prepared/accepted/provider-started timestamps, last safe phase and a
  plain statement of whether a provider request may have been sent or billed. The
  only resolution is explicit **Close without resending**; subsequent sending requires
  a new preview and consent. Opening preview while a record is unresolved routes to
  this dialog.
* Added `Dialog::TransferBrowser`: paged metadata rows (15 per page) from the pending
  preview or the durable receipt manifest, showing included/omitted/reason and lookup
  availability. Selecting a row fetches only that exact original through live lookup
  and shows its author/id/revision plus authorized neighbors; no full transcript is
  loaded into the UI. Errors are localized.

## 7. Localization and verification

All new strings are present in EN, CS and AR in both `locales/` and
`crates/rc-i18n/locales/` (key sets validated by rc-i18n tests).

Focused evidence:
* `cargo test --locked -p rc-runtime --lib project_transfer` — 20 passed (including
  3 live lease/session tests).
* `cargo test --locked -p rcommander --lib project_transfer` — 10 passed (including stale preview, interrupted resolution, restart/browser and provider-failure-after-start).
* Room privacy tests `a_public_turn_never_inherits_the_same_agents_private_aside_or_stale_digest` and `one_participants_digest_never_carries_another_agents_private_history` — passed after updating the old expectation that allowed the same agent's private content in its public answer.
* `cargo test --locked -p rcommander --lib a_public_turn_never_inherits` — passed.
* `cargo test --locked -p rc-i18n` — 68 passed.

Local workspace gates: fmt check clean; strict Clippy clean; `cargo test --locked --workspace` **4,115 passed, 0 failed, 48 ignored**; `--all-targets` **4,092 passed, 0 failed, 48 ignored**; release build exit 0. CI and Windows results are recorded in `ImplementationStatus.md` and `DevelopmentHandoff.md`.

## 8. Remaining limitations (plain)

* Automatic preview/consent on model switch and automatic shared-room transfers are
  still not enabled; the owner approval remains an explicit action.
* A lease heartbeat cannot be fast-forwarded in unit tests without waiting 300 s;
  the underlying `LeaseHeartbeat` renew loop is covered by its existing tests, and the
  session tests cover expiry/takeover, writer-loss refusal, crash unresolved state and
  explicit reconciliation.
* Native Windows execution of this stabilization slice is recorded separately; Linux
  and CI results are not a substitute for Windows runtime verification.

## Windows native verification (SLAVEK-WIN11)

Commit `c10d08f` was synced to `C:\Users\vmware\RCommander-main` and tested natively on
Windows 11 (Rust 1.100.1 MSVC, vcpkg OpenSSL 3.5.10 x64-windows-static-md):

* `cargo test --locked -p rc-runtime --lib project_transfer` — **20 passed, 0 failed**
* `cargo test --locked -p rcommander --lib project_transfer` — **10 passed, 0 failed**
* `cargo test --locked -p rcommander --lib a_public_turn_never_inherits` — **1 passed, 0 failed**
* `cargo test --locked -p rc-i18n --lib` — **68 passed, 0 failed**

These are targeted native tests; the full Windows release build/CI job is reported
separately in `ImplementationStatus.md`/`DevelopmentHandoff.md`.

## CI evidence for `c10d08f`

* [Quality gates 51184493335](https://github.com/afrowaveltd/RCommander/actions/runs/51184493335) — **success** on `c10d08f790d4cd885af9278544b38a0845b41cb1` (Linux workspace 18m20s, Windows authentication guard 22m9s; opt-in SFTP/UI-snapshot/Windows artifact jobs skipped by workflow conditions).
* [Linux UI regressions 51184493349](https://github.com/afrowaveltd/RCommander/actions/runs/51184493349) — **success** on the same commit.
