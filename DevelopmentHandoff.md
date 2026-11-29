# RCommander development handoff

## Revisions and evidence

Shared AI model verification is on canonical `main` at merge
`7d3b2676151ccacd9ddeb842142e1a5bbf516491` from PR #20. The shared network
transport source is `c665e1fd0902366774c430da7161237b8c060a0d` on
`feature/shared-network-transport`, reviewed in PR #21. See the pull request
for its verified integration state and the implementation status for the
local gates and exact test counts.
[PR #20](https://github.com/afrowaveltd/RCommander/pull/20) ·
[PR #21](https://github.com/afrowaveltd/RCommander/pull/21) ·
[Quality Gates on main](https://github.com/afrowaveltd/RCommander/actions/runs/46297953881) ·
[Linux UI regressions on main](https://github.com/afrowaveltd/RCommander/actions/runs/46297953745) ·
[Implementation status](ImplementationStatus.md)

## Owners and contracts

- `rc-runtime::model_verification` owns discovery, inspection, residency
  evidence, controlled generation and typed terminal results.
  `VerificationGate` owns cancellation and the single active test. The
  dispatcher still owns admission, reservations, unknown-outcome accounting
  and reconciliation. `ai_setup` still applies a reviewed catalogue. Ollama
  metadata uses a short deadline. Generation uses the configured response
  wait and bounded extensions on real provider activity.
- `rc-core::network` owns persisted proxy modes and validates proxy endpoint
  syntax. Older settings get `System` mode. No provider credentials or
  proxy identity are stored by these settings.
- `rc-network::proxy` picks the physical hop. `rc-network::http` owns
  connection, framing, TLS, cancellation and bounded I/O. It consumes one
  caller-approved origin. It returns typed transport kinds and keeps
  untrusted error-response bodies out of its diagnostic representation.
  Use a fresh `StreamControl` for each independently cancellable request.
- `rc-llm::OllamaProvider` owns Ollama paths, payloads and parsing.
  Runtime and application construction pass through the same proxy
  preferences for discovery, test, diagnostics and chat. Provider registry
  validation and explicit legacy endpoint permission still apply. MCP
  client HTTP currently lives in `rc-agent::client` and retains its own
  session, handshake and tool-descriptor validation.

A UI starts a probe using the same gate used by its other verification
entry points. Supply the existing scoped provider, the saved settings
snapshot and the applicable isolated or persisted quota ledger.

```rust,ignore
let task = gate.start(response_wait, move |run| {
    let mut ledger = ledger.try_lock().map_err(|_| VerificationError::Busy)?;
    model_verification::test_highlighted(
        provider.as_ref(), &agent, &highlighted_model, Some(&mut ledger), now, run,
    )
})?;
// Each frame can read task.progress() and poll task.poll().
```

An integration builds a destination scope only after the existing policy
decision. The network client consumes the decision and enforces the
provided address scope. An approved proxy is still just the physical hop.

```rust,ignore
let target = Target::parse(&approved_url)?;
let scope = Scope::authorize(target, AddressScope::Pinned(approved_ips), |origin| {
    existing_grant.permits(origin)
})?;
let response = Client::new(scope, settings.proxy.clone())
    .get("/api/tags", Budget::new(Duration::from_secs(4)), &control)?;
```

A pinned hostname over an HTTP proxy fails closed because the adapter
cannot inspect the proxy's DNS result. Use `AddressScope::Configured` only
for an origin explicitly configured and authorized by the existing
workflow. Request paths come from the adapter. The base URL's prefix
composes those paths and does not act as a server-side path permission.
The public-network broker still needs its own origin, path and public IP
checks before exposing arbitrary URLs.

## Verification boundaries

Linux fixtures cover HTTP forwarding, rejected destinations with zero
socket activity, proxy failure without fallback, 407 challenge redaction,
cancellation, malformed and oversized responses, redirects with zero
follow-up connections and TLS CONNECT with a trusted fixture CA, a wrong
name and an untrusted chain. The trust test adds the CA for one client
only. Windows build/link checks and Windows hosted authentication guard
test different contracts from a native Windows proxy acceptance test.

System mode reads static WinHTTP machine and user settings on Windows.
On other platforms it falls back to the process environment. Windows PAC
and remote WPAD are explicitly unsupported here. Desktop TLS uses
platform trust roots. Connect is bounded, response cancellation closes
the active socket and an OS DNS worker may finish after cancellation. Its
late answer cannot lead to dialing. A production DNS resolver for public
research should add bounded shared concurrency. A network timeout can
leave the server-side outcome unknown, so dispatch keeps its existing
conservative accounting.

## Implementation order and acceptance

1. **Integrate the transport with existing egress decisions and audit.**
   Bind the existing permit to a normalized origin, approved address set,
   expiry and budgets. Denied operations emit the existing audit event
   and have zero DNS, proxy or destination activity. Public DNS answers
   containing any unauthorized address fail closed. A redirect gets a
   fresh authorization and cannot forward credentials across origins.
   Bind proxy identity and trust to managed settings. Keep these checks
   below all adapters, including future read-only research tools.
2. **Finish managed proxy configuration and diagnostics.** Add the
   reviewed wizard using the existing workflow. Display effective source
   and distinguish configuration, DNS, connection, CONNECT, TLS and
   destination results. A preview does not change settings or grant
   egress. Evaluate native automatic proxy resolution with an explicit
   PAC/WPAD threat model. Test managed precedence and loopback policy on
   actual Windows. Test fallback on Linux and the macOS desktop.
3. **Add authenticated workplace proxies.** Bind a credential reference
   to the approved proxy's canonical scheme, host, port and mechanism
   using `rc_core::secrets::SecretStore` and existing authentication
   guards. Keep raw challenges and authorization headers inside the
   connection. On cancellation or rejection, stop without a retry,
   respect identity/proxy lockout, and emit only sanitized audit evidence.
   Require separate consent to use the current OS identity. Confirm
   HTTPS CONNECT with real NTLM on an approved Windows domain client
   and a supported Linux build. Include wrong credentials, proxy change,
   revocation, and independent proof no direct or downgraded attempt
   occurs.
4. **Adapt MCP HTTP before adding new network consumers.** Preserve
   session headers, live handshake, tools/list, descriptor verification
   and the existing broker. Exercise allowed and revoked calls, streaming
   where supported, 401 versus 407, and credential isolation with
   independent HTTP and stdio fixtures. Preserve registry HTTPS gating
   until endpoint and credential binding are verified. Add research and
   downloads only after those policy gates.
5. **Independent work.** Toolchain alignment can proceed separately
   against the existing Rust 1.88 workspace dependency mismatch. Native
   workplace test preparation and an isolated proxy fixture can also
   proceed before the auth adapter changes. Keep their changes in their
   own manifests and fixtures to avoid conflicts with broker and GUI work.

### NTLM implementation recommendation

On Windows, evaluate a thin WinHTTP adapter using SSPI under the platform's
identity controls. WinHTTP distinguishes NTLM and Negotiate. Test domain
identity, policy delegation, the exact proxy tier and real CONNECT behavior
on a managed Windows host. The OS API requires no new Rust dependency.
[WinHTTP authentication](https://learn.microsoft.com/en-us/windows/win32/winhttp/authentication-in-winhttp)

For Linux, evaluate an opt-in in-process libcurl adapter. Require the
runtime `CURL_VERSION_NTLM` feature before offering NTLM. GSS-API/SPNEGO
supports a separate Negotiate path. The Rust `curl` wrapper is MIT licensed
and libcurl uses the curl license. Pin and check the wrapper and `curl-sys`
against Rust 1.88 before adding them, and document TLS, distro feature and
linking requirements. No new proxy-authentication library was added in
this slice. Challenge fixture coverage exercises classification only.
[libcurl proxy authentication](https://curl.se/libcurl/c/CURLOPT_PROXYAUTH.html) ·
[libcurl feature reporting](https://curl.se/libcurl/c/curl_version_info.html) ·
[Rust wrapper manifest](https://github.com/sagebind/curl-rust/blob/main/Cargo.toml) ·
[curl license](https://curl.se/docs/copyright.html)
