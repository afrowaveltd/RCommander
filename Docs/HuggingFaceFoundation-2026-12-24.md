# Hugging Face foundation slice (HF.1–HF.4 groundwork, 2026-12-24)

## Implemented

New headless crate `rc-huggingface` (no network or GUI inside; transports injected):

- **HF.1 accounts and authorization** (`auth.rs`)
  - Anonymous public discovery and scoped capability decisions (`PublicBrowse`,
    `PrivateRead`, `OrganizationRead`, `GatedRead`, `PaidInference`, `Write`) with
    minimal requested OAuth scopes, gated-access official URL and public alternative.
  - Owner-scoped token storage through the existing `rc_core::secrets::SecretStore`
    (key `huggingface:{owner}:{id}`); failed wallet write leaves no account; rotation
    keeps old key on failure; two owners isolated; logout is explicitly `LocalOnly`.
  - OAuth PKCE S256 flow (public client id; no client secret), state/expiry/single-use
    code validation; device flow typed Pending/SlowDown/Denied/Expired; tokens redacted
    from Debug/errors.
- **HF.2 catalogue and model cards** (`hub.rs`)
  - Injected `HubTransport`; documented Hub API request shapes for search (filters:
    task/language/author/license/format/quantization, sort, limit, cursor), model info,
    recursive tree, README card.
  - Typed 401/403/404/429 errors without leaking tokens; pagination Link parsing;
    direct ID/`hf://`/Hub URL parser with revision/path; bearer token attached only to
    `huggingface.co`/`*.huggingface.co`, never to third-party CDN hosts.
  - Untrusted model cards sanitized (script/iframe/object/embed/style/form/meta/link/
    base/svg/math and javascript/data URLs stripped); license/base model evidence from
    cardData.
- **HF.3 reviewed selection groundwork** (`manifest.rs`)
  - Immutable commit validation; selection manifest for selected files + auxiliary
    config/tokenizer/index files and optional mmproj projector; excludes unrelated
    quantizations; complete shard-set enforcement; requires explicit license/terms
    acknowledgement (never auto-accept); disk-space check.
  - Path traversal/backslash/drive/control rejection; symlink escape check; verified
    existing bytes only with matching size + authoritative sha256; resume binding to
    repo/commit/path/length/validator; 200-instead-of-206 range restart decision;
    digest validation.
- **HF.4 GGUF groundwork** (`gguf.rs`)
  - Shard-aware variant detection, quantization extraction, projector association,
    incomplete-shard reporting, variant selection by quantization.
  - Reviewed registration plan distinguishing Ollama copy disclosure and verified
    Strata GGUF support; never converts/requantizes implicitly.

## Tests

`cargo test -p rc-huggingface`: **15/0** covering anonymous/scoped auth, owner isolation,
wallet failure, rotation, OAuth PKCE state/expiry/reuse/denied exchange, device states,
URL parsing/auth-host safety, search filters/pagination/rate-limit, model/tree parsing,
malicious Markdown, manifest/license/shard/path/symlink/disk checks, existing digest
verification, resume binding/range rules, GGUF variant grouping and registration plan.

## Not yet implemented (do not claim as done)

- No desktop Model Library UI/account view integration yet; no real network transport
  implementation wired to the network broker/egress yet (only injected contract).
- HF.3 background download manager (staging writes, pause/resume/cancel, atomic
  publish, rollback, concurrent same-file lock, CDN/Xet redirect execution) is not yet
  wired; current module provides review/path/resume rules only.
- HF.4 actual Ollama/llama.cpp import, local prompt test, rollback and real native smoke
  are not implemented; only variant selection and registration planning exist.
- No paid inference, no large model downloads, no production Ollama changes.
