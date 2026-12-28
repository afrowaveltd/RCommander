# CHAT.UX.1 — Recover an interrupted chat without losing the next step

**Planned follow-up, 28 December 2026.** The owner supplied a private Agent chat screenshot.
The observations below describe one view. The build, sequence of restarts and provider
configuration still need reproduction. Use synthetic data for tests and public evidence.

## 1. One notice per interruption

The same recovery warning appears three times in Czech and once in English above a draft.
At `524b5982`, [recovery persistence](../crates/rcommander/src/model/chat/recovery_persist.rs)
restores lines, translates the recovery key and appends a system line. Check whether a later
save persists that line alongside the draft. Compare stored lines and rendering separately.

**Acceptance.** Restore an interrupted draft, edit it, save and reopen three times, changing
CS to EN and then AR. Show one current-language notice for that interruption. Prefer a
transient banner keyed by conversation and recovery event. Keep draft, partial answer,
privacy status and distinct tool, workspace and pending-decision warnings. A later genuine
interruption must be visible. Never delete legacy lines by matching translated text.
Opening or dismissing the notice must not send a request or restore a grant.

## 2. Fold repeated tool reports in the transcript

Six consecutive `rcommander_builtin/read_project_lines` reports are visible. Identical
labels alone do not establish that the requests read the same ranges or formed a loop.

**Acceptance.** Render six successful calls to different ranges in one turn as one
expandable row with tool name and count. Expansion reveals each permitted entry in order.
Group by structured tool identity within a turn. Break the group at a different tool,
speaker message, turn boundary, failure, cancellation or approval request. Keep actionable
items visible. Folding changes only the [view](../crates/rcommander/src/ui/chat_window.rs).
Preserve individual calls, results, audit records and model input. Never infer tool events
from prose. Retain the ordinary view when identity is unavailable.

## 3. Explain an unknown context limit

The badge shows 2,882 tokens with an unknown total, percentage and remaining count.
The nearby `length` stop alone cannot establish that the context window was full.

**Acceptance.** With no effective limit, show a compact label such as “2,882 tokens · limit
unknown” and indicate whether usage is estimated. In details explain which information
is missing and link to the relevant model settings. Show no invented percentage or free
space. Reuse the [existing indicator](../crates/rcommander/src/model/context_indicator.rs)
and [budget rules](Chat3bContextBudget-2026-12-22.md). Test a switch from unknown to
a known effective limit and back. Refresh the source and accuracy with the active binding.
A model's advertised maximum alone does not establish the running session's allocation.

## 4. Give the user a safe next step after a length stop

The UI reports an incomplete answer and a generation limit during reasoning. Preserve
any visible text and the unsent draft. Distinguish the provider stop reason from a
diagnostic inference. Keep the output allowance separate from input capacity.

**Acceptance.** Test both a partial answer and no visible answer with a synthetic
`length` finish. Reuse [chat continuation](../crates/rcommander/src/model/chat/continuation.rs)
and its existing eligibility, limit and repetition guards. Offer **Continue** only for
eligible partial text. With no visible text, explain why continuation is unavailable
and offer **Generation settings** and an explicit review of the original request before
retry. Keep edited drafts separate. Never replay a tool call, override an explicit limit
or retry an uncertain effect. Recheck permissions, disclosure, cost and resources before
any new dispatch. Restoring the chat alone starts no inference.

## Verification to record before closure

Extend [recovery tests](../crates/rcommander/src/model/chat/tests/recovery_persist.rs)
and [transcript tests](../crates/rcommander/src/ui/chat_window/transcript_tests.rs).
Cover keyboard expansion, narrow and detached chat, EN/CS/AR and RTL. Record the tested
revision, fixture inputs, displayed states, stored line counts and dispatch counts.
Keep the original screenshot, private conversation and machine-specific settings out of Git.
