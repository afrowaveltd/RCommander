# Provider neutrality, recommendations and the evidence behind them

Status: **policy accepted** (owner direction, 2026-12-06). The policy is binding on the router,
the recommendation surface and the automatic assignment. The recommendation record below is
**maintained data**, not code: it names its sources and the date they were read, and it is
expected to be replaced rather than accumulated.

Scope: how RCommander chooses a default, what it may say about one, and what it must never do to
make a choice for the user. Normative plan text is Phase 39.10 (automatic model assignment) in
[ImplementationPlan.md](../ImplementationPlan.md); the roadmap for measuring models is Phase 45.

## 1. The policy

- **Users are free to choose any supported provider.** No provider is required, sponsored or
  preferred by the application's design, and an installation with no provider at all keeps
  working for ordinary file management.
- **All providers receive equivalent integration quality.** A provider is integrated through the
  same connection, capability, capacity, locality, disclosure, generation and accounting
  contracts. There is no "first-class" provider and no degraded second path.
- **Recommendations are based on evidence, suitability, cost and productivity** — and say which
  of those they used. A recommendation without a stated basis is not published.
- **Recommendations are revisable** as models and providers evolve. They carry a version and a
  date, so an old recommendation is recognisably old rather than silently wrong.
- **No provider receives an artificial ranking bonus based on its name.** No brand table, no
  vendor weight, no tie-break by popularity or by who contributed to this project. A router that
  has no evidence for two candidates says so; it does not break the tie with a name.
- **Commercial relationships must not determine technical recommendations.** If a commercial
  relationship ever exists, it cannot enter the routing, admission or ranking code, and evidence
  of it would be a defect rather than a feature.

### 1.1 Why marketing tiers cannot decide routing

The owner's standing example is **DeepSeek Flash versus Pro**. "Flash" reads like a smaller,
cheaper sibling, so a naive ranking would use Flash for everything cheap and Pro for everything
important. Both halves of that are wrong:

- The cheaper tier is not automatically worse at the owner's actual work. Flash's own
  documentation says its reasoning "closely approach[es]" Pro and is "on par with V4-Pro on
  simple Agent tasks" (DeepSeek API news, [V4 preview](https://api-docs.deepseek.com/news/news260424/)).
  Practical development of RCommander itself was done extensively on Flash.
- The expensive tier is not automatically right for a task either: Pro does not support vision,
  while Flash does. A name-based rule would route an image task to the "better" model and fail.

So tier names, parameter counts and prices are **inputs to eligibility and to a stated
trade-off**, never substitutes for suitability. Parameter count in particular is a useful signal,
not a universal measure of intelligence.

### 1.2 Practical experience is not a benchmark

Two kinds of evidence are kept apart, in wording and in data:

| Kind | What it is | How it may be described |
| --- | --- | --- |
| Practical development experience | Sustained firsthand use on real work by the owner or contributors | "used extensively in the development of RCommander", "our current recommendation reflects practical experience" |
| Standardized benchmark evidence | A versioned, repeatable measurement with deterministic acceptance tests (Phase 45) | A result with its benchmark version, sample count and conditions — and only once such a run exists |

Practical experience is legitimate evidence and it is *attributable*: it names whose experience
and on what work. It is never presented as a standardized measurement, and no standardized
benchmark result may be claimed for a model before one has actually been run. Today, **no
standardized benchmark results exist in this project** (Phase 45 is planned), so no surface may
imply otherwise.

### 1.3 Recommendations are data, not rules

A recommendation record is versioned, dated, attributable and replaceable. It is not a `match`
on a vendor's name, and a router must not contain a vendor-specific preference branch. The
record is what the surface reads and what the owner can inspect; the code that consumes it is
provider-neutral and treats an unknown provider exactly like a known one with no evidence.

## 2. The current recommendation record

**Version 1 — 2026-12-06.** Read from the providers' own documentation on that date.

### 2.1 A general-purpose hosted recommendation

> DeepSeek Flash is one of the models used extensively in the development of RCommander. Our
> current recommendation reflects practical experience and its balance of productivity and cost.
> You are free to use any supported provider.

Basis, split by kind:

- **Practical experience (not a benchmark).** Sustained firsthand use during the development of
  this application: long tool-driven sessions, large code readings, iterative repair.
- **Documented facts, retrieved 2026-12-06** from
  [Models & Pricing](https://api-docs.deepseek.com/quick_start/pricing/) and
  [the V4 preview announcement](https://api-docs.deepseek.com/news/news260424/):
  - the documented identifiers are `deepseek-flash` and `deepseek-v4-pro`, served by, respectively,
    DeepSeek-V4.1-Flash-1017 and DeepSeek-V4-Pro-0813;
  - both offer a 1M-token context and a maximum output of 384K tokens, with thinking and
    non-thinking modes, tool calls, JSON output and both OpenAI- and Anthropic-compatible
    endpoints;
  - `deepseek-flash` supports vision; `deepseek-v4-pro` does not;
  - published token prices are quoted off-peak and peak, with off-peak at half the peak rate and
    peak defined as 01:00–04:00 and 06:00–10:00 UTC on weekdays;
  - the legacy identifiers `deepseek-chat` and `deepseek-reasoner` were documented as retired
    after 24 July 2026, with `deepseek-v4-flash`/`deepseek-v4-flash-vision-exp` retired and still
    accepted as aliases of the current Flash model.
- **What this record does not claim.** No standardized benchmark score, no measured
  tokens-per-second on this hardware, no quality ranking against any other provider.

Prices are deliberately **not** stored in this record as routing inputs: the application records
prices as owner configuration and provider-reported schedules (39.7), reads them at request time
and labels an estimate as an estimate. A price transcribed into a document is stale on the day it
is written, and a stale price silently misroutes work.

### 2.2 Local engines

Strata and Ollama are supported as ordinary user-owned processes (LIS.1–LIS.10, 39.4). No local
engine is recommended over another on brand: suitability comes from what is measured on *this*
machine (39.5 estimates, Phase 45 measurements), and a machine with one modest local model gets a
useful proposal rather than an apology (Phase 39.10).

### 2.3 Revision history

| Version | Date | Change | Source |
| --- | --- | --- | --- |
| 1 | 2026-12-06 | First recorded recommendation: DeepSeek Flash as a general-purpose hosted option, on practical experience plus the documented facts above | DeepSeek API docs, both pages cited in 2.1 |

A later revision replaces this table's top entry and must state what changed and why. Removing a
recommendation is a normal revision: a provider's documentation changing, a retirement
(2.1 already records two), or better evidence all justify it, and none of them require an apology.

## 3. What the policy forbids in code

For review purposes, these are defects rather than preferences:

- a `match` on provider brand that changes eligibility, ranking or a default;
- a shipped default model identifier for a *hosted* provider that is not the owner's own choice,
  or a recommendation applied without the owner's confirmation;
- a recommendation that cannot be traced to this record's stated basis;
- any statement of a benchmark score, a speed measurement or a price that the application did
  not measure or read from a cited source;
- a recommendation that quietly widens a disclosure permission, authorizes a download, or spends
  money (Phase 39.10 §eligibility).

## 4. When a configured provider cannot answer (Phase 43.1)

A provider that is configured, enabled and eligible is not therefore *reachable*, and the owner should
not have to know the difference. The recovery path added in Phase 43.1 keeps this policy's promises in
four places:

- **The order is the owner's.** When a provider fails, the next candidate is the next model in the route
  the owner wrote — never a provider this code prefers. `rc_core::routing::candidates` exposes exactly
  the order the router itself would consider, so a fallback cannot quietly rank a name higher than the
  owner did.
- **A local fallback stays local.** Automatic recovery only ever moves between on-device providers. A
  paid or remote provider is offered as a choice, never selected: the policy's disclosure and cost rules
  do not stop applying because a service was slow to start.
- **No provider is treated as special.** The mechanism is generic over local engines (`LocalEngine`), and
  the same `start_plan`/`launch`/`identify` path serves every one of them. Strata is not privileged by
  having a longer startup budget; it has that budget because it loads weights before it answers.
- **A temporary failure is not a verdict.** A provider that could not start is eligible again on the next
  request. There is no cooldown list, no scoring penalty and no memory of a failure across turns, because
  an engine that is down at nine o'clock is not evidence about nine-thirty.
