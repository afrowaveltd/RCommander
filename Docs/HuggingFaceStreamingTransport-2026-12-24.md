# Hugging Face streaming download transport (HF.3)

Owner direction, 2026-12-24. Priority 1 of the HF user journey.

## What changed

- **Exact redirect re-authorization without credential leakage.** `rc-network`
  keeps the sanitized redirect evidence (`EgressError::Redirect { location }`)
  and adds `RedirectTarget` with the exact `Location` (including a signed query)
  whose `Debug` prints only the sanitized form. `EgressError::redirect_target()`
  exposes it for an explicit follow-up authorization; audit notes and `Display`
  still use the sanitized location.
- **Typed downloader outcomes.** `rc_huggingface::download::DownloadError` adds
  `Timeout`, `NotFound`, `ValidatorChanged`, `RedirectRefused` and
  `BudgetExhausted`. A refused `416` on a partial file is `InvalidRange` (adapter
  restarts from zero), and a complete partial file is verified and published
  without an invalid `bytes=N-(N-1)` range request or network exchange.
- **Dedicated manifest grant.** `model::hf_transport::ensure_download_grant`
  registers a per-receipt Download-only grant for `huggingface.co`, the LFS CDNs
  and the Xet CAS hosts, with `total_bytes = receipt.network.max_bytes`, a
  bounded request count (`16 × files`, minimum 16), a per-request response
  ceiling of the largest file plus 1 MiB and the configured exchange deadline.
  It stays separate from the Hub metadata Fetch/Download grant.
- **Production streaming adapter.** `BrokerDownloadTransport` implements
  `DownloadTransport` over the shared `EgressBroker`:
  - each response is streamed through `EgressResponse::for_each_chunk` into the
    staging sink, so RAM stays constant;
  - `Range: bytes=start-end` and `If-Range: <validator>` are sent on resume;
  - a `206` whose validator changed is closed and restarted once from zero
    (never appended to stale bytes);
  - every redirect hop is explicitly authorized by the broker, relative
    locations are resolved, HTTPS→HTTP downgrades are refused outside loopback,
    and userinfo/fragments are rejected;
  - a bearer token is attached only to the exact `https://huggingface.co` host,
    never to `cdn-lfs*.huggingface.co`, Xet `hf.co` hosts or plain HTTP;
  - an expired signed CDN URL (`401/403/410` after a redirect) is refreshed by
    re-resolving the approved Hub URL within the attempt budget;
  - `429` honours `Retry-After` (clamped by `max_retry_delay`), `5xx/408`/
    connection failures retry with bounded exponential backoff, total attempts
    and redirect hops are bounded, phase timeouts are configured
    (`first_response_timeout`, `stream_inactivity`);
  - revoked/expired grants and a mid-transfer revocation stop with
    `Unauthorized`; a cancelled `StreamControl` stops with `Cancelled`.
  - a resumed request reserves only the remaining manifest budget, so a
    retry/resume inside the same grant does not need a second approval.

## Verification

- `cargo test --locked -p rc-huggingface`: **31/0**.
- `cargo test --locked -p rc-network`: **111/0** unit, integration `connect_tls`
  **1/0**, doc-test **1/0**.
- `cargo clippy --locked -p rc-network -p rc-huggingface --all-targets -- -D warnings`
  clean; `cargo clippy --locked -p rcommander --lib --tests -- -D warnings` clean.

New local HTTP server tests in `model::hf_transport` (**11/0**):

- real 17 MiB + 123 B transfer streamed in many bounded chunks (max chunk
  ≤ 256 KiB), SHA-256 verified and atomically published;
- interrupted connection keeps 120 KiB of staging, resume sends
  `Range`/`If-Range`, completes, verifies and publishes without overwrite;
- redirect to a second approved loopback origin, first signed URL expires
  (`403`), refreshed URL succeeds; unapproved redirect origin is refused with
  **zero** connections and no query token in the evidence/error;
- `429 Retry-After: 1` is honoured (≥ 900 ms), `503` stops after 3 bounded
  attempts;
- stalled response produces `DownloadError::Timeout` within the phase timeout;
- revoking the grant mid-transfer stops with `WaitingForAuthorization`, keeps
  partial staging and publishes nothing;
- changed ETag on `206` restarts from zero (requests: no Range, Range, no Range)
  and publishes the correct content.

Grant/credential unit assertions cover the dedicated grant identity/budget,
exact-host bearer scope and redirect URL resolution.

## Deliberately not done / unverified

- Desktop Download Manager UI and job controller (next slice).
- Native Windows run and hosted CI for this revision (pending; local Linux only).
- A dedicated proxy-recording fixture: the adapter passes `ProxySettings`
  through the broker's `get_request`, but a local proxy hop is not separately
  recorded in this slice.
- Live huggingface.co traffic; all evidence is local loopback fixtures.
