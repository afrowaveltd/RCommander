# KIT.2 follow-up — production selection, Workshop workflow, honest discovery and lexicon correctness

Date: 2027-01-01
Branch: `fix/kit2-followup` from `main` `7ff79033`
Scope: focused production-correctness and end-to-end usability follow-up to
[Docs/CapabilityRouting-KIT2-2026-12-31.md](CapabilityRouting-KIT2-2026-12-31.md). No release and no
CORE.UX work.

## 1. Confirmed defects and corrections

### 1.1 Production toolkit selection (confirmed)

`Model::chat_tools_and_toolkit_context` built the offered list from the ordinary `MAX_OFFERED_TOOLS`
limit and only then called `apply_active_toolkit_context`. A selected tool late in a 200-tool
catalogue was therefore absent from the provider request.

Correction: when an active toolkit exists, the complete eligible catalogue (native base + all
eligible configured MCP tools) is built first; `filter_active_toolkit_view` keeps exact members
from `ToolkitView::available_tools` (selected, recommended and pinned members that are currently
usable/authorized), reserves room for the discovery pair, then applies `MAX_OFFERED_TOOLS`.
Without an active toolkit the original limit/discovery/no-toolkit path is unchanged. Discovery,
exact binding, broker authorization, readiness/schema checks and compact context are preserved.

Regression coverage (`toolchat_native_tests`): a 200-tool catalogue selecting tools at the
beginning (`0,1`), middle (`100,101`) and end (`195,196,197`); overlapping selection
(`195,195`); pinned late tool (`198`); a tool whose definition became unavailable (`199`); and an
owner-revoked/denied tool (`197`). Runtime toolkit permission-revocation coverage remains in
`toolkits::tests`. Late-catalogue exact selection was also added to the deterministic toolkit
benchmark cases (`kit2_late_catalogue_exact_selection_finds_tools_at_the_end_of_a_large_catalogue`,
1,000-entry synthetic catalogue at indices 100/500/995, all explicit and latency-measured).

### 1.2 Native Workshop workflow (confirmed)

The Workplace Capability panel dispatched `WorkshopConsent` through the generic
`capability_workshop_operation`, which built a request without a `WorkshopConsent` payload even
though `capability_consent_workshop` existed. Backend consent checked accepted booleans but was not
bound to the reviewed scope, so a UI checkbox could silently survive switching workshops or
proposals. Registrations were labels only; a cached `registration_id` from one workshop could be
used while another workshop was selected, and `WorkshopDisable`/`WorkshopRemove` did not verify
the registration's workshop ownership.

Corrections:
- UI dispatcher `WorkshopConsent` now calls `capability_consent_workshop` (the generic method also
  delegates for headless callers).
- `WorkshopConsent` gains optional `scope_digest` (`workshop_scope_digest`); consent requires the
  exact digest of the reviewed proposal, and approval re-checks it. CLI computes it from the
  stored workshop before asking for consent. A missing/mismatched/stale digest is refused with
  `workshop_consent_scope_mismatch`; a consent checkbox is reset on a new proposal, selected
  workshop change or ID edit.
- Workshop rows and registrations are selectable. `capability_select_workshop` refreshes the
  reviewed record and clears carry-over consent/unrelated registration selection;
  `capability_select_registration` follows the registration's workshop ownership. Stale cached
  registration IDs are cleared by refresh. Model and service both refuse disable/remove for a
  registration that is not visible or belongs to a different selected workshop
  (`registration_not_found`, `registration_unrelated`).
- Model `toolkit_catalogue` now includes active workshop registrations from
  `registered_capability_records` (previously runtime tests used that helper but the Model
  catalogue did not expose registrations, so KIT.1 discovery in the native UI could not find an
  approved workshop capability). Disabled/removed registrations disappear from the catalogue.
- Tests cover proposal, explicit consent, artifact, verification, approval, registration,
  discovery, execution, rejection, disable, removal, switching multiple workshops/registrations,
  profile restart and stale selection, plus the actual UI dispatcher path.

### 1.3 Honest missing-capability resolution (confirmed)

`CapabilityWorkshopService::resolve_missing` emitted a fixed list of `*_checked` step strings and
claimed `genuinely_missing` independently of what had actually been inspected.

Correction: `MissingCapabilityResolution` now carries structured `discovery_steps` (plus legacy
`steps` derived from them). Each step has `source`, `outcome`, `matches` and `detail`; outcomes are
`checked_with_matches`, `checked_no_match`, `unavailable`, `not_configured`, `not_checked`, `failed`,
`unknown`. The implementation performs real work for the authorized provider/registration
inventory (including Argos' honest unavailable descriptor and a failed-inventory outcome), the
installed deterministic toolkit catalogue, visible workshop workflows and the reviewed acquisition
offer table. It reports `not_configured`/`not_checked` for plugin, MCP, installed-application,
integration, Afrowave-application inventories and external open-source searches it genuinely does
not perform; no network access, installation or paid inference is initiated. When checked sources
have no match but incomplete sources remain, status is `not_found_in_checked_sources` with
`unchecked_sources_remain` rather than a claim of genuine absence. The Workplace panel displays
localized source/outcome labels.

### 1.4 Functional Workshop acceptance (confirmed)

`verify_workshop` treated a successful call to `execute_declarative_transform("hello world")` as
functional acceptance without comparing output with expected output.

Correction: independent expected-output cases (representative, Unicode/boundary, whitespace,
single-word) now validate actual output for `reverse_words`, `uppercase` and `word_count`; the
manifest transform must equal the reviewed workshop transform; expected-transform phrases in
capability/acceptance text must agree with the implementation. A word-count expectation with a
reverse-words transform fails with `transform_expectation_mismatch`; a wrong output fails with
`output_mismatch`. Free-form criteria that are not machine-checkable are listed in
`WorkshopVerification::manual_review_required` / `manual_review_criteria` (localized UI warning)
while digest-bound approval and revalidation remain unchanged.

### 1.5 Local lexicon correctness (confirmed)

`translate_segments` returned after the first phrase containment hit, did not enforce word
boundaries, translated only one recognized expression, and reported only a text result.

Correction: the bounded local lexicon now tokenizes protected spans, words, whitespace,
punctuation and numbers; matches longest multi-word expressions at token boundaries; translates
all recognized expressions in one input; preserves placeholders (`{}`, `{{}}`, `%s`), URLs, tags,
code spans, numbers, punctuation and whitespace; supports EN/CS/AR direct pairs and the existing
EN pivot. Output includes `translation_status` (`complete`, `partial`, `unchanged`) and bounded
`untranslated_terms`, distinguishing successful provider execution from complete, partial and
unchanged unsupported content. Provider version is 1.1.0 / schema lexicon-v2; it remains an
honestly limited deterministic lexicon (quality unknown, not a general MT engine).

Regression tests: `Save Cancel`; punctuation and repeated whitespace; word boundary `SaveCancel`;
mixed known/unknown (`partial`); protected spans containing recognized expressions; placeholders
with numbers; multiple phrases; CS↔AR pivot; unchanged unsupported input.

### 1.6 Workplace usability and localization (confirmed)

- Remote disclosure and public distribution reused the same checkbox label; they now have
  distinct labels and separate explanations. Public distribution remains metadata-only and never
  publishes externally.
- Numeric budget input used `.parse().ok()`, silently removing a budget constraint on invalid,
  negative or overflowing input. `parse_capability_budget` now distinguishes blank (no limit),
  explicit `0` (zero budget) and invalid (`capability_budget_invalid`, request not sent); the UI
  explains millionths/micros units and shows a localized validation warning.
- A fresh route now clears stale execution results, and editing routing inputs clears stale
  decision/execution/notice.
- Remaining hard-coded `"Workshop"` label replaced; registration rows are selectable; workshop
  state/check codes/error codes, discovery sources/outcomes and translation coverage have EN/CS/AR
  keys in both locale trees (identical byte-for-byte, Arabic kept RTL).

## 2. Findings disproved or narrowed

- No finding was wholly false. Two were narrower than stated: the backend did require explicit
  consent booleans (so a raw request without consent was refused), but the UI dispatcher never
  supplied them; and `registered_providers` inventory was already real work, while the other
  discovery step labels were static. Both underlying end-to-end defects were confirmed and fixed.
- No second broker, registry, scheduler, permission engine or task database was introduced; all
  changes extend existing KIT.1/KIT.2 contracts.

## 3. Validation evidence

Local validation (Windows 11, stable Rust 1.99, isolated temporary profiles, Git Bash build env
with `VCPKG_ROOT`/`OPENSSL_DIR` as in the KIT.2 handoff): see `ImplementationStatus.md` and
`DevelopmentHandoff.md` for exact commands, counts and exit statuses. Focused regression tests
cover all sections above; existing fresh benchmark was rerun and late-catalogue selection cases
were measured. Hosted Quality gates on the final PR head must pass before merge.

## 4. Remaining limitations

- Local lexicon translation is bounded and deterministic, not full machine translation; Argos,
  LibreTranslate, AfuTrans and colleague translation integrations remain unavailable/not
  integrated (inventory says so honestly).
- Plugin, MCP, installed-application, integration, Afrowave-application and open-source
  inventories are not attached to `CapabilityWorkshopService::resolve_missing`; it reports them as
  not configured/not checked rather than claiming a search. A caller with an authorized inventory
  would need to extend the service contract (future work).
- Workshop execution remains limited to built-in declarative transforms; arbitrary commissioned
  code, automatic installation and external publication remain refused.
- UI action path is exercised through the real dispatcher in automated tests; the native GUI
  smoke is limited to launching/checking the built executable, not a full manual click-through.
- Laya and Tev1 measurements were not run; no model was downloaded or started. No release was
  published and CORE.UX was not started.
