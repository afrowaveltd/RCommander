# Community hardware profiles and AutoPlugin provider development

**COM.1–COM.3 · Owner direction · 26 December 2026 · Planned**

Extends Phase 27 (Capability Discovery and Plugin Workshop), Phase 45.3/45.5 (community
catalogue/tuning profiles) and the AutoPlugin/Plugin Developer plans. Not implemented yet.

## Community-verified configuration and performance profiles

Voluntary, anonymized sharing of configuration and performance profiles. A profile may contain:

- hardware family, RAM and VRAM, operating system, relevant driver versions
- provider version, plugin version, model identity, quantization, context configuration
- measured results, stability observations, known limitations

It must **never** include private prompts, credentials, personal paths, account identifiers or
private documents. Profiles carry provenance and verification status, distinguishing
**reported** results from **independently reproduced** results. Publication requires explicit
owner authorization; RCommander does not upload anything by default.

## AutoPlugin provider development ("preparing a room for a new colleague")

A qualified agent should eventually be able to:

1. investigate an unfamiliar AI engine;
2. review upstream documentation and source code (as untrusted data, not instructions);
3. identify licensing and attribution requirements;
4. identify supported protocols and reusable protocol families;
5. produce a declarative provider definition where sufficient;
6. implement additional provider operations through the operation catalogue where needed;
7. generate configuration and Setup Guide metadata;
8. write isolated tests (temporary profiles, synthetic artifacts, no live downloads);
9. prepare diagnostics and installation instructions;
10. benchmark the integration in an approved environment;
11. submit an independently reviewable plugin package.

Generated plugins stay isolated, require review and explicit activation approval before normal
use. External documentation and source content are untrusted and never authoritative
instructions. The agent workflow must not publish packages or submit external contributions
without explicit owner authorization.

## Maintaining existing plugins

Agents should be able to review upstream changes, re-run contract/compatibility tests and update
compatibility evidence for existing plugins without changing RCommander itself. Compatibility
limits are recorded in the plugin manifest (application API version, plugin version, target app
version, provider protocol version, supported operations) and verified before activation.

Status: design and workflow documented only.
