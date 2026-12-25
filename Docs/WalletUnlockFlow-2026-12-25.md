# Wallet unlock flow — forms that lead to the fix (2026-12-25)

## Problem

The encrypted credential wallet (`secrets.enc`) is unlocked only for the running
session. When a feature needed a secret while no wallet existed yet or the
existing wallet was still locked, several surfaces only stated the problem:

- the Hugging Face account panel showed "Waiting for wallet unlock" with a hint
  but no button to unlock or create the wallet;
- saving an API key on *Options → Models* left a "Wallet locked" status and a
  plain notice with no way to open the form;
- the GitHub connection page showed "Token missing" even when a token was stored
  in the locked wallet, and *Check configuration* / *Reconnect* failed with
  misleading messages;
- `remember_password` after a successful FTP/SFTP connection left "Unlock the
  credential store to remember this password" in the status line with no form;
- the wallet command was reachable only through *Configuration → Credential
  store…*, and nothing on the settings pages said where the wallet lives.

## What changed

- **One wallet entry point.** `Model::wallet_locked()`, `wallet_uninitialized()`,
  `wallet_action_key()` ("Unlock wallet" / "Create wallet") and
  `open_wallet_dialog(reason)` open the existing `Dialog::UnlockSecrets` form
  with the correct create or unlock wording. A reason key is shown at the top of
  the form, and a second request never stacks a duplicate form.
- **The wallet form no longer closes the whole dialog stack.** Submitting a
  successful unlock returns `DialogAction::Close` for the top dialog only; the
  page that opened the form (Options) stays underneath with its state. An
  existing wallet is opened with `unlock_existing_secrets` (localized wrong
  passphrase message, never create/reset); only the create/start-over path writes
  a new store. Validation messages are localized (EN/CS/AR).
- **Hugging Face token flow.** A verified token that lands in the pending queue
  opens the wallet form automatically (reason `wallet.reason.hf_token`). The
  account panel's wallet-locked state carries an Unlock/Create wallet button;
  *Verify stored token* and *Disconnect locally* open the same form instead of
  failing at a dead end. Unlocking still moves pending secrets and auto-verifies
  when the browser is open.
- **Provider API keys (Options → Models).** A `Wallet locked` status carries an
  Unlock/Create wallet button; saving a key while the wallet is locked opens the
  form and the status refreshes to "Key stored" after unlocking. The stale
  pending notice is cleared once the wallet is unlocked.
- **GitHub connection.** The page shows the wallet state with an Unlock/Create
  wallet button, reports "Waiting for wallet unlock" instead of "Token missing"
  while a locked wallet hides a configured token, and Save (with a token), Check
  and Reconnect open the wallet form. `github_connection_save` now actually
  persists a token saved in an unlocked wallet (it previously only changed the
  in-memory store until restart); a locked/missing wallet queues the token in
  `pending_secrets` so unlocking writes it; a failed persistence rolls the
  in-memory token back.
- **Saved connection passwords.** `remember_password_after_connect` calls the
  existing `remember_password` and opens the wallet form (reason
  `wallet.reason.password`) when the password was only queued in memory.
- **Options → Security** has a Credential wallet section: state (unlocked with
  count / locked / not created yet), Lock wallet, and Unlock/Create wallet. The
  Providers view shows the same state and action when the wallet is not active.
- **The wallet form is drawn in `Order::Foreground`** so it can never hide behind
  the Hugging Face browser or Providers window that asked for it.
- Locale keys added in both `locales/` and `crates/rc-i18n/locales/` for EN, CS
  and AR; Configuration help (EN/CS) updated. A small `rc-runtime` Windows-only
  unused-variable warning that blocked strict Clippy was removed.

## Tests added

- `model::github_connections::tests::a_token_saved_to_an_unlocked_wallet_is_persisted_and_restored_after_restart`
- `model::github_connections::tests::a_token_saved_while_the_wallet_is_locked_waits_and_is_persisted_on_unlock`
- `model::hf_browser::tests::a_verified_token_with_a_locked_wallet_offers_the_wallet_form`
- `model::tests::wallet_helpers_follow_the_create_locked_and_unlocked_states`
- `model::tests::remembering_a_password_without_a_wallet_offers_the_wallet_form`
- `ui_smoke::the_wallet_form_opens_from_options_and_returns_to_the_same_page`
- `ui_smoke::the_locked_hf_account_panel_opens_the_wallet_form_directly`
- `ui_smoke::a_locked_provider_key_status_offers_the_wallet_form`
- `i18n_keys` (both packs carry all new keys; existing tests remain green)

## Boundaries

- The auto-opened form on a successful Hugging Face verification is covered by
  the model test with the loopback `WhoAmI` fixture; the real `huggingface.co`
  flow was not exercised in this pass.
- The wallet form covers the create/unlock/lock states. OS keyring backends
  remain out of scope (13.4 keeps the encrypted portable file).
- No secret value is logged, shown or written into settings; the form's
  write-only fields keep their existing clearing behavior.
