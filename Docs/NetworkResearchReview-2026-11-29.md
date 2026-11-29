# Independent source review — e8c86bb (2026-11-29)

Scope: targeted static review of new network, MCP and research/download
contracts, not a complete audit or local execution. The owner's pushed head
is e8c86bb7b75e257a98bddbf03472b87af4c1bac8. Author reports 2,104 workspace
passes, zero failures, two ignored; final all-targets/release, native
Windows/macOS, external services and enterprise auth unverified. Hosted
runs [Quality](https://github.com/afrowaveltd/RCommander/actions/runs/46309961692),
[UI](https://github.com/afrowaveltd/RCommander/actions/runs/46309961677),
[Wallet](https://github.com/afrowaveltd/RCommander/actions/runs/46309961713)
were in progress when inspected. Do not treat this review as a test pass.

## Blocking hardening queue before public research adapters or download exposure

- **NET-01, high:** rc-network/src/egress/broker.rs:478–655 and 776–817.
  AuthorizedEgress.get/post_json/transport borrow self and complete is
  callable repeatedly; a raw Client escapes the bound request path/method
  and the grant reservation. Expiry/revocation/end-session are not rechecked
  at exchange start. Bind caller, operation, exact destination, method and
  one-shot reservation to non-bypassable request execution; check live grant
  revision and expiry at dispatch, safely handle cancellation/revocation in
  flight, settle exactly once, account partial transfers conservatively.
  Test reuse, replacement/revocation, delayed dispatch, partial failures,
  concurrent reservations, dropped permit and zero unauthorized socket effects.
- **NET-02, high:** broker.rs:957–1001 unions zones from candidate grants
  then selects the first budget-capable grant without validating every resolved
  address against that chosen grant. Never combine independent grant scopes;
  select only one grant that covers the complete address set and request.
  Add overlapping-grant regression and expiry during bounded DNS. DNS currently
  runs while holding broker mutex; avoid blocking revocation/other callers.
- **NET-03, medium:** rc-research/src/service.rs:303–334 calls authorized.get
  (which completes internally) and then calls complete again on success/error.
  Exactly-once settlement is mandatory; validate both fixed-environment and
  normal paths, and ensure failed/aborted bodies account for transferred bytes.
- **NET-04, high:** rc-agent/src/http.rs:72–114,127–172,185–200 uses shared
  Client with Configured/Loopback address scope rather than a per-request
  EgressBroker permit. Migration of transport is real, common authorization
  integration is not established. Preserve existing registry/trust gates and
  verify production caller construction, identity/credential binding,
  per-call revocation and explicit destination policy. Do not globally enable
  HTTPS or public MCP by virtue of transport migration. Remote error bodies
  (164–172) also need sanitized diagnostics. Verify session/protocol identity
  changes and cancellation via actual broker entry points.
- **DL-01, high:** rc-research/src/download.rs:302–374 lacks separate local
  Write authorization; explicit directory is not a grant. Use existing policy
  and scoped destination custodian before effects, recheck before placement,
  separately approve overwrite. Keep download out of exposed agent catalog
  until verified. Test denial with zero local writes and zero network effects
  when destination approval is absent.
- **DL-02, high:** download.rs:370–374,424–435,515–574 uses predictable sibling
  partial path and File::create, which can truncate/follow existing files;
  existence checks and later rename are not atomic no-clobber. Replace
  deletes the old file before rename, so placement failure can lose data.
  Use exclusive unique temporary creation, scoped directory/handle safeguards,
  atomic no-clobber placement and platform-appropriate replace preserving
  original on failure. Reject unsafe links/reparse points, test pre-existing
  partials, concurrent collisions, cancellation immediately before commit,
  failed rename and old file preservation. Settle authorization on every exit.
- **RES-01, medium:** service.rs:250–295 only checks grant id, revocation and
  expiry before returning cached content. Recheck current caller, policy,
  grant scope/revision, resource access and disclosure without consuming a
  network request; test narrowed/replaced grants and ended sessions.
- **RES-02, integration:** rc-runtime/src/research.rs and rc-research/src/tools.rs
  describe only four tools (search/fetch/extract/links); service.rs:531–589
  has no web.download dispatch. Download is headless only. Search provider
  seam (service.rs:483–514) calls provider directly; ensure future adapters
  cannot bypass egress/query disclosure. Demonstrate actual application
  registration and allowed/denied invocation via production broker, not only
  standalone transport. No bundled search provider is honest unavailability.

These are source-inspection findings and proposed regression gates, not
executed reproduction tests. Do not undo the shared transport or reintroduce
duplicate policies. Keep source hardening separate from owner roadmap changes.
Next: fix blocking items test-first, full exact-head quality gates and
independent review; proxy UI/locale and workplace test preparation may
proceed independently where safe. Then GitHub, Learn, IDE and SearXNG
in owner priority order. No release or real workplace acceptance claimed.
