# CHAT.3a.1 — live chat/room integration, preview/consent UI and provider dispatch (2026-12-22)

## Delivered

- **Inventory from the real transcripts** (`crates/rcommander/src/model/transfer.rs`):
  * Chat inventory uses the actual `ChatSession.lines` with stable `chat-<seq>` ids,
    revision from the turn sequence, the first owner requirement and detected
    corrections marked essential, streaming model text marked partial, and
    application-withheld/local-context lines kept out of the inventory
    (`SourceEntry::private`), so they never enter previews, digests, payloads or lookups.
  * Room inventory uses the actual `Room.messages` visible to the addressed
    participant. Private messages visible only to other participants never enter
    the inventory; public messages are project audience and private messages are
    scoped to the listed participant.
- **Preview and consent UI**:
  * `Dialog::TransferPreview` renders the destination label/account/endpoint, the
    transfer mode (full history / reduced with lookup / paused), history/outgoing/
    window/usable sizes, included and omitted counts, omissions note and a pause
    reason. Approve is enabled only for a dispatchable decision; Cancel or closing
    the window cancels the preview and preserves the draft. Cancel records a
    `Cancelled` lifecycle phase for the exact digest.
  * Chat window toolbar has "Preview project transfer" (enabled with a non-empty
    draft); the room composer has the same action for `PublicTo` one-agent turns.
    New i18n keys exist in en/cs/ar in both locale copies.
- **Live destination and dispatch**:
  * Chat destination resolves the selected/available catalogue binding: account,
    endpoint, provider, model, effective window (unknown stays unknown and pauses),
    tool capability and estimated cost. Private conversations and remote models
    without `allow_remote_models` are refused before any preview.
  * `prepare_transfer` measures the complete authorized request. Whenever the full
    history fits the target window it is sent as `FullHistory`; reduced context is
    chosen only on real capacity shortage, keeps essential facts and active turn,
    and lists omissions with exact revisions.
  * Approving acquires the real `HandoverQueueStore` single-writer lease for the
    conversation and verifies the exact token/expiry through `WriterClaimVerifier`;
    the transfer journal is persisted as `Prepared` at preview, `Dispatching`
    before provider start and `Dispatched` with receipt after the real send path
    accepts the turn. A crash in `Dispatching` returns `OutcomeUnknown` and never
    re-sends (tested).
  * Chat dispatch carries the approved `Plan.messages` into the ordinary
    `chat_send_request` path and skips the generic projection pass, so the plan
    decided by the target window is what reaches the provider. Room dispatch
    carries the same plan into the room worker for the addressed participant and
    commits the answer through the normal room path. Nothing is re-compressed
    when the full history fits.
- **Live indexed lookup**: `Model::lookup_transfer_original` serves the latest
  live chat/room transfer inventory and rechecks on every read that the
  conversation is still the same/open, the room participant still exists, a
  private chat stays refused and a remote destination still has
  `allow_remote_models`; exact revision and audience/redaction rules come from
  `lookup_original`.

## Tests (recording provider / recording backend; no network or paid call)

`crates/rcommander/src/model/chat/tests/project_transfer.rs` (5):
live chat full-history preview/dispatch with withheld line excluded, one provider
turn, exact active turn once and metadata-only journal; small-window reduced
transfer with essential/active preserved, omission lookup before and after
dispatch, and refusal after live conversation revocation; cancel leaves draft and
provider untouched and records `Cancelled`; live room transfer from actual room
transcript through the room worker; crashed `Dispatching` transfer refuses retry
and never calls the provider.

`crates/rcommander/src/model/transfer.rs` unit test: room private messages do not
enter another participant's inventory. UI test in `ui/dialogs/workspace_tests.rs`:
preview dialog shows destination/mode/actions and Cancel closes/preserves draft.

## Boundaries

- Preview is opened from the explicit toolbar/composer action, not automatically
  on every model switch or automatic failover.
- Chat lookup is exposed in the model API and covered by tests; the desktop UI
  does not yet show a lookup browser or a resolution control for an interrupted
  `Dispatching` record.
- Room transfer currently targets one addressed participant from the group room
  and dispatches a plain provider turn (the room's no-tools/narrow contract);
  shared-room failover/automatic transfer remains future work.
