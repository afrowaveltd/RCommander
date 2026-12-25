# Hugging Face account token flow and OAuth availability (2026-12-25)

## Token flow

Account states are explicit in `model::hf_browser::HfAccountState` and shown in
the browser's account panel:

- `Anonymous`: public search/download without an account.
- `TokenMissing`: no token stored when a private/gated action needs one.
- `StoredUnverified`: token exists in the wallet but has not been checked yet.
- `WalletLocked`: token waits for the profile wallet to be unlocked.
- `Verified { username }`: `whoami-v2` confirmed the account and read access;
  the account name is displayed.
- `InvalidToken`: 401/revoked token.
- `InsufficientPermission`: valid token without repository read access.
- `ServiceUnavailable`: network/5xx/transport failure.

`hf_connect_token` validates the pasted token (password field, cleared on
submit, never logged or included in state/debug), then verifies it on a worker
thread against `https://huggingface.co/api/whoami-v2` through
`BrokerHubTransport`/EgressBroker and the existing HF Hub grant (loopback
fixture override only in tests). `WhoAmI` parses the official response:
account name, token role (`read`/`write`/`admin` or `fineGrained`), fine-grained
global/scoped permissions (`repo.content.read`) and `canReadGatedRepos`. The
token is written to the owner-scoped secret store only after successful
verification and persistence.

An invalid, under-permissioned or unreachable replacement never modifies a
working stored token: the previous verified state and token are kept and a
localized "replacement rejected; existing connection kept" detail is shown.
Stored tokens can be re-verified (`hf_verify_stored_token`); verification
results are fenced by job id, owner and epoch so logout, token change, profile
switch or an interrupted worker cannot promote a stale result. Closing the
worker channel reports `ServiceUnavailable` instead of hanging.

Wallet integration: a token entered while the profile wallet is locked stays in
pending secrets with state `WalletLocked`; unlocking moves it into the
encrypted store and switches to `StoredUnverified` (auto-verify when the
browser is open). Locking a wallet that held a verified token switches to
`WalletLocked`. `hf_logout` refuses while an encrypted wallet file is locked
(`hf.error.wallet_locked`) rather than claiming the on-disk token was removed;
with an unlocked or in-memory-only wallet it deletes the token and clears
identity, pending verification and account state.

The token help panel explains anonymous vs account use, links the official
token page (`https://huggingface.co/settings/tokens`), recommends the minimum
read-only permission (`repo.content.read` / public gated repo read only for
gated models) and warns against write/billing/inference permissions.

## Official OAuth availability for desktop apps

Researched from the official Hugging Face documentation
(https://huggingface.co/docs/hub/en/oauth and the `hf auth whoami --raw` CLI
guide, accessed 2026-12-25):

- Hugging Face supports public OAuth apps without a client secret for native
  apps/CLIs, using the **device code flow** (RFC 8628): `POST
  https://huggingface.co/oauth/device` returns `device_code`, `user_code`,
  `verification_uri`, `expires_in`, `interval`; the user enters the code on the
  official page; the app polls `POST https://huggingface.co/oauth/token` with
  `grant_type=urn:ietf:params:oauth:grant-type:device_code`, `device_code` and
  `client_id`.
- Authorization-code + PKCE is also supported for native apps with loopback
  redirect URIs (`http://localhost/...`, any port) and an app-specific public
  client ID; tokens can be verified with `GET /api/whoami-v2`.
- No OAuth client secret may be embedded in a binary. An app must be created at
  `https://huggingface.co/settings/applications/new` to obtain a public client
  ID.

Existing contracts in `rc-huggingface::auth` (`OAuthFlow`, `Pkce`,
`DeviceFlow`, `AccountManager`) are now aligned with the official endpoints:
`DEVICE_CODE_URL` was corrected from `/oauth/device/code` to `/oauth/device`,
`DeviceFlow::from_official_response` parses the official device response,
`DeviceFlow::poll_result_from_error` maps `authorization_pending`, `slow_down`,
`access_denied`, `expired_token`, and `Debug` redacts `device_code`.

Not wired yet: RCommander has no registered public OAuth client ID and the
EgressBroker currently allows POST bodies only for reviewed inference/search
scopes, so there is no device-code login button yet. The credentials for the
paste flow are obtained only on the official Hugging Face site; RCommander
never asks for the account password.

## Verification

- `cargo test --locked -p rcommander --lib model::hf_browser`: 9 passed, 0 failed.
- `cargo test --locked -p rcommander --lib model::hf_download`: 5 passed, 0 failed.
- `cargo test --locked -p rc-huggingface --lib`: 38 passed, 0 failed.
- `cargo test --locked -p rcommander --test i18n_keys`: 5 passed, 0 failed.
- `cargo clippy --locked -p rc-core -p rc-huggingface -p rcommander --lib --tests -- -D warnings`: clean.
