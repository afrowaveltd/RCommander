# Live provider acceptance — bounded, opt-in, owner-authorized

This document is the procedure for the **only** kind of provider test that contacts a paid service. It
exists so the owner can authorize a small, bounded, repeatable check without any of it happening by
accident.

**No paid request is authorized by any assignment, by this document, or by the presence of the test.**
The test below does nothing unless the owner both names the provider and supplies the credential
through the environment of a single command.

## What is being accepted, and what is not

| Kind of verification | Where it lives | What it proves |
| --- | --- | --- |
| Fixture tests | `cargo test -p rc-llm --lib deepseek ollama_cloud` | The adapter reads and writes the **documented** protocol shape, against a loopback fake server |
| Mocked transport | `cargo test -p rc-runtime`, `cargo test -p rcommander` | Admission, reservation, ledger reconciliation, routing, approvals and the views behave around the provider |
| **Live acceptance** | this document | The real service answers the real endpoints the way the fixtures assume |
| Workload acceptance | a later, separately authorized step | A real workload runs to completion through a paid connection |

A green fixture suite is **not** live evidence. A green live run is **not** evidence that every model,
plan or account behaves the same way.

## Authorization the owner gives, in one command

The live test reads exactly two things from its environment:

- `RCOMMANDER_LIVE_PROVIDER` — `deepseek` or `ollama-cloud`. Anything else (or nothing) means the test
  is skipped, not failed.
- `RCOMMANDER_LIVE_API_KEY` — the credential for that provider, supplied **in the environment of this
  one command**. It is never written to a file by the test, never logged, and never printed.

Optionally:

- `RCOMMANDER_LIVE_BASE_URL` — an override, for a proxy or a regional endpoint. Defaults to the
  provider's documented endpoint.
- `RCOMMANDER_LIVE_MODEL` — the model to use for the completion. When absent, the test uses the first
  model the discovery answer returns.

The owner is authorizing, by running that command: the provider, the credential, the destination and
the (very small) budget below. Nothing else is implied, and nothing repeats without the same command.

## The exact procedure

```sh
# 1. Fixture verification first, with no credential and no network.
cargo test --locked -p rc-llm --lib deepseek ollama_cloud

# 2. Live acceptance, bounded. This is the command the owner authorizes.
RCOMMANDER_LIVE_PROVIDER=deepseek \
RCOMMANDER_LIVE_API_KEY='<the owner's key>' \
cargo test --locked -p rc-llm --lib live_acceptance -- --ignored --nocapture
```

For Ollama Cloud, use `RCOMMANDER_LIVE_PROVIDER=ollama-cloud` and the same command.

## What the live test does — exactly three requests

1. **One model-discovery request.** `GET /models` (DeepSeek) or `GET /api/tags` (Ollama Cloud), with a
   short timeout, to prove the endpoint, the credential and the documented list shape.
2. **One short completion.** A single `POST /chat/completions` (or `/api/chat`) with a one-line prompt
   and a deliberately small output limit (32 tokens), to prove inference, streaming-off parsing and the
   usage accounting path.
3. **One balance request.** `GET /user/balance` (DeepSeek) or `GET /api/balance` (Ollama Cloud), to
   prove the read-only account endpoint. A plan that does not offer one is reported as unavailable —
   that is a legitimate outcome, not a failure.

There are no retries, no background polling and no other endpoint. The whole run is under a minute and
costs a fraction of a cent at current published rates.

## What the owner will see, and what it means

The test prints one line per step and asserts what it can:

- discovery: the number of models and the first model identifier;
- completion: the answer length and the token counts the provider reported;
- balance: the currency and the amount, or the reason the endpoint was unavailable.

A failure states which request failed and why (transport, status, or shape). **A failure is not a
verification of anything else**: it does not invalidate the fixture tests, and it does not authorize a
retry loop.

## Recording the result

Copy the three lines into `ImplementationStatus.md` under a heading that names the date, the provider,
the revision and the endpoint, and mark them explicitly as **live** evidence. Keep them separate from
the fixture evidence, exactly as the status document already separates mock, local live and external
live results.

## What this procedure will never do

- It never searches the machine for credentials, and it never reads a key from any other location.
- It never writes a credential to a file, a log, a journal or the handover.
- It never purchases credit, consumes a reset credit, or calls an undocumented billing endpoint.
- It never turns a monetary balance into a token allowance or a percentage.
- It never runs automatically: without `RCOMMANDER_LIVE_PROVIDER` the test is skipped.

## Live edit acceptance against a local engine, when the owner wants it

The owner reported that ordinary analysis works while **Edit with AI** reports an exhausted context,
even on a model with a large window. Fixtures prove the pipeline's bookkeeping; this acceptance is what
shows what a real engine does with a real project. It costs nothing and contacts nothing but the engine
the owner names on this machine.

```sh
RCOMMANDER_LIVE_EDIT=1 \
RCOMMANDER_LIVE_EDIT_MODEL=granite4.1:8b \
cargo test --locked -p rcommander --lib live_edit -- --ignored --nocapture --test-threads=1
```

| Variable | Meaning | Default |
| --- | --- | --- |
| `RCOMMANDER_LIVE_EDIT=1` | the authorization; without it the test prints why it did nothing | — |
| `RCOMMANDER_LIVE_EDIT_MODEL` | the model, exactly as the engine names it | required |
| `RCOMMANDER_LIVE_EDIT_URL` | the endpoint | `http://127.0.0.1:11434` |
| `RCOMMANDER_LIVE_EDIT_LARGE_LINES` | how many untouched lines the large file carries | `1500` |
| `RCOMMANDER_LIVE_EDIT_BUDGET_SECONDS` | how long the run may take before the test reports a timeout | `1800` |
| `RCOMMANDER_LIVE_EDIT_WORKING_CONTEXT` | optional explicit context size in tokens | automatic recommendation |

The run uses the application's own path — a temporary project, `Edit with AI`, the real
`rc_llm::OllamaProvider` — and writes only inside that temporary directory. The output shows
file sizes, provider calls, wall time, token use and confirmed coverage. The context diagnostics
show the source bytes supplied to the recommendation, the requested window and the allocation
reported by the runner. For an automatic-context check with a roughly 100 KB source, set
`RCOMMANDER_LIVE_EDIT_LARGE_LINES=5000` and leave `RCOMMANDER_LIVE_EDIT_WORKING_CONTEXT` unset.
The recommended value depends on the selected model and the available memory. At the timeout, the
progress line shows how far the run got. The test only contacts the named loopback engine and opens
its temporary project files.

What it asserts, in order: the analysis read every range before an edit was proposed; an edit review
exists (a model that proposes nothing usable is reported, not asserted away); applying it changes the
copies and never the originals; promotion is a separate decision and writes the proposed text.

## Workload acceptance, when the owner wants it

Once the three calls above are green, a bounded workload acceptance can be authorized separately:

1. configure the connection and discover one model (`GET /models`, one request);
2. create a workload whose single step writes one small file (one planning request, one completion);
3. approve the artifact operation through the approval channel;
4. stop there, and inspect the journal.

The prompt is the owner's, the output limit stays small, and the run is one step.

## Provider recovery by hand, when the owner wants to see it

Phase 43.1's behaviour is proven by deterministic fixtures over the real code path. Seeing it with a real
engine is a separate, owner-authorized exercise, because it starts a service on this machine and loads a
model. The scenario is:

1. In **Models**, configure Strata as the first entry of the chat route and Ollama as the second, both with
   an executable path. Approve each start command **with** "start automatically" — that approval is what
   makes a recovery unattended; without it the review appears first, and declining it still allows the local
   fallback.
2. Stop Strata (`strata serve` is not running) and leave Ollama running.
3. Ask a question in the chat window. What should happen: a line naming Strata and "preparing to start it",
   then the service starting and the model loading, then either the same provider answering or — if the
   start cannot work — a line saying Strata could not be started and that Ollama is being used, followed by
   one answer.
4. What must be true afterwards: the question appears **once** in the transcript, one answer follows, the
   status row names the model that actually answered, and the chat input still holds whatever was typed
   while the recovery ran.
5. To see the fallback path deliberately, point Strata's executable at a program that exits immediately,
   ask again, and confirm the same single-question/single-answer outcome with the fallback named.

Stop anything the application started before finishing (`Stop service` in **Models**), and do not leave a
model loaded that would not otherwise be.

If none of this is run, the honest statement is the one in `ImplementationStatus.md`: the recovery is
verified by fixtures, not by real inference.
