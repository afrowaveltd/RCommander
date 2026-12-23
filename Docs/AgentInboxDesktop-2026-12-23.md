# Agent Inbox desktop bridge and long-menu scrolling (2026-12-23)

## Long menus

`ui::scrollable_menu` bounds application menus to 360 px with a vertical scrollbar.
Applied to top menu groups with more than ten commands, panel folder and row context
menus, and drive selector menus; short menus fit without a scrollbar. Regression test
`ui::scrollable_menu_tests` lays out a 25-entry menu and verifies it stays bounded while
all entries remain in the scroll area. Command selection dialog already scrolled.

## Desktop Agent Inbox

* `Model::agent_inbox_requests` / `agent_inbox_pending_count` read durable requests of
  the current profile owner from the shared workload journal.
* `Model::open_next_agent_inbox` and `open_agent_inbox_request` open a durable
  `Dialog::AgentInbox` with agent/project/task/checkpoint/kind/priority/prompt/
  description/options/scope and a natural-language reply field.
* `Model::answer_agent_inbox` delegates to the shared `AgentInbox` validator (never
  interprets in the view); exact approval/choice/text/deferral closes the dialog and
  reports the durable outcome, while conditional/ambiguous wording keeps it open with
  the clarification text and leaves the request pending.
* `Model::cancel_agent_inbox_request` withdraws an open request without approval.
* The menu bar shows a localized `Inbox (N)` indicator with a hover title; clicking it
  opens the oldest pending question. No modal storm: questions stay in the inbox until
  the owner opens or answers them.
* New EN/CS/AR strings added to both localization trees for all inbox labels/statuses,
  validated by `rc-i18n` 68/0.

Verified locally: `model::agentinbox` 1/0 (list/open/natural answer/conditional
clarification/durable answer), UI menu scroll test 1/0, `rc-i18n` 68/0.

## Remaining

* The indicator currently scans the workload journal each frame; a cached/pushed
  snapshot and virtualized task board remain for large workloads.
* Scheduler resume does not yet append the inbox reply into the task context; the
  durable `inbox:<id>` event wakes waits, but live session-store/scheduler binding and
  automatic multi-step resume remain open.
* Task board UI, wait adapters, handover, streaming/cancellation through scheduler,
  multi-document, P4 and future-channel integrations remain.
