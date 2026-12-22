# CHAT.3a.1 — transfer lifecycle, crash recovery and live permission lookup (2026-12-22)

## Delivered

- **Transfer lifecycle in `TransferJournal`**: versioned `TransferLifecycleRecord`
  per preview digest with identity, destination, mode, `Prepared` / `Approved` /
  `Dispatching` / `Dispatched` / `Cancelled` phase, timestamps and receipt.
  `record_prepared`, `record_approval` and `cancel_transfer` implement explicit
  transitions; approval refuses cancelled, already-dispatched or dispatching
  records (dispatching returns `OutcomeUnknown`).
- **Two-phase dispatch**: `begin_dispatch_transfer` validates consent, scope,
  live claim and stale preview, then records `Dispatching` and returns the exact
  payload plan. The caller persists the journal, sends the payload and calls
  `complete_dispatch_transfer` with the receipt. A crash or restart between
  phases leaves `Dispatching`; a retry returns `OutcomeUnknown` and does not
  start a second send. `dispatch_transfer` remains the atomic headless wrapper
  and refuses duplicates with the stored receipt.
- **Real single-writer claim verification**: `WriterClaimVerifier` checks the
  presented token against the authoritative holder. `HandoverQueueStore`
  verifies the exact on-disk lease (conversation, token and unexpired deadline)
  via `lease_is_held_by`; `HandoverLease` gained `conversation()` and
  `is_still_owned_at(now)` and `LeaseClaimVerifier` verifies a held lease.
  An expired or taken-over lease invalidates the old holder's claim.
- **Per-read live permission**: `LookupAuthority` is called on every
  `lookup_original` and for every included entry returned by `lookup_neighbors`;
  a mutable authority can revoke permission between reads and the next read is
  refused with `PermissionDenied`. Static audience/disclosure, exact revision
  and redacted/unavailable/reference-only checks remain.
- All lifecycle records and receipts carry no credentials, provider reasoning
  or conversation content; journal save remains atomic and versioned.

## Tests (rc-runtime `project_transfer`, 14 total)

New cases: real `HandoverQueueStore` lease holder verification, expired/taken-over
claim rejection, crash between `Dispatching` and `Dispatched` returning
`OutcomeUnknown` without resend, completion then duplicate refusal, prepared/
approved/cancelled transitions and restart, and live revocable lookup authority
checking every read and every returned neighbour. No network/paid call.

## Next

Build the inventory from the live chat/room transcript, expose preview/consent
UI, dispatch the plan through the provider path, and add recording-provider
end-to-end tests.
