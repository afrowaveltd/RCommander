# Personal mailboxes and asynchronous communication — Milestone 2E.9

Date: 2026-12-29
Status: implemented and fixture-verified; local live-model validation and hosted CI evidence are
recorded in `ImplementationStatus.md` and `DevelopmentHandoff.md`.
Scope: durable, private, personal correspondence for human and AI participants, built over the
existing profile session database, external-session identity/permission primitive and 2E.6–2E.8
workplace. No second messaging engine, task store, scheduler, permission registry, database,
network listener or mail server was introduced.

## 1. Communication philosophy

TokenHouse keeps these channels distinct: direct communication, work instructions, consultation,
personal mailbox and (future) social rooms. A personal message:

- is **not** a task and never creates a durable task, work request, consultation or conversation;
- creates **no obligation** to respond; reading does not imply acceptance or agreement;
- may remain unread indefinitely without any failure, metric or penalty;
- never wakes a resident, starts inference, consumes tokens or opens links/resources;
- is stored as untrusted **data only**; instructions inside a message never grant filesystem,
  network, execution, credential or workspace permissions.

There are no reputation scores, participation metrics, behavioural penalties or leaderboards.

## 2. Durable mailbox identity

Schema **v11** (additive, same `<profile>/session.sqlite3`) adds `mailbox_identities`,
`mailbox_aliases`, `mailbox_messages`, `mailbox_recipients`, `mailbox_items`, `mailbox_drafts`,
`mailbox_preferences` and `mailbox_idempotency`. All sealed records store canonical JSON plus a
SHA-256 `record_digest`; every load verifies digest and profile identity, and a tampered row
returns `storage_corrupt`. Older databases migrate in place; v10 and earlier consultation/round
data remain untouched and compatible.

A mailbox belongs to a durable owner identity, never to a process, model, provider, inference
session, external session, hostname or loaded weights:

- `mailbox_id` — stable `mbx:<hash>` identity;
- `owner_kind` + `owner_id` — stable owner reference (`human`/`owner` for the human resident,
  `agent`/`<logical_agent_id>` for an AI resident); one active mailbox per owner pair;
- `display_name`, local `address` (`<local>@tokenhouse.local`) and optional unique `aliases`;
- `state` (`active`/`disabled`), `capacity_bytes` (default 16 MiB, range 256 B – 256 MiB);
- `external_bindings` — metadata-only extension point for future external transports (provider,
  external address, state, verified flag; never credentials);
- timestamps and a sealed monotonic record revision.

The external-session adapter resolves the acting mailbox exclusively from the authenticated
session's `logical_agent_id` and requires the owner-granted `external.mailbox` permission. A
resident may change model version, provider, machine, runtime or session credentials and keep the
same correspondence: a new approved session with the same durable logical identity maps to the
same mailbox. A different session for the same human/AI identity, a revoked/expired session, a
disabled mailbox and an unprovisioned identity fail closed with stable codes
(`mailbox_not_provisioned`, `mailbox_disabled`, `session_revoked`, `permission_required`, ...).
The owner CLI manages mailbox identities (`mailbox create|show|list|set-capacity|enable|disable`).

## 3. Message domain and delivery semantics

A submitted message is immutable: `mailbox_messages` stores `id`, sender mailbox/address,
thread id, `to`/`cc`/`bcc` recipient refs, subject, body, optional language, advisory priority,
optional labels (on the sender's copy), structured references, attachment metadata, reply/forward
references, created/submitted timestamps and digest. Message content is never rewritten,
translated, summarized or executed; Unicode, Markdown-style text and RTL content are preserved
verbatim. Credential-like content is refused at submission with `secret_material_rejected`.

Delivery is purely local and transactional in one SQLite `BEGIN IMMEDIATE` transaction:

- sender gets a `Sent` copy (read), every other recipient gets an `Inbox` copy (unread);
- `bcc` recipients receive a copy, but `bcc` is visible only on the sender's own sent copy and is
  never leaked in recipient headers/details or auto-included by reply-all;
- recipients are resolved from mailbox id, full address, local part or alias; unknown recipients
  fail with `recipient_not_found`, disabled ones with `recipient_unavailable`; duplicates are
  collapsed with `to` taking precedence over `cc`/`bcc`; max 32 distinct recipients;
- sender and every recipient are capacity-checked **before** any row is written; if any mailbox
  lacks room the whole send fails (`mailbox_capacity_exceeded` or
  `recipient_capacity_exceeded`, without disclosing recipient identity) and no partial Sent or
  Inbox copy is left behind;
- successful sends store an idempotency record keyed by sending mailbox + key and a digest of
  the content; retries replay the same `message_id`/`thread_id` with `duplicate_replay: true`,
  while a different payload with the same key returns `idempotency_conflict`.

Limits: subject 300 chars, body 64 KiB, 32 recipients, 16 labels × 48 chars, 16 structured
references × 200-char id, 16 attachment metadata entries (metadata only: id, name, MIME type,
size, optional hex digest/workspace ref; no content bytes or unrestricted transfer), 120-char
idempotency key, page default 20/max 50. Delivery creates **zero** durable tasks, conversations,
consultation rounds/series or inference requests.

## 4. Offline, sleeping and unavailable residents

Delivery touches only the recipient mailbox row and item rows; the recipient's session, model
and process are not consulted and need not exist. An offline, sleeping, unloaded or migrated
resident therefore receives correspondence durably. On the next authorized activation a session
can discover:

- `status` — unread count, total messages, draft count, latest message timestamp, `since`
  parameter with `new_messages_since`, used/remaining capacity, advisory notification flag;
- `list` / `unread` / `search` — bounded, paginated **headers only** (no body), filterable by
  folder, unread, label, starred, since, sort; context-efficient for small windows;
- `read` — explicit retrieval of one full body/detail (does not mark read);
- `thread` — ordered headers for one thread with optional `include_bodies` and pagination.

Listing never loads all bodies into a model context; no automatic answer, wake-up, inference,
token spend or paid call occurs because a message was delivered. Marking read/unread is a
separate explicit operation.

## 5. Ownership, privacy and trust boundaries

Every list/search/read/thread/mutation query is scoped by the authenticated `mailbox_id`; there
is no caller-supplied mailbox parameter on the external surface. A message not present in the
acting mailbox is indistinguishable from a missing one (`message_not_found` / `thread_not_found`),
and drafts answer `draft_not_found`; another mailbox's state, drafts, counts, storage, export and
search results reveal nothing. One recipient's read/unread, star, labels, archive/trash and
permanent deletion change only that mailbox's item; another mailbox's copy is untouched. Message
content is immutable and shared only through independent per-mailbox item pointers.

The local profile owner (administrative/recovery surface) can inspect/manage any mailbox in the
same profile through the local CLI; this is profile-local recovery, not a remote privilege and
not cryptographic privacy against a machine administrator. No claim of encryption at rest
against the OS administrator is made. Messages carry `content_trust: "data_only"` and references
are metadata only: opening a reference resolves permissions independently, and holding a
reference grants nothing. No automatic command execution, link opening or remote resource load
exists; private bodies are not written to audit notes or diagnostic logs.

## 6. Folders, threading, drafts and personal organization

Standard folders are `inbox`, `sent`, `drafts`, `archive`, `trash`. Mutable personal state lives
in `mailbox_items` (folder, read, starred, muted, labels, previous folder); drafts live in
`mailbox_drafts` and may be edited (monotonic revision), sent (consumed atomically) or discarded
only with explicit confirmation. Drafts are mailbox-private and count against capacity.
Organization operations: `mark_read`/`mark_unread`, `flag` (star/mute/labels), `move`
(inbox/archive/trash), `archive`, `trash`, `restore` (returns to the remembered previous folder,
default inbox), explicit two-step permanent `delete` (must already be in Trash, requires
confirmation; removes only that mailbox's copy, and purges shared message rows only when no
mailbox item remains), `discard_draft` (confirmation), preferences (notifications, summary,
muted thread ids, quiet hours advisory), storage view, and portable export.

Threading: new compose creates a thread; `reply` uses the original thread, sets `reply_to`,
defaults subject `Re: <subject>`, and replies to the original sender; `reply_all` adds the
original `to`/`cc` except the sender and never includes any `bcc`; `forward` creates a new
thread, sets `forward_of`, defaults subject `Fwd: <subject>`, and requires explicit recipients.
A thread view returns only entries visible in the acting mailbox, ordered chronologically with
pagination.

## 7. Priority, notifications, capacity and export

Priority (`low`/`normal`/`important`/`urgent`) is advisory only; it never overrides recipient
autonomy, permissions, availability or budgets. Preferences are advisory (notifications enabled,
summary enabled, muted thread ids, quiet hours text like `22:00-07:00`); no notification content
is pushed to unauthorized users and no wake-up scheduler exists. Notification status only
reports counts/flags.

Storage: `storage` returns capacity, used, remaining, message/draft counts, per-folder
total/unread/bytes, trash bytes, attachment-metadata count, `export_supported: true` and
`silent_deletion: false`. Saving a draft/sending checks capacity transactionally and preserves
old drafts/messages on failure. No automatic deletion exists; only explicit permanent deletion
or draft discard frees space. `export` (CLI `mailbox export`, domain `export_mailbox`) produces a
portable `rcommander-mailbox-export-v1` document with mailbox identity metadata, preferences,
messages (including state/body/references/attachments metadata) and drafts, explicitly excluding
credentials, session secrets and unrelated profile data.

## 8. Integration with existing communication

- **External sessions and MCP**: one new stdio MCP tool `rc_mailbox` (27 operations total) uses
  the existing `rc_session_request`/owner approval flow, one-time credentials, active-session
  authentication and the new grantable permission `external.mailbox` (code `external.mailbox`,
  owner-granted, non-read-only, never implied by other grants). External operation
  `Mailbox` is state-mutating and never exposed as a listener.
- **Durable Workplace**: consultations, rounds and series remain separate; mailbox messages do
  not appear in the conversation inbox (`rc_agent_inbox`), and 2E.6–2E.8 flows are unchanged.
  The Workplace sidebar gains a **Mailboxes** strip; the mailbox pane provides selector/folder
  buttons with unread counts, search, storage summary, header list with unread/star indicators,
  message detail (body, advisory priority, references/attachments metadata marked metadata-only),
  thread list, actions mark read/unread, star/unstar, archive, trash, restore, explicit permanent
  delete in Trash, reply, forward, Compose/Save draft/Cancel, draft list with edit and confirmed
  discard. Compose is session-only until Send/Save draft; the pane only renders data and never
  executes or opens content. All new labels exist in EN/CS/AR in both byte-identical locale trees
  with existing RTL behaviour.
- **Owner CLI**: `rcommander mailbox create|list|show|set-capacity|enable|disable|folders|storage|status|list-messages|read|thread|send|reply|forward|save-draft|discard-draft|mark-read|mark-unread|flag|move|archive|trash|restore|delete|preferences|export`
  (`--json` supported; every state change requires `--confirm`, exit 2 without it). It opens the
  profile database directly, never boots the GUI, starts inference or contacts external mail.
- **Structured references** (conversation, consultation_round, consultation_series, finding,
  work_request, document, workspace_resource) and attachment metadata are stored as inert
  metadata; conversion of a message into a work request or consultation is deliberately not
  automatic (future explicit authorized action).
- **Context budgets**: headers-only listing/search, one-body read, paged threads and bounded
  fields mirror the 2E.8 snapshot approach; full logical content remains in SQLite and is
  retrieved incrementally.

## 9. Future external mail integration

The domain keeps internal identity/message ids, external address/bindings, transport and
synchronization state separate: `MailboxTransportBinding` metadata is an unused extension slot
today, and every service operation is transport-independent. A future adapter (SMTP submission,
IMAP/JMAP sync, self-hosted Exchange-compatible or Afrowave mail) can map local residents to
external accounts and add delivery/sync jobs through a new adapter without redesigning mailbox
identity, folders, threading, privacy scoping or storage. No external email was sent, no DNS or
external account was configured, and no network listener exists in this milestone.

## 10. Token House residents and personal living spaces (architectural note)

A future resident's personal living space can treat its mailbox as a durable room of its own:
the mailbox identity is bound to the resident's stable logical soul identity rather than to a
particular model or machine, so correspondence and thread history persist while residents move
between local inference runtimes or sleeping schedules. A resident activation flow can call
`status(since)` and `unread` to decide deliberately whether to inspect letters, then `read` one
selected message and optionally `reply` — no mailbox event wakes a resident or spends tokens by
itself. Personal folders, labels, drafts and muted threads are private to the resident's space;
the human owner retains local profile recovery through the CLI. Future social rooms and
resident-managed export/backup can consume the same mailbox events/export format without
replacing the mailbox domain or adding a parallel store. This milestone deliberately does not
implement residential scheduling, autonomous wake-up, shared rooms, external mail servers or
agent personality/reputation systems.

## 11. Tests and verification mapping

- `crates/rc-runtime/src/mailbox/tests.rs` — 11 focused tests covering Scenario A
  (offline delivery + restart + new session identity + reply/thread + no tasks/conversations),
  Scenario B (privacy across list/search/direct id/thread/serialization/export/mutations/drafts),
  Scenario C (independent multi-recipient organization, bcc privacy, copy-scoped deletion,
  restore), reply/reply-all/forward threading, drafts edit/send/discard, Scenario E capacity
  exhaustion and atomic preservation, Scenario D/F inert instructions/references/attachments and
  consultation access not granted, Scenario G idempotency/duplicate prevention/concurrent
  separate SQLite handles/restart, search/sort/labels/preferences/export/schema v11 migration, and
  invalid transitions/secrets/bounds.
- `crates/rcommander/tests/external_sessions_mcp.rs` —
  `separate_process_mailboxes_deliver_to_sleeping_resident_and_keep_privacy`: real
  `external-mcp` child processes + owner `mailbox`/`external-sessions` CLI processes with a temp
  profile, offline delivery while no session exists, new-process/new-session same identity
  discovery, headers-only unread, explicit read/mark read/reply/thread, private drafts and
  confirmation-gated discard, preferences/storage, consultation reference not granting access
  (permission_required), another resident unable to search/read/thread/draft, export without
  credentials; tool count updated to 27.
- `crates/rcommander/tests/durable_workplace.rs` —
  `workplace_mailbox_views_compose_and_actions_are_bounded_and_durable`: model refresh/select,
  folder counts/status/storage, message detail/thread, mark read/star, reply send, archive,
  draft save/edit/discard, refused send with no recipient, and fresh model over the same profile.
- `crates/rcommander/tests/i18n_keys.rs`, `rc-i18n` tests; permission counts updated in
  `rc-core` (`ALL` 23, `GRANTABLE` 22), `EXTERNAL_GRANTABLE_PERMISSIONS` 15.
- Local optional live validation and hosted CI evidence are recorded in
  `ImplementationStatus.md` / `DevelopmentHandoff.md`.

## 12. Known limitations and recovery

- No external transport, mail server, DNS, network sync or public listener; external bindings
  are metadata only.
- No attachment content transfer: metadata/extension boundary only.
- No cryptographic privacy against a machine administrator; local owner CLI is the legitimate
  profile recovery surface. WAL + `synchronous=FULL` and `BEGIN IMMEDIATE` transactions provide
  durable local commits; every mutation is transactional and idempotent send replays survive
  restart. Mailbox tables live in the existing schema-v11 migration path (fresh init, reopen,
  future-schema and tampered record checks are covered by existing store tests and mailbox digest
  checks).
- No automatic conversion to work/consultation, no reply-all drafts in the UI (compose supports
  reply/forward), no custom folders (labels cover personal organization), no autonomous wake-up
  or paid inference. Release not published.
