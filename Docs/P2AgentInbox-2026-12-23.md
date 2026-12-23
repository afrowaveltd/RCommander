# P2 Agent Inbox and natural owner replies (2026-12-23)

## Implemented

`rc_runtime::agent_inbox::AgentInbox` is a headless, durable shared inbox over the
existing workload journal (`Workload.inbox_requests`):

* Request kinds: Question, Clarification, Choice, Approval, Access, RemoteTransfer,
  ProviderChange, Cost, SourceConflict, OutcomeUnknown. Each record has a stable
  content/dedupe hash ID, owner, workload, agent, project, task, checkpoint, task
  revision, scope digest, expected answer type, options, permission scope labels,
  priority, optional expiry, timestamps and status (`Pending`, `Deferred`, `Answered`,
  `Expired`, `Invalidated`, `Cancelled`).
* Validation refuses empty/control-character identities, missing/duplicate options,
  choice requests with fewer than two options, and credential/token-like text or scope
  labels (`Bearer …`, `password=`, `token=`, `api_key`, `sk-…`). Credentials never enter
  question text.
* `ask` is idempotent for the same stable request; an ID/hash clash with different
  content is refused. Requests survive restart and channel failure (the request is
  saved before notification; a test adapter failure is reported but does not lose it).
* Transport-neutral `InboxChannel` contract with `Desktop`, `Web`, `MailCraft`,
  `SmsGateway`, `Voice`, `Mobile`, `Test` kinds and an in-memory desktop/recording
  adapter with unread count, mark-read and simulated failure. External paid channels
  are not wired.
* Natural-language reply parsing is separate from deterministic authorization:
  * plain exact approval (`ano`, `yes`, `schvaluji`, `souhlasím`, `pokračuj`, …)
    approves a confirmation request;
  * conditional approval (“Ano, můžeš pokračovat, ale zatím nic nepublikuj.”,
    “udělej to až po kompilaci”, “and also ask Gemma”, …) returns
    `NeedsClarification` and leaves the request `Pending` with no answer;
  * reject (`ne`, `no`, `zamítám`, `reject`) records rejection;
  * choice parsing accepts ordinals and phrases (“první dvě varianty schvaluji, třetí
    ještě promyslíme” → select first two, defer third; “first two”; “all options”),
    enforces option bounds, multiple=false single selection, and refuses unknown
    option mentions;
  * deferral (“Připomeň mi to zítra…”, “defer”, “later”) marks `Deferred`; a deferred
    request remains answerable later;
  * free-text questions take the owner's text as information, never as approval.
* Revision or scope changes invalidate a stale request (`task_revision_changed` /
  `scope_changed`); answering a stale request never approves. Expiry never approval;
  owner mismatch returns NotFound (no cross-owner leak).
* `cancel` cancels only an open inbox request.
* Answering/cancelling/expiring/invalidating delivers the durable WaitService event
  `inbox:<request_id>` (`Succeeded` or typed `Failed(reason)`) so a task waiting in a
  freed inference slot wakes through the existing durable event/wait path. Clarification
  and deferral do not wake work.

## Verified (`agent_inbox`, 6/0 local)

1. Durable idempotent question across restart, notification unread count, answer text.
2. Conditional natural approval requires clarification and never approves; exact plain
   approval succeeds.
3. Natural choice selects first two and defers third without expanding bounds; unknown
   option/ambiguous multiple selection rejected.
4. Deferral stays open; owner isolation; revision invalidation; expiry never approval.
5. Credentials refused; channel failure does not lose the request.
6. Natural answer wakes a registered WaitService event once; clarification and deferral
   do not wake it.

## Remaining for a desktop-usable whole

* Desktop UI: inbox panel/dialog and non-intrusive unread indicator, natural-language
  reply box, request detail (agent/task/revision/scope/options/checkpoint), open chat and
  project actions, EN/CS/AR localizations in both trees, high-contrast/icon status.
* Binding to live chat/room session store, automatic scheduler resume with the reply in
  the task context, and scheduler `WaitForUser`/`WaitForApproval` provider actions.
* Live authorization/approval operation matching beyond the revision/scope digest hook
  (exact operation, target and source revisions must be supplied by the app layer),
  outcome-unknown owner decision UI, source-conflict flow.
* Future channels (web/MailCraft/SMS/voice/mobile) remain interfaces only.
* Task board UI and remaining P2/CHAT.3b/P4 priorities.
