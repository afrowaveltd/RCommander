# Provider API key storage indicator (2026-12-22)

## Delivered

- `model::ProviderKeyStatus` (`Stored`, `Missing`, `Locked`, `Unavailable`) and a
  cached provider-key presence model in `routing.rs`. Presence uses the same
  `ProviderConnection::provider_secret_id()` as inference (kind, connection id,
  normalized endpoint). Only a status leaves the resolver; key characters,
  length and fingerprints are never returned, stored in settings or shown.
- `Locked` covers a wallet file that is not unlocked and a pending key saved
  while the wallet is locked; `Unavailable` covers wallet lookup errors or an
  invalid endpoint slot.
- `remember_provider_key` now treats wallet persistence atomically: a failed
  write rolls back the in-memory set/delete and reports an error, so a failed
  save cannot appear as stored and a failed replacement keeps the old key.
- Model status cache has a generation counter; wallet lock/unlock/reset,
  store replacement and key changes invalidate it, stale results applied with
  an old generation are ignored, and `refresh_provider_key_statuses` is the
  only explicit read path.
- Options → Models and routing shows a persistent localized status label next
  to each write-only key field: **Key stored / Klíč uložen**, **No key stored /
  Klíč není uložen**, **Wallet locked / Peněženka je uzamčena**, **Wallet
  unavailable / Peněženka není dostupná** (plus Arabic labels). The page
  refreshes on open, draft rebinding (slot change), wallet lock/unlock and key
  changes; it never refreshes on every repaint and never contacts a provider.

## Tests (isolated wallets, zero provider traffic)

- Model tests: absent, saved, replaced, removed, restart (locked then
  unlocked), two connections to the same provider, endpoint rebinding,
  locked/unavailable, stale generation rejection, failed write for absent and
  existing keys (rollback restores the old key), and a panicking provider
  fixture proving refresh makes no provider call.
- UI harness tests: status labels in EN/CS/AR for stored/missing/locked/
  unavailable, no secret material in settings or cached status, and live
  lock/unlock refresh while the settings page stays open.

## Boundaries

Storage presence is local only; key validity remains a separate action and no
provider discovery, balance read or paid inference occurs. No existing
credential, approval or egress rule changed.
