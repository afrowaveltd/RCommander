# Hugging Face UX acceptance and OAuth owner setup (2026-12-25)

## Automated acceptance coverage

| Area | Evidence |
| --- | --- |
| Directory picker (drives/volumes, pasted path, left/right shortcuts, new folder, history, favorites, free space/writability, long/space/Unicode paths, keyboard, cache/invalidation, background worker) | `rc-core::dir_picker` 6/0, `rcommander model::dir_picker` 4/0, `model::hf_storage` 4/0 |
| Folder choice remembered across restart and applied only to its target field | `dir_picker` persistence/cancel tests, `shared_picker_applies_chosen_path_only_to_its_target_field` |
| Existing library after reinstall/dual boot | `hf_storage` reattach/existing-model detection tests, storage identity tests |
| Anonymous public model use | `hf_browser` fixture search/token isolation tests; default account state `Anonymous` |
| Token help, official link, minimum permission guidance | `Docs/HuggingFaceAccountTokenFlow-2026-12-25.md`; localized `hf.account.*` help keys |
| Verify, replace, logout, invalid/under-permission/service states, locked wallet | `model::hf_browser` 9/0 (WhoAmI fixture through broker); `hf_download` 5/0 |
| Error states and continuation | localized error keys + retry paths in browser/storage; `i18n_keys` 5/0 |
| Native rendered window with HF browser + First AI Setup | Xvfb screenshot (`Docs/FirstAiSetupUxAudit-2026-12-25.md`) |

## Official OAuth device flow — what is ready and what the owner must provide

Research (official docs, accessed 2026-12-25):

- Public OAuth apps for native/CLI use **device code flow** (RFC 8628):
  `POST https://huggingface.co/oauth/device` with `client_id` returns
  `device_code`, `user_code`, `verification_uri`, `expires_in`, `interval`;
  the user enters the code on the official page; the app polls
  `POST https://huggingface.co/oauth/token` with
  `grant_type=urn:ietf:params:oauth:grant-type:device_code`, `device_code`,
  `client_id`.
- No client secret is embedded for public apps. The client ID must be created
  by the app owner at `https://huggingface.co/settings/applications/new`.
- `rc-huggingface::auth` already has: corrected `DEVICE_CODE_URL`
  (`/oauth/device`), `DeviceFlow::from_official_response` parser,
  `DeviceFlow::poll_result_from_error` mapping and redacted `Debug` for the
  device code.

Not yet wired in the UI, because two owner inputs are required:

1. **A registered public OAuth client ID** for RCommander. The owner needs to:
   - sign in at `https://huggingface.co/settings/applications/new`;
   - create a public/native application named RCommander (no client secret);
   - enable device flow / redirect URI `http://localhost/callback` if the form
     asks for a redirect (any loopback port is allowed for PKCE auth code);
   - provide the public **client ID** (not a secret) and confirm which scopes
     are approved. Minimal scopes: `openid`, `profile`, `read-repos`;
     `read-memberships` only if private/gated org membership is needed.
2. **An EgressBroker POST grant for the two OAuth endpoints.** The broker
   currently permits POST bodies only for reviewed inference/search operations;
   `POST /oauth/device` and `POST /oauth/token` need a narrow reviewed
   `WebOperation` carrying only the device/token form fields, allowlisted
   origins `https://huggingface.co`, bounded body size and the same
   owner-scoped audit/consent path. Credentials/codes must never be logged.

Once those exist, the UI hook is small: an "Sign in with Hugging Face" button
calls device endpoint through the broker, displays `user_code` and opens
`verification_uri` with the system browser (credentials are typed only on the
official site), polls the token endpoint with the existing `DeviceFlow` parser,
then verifies the resulting token with the existing `whoami-v2` flow and stores
it only in the owner-scoped wallet after successful verification. Until then the
paste-token flow remains fully usable and safe.
