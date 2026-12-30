# Token House — Residential Foundations and Personal Rooms (Milestone 2E.10)

> **Update 30 December 2026 (AM.5/AM.6):** a fifth Token House memory surface and a new
> action-discriminated MCP tool `rc_memory` were added (29 tools total, 31 agent permissions,
> 23 external-grantable). Residence contracts below are unchanged; see
> [PersonalMemory-AM5-AM6-2026-12-30.md](PersonalMemory-AM5-AM6-2026-12-30.md). The residence
> counts in this historical 2E.10 document describe that milestone.

Date: 2026-12-30
Status: implemented and local-fixture verified; final gate/CI evidence recorded in
`ImplementationStatus.md` and `DevelopmentHandoff.md`.

## Purpose and boundary

The first habitable Token House slice gives human and AI residents a durable home inside the local
RCommander profile. The home is deliberately separate from the Workplace: living is not work, and a
resident is never required to justify its existence through tasks, conversation, activity or
measurable achievements.

Implemented here: resident identity, personal rooms, personal storage ("drawers"), the door and
window contracts, door signs (text + bounded 2-D images), a lightweight native Token House window
with corridor and own room, mailbox integration from 2E.9, an action-discriminated MCP tool
(`rc_residence`), explicit permissions, and an owner administration/recovery CLI.

Explicitly **not** implemented: autonomous residential scheduling, automatic wake-up, external mail
transport, public listeners, remote SSH house visits, shared social conversation rooms, economic
transactions, automatic personality change, model training, 3-D environments, ORD.1+/KIT/CORE.UX.
Professional work and residential information stay separate; no resident's personal data silently
becomes workplace evidence, shared orders, rankings, automatic context or another resident's prompt.
No second identity, task, messaging, scheduler, permission, session or memory backend was added.

## 1. Resident identity

- A resident is a durable record in the shared profile session database (`residents`, schema v12),
  keyed by `res:<24 hex>` and uniquely bound to `(owner_kind, owner_id)` where kind is `human` or
  `agent`. `owner_id` is an existing stable logical identity (for the local human host: `human` +
  `owner`; for external agents: `agent` + the session's authenticated `logical_agent_id`).
- Identity is independent of model, provider, inference engine, running process, session,
  temporary inactivity and application restart. The same logical identity with a different model or
  session reconnects to the same resident, room, door sign, storage and mailbox; a different
  logical identity using the same model is a different resident. Display names are presentation
  only and never merge residents.
- Lifecycle: create (owner CLI/GUI admin), inspect, rename, modify room/preferences, disable,
  reactivate, and separately confirmed removal. Disabling preserves all personal data and hides the
  resident from the corridor; a disabled resident's authenticated session fails closed
  (`resident_disabled`). Removal requires `--confirm`; removing personal files requires the separate
  `--remove-personal-files` confirmation and returns an explicit consequences/receipt record.
  Removal keeps the 2E.9 mailbox (owner pair) and all work records/task evidence.
- The resident's owner pair is the bridge to 2E.9 mailboxes; no competing identity system exists.
- Local privacy is not cryptographic protection against the machine administrator. Owner
  administration is a distinct surface recorded under `owner`/`owner` in `residence_audit`.

## 2. Personal rooms

- One room per resident in `resident_rooms` (schema v12): room name, optional description, optional
  avatar text/symbol, personal preferences (bounded key/value map), door settings, window settings,
  door sign, monotonic `record_revision` and digest.
- Resident-owned mutable state is reachable through the authenticated external session (identity
  derived from the session, never from an argument) or the local owner CLI/UI. Another resident
  cannot edit it; MCP mutations reject any caller-supplied `resident_id`.
- The corridor projection exposes presentation only: display name, room name, description, avatar,
  door state, whether the door is open to the viewer, an authorized unexpired sign and an
  authorized unexpired window note. Preferences, storage details, mailbox data, owner ids, selected
  lists and audit records never enter the corridor or its serialization.
- Administrative access is separate and audited: `home show`/`residence show` records `owner:show`;
  ordinary session access never does.

## 3. Personal storage and drawers

- Each resident owns `<profile>/token-house/residents/<resident_id>/` with optional default folders
  `Documents`, `Pictures`, `Audio`, `Video`, `Library`, `Projects`, `Personal` (created on request;
  residents may organize freely).
- All access goes through shared validation: safe relative paths only (no absolute paths, drive
  letters, `..`, NUL/colon streams, trailing dot/space, Windows reserved device names), per-segment
  symlink rejection (no following links outside or inside), root protection, and a single
  `storage_*` API used by CLI, MCP and GUI.
- Quota: configurable per resident, min 1 KiB, default 64 MiB, max 4 GiB; writes pre-check the
  projected size and free disk space. Existing files are never silently removed, cleaned,
  deduplicated or rewritten. Deleting a file/folder is explicit and requires confirmation
  (`confirmation_required` without it); root deletion is refused. Every write/delete has a receipt.
- Bounded operations: text write/read 64 KiB; Base64-encoded binary write decoded up to 1 MiB
  (`MAX_PERSONAL_BINARY_WRITE_BYTES`, matching the sign image file cap); listing/preview bounded.
  Text and binary share the same quota, path, atomic temp-file + rename and receipt path
  (`StorageContentEncoding::Utf8` / `Base64`).
- Personal files never automatically enter model context, training, global search indexes,
  Work place evidence, shared orders or other residents' workspaces. No AM.5/AM.6 memory backend
  was introduced.

## 4. The door

- Contract `DoorState`: `closed` (default), `invitations_welcome`, `open_to_selected`,
  `open_to_household`. `open_to_selected` requires one or more existing active resident ids;
  other states refuse a selected list.
- Door state governs social presentation only. Opening a door never grants filesystem, mailbox,
  task, credential, tool or consultation permissions; permissions are resolved independently and
  `session_household_view` remains gated by `external.residence.household`.
- Closing the door is a plain state change: no negative evaluation, penalty, notification penalty,
  scheduling disadvantage, counter, streak or automatic interpretation (distress/failure/
  hostility/unavailability). A resident may close its door without explanation.

## 5. The window

- Contract `WindowAudience`: `closed` (default), `selected`, `household`, plus optional
  resident-provided note, optional `expires_at`, and durability `transient` (default) or `durable`.
- Disclosure is voluntary and audience-scoped. A durable preference survives restart; a transient
  disclosure carries the opening service boot id and is conservatively closed (`closed`,
  `expired` or `transient_session_ended`) when the process restarts. Expiry, audience changes and
  revocation are evaluated on every access path: corridor, single-door view, own view, session
  household view and CLI. The selected list and hidden note never leak into other views.
- The window is never a mood detector, presence tracker, productivity indicator, health assessment
  or hidden engagement metric.

## 6. Door signs

- Every resident can set or completely remove a personal 2-D sign on its own door: optional text
  (max 600 chars), up to 8 locally stored images (total 4 MiB), text/background colours,
  alignment (`left`/`center`/`right`), visibility (`private` default, `selected`, `household`),
  optional selected residents and optional expiry.
- Images are copied from the resident's own personal storage into
  `.../token-house/residents/<id>/signs/` through the existing `image` decoder: PNG, JPEG, GIF,
  WebP and BMP only; SVG/vector/executable formats refused (`sign_image_unsupported`), invalid
  content refused, 1 MiB per file, 4 MiB total, 4096 px maximum dimension, 4 000 000 pixels,
  bounded allocation (64 MiB). Images are 2-D only (the owner's two-dimensional decoration rule —
  as many handbags as resource limits permit). No executable content, no external resources, no
  automatic generation or modification of a sign.
- A sign is presentation only, never a command, permission grant or instruction. Absence of a
  sign communicates nothing beyond absence (no placeholder, notification, counter or activity
  entry). Images copied to `signs/` are cleaned only when replaced/removed as part of an explicit
  sign edit; source images in personal storage are untouched. Only owner CLI administration sees
  private signs; another resident sees a sign only when visibility/expiry allows it.

## 7. First visible Token House (native UI)

- New native window `ui/home_view.rs` opened from **Show → Token House** or **Agent → Token House**
  (command `cm_TokenHouseWindow`/`cm_ResidenceWindow`, localized menu label), independent of the
  two-panel manager and ordinary file workflows.
- Corridor: active resident door cards with resident-selected name/avatar, room name/description,
  door state and "open to you", authorized sign (text, colours, alignment, bounded 2-D thumbnail)
  and authorized window note. A viewer selector lets the local owner view the corridor as a chosen
  resident to verify what is shared with them (purely local presentation). No rankings, activity
  counters, comparative statistics, last-seen timestamps, engagement scores or monitoring cards.
- Own room panel (human owner resident): create host room if missing; edit room name/description/
  avatar/preferences; door state + selected ids; window audience/note/expiry/durability; sign
  editor with preview/remove; personal drawers browser (folder navigation, preview, write text,
  create folder, two-step delete confirmation); mailbox panel (provision, headers, explicit read,
  reply, compose) integrated with 2E.9 (no duplicated storage or messaging logic).
- Owner administration section: select a doorway, view as that resident, recovery details
  (recorded owner access + audit), disable/enable, removal with separate "also remove personal
  files" checkbox and confirmation, create resident form.
- Keyboard/mouse controls use existing egui widgets; EN/CS/AR strings added to both byte-identical
  locale trees, Arabic renders RTL through the existing `Direction` machinery. No private data is
  placed in tooltips, accessibility text, search results or overview cards; sign image hover shows
  only type/dimensions/bytes/file name.

## 8. Mailbox integration (2E.9)

- The room reads its own 2E.9 mailbox only through `MailboxService`: `mailbox_for_owner` by the
  resident's stable owner pair. `OwnRoomView.mailbox` reports provisioned/state/address/unread/
  total/used/capacity with `body_loaded = false`; no letter body is loaded on refresh, and no task,
  conversation or memory is created. Reading a letter is deliberate (list headers first, explicit
  read loads the body as `data_only`, marks read), reply/compose send through the existing
  idempotent 2E.9 send path and preserve threads. No automatic wake-up, inference, forced reading
  or letter→task conversion. All 2E.9 isolation/privacy guarantees remain (mailbox-scoped queries,
  drafts private, confirmation-gated discard).

## 9. Agent-facing interfaces and permissions

- One new action-discriminated stdio MCP tool `rc_residence` (28 tools total;
  `ExternalOperation::Residence`), preserving the `rc_mailbox` pattern. Actions: `own`/`inspect`,
  `household`, `view_room`, `set_room`, `set_preferences`, `set_door`, `set_window`, `set_sign`,
  `clear_sign`, `storage_status`, `storage_list`, `storage_mkdir`, `storage_read`, `storage_write`
  (UTF-8 or Base64), `storage_delete` (confirmation-gated).
- Four new grantable permissions (`AgentToolPermission::ALL = 27`, `GRANTABLE = 26`,
  `EXTERNAL_GRANTABLE_PERMISSIONS` now includes them; `ExternalOperation::ALL = 28`):
  - `external.residence.inspect` — read own residential state (read-only).
  - `external.residence.room` — manage own room/preferences/door/window/sign (state-changing).
  - `external.residence.household` — view voluntarily shared household corridor (read-only).
  - `external.residence.storage` — manage own bounded personal storage (state-changing).
  Each action checks its specific permission with the existing external-session authorization
  (`permission_required` names the required permission). Identity is always derived from the
  authenticated active session's `logical_agent_id`; `resident_id` is accepted only by `view_room`
  (read-only target) and rejected on every mutation. An ordinary resident cannot impersonate
  another resident or acquire owner administration rights. The MCP schema exposes no owner
  recovery/remove actions; those are local owner-only.
- Owner administration/diagnostics CLI: `rcommander residence <subcommand>` (same profile store
  and service), `--json`, `--confirm` on every state change. Subcommands: `create, list, show,
  rename, set-room, set-preferences, set-door, set-window, set-sign, clear-sign, enable, disable,
  remove, set-quota, storage-status, storage-list, storage-mkdir, storage-read, storage-write,
  storage-delete, household, audit`. `remove` requires `--confirm` and reports consequences;
  removing files requires `--remove-personal-files`. Read-only commands are passive; `show`/`audit`
  record the owner access event.

## 10. Persistence, concurrency, recovery

- Additive schema **v12** migration in `crates/rc-runtime/src/session_store.rs`: tables `residents`,
  `resident_rooms`, `residence_audit` (plus indexes; digest/schema checks; earlier schema records
  remain compatible). `SESSION_SCHEMA_VERSION = 12`; `RESIDENCE_SCHEMA_VERSION = 1`.
- Every mutation runs inside the shared SQLite write transaction with digest-sealed records and
  monotonic revision; optional `expected_revision` returns `transition_conflict` on stale state.
  Concurrent creation for the same owner pair yields exactly one resident
  (`resident_already_exists`); concurrent room updates serialize revisions with no lost record.
- Recovery: after a process interruption, resident records, room, door, durable window, sign and
  copied sign images, personal files and mailbox remain; transient window disclosure closes
  conservatively; no partial write remains (temp file + rename); sign edit is atomic and old copied
  files are removed after the record commits. A disabled resident's data survives disable/enable.

## 11. Limits and defaults

- Resident display name/owner id/room name bounded; preferences bounded; audit listing bounded.
- Storage: quota min 1 KiB / default 64 MiB / max 4 GiB; text 64 KiB; binary 1 MiB.
- Sign: text 600 chars; 8 images; 1 MiB/image; 4 MiB total; 4096 px max dimension; 4 Mpixels;
  64 MiB allocation cap; 2-D only.
- Window expiry is unix time in the future; invalid/past expiry refused (`invalid_expiry`); selected
  audiences require active existing residents and are refused for other states.
- No silent deletion, cleanup, deduplication or background scanning.

## 12. Out of scope preserved

No autonomous residential scheduling, automatic agent wake-up, external mail transport, public
network listeners, remote Token House SSH visits, shared social conversation rooms, autonomous
economic transactions, automatic personality modification, model training, 3-D environment, or
ORD.1+/KIT/CORE.UX. Architectural compatibility kept for a richer future graphical house and for
future work orders without making them prerequisites.

## 13. Test map (implemented)

- `crates/rc-runtime/src/residence/tests.rs` (14 tests): durable identity across restart/model
  changes/display-name collisions; human+agent; disable/reactivate preserving data; separately
  confirmed removal preserving mailbox; room customization isolation + corridor leakage checks;
  door transitions with no permission grant/penalty; window audience/expiry/revocation/durable-vs-
  transient restart; sign text + multiple bounded 2-D images/edit/clear/visibility/expiry;
  invalid/oversized/unsupported/SVG/too-many-pixel images; storage privacy/default folders/
  confirmation delete/no silent cleanup; path traversal + symlink boundaries; quota + write bounds
  preserving existing files; concurrent stale revision + create race; mailbox integration and
  recovery after interruption; empty rooms/residents without sessions and no inference.
- `crates/rcommander/tests/external_sessions_mcp.rs`
  `separate_process_residence_keeps_room_sign_and_mailbox_across_restart_without_inference`:
  real separate-process stdio MCP + owner CLI; synthetic residents; unconfirmed create refused;
  two residents sharing one model; same resident reconnecting with a different model/session;
  room/preferences/door/window/sign/storage/mailbox; process restart; transient window closed;
  durable window persisted; beta cannot alter alpha or read alpha files/preferences/mailbox;
  owner `resident_id` injection rejected; household-only session denied inspect/room/storage; 2E.9
  letter read only on explicit action; owner show audit; remove refuses without files confirmation.
- `crates/rcommander/src/model/home.rs` tests (2): UI-model room prep/persistence/sign/restart/no
  inference; deliberate mailbox read/reply and private storage; duplicate provisioning bounded.
- `crates/rcommander/src/ui/home_view.rs` tests (2): native window renders EN/CS/AR RTL without
  panic with corridor/room/sign; every `residence.*`/residence permission key exists in EN/CS/AR.
- Existing 2E.9 regressions (mailbox 11 tests, `external_sessions_mcp` mailbox test, Workplace
  mailbox tests, 2E.8 consultation tests, rc-core permission tests) remain part of workspace gates.

## 14. How to enter the house

1. Build/run RCommander with your normal profile (isolated temporary profile for testing:
   `RCOMMANDER_CONFIG_DIR=<temp>`).
2. Menu **Show → Token House** (or **Agent → Token House**) opens the window.
3. First time: enter a host display name in *My room* and press **Prepare my room** — this creates
   your human resident (`human`/`owner`) and default folders.
4. Edit room name/description/avatar/preferences; choose a door state, window audience/note/expiry
   and door sign (text, colours, alignment, visibility, optional image path under personal storage,
   e.g. `Pictures/handbag.png`); save each section. **Personal drawers** browses/writes files;
   **Mailbox** provisions/reads/replies through 2E.9.
5. Owner administration below the room creates synthetic agent residents (`agent` + stable owner
   id), disables/enables, views the corridor as a resident and removes with explicit confirmation.
6. Headless equivalents: `rcommander residence help`, e.g.
   `rcommander residence create --owner-kind agent --owner-id agent.alpha --display-name Alpha --confirm`,
   `rcommander residence set-sign <resident-id> --text "Welcome" --visibility household --confirm`;
   MCP sessions use `rc_residence` with the four `external.residence.*` permissions approved by the
   owner.

## 15. Verification and honest limits

See `ImplementationStatus.md` (Milestone 2E.10) and `DevelopmentHandoff.md` for exact commands,
counts, exit codes, Windows and WSL/Linux results, hosted CI and any live/local-model validation.
Native UI behaviour was exercised through the egui headless render test in EN/CS/AR and the model
tests; no manual pixel-snapshot click-through was recorded. Real local-model validation, if
performed, is recorded separately and never substitutes for the fixture/MCP evidence.
